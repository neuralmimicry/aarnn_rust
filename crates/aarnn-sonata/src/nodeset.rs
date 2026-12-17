// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `node_sets.json` evaluation (SONATA and the BBP extension).
//!
//! - a basic set is an object: every key must match (AND); a list value
//!   matches any element (OR); an object value holds one operator
//!   (`$regex`, `$gt`, `$lt`, `$gte`, `$lte`);
//! - `population` (string or list) restricts populations, `node_id` (int or
//!   list) selects ids;
//! - a compound set is a list of set names (union), nested freely.

use std::collections::BTreeMap;

use anyhow::Result;
use serde_json::Value;

use crate::table::{AttrVal, TableView};

/// One population as the evaluator sees it.
pub struct PopRows<'a> {
    pub name: &'a str,
    pub view: &'a TableView<'a>,
    /// Node id of each row.
    pub ids: &'a [u64],
}

pub type Masks = BTreeMap<String, Vec<bool>>;

pub fn evaluate(sets: &Value, name: &str, pops: &[PopRows<'_>]) -> Result<Masks> {
    let mut stack = Vec::new();
    eval_named(sets, name, pops, &mut stack)
}

fn eval_named(
    sets: &Value,
    name: &str,
    pops: &[PopRows<'_>],
    stack: &mut Vec<String>,
) -> Result<Masks> {
    if stack.iter().any(|s| s == name) {
        return Err(crate::error::err(
            crate::error::ErrorKind::InvalidNodeSet,
            format!("node set {name:?} refers to itself"),
        ));
    }
    let Some(expr) = sets.get(name) else {
        return Err(crate::error::err(
            crate::error::ErrorKind::NodeSetNotFound,
            format!("unknown node set {name:?}"),
        ));
    };
    stack.push(name.to_string());
    let r = eval_expr(sets, expr, pops, stack);
    stack.pop();
    r
}

/// Evaluate an expression (inline object or list of names).
pub fn eval_expr(
    sets: &Value,
    expr: &Value,
    pops: &[PopRows<'_>],
    stack: &mut Vec<String>,
) -> Result<Masks> {
    match expr {
        Value::Array(names) => {
            let mut acc: Masks = pops
                .iter()
                .map(|p| (p.name.to_string(), vec![false; p.ids.len()]))
                .collect();
            for n in names {
                let Some(n) = n.as_str() else {
                    return Err(crate::error::err(
                        crate::error::ErrorKind::InvalidNodeSet,
                        "a compound node set lists set names only",
                    ));
                };
                let m = eval_named(sets, n, pops, stack)?;
                for (pop, mask) in m {
                    if let Some(a) = acc.get_mut(&pop) {
                        for (x, y) in a.iter_mut().zip(mask) {
                            *x |= y;
                        }
                    }
                }
            }
            Ok(acc)
        }
        Value::Object(clauses) => {
            let mut out = Masks::new();
            for p in pops {
                let mut mask = vec![true; p.ids.len()];
                for (key, want) in clauses {
                    match key.as_str() {
                        "population" => {
                            if !one_of(want, |v| v.as_str() == Some(p.name)) {
                                mask.iter_mut().for_each(|m| *m = false);
                            }
                        }
                        "node_id" => {
                            let ids: Vec<u64> = match want {
                                Value::Array(a) => a.iter().filter_map(Value::as_u64).collect(),
                                v => v.as_u64().into_iter().collect(),
                            };
                            let set: std::collections::HashSet<u64> = ids.into_iter().collect();
                            for (m, id) in mask.iter_mut().zip(p.ids) {
                                *m &= set.contains(id);
                            }
                        }
                        attr => {
                            for (i, m) in mask.iter_mut().enumerate() {
                                if *m {
                                    let v = p.view.get(i, attr);
                                    *m = matches_value(v.as_ref(), want)?;
                                }
                            }
                        }
                    }
                }
                out.insert(p.name.to_string(), mask);
            }
            Ok(out)
        }
        other => {
            return Err(crate::error::err(
                crate::error::ErrorKind::InvalidNodeSet,
                format!("node set expression must be an object or a list, got {other}"),
            ));
        }
    }
}

fn one_of(v: &Value, f: impl Fn(&Value) -> bool) -> bool {
    match v {
        Value::Array(a) => a.iter().any(f),
        x => f(x),
    }
}

fn eq(have: &AttrVal, want: &Value) -> bool {
    match want {
        Value::Number(n) => have.num().zip(n.as_f64()).is_some_and(|(a, b)| a == b),
        Value::Bool(b) => have.num() == Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => match have {
            AttrVal::Str(h) => h == s,
            AttrVal::Num(x) => s.parse::<f64>().ok() == Some(*x),
        },
        _ => false,
    }
}

fn matches_value(have: Option<&AttrVal>, want: &Value) -> Result<bool> {
    let Some(have) = have else {
        return Ok(false);
    };
    Ok(match want {
        Value::Array(a) => a.iter().any(|w| eq(have, w)),
        Value::Object(op) => {
            let mut ok = true;
            for (k, v) in op {
                ok &= match k.as_str() {
                    "$regex" => {
                        let re = regex::Regex::new(&format!(
                            "^(?:{})$",
                            v.as_str().unwrap_or_default()
                        ))?;
                        re.is_match(&have.text())
                    }
                    "$gt" | "$lt" | "$gte" | "$lte" => {
                        let (Some(a), Some(b)) = (have.num(), v.as_f64()) else {
                            return Ok(false);
                        };
                        match k.as_str() {
                            "$gt" => a > b,
                            "$lt" => a < b,
                            "$gte" => a >= b,
                            _ => a <= b,
                        }
                    }
                    other => {
                        return Err(crate::error::err(
                            crate::error::ErrorKind::InvalidNodeSet,
                            format!("unknown node set operator {other}"),
                        ));
                    }
                };
            }
            ok
        }
        w => eq(have, w),
    })
}

/// Attribute names a node set (transitively) refers to, so the selection
/// pass reads only those columns.
pub fn referenced_attributes(sets: &Value, name: &str) -> Vec<String> {
    fn walk(sets: &Value, e: &Value, out: &mut Vec<String>, depth: usize) {
        if depth > 64 {
            return;
        }
        match e {
            Value::Array(names) => {
                for n in names.iter().filter_map(Value::as_str) {
                    if let Some(x) = sets.get(n) {
                        walk(sets, x, out, depth + 1);
                    }
                }
            }
            Value::Object(m) => {
                for k in m.keys() {
                    if k != "population" && k != "node_id" && !out.contains(k) {
                        out.push(k.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(e) = sets.get(name) {
        walk(sets, e, &mut out, 0);
    }
    out
}
