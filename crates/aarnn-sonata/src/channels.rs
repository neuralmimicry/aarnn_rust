// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Ion-channel models of a circuit, indexed for a conductance-based
//! (Hodgkin-Huxley / NMODL) tier.
//!
//! The store keeps every channel source verbatim: NMODL `.mod` files, hoc
//! e-model templates, NeuroML cell and channel files, and dynamics JSON.
//! This module reads them, without further I/O, into a [`ChannelIndex`]
//! that a later HH engine can use per cell:
//!
//! * each **mechanism** (`SUFFIX` / `POINT_PROCESS` / `ARTIFICIAL_CELL`):
//!   its file, SHA-256, ions read and written, RANGE/GLOBAL variables,
//!   PARAMETER defaults and the blocks present (VERBATIM C code flagged);
//! * each **cell model** (a node's `model_template`, with its dynamics
//!   JSON): the mechanisms inserted per section list, the per-list
//!   parameters (densities, `cm`, `Ra`, `e_pas`), distance-dependent
//!   expressions, reversal potentials, `celsius` / `v_init`, and any
//!   inserted mechanism with no source in the circuit;
//! * the circuit's simulation **conditions** (`celsius`, `v_init`) with
//!   where each value came from.
//!
//! The scanners recognise the BluePyOpt/BBP hoc template layout
//! (`insertChannel`, `biophys`, `distribute_distance`), NeuroML 2
//! `biophysicalProperties`, and the Allen fit JSON (`genome`, `passive`,
//! `conditions`). What they do not recognise stays in the verbatim source,
//! which remains the authority (the index records its hash).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::store::CircuitStore;
use crate::table::{Kind, TableView};

pub const CHANNELS_SCHEMA: &str = "aarnn-sonata-channels-v1";

/// Mechanisms NEURON provides without a `.mod` file.
pub const BUILTIN_MECHANISMS: &[&str] = &[
    "pas",
    "hh",
    "extracellular",
    "fastpas",
    "capacitance",
    "morphology",
    "na_ion",
    "k_ion",
    "ca_ion",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct IonUse {
    pub ion: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub write: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valence: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MechParam {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// One NMODL mechanism.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mechanism {
    pub name: String,
    /// `density` (SUFFIX), `point_process` or `artificial_cell`.
    pub kind: String,
    pub rel_path: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ions: Vec<IonUse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nonspecific_currents: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub range: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub global: Vec<String>,
    /// PARAMETER block defaults.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<MechParam>,
    /// Top-level blocks present (BREAKPOINT, DERIVATIVE, KINETIC, ...).
    pub blocks: Vec<String>,
    /// The file embeds C code (VERBATIM): a kernel needs it by hand.
    pub verbatim: bool,
}

/// A value set on a section list (density, capacitance, reversal, ...).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SectionParam {
    pub section_list: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// Distance-dependent expression (`%.17g` / `x` = path distance from
    /// the soma, um), when the value is not uniform.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanism: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
}

/// The channel model of the cells sharing a `model_template` (and
/// dynamics file).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellModel {
    pub key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dynamics_params: Option<String>,
    /// `hoc`, `nml`, `allen_json` or `none` (source not in the circuit).
    pub format: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<SourceRef>,
    /// Mechanisms inserted per section list.
    pub inserted: BTreeMap<String, Vec<String>>,
    pub parameters: Vec<SectionParam>,
    pub reversal: Vec<SectionParam>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub celsius: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v_init: Option<f64>,
    /// Procedures of a hoc template (e.g. `replace_axon`): code the index
    /// does not interpret.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub procedures: Vec<String>,
    /// Inserted mechanisms with no source in the circuit (not built in).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mechanisms_missing: Vec<String>,
    /// Cells of the selection using this model, per population.
    pub cells: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SourceRef {
    pub rel_path: String,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Condition {
    pub name: String,
    pub value: f64,
    pub source: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelIndex {
    pub schema: String,
    pub mechanisms: Vec<Mechanism>,
    pub models: Vec<CellModel>,
    pub conditions: Vec<Condition>,
    pub gaps: Vec<String>,
}

impl ChannelIndex {
    /// Index of the model a node row uses.
    pub fn model_of(&self, v: &TableView<'_>, row: usize) -> Option<usize> {
        let (key, _, _) = cell_model_key(v, row)?;
        self.models.iter().position(|m| m.key == key)
    }

    /// Cells (of the selection) whose model inserts at least one
    /// mechanism: what a conductance-based tier could run.
    pub fn cells_with_channels(&self) -> u64 {
        self.models
            .iter()
            .filter(|m| m.inserted.values().any(|v| !v.is_empty()))
            .map(|m| m.cells.values().sum::<u64>())
            .sum()
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// The model key of a node row: its `model_template`, joined with its
/// dynamics file when that file carries channel parameters.
pub fn cell_model_key(
    v: &TableView<'_>,
    row: usize,
) -> Option<(String, Option<String>, Option<String>)> {
    let template = v.text(row, "model_template").filter(|t| !t.is_empty());
    let dynamics = v
        .csv(row, "dynamics_params")
        .map(|x| x.text())
        .filter(|d| !d.is_empty() && d != "NULL" && d != "NONE");
    let key = match (&template, &dynamics) {
        (Some(t), Some(d)) => format!("{t}|{d}"),
        (Some(t), None) => t.clone(),
        (None, Some(d)) => format!("|{d}"),
        (None, None) => return None,
    };
    Some((key, template, dynamics))
}

// ------------------------------------------------------------------ NMODL

/// Remove `:` comments and COMMENT ... ENDCOMMENT blocks.
fn strip_nmodl_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_block = false;
    for line in text.lines() {
        let t = line.trim();
        if in_block {
            if t.starts_with("ENDCOMMENT") {
                in_block = false;
            }
            continue;
        }
        if t.starts_with("COMMENT") {
            in_block = true;
            continue;
        }
        let code = match line.find(':') {
            Some(i) => &line[..i],
            None => line,
        };
        out.push_str(code);
        out.push('\n');
    }
    out
}

fn names_after(s: &str) -> Vec<String> {
    s.split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
        .collect()
}

/// Read an NMODL file's interface (no kinetics are interpreted).
pub fn scan_nmodl(text: &str) -> Mechanism {
    let mut m = Mechanism {
        verbatim: text.contains("VERBATIM"),
        ..Mechanism::default()
    };
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("TITLE") {
            m.title = Some(rest.trim().to_string());
            break;
        }
    }
    let code = strip_nmodl_comments(text);
    // Top-level blocks and the NEURON / PARAMETER block bodies.
    let mut depth = 0i32;
    let mut current: Option<String> = None;
    let mut blocks: BTreeSet<String> = BTreeSet::new();
    let mut bodies: BTreeMap<String, String> = BTreeMap::new();
    for line in code.lines() {
        let t = line.trim();
        if depth == 0 {
            if let Some(word) = t.split_whitespace().next() {
                if word.chars().all(|c| c.is_ascii_uppercase() || c == '_') && t.contains('{') {
                    blocks.insert(word.to_string());
                    current = Some(word.to_string());
                }
            }
        }
        if let Some(c) = &current {
            let body = bodies.entry(c.clone()).or_default();
            let inner = if depth == 0 {
                t.split_once('{').map(|x| x.1).unwrap_or("")
            } else {
                t
            };
            body.push_str(inner.trim_end_matches('}'));
            body.push('\n');
        }
        depth += t.matches('{').count() as i32 - t.matches('}').count() as i32;
        if depth <= 0 {
            depth = 0;
            current = None;
        }
    }
    m.blocks = blocks.into_iter().collect();
    if let Some(neuron) = bodies.get("NEURON") {
        for line in neuron.lines() {
            let t = line.trim();
            let mut words = t.split_whitespace();
            let Some(kw) = words.next() else { continue };
            let rest = t[kw.len()..].trim();
            match kw {
                "SUFFIX" => {
                    m.name = rest.to_string();
                    m.kind = "density".into();
                }
                "POINT_PROCESS" => {
                    m.name = rest.to_string();
                    m.kind = "point_process".into();
                }
                "ARTIFICIAL_CELL" => {
                    m.name = rest.to_string();
                    m.kind = "artificial_cell".into();
                }
                "USEION" => {
                    let mut u = IonUse::default();
                    let mut mode = "";
                    for (i, w) in rest
                        .split([' ', ',', '\t'])
                        .filter(|w| !w.is_empty())
                        .enumerate()
                    {
                        if i == 0 {
                            u.ion = w.to_string();
                            continue;
                        }
                        match w {
                            "READ" | "WRITE" | "VALENCE" => mode = w,
                            _ => match mode {
                                "READ" => u.read.push(w.to_string()),
                                "WRITE" => u.write.push(w.to_string()),
                                "VALENCE" => u.valence = w.parse().ok(),
                                _ => {}
                            },
                        }
                    }
                    m.ions.push(u);
                }
                "NONSPECIFIC_CURRENT" => m.nonspecific_currents.extend(names_after(rest)),
                "RANGE" => m.range.extend(names_after(rest)),
                "GLOBAL" => m.global.extend(names_after(rest)),
                _ => {}
            }
        }
    }
    if let Some(params) = bodies.get("PARAMETER") {
        for line in params.lines() {
            let t = line.trim();
            let Some((name, rest)) = t.split_once('=') else {
                continue;
            };
            let name = name.trim();
            if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let rest = rest.trim();
            let num: String = rest
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '(' && *c != '<')
                .collect();
            let unit = rest
                .split_once('(')
                .and_then(|(_, u)| u.split_once(')'))
                .map(|(u, _)| u.trim().to_string());
            m.parameters.push(MechParam {
                name: name.to_string(),
                value: num.parse().ok(),
                unit,
            });
        }
    }
    m
}

// ------------------------------------------------------------------ cell models

#[derive(Default)]
struct ModelScan {
    inserted: BTreeMap<String, Vec<String>>,
    parameters: Vec<SectionParam>,
    celsius: Option<f64>,
    v_init: Option<f64>,
    procedures: Vec<String>,
    includes: Vec<String>,
}

/// Remove `//` and `/* */` comments and the contents of string literals
/// (kept as `""`) from hoc, returning (code, strings in order).
fn strip_hoc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let b: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < b.len() {
        if b[i] == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if b[i] == '/' && b.get(i + 1) == Some(&'*') {
            i += 2;
            while i < b.len() && !(b[i] == '*' && b.get(i + 1) == Some(&'/')) {
                if b[i] == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

fn quoted(s: &str) -> Vec<String> {
    s.split('"')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, x)| x.to_string())
        .collect()
}

fn list_name(expr: &str) -> String {
    let e = expr.trim().trim_end_matches('{').trim();
    e.rsplit('.').next().unwrap_or(e).trim().to_string()
}

/// A BluePyOpt/BBP hoc template: inserts per section list, `biophys`
/// assignments, `distribute_distance` expressions, `celsius`/`v_init`.
fn scan_hoc(text: &str) -> ModelScan {
    let code = strip_hoc(text);
    let mut s = ModelScan::default();
    let mut depth = 0i32;
    let mut proc_name: Option<(String, i32)> = None;
    let mut lists: Vec<(String, i32)> = Vec::new();
    for raw in code.lines() {
        let t = raw.trim();
        let no_strings: String = t
            .split('"')
            .enumerate()
            .filter(|(i, _)| i % 2 == 0)
            .map(|(_, x)| x)
            .collect();
        if let Some(rest) = t.strip_prefix("proc ").or_else(|| t.strip_prefix("func ")) {
            let name = rest.split('(').next().unwrap_or("").trim().to_string();
            s.procedures.push(name.clone());
            proc_name = Some((name, depth));
        }
        if let Some(rest) = t.strip_prefix("forsec ") {
            let expr = rest.split('{').next().unwrap_or(rest);
            if !expr.contains("for(") {
                lists.push((list_name(expr), depth));
            } else {
                lists.push((list_name(expr.split(" for").next().unwrap_or(expr)), depth));
            }
        } else if t.starts_with("forall") {
            lists.push(("all".into(), depth));
        }
        if t.contains("check_parameter(") {
            let q = quoted(t);
            let num = t
                .split(',')
                .nth(1)
                .and_then(|x| x.trim().parse::<f64>().ok());
            match q.first().map(String::as_str) {
                Some("celsius") => s.celsius = num,
                Some("v_init") => s.v_init = num,
                _ => {}
            }
        }
        let in_biophys = proc_name
            .as_ref()
            .is_none_or(|(n, _)| n.to_ascii_lowercase().contains("biophys"));
        if let Some(list) = lists.last().map(|l| l.0.clone()) {
            if let Some(mech) = t.strip_prefix("insert ") {
                let mech = mech.trim().trim_end_matches(';').to_string();
                let v = s.inserted.entry(list.clone()).or_default();
                if !v.contains(&mech) {
                    v.push(mech);
                }
            } else if in_biophys {
                if let Some((name, value)) = t.split_once('=') {
                    let name = name.trim();
                    let value = value.trim().trim_end_matches(';');
                    if !name.is_empty()
                        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                        && !name.ends_with(['+', '-', '*', '/'])
                    {
                        if let Ok(x) = value.parse::<f64>() {
                            s.parameters.push(SectionParam {
                                section_list: list,
                                name: name.to_string(),
                                value: Some(x),
                                ..SectionParam::default()
                            });
                        }
                    }
                }
            }
        } else if proc_name.is_none() {
            for (var, slot) in [("celsius", &mut s.celsius), ("v_init", &mut s.v_init)] {
                if let Some(rest) = t.strip_prefix(var) {
                    if let Some(v) = rest.trim().strip_prefix('=') {
                        if let Ok(x) = v.trim().parse() {
                            *slot = Some(x);
                        }
                    }
                }
            }
        }
        if t.starts_with("distribute") && t.contains('(') {
            let args = t.split_once('(').map(|x| x.1).unwrap_or("");
            let list = list_name(args.split(',').next().unwrap_or(""));
            let q = quoted(t);
            if q.len() >= 2 {
                s.parameters.push(SectionParam {
                    section_list: list,
                    name: q[0].clone(),
                    expression: Some(q[1].replace("%.17g", "x").replace("%g", "x")),
                    ..SectionParam::default()
                });
            }
        }
        depth += no_strings.matches('{').count() as i32 - no_strings.matches('}').count() as i32;
        while lists.last().is_some_and(|l| depth <= l.1) {
            lists.pop();
        }
        if proc_name.as_ref().is_some_and(|p| depth <= p.1) {
            proc_name = None;
        }
    }
    s
}

fn xml_attr(tag: &str, name: &str) -> Option<String> {
    let pat = format!("{name}=\"");
    let i = tag.find(&pat)? + pat.len();
    let j = tag[i..].find('"')? + i;
    Some(tag[i..j].to_string())
}

/// A number and its unit from a NeuroML quantity (`"0.0012 S_per_cm2"`).
fn quantity(s: &str) -> (Option<f64>, Option<String>) {
    let mut it = s.split_whitespace();
    let v = it.next().and_then(|x| x.parse().ok());
    let u = it.next().map(str::to_string);
    (v, u)
}

/// NeuroML 2 cell: channel densities, capacitance, resistivity, includes.
fn scan_neuroml(text: &str) -> ModelScan {
    let mut s = ModelScan::default();
    for chunk in text.split('<').skip(1) {
        let tag = chunk.split('>').next().unwrap_or("");
        let name = tag.split_whitespace().next().unwrap_or("");
        let group = xml_attr(tag, "segmentGroup").unwrap_or_else(|| "all".into());
        match name {
            "include" => {
                if let Some(h) = xml_attr(tag, "href") {
                    s.includes.push(h);
                }
            }
            "channelDensity" | "channelDensityNernst" | "channelDensityGHK" => {
                let chan = xml_attr(tag, "ionChannel").unwrap_or_default();
                let v = s.inserted.entry(group.clone()).or_default();
                if !v.contains(&chan) {
                    v.push(chan.clone());
                }
                let (value, unit) = quantity(&xml_attr(tag, "condDensity").unwrap_or_default());
                s.parameters.push(SectionParam {
                    section_list: group.clone(),
                    name: xml_attr(tag, "id").unwrap_or_else(|| format!("gbar_{chan}")),
                    value,
                    unit,
                    mechanism: Some(chan.clone()),
                    ..SectionParam::default()
                });
                if let Some(e) = xml_attr(tag, "erev") {
                    let (value, unit) = quantity(&e);
                    let ion = xml_attr(tag, "ion").unwrap_or_default();
                    s.parameters.push(SectionParam {
                        section_list: group,
                        name: format!("e{ion}"),
                        value,
                        unit,
                        mechanism: Some(chan),
                        ..SectionParam::default()
                    });
                }
            }
            "specificCapacitance" | "resistivity" | "initMembPotential" => {
                let (value, unit) = quantity(&xml_attr(tag, "value").unwrap_or_default());
                let n = match name {
                    "specificCapacitance" => "cm",
                    "resistivity" => "Ra",
                    _ => "v_init",
                };
                if n == "v_init" {
                    s.v_init = value;
                }
                s.parameters.push(SectionParam {
                    section_list: group,
                    name: n.into(),
                    value,
                    unit,
                    ..SectionParam::default()
                });
            }
            _ => {}
        }
    }
    s
}

/// Allen Cell Types fit JSON (`genome`, `passive`, `conditions`).
fn scan_allen_json(v: &Value) -> ModelScan {
    let mut s = ModelScan::default();
    for g in v["genome"].as_array().into_iter().flatten() {
        let section = g["section"].as_str().unwrap_or("all").to_string();
        let mech = g["mechanism"].as_str().unwrap_or("").to_string();
        if !mech.is_empty() {
            let l = s.inserted.entry(section.clone()).or_default();
            if !l.contains(&mech) {
                l.push(mech.clone());
            }
        }
        s.parameters.push(SectionParam {
            section_list: section,
            name: g["name"].as_str().unwrap_or("").to_string(),
            value: g["value"]
                .as_f64()
                .or_else(|| g["value"].as_str().and_then(|x| x.parse().ok())),
            mechanism: (!mech.is_empty()).then_some(mech),
            ..SectionParam::default()
        });
    }
    for p in v["passive"].as_array().into_iter().flatten() {
        if let Some(ra) = p["ra"].as_f64() {
            s.parameters.push(SectionParam {
                section_list: "all".into(),
                name: "Ra".into(),
                value: Some(ra),
                ..SectionParam::default()
            });
        }
        if let Some(e) = p["e_pas"].as_f64() {
            s.parameters.push(SectionParam {
                section_list: "all".into(),
                name: "e_pas".into(),
                value: Some(e),
                mechanism: Some("pas".into()),
                ..SectionParam::default()
            });
        }
        for c in p["cm"].as_array().into_iter().flatten() {
            s.parameters.push(SectionParam {
                section_list: c["section"].as_str().unwrap_or("all").into(),
                name: "cm".into(),
                value: c["cm"].as_f64(),
                ..SectionParam::default()
            });
        }
    }
    for c in v["conditions"].as_array().into_iter().flatten() {
        s.celsius = s.celsius.or(c["celsius"].as_f64());
        s.v_init = s.v_init.or(c["v_init"].as_f64());
        for e in c["erev"].as_array().into_iter().flatten() {
            let section = e["section"].as_str().unwrap_or("all").to_string();
            if let Some(o) = e.as_object() {
                for (k, x) in o {
                    if k != "section" {
                        s.parameters.push(SectionParam {
                            section_list: section.clone(),
                            name: k.clone(),
                            value: x.as_f64(),
                            ..SectionParam::default()
                        });
                    }
                }
            }
        }
    }
    s
}

fn is_reversal(name: &str) -> bool {
    const IONS: &[&str] = &["na", "k", "ca", "cl", "h", "hcn", "non_specific"];
    name.starts_with("e_")
        || name
            .strip_prefix('e')
            .is_some_and(|ion| IONS.contains(&ion))
}

// ------------------------------------------------------------------ index

/// Index the channel sources a store holds (no file I/O).
pub fn index(store: &CircuitStore) -> ChannelIndex {
    let mut ix = ChannelIndex {
        schema: CHANNELS_SCHEMA.into(),
        ..ChannelIndex::default()
    };
    for t in store.text_files.iter().filter(|t| t.kind == "mod") {
        let mut m = scan_nmodl(&t.text);
        m.rel_path = t.rel_path.clone();
        m.sha256 = sha256_hex(t.text.as_bytes());
        m.bytes = t.text.len() as u64;
        if m.name.is_empty() {
            ix.gaps
                .push(format!("{}: no SUFFIX/POINT_PROCESS found", t.rel_path));
        }
        ix.mechanisms.push(m);
    }
    let known: BTreeSet<&str> = ix.mechanisms.iter().map(|m| m.name.as_str()).collect();

    // Models by key, with cell counts per population.
    let empty = BTreeMap::new();
    let mut keys: BTreeMap<String, (Option<String>, Option<String>, BTreeMap<String, u64>)> =
        BTreeMap::new();
    for p in store.populations(Kind::Nodes) {
        // Virtual cells only relay spikes: their templates never run.
        if store.population_type(&p, Kind::Nodes) == "virtual" {
            continue;
        }
        let v = store.view(&p, Kind::Nodes, &empty);
        for row in 0..v.n {
            if let Some((key, t, d)) = cell_model_key(&v, row) {
                let e = keys.entry(key).or_insert((t, d, BTreeMap::new()));
                *e.2.entry(p.name.to_string()).or_default() += 1;
            }
        }
    }
    let text_for = |kind: &str, res: &str| {
        store.text_files.iter().find(|t| {
            t.kind == kind
                && (t.rel_path == res
                    || t.rel_path.ends_with(&format!("/{res}"))
                    || t.rel_path.ends_with(&format!("/{res}.hoc"))
                    || t.rel_path == format!("{res}.hoc"))
        })
    };
    for (key, (template, dynamics, cells)) in keys {
        let mut model = CellModel {
            key,
            model_template: template.clone(),
            dynamics_params: dynamics.clone(),
            format: "none".into(),
            cells,
            ..CellModel::default()
        };
        let mut scans: Vec<ModelScan> = Vec::new();
        if let Some((schema, res)) = template.as_deref().and_then(|t| t.split_once(':')) {
            if let Some(t) = text_for(schema, res) {
                model.format = schema.into();
                model.sources.push(SourceRef {
                    rel_path: t.rel_path.clone(),
                    sha256: sha256_hex(t.text.as_bytes()),
                });
                match schema {
                    "hoc" => scans.push(scan_hoc(&t.text)),
                    "nml" => {
                        let s = scan_neuroml(&t.text);
                        let dir = t.rel_path.rsplit_once('/').map(|x| x.0).unwrap_or("");
                        for inc in &s.includes {
                            let rel = if dir.is_empty() {
                                inc.clone()
                            } else {
                                format!("{dir}/{inc}")
                            };
                            match store.text_files.iter().find(|x| x.rel_path == rel) {
                                Some(x) => model.sources.push(SourceRef {
                                    rel_path: x.rel_path.clone(),
                                    sha256: sha256_hex(x.text.as_bytes()),
                                }),
                                None => model.mechanisms_missing.push(format!(
                                    "{inc} (NeuroML channel file not in the circuit)"
                                )),
                            }
                        }
                        scans.push(s);
                    }
                    _ => {}
                }
            } else if schema == "nrn" {
                // NEURON's built-in artificial cells (IntFire1, ...).
                model.format = "nrn_builtin".into();
            } else if schema != "ctdb" {
                ix.gaps.push(format!(
                    "{}: model template source not found in the circuit",
                    template.as_deref().unwrap_or_default()
                ));
            }
        }
        if let Some(d) = &dynamics {
            if let Some(j) = store
                .json_files
                .iter()
                .find(|j| j.rel_path == *d || j.rel_path.ends_with(&format!("/{d}")))
            {
                if j.value.get("genome").is_some() {
                    model.format = if model.format == "none" {
                        "allen_json".into()
                    } else {
                        format!("{}+allen_json", model.format)
                    };
                    model.sources.push(SourceRef {
                        rel_path: j.rel_path.clone(),
                        sha256: sha256_hex(
                            j.text
                                .as_deref()
                                .map(str::as_bytes)
                                .unwrap_or(j.value.to_string().as_bytes()),
                        ),
                    });
                    scans.push(scan_allen_json(&j.value));
                }
            }
        }
        for s in scans {
            for (list, mechs) in s.inserted {
                let v = model.inserted.entry(list).or_default();
                for m in mechs {
                    if !v.contains(&m) {
                        v.push(m);
                    }
                }
            }
            model.parameters.extend(s.parameters);
            model.celsius = model.celsius.or(s.celsius);
            model.v_init = model.v_init.or(s.v_init);
            model.procedures.extend(s.procedures);
        }
        // Each parameter's mechanism: the longest `_<mechanism>` suffix.
        let inserted: BTreeSet<String> = model.inserted.values().flatten().cloned().collect();
        for p in &mut model.parameters {
            if p.mechanism.is_none() {
                p.mechanism = inserted
                    .iter()
                    .map(String::as_str)
                    .chain(known.iter().copied())
                    .chain(BUILTIN_MECHANISMS.iter().copied())
                    .filter(|m| p.name.ends_with(&format!("_{m}")))
                    .max_by_key(|m| m.len())
                    .map(str::to_string);
            }
        }
        let (rev, rest): (Vec<_>, Vec<_>) = model
            .parameters
            .drain(..)
            .partition(|p| is_reversal(&p.name));
        model.parameters = rest;
        model.reversal = rev;
        if model.format.starts_with("nml") {
            let defined = |m: &str| {
                store.text_files.iter().any(|x| {
                    x.kind == "nml"
                        && (x.text.contains(&format!("<ionChannel id=\"{m}\""))
                            || x.text.contains(&format!("<ionChannelHH id=\"{m}\"")))
                })
            };
            for m in &inserted {
                if !defined(m) && !BUILTIN_MECHANISMS.contains(&m.as_str()) {
                    model
                        .mechanisms_missing
                        .push(format!("{m} (NeuroML ionChannel not in the circuit)"));
                }
            }
        }
        if model.format == "hoc" || model.format.starts_with("hoc+") {
            for m in &inserted {
                if !known.contains(m.as_str()) && !BUILTIN_MECHANISMS.contains(&m.as_str()) {
                    model
                        .mechanisms_missing
                        .push(format!("{m} (no .mod in the circuit)"));
                }
            }
        }
        ix.models.push(model);
    }

    // Simulation conditions: the simulation config, then the models.
    if let Some(sim) = &store.simulation_config {
        for k in ["celsius", "v_init"] {
            if let Some(x) = sim.value["conditions"][k].as_f64() {
                ix.conditions.push(Condition {
                    name: k.into(),
                    value: x,
                    source: format!("{} conditions", sim.rel_path),
                });
            }
        }
    }
    let mut by_model: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for m in &ix.models {
        for (k, v) in [("celsius", m.celsius), ("v_init", m.v_init)] {
            if let Some(x) = v {
                by_model
                    .entry((k.to_string(), format!("{x}")))
                    .or_default()
                    .insert(m.key.clone());
            }
        }
    }
    for ((k, x), models) in by_model {
        ix.conditions.push(Condition {
            name: k,
            value: x.parse().unwrap_or(f64::NAN),
            source: format!(
                "model {}",
                models.into_iter().collect::<Vec<_>>().join(", ")
            ),
        });
    }
    if !ix.models.is_empty() && !ix.conditions.iter().any(|c| c.name == "celsius") {
        ix.gaps.push(
            "no temperature (celsius) in the circuit: a conductance-based run must be given one"
                .into(),
        );
    }
    if ix.models.iter().any(|m| !m.mechanisms_missing.is_empty()) {
        ix.gaps.push(
            "cell models insert channels the circuit does not define (no .mod / NeuroML ionChannel): see each model's mechanisms_missing"
                .into(),
        );
    }
    if ix.mechanisms.iter().any(|m| m.verbatim) {
        ix.gaps.push(
            "some mechanisms embed VERBATIM C code (stochastic release, random streams): their kernels need hand porting"
                .into(),
        );
    }
    ix
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmodl_interface_is_read() {
        let m = scan_nmodl(
            "TITLE fly sodium\nCOMMENT\nSUFFIX fake\nENDCOMMENT\nNEURON {\n    SUFFIX NaT_fly\n    USEION na READ ena WRITE ina\n    RANGE gbar, g : conductance\n}\nPARAMETER {\n    gbar = 0.1 (S/cm2) <0,1e9>\n}\nBREAKPOINT {\n    SOLVE states METHOD cnexp\n}\nDERIVATIVE states {\n}\n",
        );
        assert_eq!(m.name, "NaT_fly");
        assert_eq!(m.kind, "density");
        assert_eq!(m.title.as_deref(), Some("fly sodium"));
        assert_eq!(m.ions[0].ion, "na");
        assert_eq!(m.ions[0].read, vec!["ena"]);
        assert_eq!(m.ions[0].write, vec!["ina"]);
        assert_eq!(m.range, vec!["gbar", "g"]);
        assert_eq!(m.parameters[0].value, Some(0.1));
        assert_eq!(m.parameters[0].unit.as_deref(), Some("S/cm2"));
        assert!(m.blocks.contains(&"DERIVATIVE".to_string()));
        assert!(!m.verbatim);
    }

    #[test]
    fn bluepyopt_hoc_template_is_read() {
        let hoc = r#"
proc check_simulator() {
  check_parameter("celsius", 34, celsius)
  check_parameter("v_init", -80, v_init)
}
begintemplate t
proc insertChannel() {
  forsec this.all {
    insert pas
  }
  forsec this.axonal {
    insert NaT_fly
    insert Kdr_fly
  }
}
proc biophys() {
  forsec CellRef.all {
    cm = 0.8
    g_pas = 4.8e-05
    e_pas = -60
  }
  forsec CellRef.axonal {
    gbar_NaT_fly = 0.1
    ena = 45
  }
  distribute_distance(CellRef.apical, "gIhbar_Ih", "exp(%.17g*0.003)*2e-5")
}
proc indexSections() { local index
  index = 0
  forsec all {
    index += 1
  }
}
endtemplate t
"#;
        let s = scan_hoc(hoc);
        assert_eq!(s.celsius, Some(34.0));
        assert_eq!(s.v_init, Some(-80.0));
        assert_eq!(s.inserted["all"], vec!["pas"]);
        assert_eq!(s.inserted["axonal"], vec!["NaT_fly", "Kdr_fly"]);
        let names: Vec<(&str, &str)> = s
            .parameters
            .iter()
            .map(|p| (p.section_list.as_str(), p.name.as_str()))
            .collect();
        assert!(names.contains(&("all", "g_pas")));
        assert!(names.contains(&("axonal", "gbar_NaT_fly")));
        assert!(!names.iter().any(|(_, n)| *n == "index"));
        let ih = s.parameters.iter().find(|p| p.name == "gIhbar_Ih").unwrap();
        assert_eq!(ih.section_list, "apical");
        assert_eq!(ih.expression.as_deref(), Some("exp(x*0.003)*2e-5"));
    }

    #[test]
    fn neuroml_densities_are_read() {
        let s = scan_neuroml(
            r#"<include href="Ih.channel.nml"/><channelDensity id="gbar_Ih" segmentGroup="soma" ion="hcn" ionChannel="Ih" erev="-45 mV" condDensity="4.1e-05 S_per_cm2"/><specificCapacitance segmentGroup="soma" value="1.0 uF_per_cm2"/>"#,
        );
        assert_eq!(s.includes, vec!["Ih.channel.nml"]);
        assert_eq!(s.inserted["soma"], vec!["Ih"]);
        let g = s.parameters.iter().find(|p| p.name == "gbar_Ih").unwrap();
        assert_eq!(g.value, Some(4.1e-05));
        assert_eq!(g.unit.as_deref(), Some("S_per_cm2"));
        assert!(
            s.parameters
                .iter()
                .any(|p| p.name == "ehcn" && p.value == Some(-45.0))
        );
    }
}
