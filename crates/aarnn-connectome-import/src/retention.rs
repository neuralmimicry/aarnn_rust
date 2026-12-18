// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Import completeness: every neuron and every synapse of the source is in
//! the output, or the import fails.
//!
//! Owner rule (18 Dec 2026): connectome imports keep all of their neurons,
//! of every type, and all of their synapses; an import that would drop
//! anything is an error, not a warning. A [`Ledger`] holds, per category,
//! what the source has and what the written representation holds (counted
//! from the entries actually written, not from the plan), and
//! [`Ledger::check`] fails unless the two are equal in every category.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde_json::{Value, json};

#[derive(Debug, Default, Clone)]
pub struct Ledger {
    rows: BTreeMap<String, [u64; 2]>,
    notes: BTreeMap<String, String>,
}

impl Ledger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add `n` to the source total of `category`.
    pub fn source(&mut self, category: impl Into<String>, n: u64) {
        self.rows.entry(category.into()).or_default()[0] += n;
    }

    /// Add `n` to the output total of `category`.
    pub fn placed(&mut self, category: impl Into<String>, n: u64) {
        self.rows.entry(category.into()).or_default()[1] += n;
    }

    /// Attach a note to a category's row (for example "accounted, not
    /// simulated").
    pub fn note(&mut self, category: impl Into<String>, text: impl Into<String>) {
        self.notes.insert(category.into(), text.into());
    }

    pub fn get(&self, category: &str) -> Option<[u64; 2]> {
        self.rows.get(category).copied()
    }

    /// The retention table (100.000 % in every row), or an error naming
    /// every category whose output differs from its source.
    pub fn check(&self) -> Result<Value> {
        let mut bad = Vec::new();
        let mut table = serde_json::Map::new();
        for (k, &[src, out]) in &self.rows {
            if src != out {
                bad.push(if out < src {
                    format!("{k}: {} of {src} missing from the output", src - out)
                } else {
                    format!("{k}: output holds {out}, more than the source's {src}")
                });
            }
            let pct = if src == 0 {
                100.0
            } else {
                out as f64 / src as f64 * 100.0
            };
            let mut row = json!({"source": src, "output": out, "retention": format!("{pct:.3} %")});
            if let Some(n) = self.notes.get(k) {
                row["note"] = n.clone().into();
            }
            table.insert(k.clone(), row);
        }
        if !bad.is_empty() {
            bail!(
                "incomplete import: the output must hold every neuron and synapse of the source.\n  {}",
                bad.join("\n  ")
            );
        }
        Ok(Value::Object(table))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_ledger_reports_full_retention() {
        let mut l = Ledger::new();
        l.source("neurons: motor", 3);
        l.placed("neurons: motor", 3);
        l.source("synapses", 10);
        l.placed("synapses", 10);
        let t = l.check().unwrap();
        assert_eq!(t["neurons: motor"]["retention"], "100.000 %");
        assert_eq!(t["synapses"]["output"], 10);
    }

    /// Negative control: one synapse short fails the import.
    #[test]
    fn a_single_dropped_synapse_fails() {
        let mut l = Ledger::new();
        l.source("neurons", 5);
        l.placed("neurons", 5);
        l.source("synapses", 10);
        l.placed("synapses", 9);
        let e = l.check().unwrap_err().to_string();
        assert!(e.contains("synapses: 1 of 10 missing"), "{e}");
    }

    #[test]
    fn a_category_never_placed_fails() {
        let mut l = Ledger::new();
        l.source("neurons: Kenyon cell", 8);
        assert!(l.check().is_err());
        let mut l = Ledger::new();
        l.placed("neurons", 2);
        assert!(l.check().is_err(), "more than the source is an error too");
    }
}
