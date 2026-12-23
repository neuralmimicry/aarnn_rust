// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The fly sensory channel contract (`drosophila_senses_v1`, milestone M3):
//! `docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv`, one row
//! per channel group. Each group names its channel labels and how to select
//! the connectome's sensory neurons for it in BANC v888 and in the male CNS
//! v1.0. The network import (M4) gives every channel one sensory node whose
//! outgoing synapses are those of the real afferents assigned to it.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::dataset::{Kind, Neuron};

/// One field clause: the neuron's `field` equals one of `values`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldClause {
    pub field: String,
    pub values: Vec<String>,
}

/// How one dataset selects the afferents of a channel group.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Selector {
    pub clauses: Vec<FieldClause>,
    /// Cell-type patterns (`*` is a wildcard); empty: no type condition.
    pub types: Vec<String>,
}

impl Selector {
    pub fn matches(&self, n: &Neuron) -> bool {
        // "NA" in the contract stands for an unannotated (null) field.
        let clauses = self.clauses.iter().all(|c| match n.field(&c.field) {
            Some(v) => c.values.iter().any(|w| w == v),
            None => c.values.iter().any(|w| w == "NA"),
        });
        let types = self.types.is_empty()
            || n.cell_type
                .as_deref()
                .is_some_and(|t| self.types.iter().any(|p| glob(p, t)));
        clauses && types
    }

    /// Canonical text: groups with the same selector share one afferent pool.
    pub fn key(&self) -> String {
        let mut parts: Vec<String> = self
            .clauses
            .iter()
            .map(|c| format!("{}={}", c.field, c.values.join("|")))
            .collect();
        parts.sort();
        if !self.types.is_empty() {
            parts.push(format!("type={}", self.types.join("|")));
        }
        parts.join(";")
    }
}

fn glob(pattern: &str, text: &str) -> bool {
    match pattern.split_once('*') {
        None => pattern == text,
        Some((head, tail)) => {
            text.len() >= head.len() + tail.len()
                && text.starts_with(head)
                && glob_tail(tail, &text[head.len()..])
        }
    }
}

fn glob_tail(pattern: &str, text: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    if !pattern.contains('*') {
        return text.ends_with(pattern);
    }
    (0..=text.len())
        .filter(|&i| text.is_char_boundary(i))
        .any(|i| glob(pattern, &text[i..]))
}

/// One channel group (a row of the contract).
#[derive(Debug, Clone)]
pub struct ChannelGroup {
    pub group: String,
    pub labels: Vec<String>,
    pub sex: String,
    pub organ: String,
    pub device_source: String,
    pub site: String,
    pub side: String,
    pub modality: String,
    pub confidence: String,
    pub banc: Option<Selector>,
    pub male_cns: Option<Selector>,
}

impl ChannelGroup {
    pub fn selector(&self, kind: Kind) -> Option<&Selector> {
        match kind {
            Kind::Banc => self.banc.as_ref(),
            Kind::MaleCns => self.male_cns.as_ref(),
        }
    }
}

/// Parse one RFC 4180 record (quoted fields, doubled quotes).
fn split_record(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => out.push(std::mem::take(&mut cur)),
            (c, _) => cur.push(c),
        }
    }
    out.push(cur);
    out
}

/// Expand `{a..b}` (zero-padded to the width written) in a label pattern.
pub fn expand(pattern: &str) -> Result<Vec<String>> {
    let Some(open) = pattern.find('{') else {
        return Ok(vec![pattern.to_string()]);
    };
    let close = pattern[open..]
        .find('}')
        .map(|c| open + c)
        .with_context(|| format!("unclosed brace in {pattern:?}"))?;
    let (a, b) = pattern[open + 1..close]
        .split_once("..")
        .with_context(|| format!("range without '..' in {pattern:?}"))?;
    let width = a.len();
    let (lo, hi): (u32, u32) = (a.parse()?, b.parse()?);
    if hi < lo {
        bail!("empty range in {pattern:?}");
    }
    let mut out = Vec::new();
    for k in lo..=hi {
        let head = format!("{}{:0width$}", &pattern[..open], k, width = width);
        for rest in expand(&pattern[close + 1..])? {
            out.push(format!("{head}{rest}"));
        }
    }
    Ok(out)
}

/// Strip parenthetical notes: `side=left (tarsomere not annotated)`.
fn strip_notes(s: &str) -> String {
    let mut out = String::new();
    let mut depth = 0usize;
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            c if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out.trim().to_string()
}

fn filter_clauses(filter: &str, rename: &dyn Fn(&str) -> String) -> Vec<FieldClause> {
    strip_notes(filter)
        .split(';')
        .filter_map(|p| {
            let (k, v) = p.trim().split_once('=')?;
            Some(FieldClause {
                field: rename(k.trim()),
                values: v.split('|').map(|x| x.trim().to_string()).collect(),
            })
        })
        .collect()
}

fn banc_selector(field: &str, value: &str, filter: &str) -> Option<Selector> {
    let field = field.trim();
    if field.is_empty() || field.starts_with('(') {
        return None;
    }
    let fields: Vec<&str> = field.split(" + ").map(str::trim).collect();
    let values: Vec<&str> = value.split(" + ").map(str::trim).collect();
    if fields.len() != values.len() {
        return None;
    }
    let mut clauses: Vec<FieldClause> = fields
        .iter()
        .zip(&values)
        .map(|(f, v)| FieldClause {
            field: f.to_string(),
            values: v.split('|').map(strip_notes).collect(),
        })
        .collect();
    clauses.extend(filter_clauses(filter, &|k| k.to_string()));
    Some(Selector {
        clauses,
        types: Vec::new(),
    })
}

fn male_selector(types: &str, filter: &str, side: &str) -> Option<Selector> {
    let types = types.trim();
    if types.is_empty() || types.starts_with('(') {
        return None;
    }
    let mut clauses = filter_clauses(filter, &|k| match k {
        "entryNerve" => "nerve".to_string(),
        "receptorType" => "cell_function".to_string(),
        k => k.to_string(),
    });
    if matches!(side, "left" | "right") {
        clauses.push(FieldClause {
            field: "side".into(),
            values: vec![side.to_string()],
        });
    }
    Some(Selector {
        clauses,
        types: types.split('|').map(|t| t.trim().to_string()).collect(),
    })
}

/// Read the contract table.
pub fn load(path: &Path) -> Result<Vec<ChannelGroup>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header = split_record(lines.next().context("empty channel table")?);
    let col = |name: &str| -> Result<usize> {
        header
            .iter()
            .position(|h| h == name)
            .with_context(|| format!("channel table lacks column {name:?}"))
    };
    let c = [
        "group",
        "label_pattern",
        "n_channels",
        "sex",
        "organ",
        "device_source",
        "site",
        "side",
        "modality",
        "banc_field",
        "banc_value",
        "banc_filter",
        "malecns_types",
        "malecns_filter",
        "confidence",
    ]
    .iter()
    .map(|n| col(n))
    .collect::<Result<Vec<usize>>>()?;
    let mut out = Vec::new();
    for (k, line) in lines.enumerate() {
        let r = split_record(line);
        if r.len() != header.len() {
            bail!(
                "channel table row {}: {} fields, header has {}",
                k + 2,
                r.len(),
                header.len()
            );
        }
        let get = |i: usize| r[c[i]].trim().to_string();
        let labels = expand(&get(1))?;
        let n: usize = get(2).parse().context("n_channels")?;
        if labels.len() != n {
            bail!(
                "group {}: pattern gives {} labels, n_channels {n}",
                get(0),
                labels.len()
            );
        }
        let side = get(7);
        out.push(ChannelGroup {
            group: get(0),
            labels,
            sex: get(3),
            organ: get(4),
            device_source: get(5),
            site: get(6),
            modality: get(8),
            confidence: get(14),
            banc: banc_selector(&get(9), &get(10), &get(11)),
            male_cns: male_selector(&get(12), &get(13), &side),
            side,
        });
    }
    let mut seen: HashMap<&str, &str> = HashMap::new();
    for g in &out {
        for l in &g.labels {
            if let Some(o) = seen.insert(l, &g.group) {
                bail!("label {l} in groups {o} and {}", g.group);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_padded_ranges() {
        assert_eq!(expand("a_{0..2}").unwrap(), vec!["a_0", "a_1", "a_2"]);
        let e = expand("e_{000..720}_r7").unwrap();
        assert_eq!(e.len(), 721);
        assert_eq!(e[5], "e_005_r7");
        assert_eq!(expand("plain").unwrap(), vec!["plain"]);
    }

    #[test]
    fn splits_quoted_records() {
        let r = split_record("a,\"b, c\",\"say \"\"hi\"\"\",");
        assert_eq!(r, vec!["a", "b, c", "say \"hi\"", ""]);
    }

    #[test]
    fn globs() {
        assert!(glob("JO-A*", "JO-A_dorsal"));
        assert!(glob("SNta*", "SNta02"));
        assert!(!glob("SNta*", "SNpp02"));
        assert!(glob("ORN_V", "ORN_V"));
        assert!(!glob("ORN_V", "ORN_VA2"));
    }

    #[test]
    fn parses_selectors() {
        let s = banc_selector(
            "cell_sub_class + cell_function_detailed",
            "front_leg_taste_bristle_gustatory_neuron + sugar, Gr5a",
            "side=left (tarsomere not annotated)",
        )
        .unwrap();
        assert_eq!(s.clauses.len(), 3);
        assert_eq!(s.clauses[1].values, vec!["sugar, Gr5a"]);
        assert_eq!(s.clauses[2].field, "side");
        assert_eq!(s.clauses[2].values, vec!["left"]);
        assert!(banc_selector("(female: absent)", "", "").is_none());
        let m = male_selector(
            "LgLG1a|LgLG6",
            "entryNerve=ProLN; receptorType=putative_ppk23",
            "left",
        )
        .unwrap();
        assert_eq!(m.types, vec!["LgLG1a", "LgLG6"]);
        assert_eq!(m.clauses[0].field, "nerve");
        assert_eq!(m.clauses[1].field, "cell_function");
        assert_eq!(m.clauses[2].values, vec!["left"]);
        assert!(male_selector("(not identified; candidates)", "", "left").is_none());
    }
}
