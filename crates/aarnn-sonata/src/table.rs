// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Typed attribute access to a captured SONATA node or edge population.
//!
//! An attribute of row `i` is resolved as SONATA specifies: the row's group
//! column (decoding `@library` enumerations), then its `dynamics_params`
//! sub-group for parameters, then the type table (`node_types.csv` /
//! `edge_types.csv`) row of its `node_type_id` / `edge_type_id`. Per-row HDF5
//! values override the CSV.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::csv::CsvTable;
use crate::h5::{H5Group, Values};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttrVal {
    Num(f64),
    Str(String),
}

impl AttrVal {
    pub fn num(&self) -> Option<f64> {
        match self {
            AttrVal::Num(x) => Some(*x),
            AttrVal::Str(s) => s.trim().parse().ok(),
        }
    }

    pub fn text(&self) -> String {
        match self {
            AttrVal::Num(x) => x.to_string(),
            AttrVal::Str(s) => s.clone(),
        }
    }
}

/// Nodes (`node_*`) or edges (`edge_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Nodes,
    Edges,
}

impl Kind {
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Nodes => "node",
            Kind::Edges => "edge",
        }
    }
}

/// A population's rows with their group membership resolved.
pub struct TableView<'a> {
    pub kind: Kind,
    pub pop: &'a H5Group,
    pub n: usize,
    pub type_ids: Vec<i64>,
    /// (group name, index within the group) per row.
    pub membership: Vec<(usize, usize)>,
    pub group_names: Vec<String>,
    pub csv: Option<&'a CsvTable>,
    csv_index: HashMap<i64, usize>,
    /// Parsed `dynamics_params` JSON files by file name (from the CSV).
    pub dyn_files: &'a BTreeMap<String, serde_json::Value>,
}

/// Numeric group ids of a population group (`"0"`, `"1"`, ...).
pub fn group_names(pop: &H5Group) -> Vec<String> {
    let mut v: Vec<String> = pop
        .groups
        .iter()
        .filter(|g| g.name.parse::<i64>().is_ok())
        .map(|g| g.name.clone())
        .collect();
    v.sort_by_key(|s| s.parse::<i64>().unwrap_or(0));
    v
}

impl<'a> TableView<'a> {
    pub fn new(
        kind: Kind,
        pop: &'a H5Group,
        csv: Option<&'a CsvTable>,
        dyn_files: &'a BTreeMap<String, serde_json::Value>,
    ) -> Self {
        let p = kind.prefix();
        let type_ds = pop.dataset(&format!("{p}_type_id"));
        let n = match kind {
            Kind::Nodes => type_ds.map(|d| d.rows()).unwrap_or(0),
            Kind::Edges => pop.dataset("source_node_id").map(|d| d.rows()).unwrap_or(0),
        };
        let type_ids = (0..n)
            .map(|i| type_ds.and_then(|d| d.values.i64_at(i)).unwrap_or(-1))
            .collect();
        let names = group_names(pop);
        let gid = pop.dataset(&format!("{p}_group_id"));
        let gix = pop.dataset(&format!("{p}_group_index"));
        let membership = (0..n)
            .map(|i| {
                let g = gid.and_then(|d| d.values.i64_at(i)).unwrap_or(0);
                let slot = names
                    .iter()
                    .position(|x| x.parse::<i64>().ok() == Some(g))
                    .unwrap_or(usize::MAX);
                let idx = gix
                    .and_then(|d| d.values.i64_at(i))
                    .map(|x| x as usize)
                    .unwrap_or(i);
                (slot, idx)
            })
            .collect();
        let csv_index = csv
            .map(|c| c.index_by(&format!("{p}_type_id")))
            .unwrap_or_default();
        Self {
            kind,
            pop,
            n,
            type_ids,
            membership,
            group_names: names,
            csv,
            csv_index,
            dyn_files,
        }
    }

    fn group(&self, slot: usize) -> Option<&'a H5Group> {
        self.pop.group(self.group_names.get(slot)?)
    }

    /// Value of `name` from the HDF5 group column of row `i`.
    pub fn h5(&self, i: usize, name: &str) -> Option<AttrVal> {
        let (slot, idx) = *self.membership.get(i)?;
        let g = self.group(slot)?;
        let d = g.dataset(name)?;
        if let Some(lib) = g.path("@library").and_then(|l| l.dataset(name)) {
            let code = d.values.i64_at(idx)?;
            return lib
                .values
                .str_at(code.max(0) as usize)
                .map(|s| AttrVal::Str(s.to_string()));
        }
        value_at(&d.values, idx * d.inner())
    }

    /// Text of an attribute for comparison with a label: 64-bit integers
    /// (connectome body and root ids) exactly, library values by name, and
    /// type-table cells as written.
    pub fn exact_text(&self, i: usize, name: &str) -> Option<String> {
        if let Some(&(slot, idx)) = self.membership.get(i) {
            if let Some(g) = self.group(slot) {
                if let Some(d) = g.dataset(name) {
                    if g.path("@library").and_then(|l| l.dataset(name)).is_some() {
                        return self.h5(i, name).map(|v| v.text());
                    }
                    let k = idx * d.inner();
                    return match &d.values {
                        Values::U64(v) => v.get(k).map(u64::to_string),
                        Values::I64(v) => v.get(k).map(i64::to_string),
                        other => value_at(other, k).map(|x| x.text()),
                    };
                }
            }
        }
        let c = self.csv?;
        let col = c.column(name)?;
        let row = *self.csv_index.get(self.type_ids.get(i)?)?;
        let s = c.rows.get(row)?.get(col)?;
        (!s.is_empty() && s != "NULL" && s != "NONE").then(|| s.clone())
    }

    /// Value of `name` from the type table row of row `i`.
    pub fn csv(&self, i: usize, name: &str) -> Option<AttrVal> {
        let c = self.csv?;
        let col = c.column(name)?;
        let row = *self.csv_index.get(self.type_ids.get(i)?)?;
        let s = c.rows.get(row)?.get(col)?;
        if s.is_empty() || s == "NULL" || s == "NONE" {
            return None;
        }
        Some(match crate::csv::cell_value(s) {
            serde_json::Value::Number(n) => AttrVal::Num(n.as_f64().unwrap_or(f64::NAN)),
            serde_json::Value::String(s) => AttrVal::Str(s),
            other => AttrVal::Str(other.to_string()),
        })
    }

    /// Resolved attribute: HDF5 first, then the type table.
    pub fn get(&self, i: usize, name: &str) -> Option<AttrVal> {
        self.h5(i, name).or_else(|| self.csv(i, name))
    }

    pub fn num(&self, i: usize, name: &str) -> Option<f64> {
        self.get(i, name).and_then(|v| v.num())
    }

    pub fn text(&self, i: usize, name: &str) -> Option<String> {
        self.get(i, name).map(|v| v.text())
    }

    /// A dynamics parameter: the row's `dynamics_params/<name>` column, then
    /// the JSON file named by the type table's `dynamics_params` column.
    pub fn dyn_param(&self, i: usize, name: &str) -> Option<AttrVal> {
        let (slot, idx) = *self.membership.get(i)?;
        if let Some(d) = self
            .group(slot)
            .and_then(|g| g.group("dynamics_params"))
            .and_then(|g| g.dataset(name))
        {
            return value_at(&d.values, idx * d.inner());
        }
        let file = self.csv(i, "dynamics_params")?.text();
        let json = self.dyn_files.get(&file)?;
        json_param(json, name)
    }

    /// All dynamics parameters of row `i` (HDF5 columns and the JSON file).
    pub fn dyn_params(&self, i: usize) -> BTreeMap<String, serde_json::Value> {
        let mut out = BTreeMap::new();
        if let Some(file) = self.csv(i, "dynamics_params").map(|v| v.text()) {
            if let Some(serde_json::Value::Object(m)) = self.dyn_files.get(&file) {
                for (k, v) in m {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some((slot, idx)) = self.membership.get(i).copied() {
            if let Some(g) = self.group(slot).and_then(|g| g.group("dynamics_params")) {
                for d in &g.datasets {
                    if let Some(v) = value_at(&d.values, idx * d.inner()) {
                        out.insert(d.name.clone(), serde_json::to_value(v).unwrap_or_default());
                    }
                }
            }
        }
        out
    }

    /// Every attribute name available to row `i`'s group plus the CSV.
    pub fn attribute_names(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for gname in &self.group_names {
            if let Some(g) = self.pop.group(gname) {
                for d in &g.datasets {
                    if !v.contains(&d.name) {
                        v.push(d.name.clone());
                    }
                }
            }
        }
        if let Some(c) = self.csv {
            for h in &c.header {
                if !v.contains(h) {
                    v.push(h.clone());
                }
            }
        }
        v
    }
}

fn value_at(v: &Values, i: usize) -> Option<AttrVal> {
    match v {
        Values::Str(s) => s.get(i).map(|x| AttrVal::Str(x.clone())),
        Values::Raw { .. } => None,
        other => other.f64_at(i).map(AttrVal::Num),
    }
}

fn json_param(json: &serde_json::Value, name: &str) -> Option<AttrVal> {
    let v = json.get(name)?;
    match v {
        serde_json::Value::Number(n) => n.as_f64().map(AttrVal::Num),
        serde_json::Value::String(s) => Some(AttrVal::Str(s.clone())),
        serde_json::Value::Bool(b) => Some(AttrVal::Num(if *b { 1.0 } else { 0.0 })),
        other => Some(AttrVal::Str(other.to_string())),
    }
}
