// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small closed formula language for user-designed signals, for example
//! `a*sin(2*pi*f*t_s)*exp(-t/tau)`.
//!
//! It knows numbers, the time (`t` in ms, `t_s` in s), `pi`, named
//! parameters, `+ - * / ^`, brackets and the functions in [`FUNCTIONS`], and
//! nothing else: no assignment, no loops, no access to anything outside the
//! formula. The text becomes a flat list of operations that runs without
//! recursion or allocation, so length, depth and cost are all bounded
//! ([`MAX_FORMULA_LEN`], [`MAX_FORMULA_DEPTH`], [`MAX_FORMULA_OPS`]).
//! `^` binds more tightly than a sign and groups to the right: `-2^2` is -4
//! and `2^3^2` is 512. There is no implicit multiplication.

use crate::limits::{
    MAX_FORMULA_DEPTH, MAX_FORMULA_LEN, MAX_FORMULA_OPS, MAX_FORMULA_PARAMETERS, MAX_NAME_LEN,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Names a parameter may not take, besides the function names.
pub const RESERVED_NAMES: &[&str] = &["pi", "t", "t_s"];

/// Why a formula was refused. `position` counts characters from 0.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FormulaError {
    #[error("the formula is empty")]
    Empty,
    #[error("the formula has {length} characters; at most {max} are allowed")]
    TooLong { length: usize, max: usize },
    #[error("the formula is nested more than {max} levels deep")]
    TooDeep { max: usize },
    #[error("the formula needs more than {max} operations per sample")]
    TooCostly { max: usize },
    #[error("the formula uses more than {max} parameters")]
    TooManyParameters { max: usize },
    #[error("unexpected `{found}` at character {position}")]
    Unexpected { found: String, position: usize },
    #[error("the formula ends too early")]
    UnexpectedEnd,
    #[error("`{text}` at character {position} is not a number")]
    BadNumber { text: String, position: usize },
    #[error("there is no function `{name}` (character {position})")]
    UnknownFunction { name: String, position: usize },
    #[error("`{name}` takes {expected} argument(s), not {found} (character {position})")]
    WrongArguments {
        name: String,
        expected: usize,
        found: usize,
        position: usize,
    },
    #[error("parameter `{name}` has no value")]
    MissingParameter { name: String },
    #[error("parameter `{name}` must be a finite number")]
    BadParameter { name: String },
    #[error("`{name}` cannot be a parameter name")]
    BadParameterName { name: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Function {
    Abs,
    Ceil,
    Clamp,
    Cos,
    Exp,
    Floor,
    Ln,
    Log10,
    Max,
    Min,
    Mod,
    Round,
    Sign,
    Sin,
    Sqrt,
    Step,
    Tan,
    Tanh,
}

/// Every function of the language and its number of arguments.
const FUNCTION_TABLE: &[(&str, usize, Function)] = &[
    ("abs", 1, Function::Abs),
    ("ceil", 1, Function::Ceil),
    ("clamp", 3, Function::Clamp),
    ("cos", 1, Function::Cos),
    ("exp", 1, Function::Exp),
    ("floor", 1, Function::Floor),
    ("ln", 1, Function::Ln),
    ("log10", 1, Function::Log10),
    ("max", 2, Function::Max),
    ("min", 2, Function::Min),
    ("mod", 2, Function::Mod),
    ("round", 1, Function::Round),
    ("sign", 1, Function::Sign),
    ("sin", 1, Function::Sin),
    ("sqrt", 1, Function::Sqrt),
    ("step", 1, Function::Step),
    ("tan", 1, Function::Tan),
    ("tanh", 1, Function::Tanh),
];

/// Names and argument counts of all functions, for help texts.
pub fn functions() -> impl Iterator<Item = (&'static str, usize)> {
    FUNCTION_TABLE.iter().map(|(name, n, _)| (*name, *n))
}

/// One operation of the postfix program.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Op {
    Number(f64),
    TimeMs,
    TimeS,
    /// Index into [`Formula::parameters`]; replaced by a number on binding.
    Parameter(usize),
    Add,
    Subtract,
    Multiply,
    Divide,
    Power,
    Negate,
    Call(Function, usize),
}

/// A parsed formula whose parameters have no values yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Formula {
    ops: Vec<Op>,
    parameters: Vec<String>,
}

/// A formula with all parameters filled in, ready to evaluate.
#[derive(Clone, Debug, PartialEq)]
pub struct BoundFormula {
    ops: Vec<Op>,
}

impl Formula {
    pub fn parse(text: &str) -> Result<Self, FormulaError> {
        let length = text.chars().count();
        if length > MAX_FORMULA_LEN {
            return Err(FormulaError::TooLong {
                length,
                max: MAX_FORMULA_LEN,
            });
        }
        let tokens = tokenise(text)?;
        if tokens.is_empty() {
            return Err(FormulaError::Empty);
        }
        let mut parser = Parser {
            tokens,
            next: 0,
            depth: 0,
            ops: Vec::new(),
            parameters: Vec::new(),
        };
        parser.sum()?;
        if let Some((token, position)) = parser.peek() {
            return Err(unexpected(token, position));
        }
        Ok(Self {
            ops: parser.ops,
            parameters: parser.parameters,
        })
    }

    /// Names of the parameters in order of first use.
    pub fn parameters(&self) -> &[String] {
        &self.parameters
    }

    /// Fills in the parameters. Values the formula does not use are
    /// accepted if their names and values are valid.
    pub fn bind(&self, values: &BTreeMap<String, f64>) -> Result<BoundFormula, FormulaError> {
        if values.len() > MAX_FORMULA_PARAMETERS {
            return Err(FormulaError::TooManyParameters {
                max: MAX_FORMULA_PARAMETERS,
            });
        }
        for (name, value) in values {
            if !is_parameter_name(name) {
                return Err(FormulaError::BadParameterName { name: name.clone() });
            }
            if !value.is_finite() {
                return Err(FormulaError::BadParameter { name: name.clone() });
            }
        }
        let bind_op = |op: &Op| match op {
            Op::Parameter(index) => {
                let name = &self.parameters[*index];
                let missing = || FormulaError::MissingParameter { name: name.clone() };
                values
                    .get(name)
                    .copied()
                    .map(Op::Number)
                    .ok_or_else(missing)
            }
            other => Ok(*other),
        };
        let ops = self.ops.iter().map(bind_op).collect::<Result<_, _>>()?;
        Ok(BoundFormula { ops })
    }
}

/// True for a name a parameter may have.
pub fn is_parameter_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= MAX_NAME_LEN
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !RESERVED_NAMES.contains(&name)
        && !functions().any(|(function, _)| function == name)
}

impl BoundFormula {
    /// The value at `t_ms`. It may be infinite or not a number (`1/0`,
    /// `sqrt(-1)`); the caller must refuse such a sample.
    pub fn evaluate(&self, t_ms: f64) -> f64 {
        // The parser bounds the number of operations, and every operation
        // adds at most one value, so this can never overflow.
        let mut stack = [0.0f64; MAX_FORMULA_OPS];
        let mut top = 0usize;
        for op in &self.ops {
            let arguments = match op {
                Op::Number(_) | Op::TimeMs | Op::TimeS | Op::Parameter(_) => 0,
                Op::Negate => 1,
                Op::Add | Op::Subtract | Op::Multiply | Op::Divide | Op::Power => 2,
                Op::Call(_, arguments) => *arguments,
            };
            let base = top - arguments;
            let x = stack[base];
            let y = if arguments > 1 { stack[base + 1] } else { 0.0 };
            let z = if arguments > 2 { stack[base + 2] } else { 0.0 };
            stack[base] = match op {
                Op::Number(value) => *value,
                Op::TimeMs => t_ms,
                Op::TimeS => t_ms / 1000.0,
                // Binding replaces every parameter.
                Op::Parameter(_) => f64::NAN,
                Op::Add => x + y,
                Op::Subtract => x - y,
                Op::Multiply => x * y,
                Op::Divide => x / y,
                Op::Power => libm::pow(x, y),
                Op::Negate => -x,
                Op::Call(function, _) => call(*function, x, y, z),
            };
            top = base + 1;
        }
        stack[0]
    }
}

fn call(function: Function, x: f64, y: f64, z: f64) -> f64 {
    match function {
        Function::Abs => libm::fabs(x),
        Function::Ceil => libm::ceil(x),
        // Not f64::clamp: it panics when the limits cross.
        Function::Clamp => larger(smaller(x, z), y),
        Function::Cos => libm::cos(x),
        Function::Exp => libm::exp(x),
        Function::Floor => libm::floor(x),
        Function::Ln => libm::log(x),
        Function::Log10 => libm::log10(x),
        Function::Max => larger(x, y),
        Function::Min => smaller(x, y),
        // Takes the sign of y, so it also repeats to the left of 0.
        Function::Mod => x - y * libm::floor(x / y),
        Function::Round => libm::round(x),
        Function::Sign if x == 0.0 || x.is_nan() => x,
        Function::Sign => libm::copysign(1.0, x),
        Function::Sin => libm::sin(x),
        Function::Sqrt => libm::sqrt(x),
        Function::Step if x.is_nan() => x,
        Function::Step => f64::from(x >= 0.0),
        Function::Tan => libm::tan(x),
        Function::Tanh => libm::tanh(x),
    }
}

/// The larger value; not a number if either is not (`f64::max` hides it).
fn larger(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        f64::NAN
    } else {
        x.max(y)
    }
}

/// The smaller value; not a number if either is not.
fn smaller(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        f64::NAN
    } else {
        x.min(y)
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Number(f64),
    Name(String),
    Symbol(char),
}

fn unexpected(token: &Token, position: usize) -> FormulaError {
    let found = match token {
        Token::Number(value) => value.to_string(),
        Token::Name(name) => name.clone(),
        Token::Symbol(symbol) => symbol.to_string(),
    };
    FormulaError::Unexpected { found, position }
}

fn tokenise(text: &str) -> Result<Vec<(Token, usize)>, FormulaError> {
    let chars: Vec<char> = text.chars().collect();
    let skip = |mut at: usize, wanted: fn(char) -> bool| {
        while chars.get(at).is_some_and(|c| wanted(*c)) {
            at += 1;
        }
        at
    };
    let digits = |at: usize| skip(at, |c| c.is_ascii_digit());
    let mut tokens = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let start = at;
        if c.is_ascii_whitespace() {
            at += 1;
        } else if c.is_ascii_digit() || c == '.' {
            at = digits(at);
            if chars.get(at) == Some(&'.') {
                at = digits(at + 1);
            }
            if matches!(chars.get(at), Some('e' | 'E')) {
                let sign = usize::from(matches!(chars.get(at + 1), Some('+' | '-')));
                at = digits(at + 1 + sign);
            }
            // A letter or point straight after the number belongs to the
            // same mistake (`3t`, `1.2.3`): show the whole of it.
            at = skip(at, |c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
            let text: String = chars[start..at].iter().collect();
            match text.parse::<f64>() {
                Ok(value) if value.is_finite() => tokens.push((Token::Number(value), start)),
                _ => {
                    return Err(FormulaError::BadNumber {
                        text,
                        position: start,
                    });
                }
            }
        } else if c.is_ascii_alphabetic() || c == '_' {
            at = skip(at, |c| c.is_ascii_alphanumeric() || c == '_');
            tokens.push((Token::Name(chars[start..at].iter().collect()), start));
        } else if "+-*/^(),".contains(c) {
            tokens.push((Token::Symbol(c), start));
            at += 1;
        } else {
            return Err(unexpected(&Token::Symbol(c), start));
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<(Token, usize)>,
    next: usize,
    depth: usize,
    ops: Vec<Op>,
    parameters: Vec<String>,
}

impl Parser {
    fn peek(&self) -> Option<(&Token, usize)> {
        self.tokens.get(self.next).map(|(token, at)| (token, *at))
    }

    fn take(&mut self, symbol: char) -> bool {
        let found = matches!(self.peek(), Some((Token::Symbol(s), _)) if *s == symbol);
        self.next += usize::from(found);
        found
    }

    fn expect(&mut self, symbol: char) -> Result<(), FormulaError> {
        if self.take(symbol) {
            return Ok(());
        }
        Err(match self.peek() {
            Some((token, position)) => unexpected(token, position),
            None => FormulaError::UnexpectedEnd,
        })
    }

    fn push(&mut self, op: Op) -> Result<(), FormulaError> {
        if self.ops.len() == MAX_FORMULA_OPS {
            return Err(FormulaError::TooCostly {
                max: MAX_FORMULA_OPS,
            });
        }
        self.ops.push(op);
        Ok(())
    }

    fn sum(&mut self) -> Result<(), FormulaError> {
        self.product()?;
        loop {
            let op = if self.take('+') {
                Op::Add
            } else if self.take('-') {
                Op::Subtract
            } else {
                return Ok(());
            };
            self.product()?;
            self.push(op)?;
        }
    }

    fn product(&mut self) -> Result<(), FormulaError> {
        self.signed()?;
        loop {
            let op = if self.take('*') {
                Op::Multiply
            } else if self.take('/') {
                Op::Divide
            } else {
                return Ok(());
            };
            self.signed()?;
            self.push(op)?;
        }
    }

    /// Every recursion of the parser passes through here, so this is where
    /// the depth is counted.
    fn signed(&mut self) -> Result<(), FormulaError> {
        if self.depth == MAX_FORMULA_DEPTH {
            return Err(FormulaError::TooDeep {
                max: MAX_FORMULA_DEPTH,
            });
        }
        self.depth += 1;
        if self.take('-') {
            self.signed()?;
            self.push(Op::Negate)?;
        } else if self.take('+') {
            self.signed()?;
        } else {
            self.atom()?;
            if self.take('^') {
                self.signed()?;
                self.push(Op::Power)?;
            }
        }
        self.depth -= 1;
        Ok(())
    }

    fn atom(&mut self) -> Result<(), FormulaError> {
        let Some((token, position)) = self.tokens.get(self.next).cloned() else {
            return Err(FormulaError::UnexpectedEnd);
        };
        self.next += 1;
        match token {
            Token::Number(value) => self.push(Op::Number(value)),
            Token::Symbol('(') => {
                self.sum()?;
                self.expect(')')
            }
            Token::Name(name) if self.take('(') => self.call(name, position),
            Token::Name(name) => match name.as_str() {
                "t" => self.push(Op::TimeMs),
                "t_s" => self.push(Op::TimeS),
                "pi" => self.push(Op::Number(std::f64::consts::PI)),
                _ => self.parameter(name),
            },
            symbol => Err(unexpected(&symbol, position)),
        }
    }

    fn call(&mut self, name: String, position: usize) -> Result<(), FormulaError> {
        let known = FUNCTION_TABLE.iter().find(|(known, _, _)| *known == name);
        let Some((_, expected, function)) = known else {
            return Err(FormulaError::UnknownFunction { name, position });
        };
        let mut found = 0;
        if !self.take(')') {
            loop {
                self.sum()?;
                found += 1;
                if !self.take(',') {
                    break;
                }
            }
            self.expect(')')?;
        }
        if found != *expected {
            return Err(FormulaError::WrongArguments {
                name,
                expected: *expected,
                found,
                position,
            });
        }
        self.push(Op::Call(*function, found))
    }

    fn parameter(&mut self, name: String) -> Result<(), FormulaError> {
        if !is_parameter_name(&name) {
            return Err(FormulaError::BadParameterName { name });
        }
        let index = match self.parameters.iter().position(|known| *known == name) {
            Some(index) => index,
            None if self.parameters.len() == MAX_FORMULA_PARAMETERS => {
                return Err(FormulaError::TooManyParameters {
                    max: MAX_FORMULA_PARAMETERS,
                });
            }
            None => {
                self.parameters.push(name);
                self.parameters.len() - 1
            }
        };
        self.push(Op::Parameter(index))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn value(text: &str, t_ms: f64) -> f64 {
        Formula::parse(text)
            .unwrap()
            .bind(&BTreeMap::new())
            .unwrap()
            .evaluate(t_ms)
    }

    #[test]
    fn arithmetic_follows_the_usual_rules() {
        for (text, expected) in [
            ("1+2*3", 7.0),
            ("(1+2)*3", 9.0),
            ("10-4-3", 3.0),
            ("24/4/2", 3.0),
            ("2^3^2", 512.0),
            ("-2^2", -4.0),
            ("(-2)^2", 4.0),
            ("2^-1", 0.5),
            ("--3", 3.0),
            ("+3 - -2", 5.0),
            ("1.5e2 + .5", 150.5),
            ("2E-1", 0.2),
            ("t/4", 2.5),
            ("t_s*1000", 10.0),
            ("min(3, max(1, 2))", 2.0),
            ("clamp(t, 0, 4)", 4.0),
            ("clamp(-t, 0, 4)", 0.0),
            ("mod(-1, 4)", 3.0),
            ("sign(-5) + step(0) + step(-0.1)", 0.0),
            ("abs(-2) + floor(1.7) + ceil(1.2) + round(2.5)", 8.0),
            ("sqrt(16) + log10(100) + ln(1)", 6.0),
            ("sin(pi/2)", 1.0),
            ("tanh(1)", 0.761_594_155_955_764_9),
            ("cos(1)*tan(1)*exp(-1)", 0.309_559_875_653_112_2),
        ] {
            assert!((value(text, 10.0) - expected).abs() < 1e-12, "{text}");
        }
    }

    #[test]
    fn parameters_are_listed_and_bound() {
        let formula = Formula::parse("a*sin(2*pi*f*t_s)*exp(-t/tau) + a").unwrap();
        assert_eq!(formula.parameters(), ["a", "f", "tau"]);
        let mut values = BTreeMap::from([("a".to_owned(), 4.0), ("f".to_owned(), 20.0)]);
        assert_eq!(
            formula.bind(&values),
            Err(FormulaError::MissingParameter { name: "tau".into() })
        );
        values.insert("tau".into(), 50.0);
        // 20 Hz at 12.5 ms is a quarter turn.
        let expected = 4.0 * libm::exp(-0.25) + 4.0;
        let got = formula.bind(&values).unwrap().evaluate(12.5);
        assert!((got - expected).abs() < 1e-12, "{got}");
        for bad in [f64::NAN, f64::INFINITY] {
            values.insert("tau".into(), bad);
            assert!(matches!(
                formula.bind(&values),
                Err(FormulaError::BadParameter { .. })
            ));
        }
        for name in ["t", "pi", "sin", "", "2a", "a-b", "gr\u{f6}sse"] {
            let values = BTreeMap::from([(name.to_owned(), 1.0)]);
            let error = Formula::parse("1").unwrap().bind(&values).unwrap_err();
            assert!(
                matches!(error, FormulaError::BadParameterName { .. }),
                "{name}"
            );
        }
    }

    #[test]
    fn mistakes_are_refused_with_their_place() {
        use FormulaError as E;
        let error = |text: &str| Formula::parse(text).unwrap_err();
        assert_eq!(error("  "), E::Empty);
        for text in ["1+", "(1", "sin(1", "2^", "-"] {
            assert_eq!(error(text), E::UnexpectedEnd, "{text}");
        }
        for (text, found, position) in [
            ("1 2", "2", 2),
            ("2 t", "t", 2),
            ("1)", ")", 1),
            ("a=1", "=", 1),
            ("a;b", ";", 1),
            ("f[0]", "[", 1),
            ("\"a\"", "\"", 0),
            ("\u{b5}+1", "\u{b5}", 0),
            ("*2", "*", 0),
            ("sin(1,)", ")", 6),
        ] {
            let expected = E::Unexpected {
                found: found.into(),
                position,
            };
            assert_eq!(error(text), expected, "{text}");
        }
        for text in ["3t", "1.2.3", "1e", "1e+", ".", "1e999", "0x10", "x.y"] {
            assert!(matches!(error(text), E::BadNumber { .. }), "{text}");
        }
        for text in ["eval(1)", "Function(1)", "a(1)", "t(1)", "constructor(1)"] {
            assert!(matches!(error(text), E::UnknownFunction { .. }), "{text}");
        }
        for text in ["sin()", "sin(1,2)", "min(1)", "clamp(1,2)"] {
            assert!(matches!(error(text), E::WrongArguments { .. }), "{text}");
        }
        assert!(matches!(error("sin"), E::BadParameterName { .. }));
    }

    #[test]
    fn length_depth_cost_and_parameters_are_bounded() {
        let error = |text: String| Formula::parse(&text).unwrap_err();
        assert!(matches!(
            error("1".repeat(MAX_FORMULA_LEN + 1)),
            FormulaError::TooLong { .. }
        ));
        let n = MAX_FORMULA_DEPTH;
        for deep in [
            format!("{}1{}", "(".repeat(n), ")".repeat(n)),
            format!("{}1", "-".repeat(n)),
            format!("1{}", "^1".repeat(n)),
            format!("{}1{}", "abs(".repeat(n), ")".repeat(n)),
        ] {
            assert!(matches!(error(deep), FormulaError::TooDeep { .. }));
        }
        let fits = format!("{}1{}", "(".repeat(n - 1), ")".repeat(n - 1));
        assert!(Formula::parse(&fits).is_ok());
        // 1+1+...: one number and one addition per term.
        let terms = MAX_FORMULA_OPS / 2;
        assert!(Formula::parse(&vec!["1"; terms].join("+")).is_ok());
        assert!(matches!(
            error(vec!["1"; terms + 1].join("+")),
            FormulaError::TooCostly { .. }
        ));
        let names = |n: usize| (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>();
        assert!(Formula::parse(&names(MAX_FORMULA_PARAMETERS).join("+")).is_ok());
        assert!(matches!(
            error(names(MAX_FORMULA_PARAMETERS + 1).join("+")),
            FormulaError::TooManyParameters { .. }
        ));
    }

    /// An undefined value must reach the caller, never be hidden by a
    /// comparison.
    #[test]
    fn undefined_values_are_not_hidden() {
        for text in [
            "sqrt(-1)",
            "ln(-1)",
            "0/0",
            "max(0/0, 1)",
            "min(1, 0/0)",
            "clamp(0/0, 0, 1)",
            "step(0/0)",
            "sign(0/0)",
            "mod(1, 0)",
        ] {
            assert!(value(text, 0.0).is_nan(), "{text}");
        }
        assert!(value("1/0", 0.0).is_infinite());
        assert!(value("exp(1000)", 0.0).is_infinite());
        // Crossed limits give the lower limit instead of a panic.
        assert_eq!(value("clamp(5, 3, 1)", 0.0), 3.0);
    }

    /// A random expression and its value by direct recursion.
    fn random_expression(rng: &mut Rng, depth: u32, t: f64) -> (String, f64) {
        if depth == 0 || rng.below(5) == 0 {
            return match rng.below(4) {
                0 => ("t".into(), t),
                1 => ("t_s".into(), t / 1000.0),
                2 => ("p".into(), 1.75),
                _ => {
                    let x = libm::round(rng.f64() * 1000.0) / 64.0;
                    (format!("{x}"), x)
                }
            };
        }
        let (a, x) = random_expression(rng, depth - 1, t);
        let (b, y) = random_expression(rng, depth - 1, t);
        let gap = " ".repeat(rng.below(2) as usize);
        match rng.below(8) {
            0 => (format!("({a}){gap}+({b})"), x + y),
            1 => (format!("({a}) -{gap}({b})"), x - y),
            2 => (format!("({a})*{gap}({b})"), x * y),
            3 => (format!("({a}){gap}/ ({b})"), x / y),
            4 => (format!("-{gap}({a})"), -x),
            5 => (format!("sin({gap}{a})"), libm::sin(x)),
            6 => (format!("({a})^2"), libm::pow(x, 2.0)),
            _ => (format!("abs({a}{gap})+({b})"), libm::fabs(x) + y),
        }
    }

    #[test]
    fn random_formulas_match_direct_evaluation() {
        let mut rng = Rng::new(7, 0);
        let values = BTreeMap::from([("p".to_owned(), 1.75)]);
        let mut compared = 0;
        for _ in 0..4000 {
            let t = rng.f64() * 500.0;
            let (text, expected) = random_expression(&mut rng, 4, t);
            let Ok(formula) = Formula::parse(&text) else {
                continue; // over one of the limits
            };
            let got = formula.bind(&values).unwrap().evaluate(t);
            assert!(
                got.to_bits() == expected.to_bits() || (got.is_nan() && expected.is_nan()),
                "{text} at {t}: {got} instead of {expected}"
            );
            compared += 1;
        }
        assert!(compared > 3000, "{compared}");
    }

    /// Random text never panics, and whatever parses also evaluates.
    #[test]
    fn random_text_never_panics() {
        let pieces = [
            "1", "2.5", "t", "t_s", "pi", "a", "sin", "min", "clamp", "(", ")", ",", "+", "-", "*",
            "/", "^", " ", ".", "e", "\u{b5}", "=", "1e9", "mod",
        ];
        let mut rng = Rng::new(11, 0);
        let values = BTreeMap::from([("a".to_owned(), 2.0), ("e".to_owned(), 1.0)]);
        let mut parsed = 0;
        for _ in 0..60_000 {
            let n = 1 + rng.below(9) as usize;
            let text: String = (0..n)
                .map(|_| pieces[rng.below(pieces.len() as u64) as usize])
                .collect();
            if let Ok(formula) = Formula::parse(&text) {
                parsed += 1;
                if let Ok(bound) = formula.bind(&values) {
                    let _ = bound.evaluate(3.0);
                }
            }
        }
        assert!(parsed > 1000, "{parsed}");
    }

    #[test]
    fn every_listed_function_can_be_called() {
        for (name, arguments) in functions() {
            let text = format!("{name}({})", vec!["0.5"; arguments].join(","));
            assert!(value(&text, 0.0).is_finite(), "{text}");
        }
    }
}
