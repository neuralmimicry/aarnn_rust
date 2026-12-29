// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Ion-channel explorer (f): what the circuit's cells insert, per cell
//! model and per section list, with each NMODL mechanism's parameters and
//! units, the ions it reads and writes, and warnings for mechanisms a
//! model inserts that the circuit ships no source for.
//!
//! The data is the SONATA store's channel index (`aarnn_sonata::channels`):
//! read from a circuit, from a converted network's labels
//! (`sonata_channels`), or from loose `.mod` files in the library. These
//! mechanisms are the inputs of the planned conductance-based tier
//! (dynamics depth 4, owner decision D1); today cells run their e-type's
//! spiking kernel, and the explorer says so.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use aarnn_sonata::channels::{BUILTIN_MECHANISMS, ChannelIndex, IonUse, MechParam, SectionParam};

pub use aarnn_sonata::channels::scan_nmodl;

/// Warning severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelWarning {
    pub severity: Severity,
    /// Model key or mechanism name the warning is about.
    pub subject: String,
    pub text: String,
}

/// A mechanism with where it is used.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MechanismView {
    pub name: String,
    pub kind: String,
    pub title: Option<String>,
    pub file: String,
    pub ions: Vec<IonUse>,
    pub nonspecific_currents: Vec<String>,
    pub parameters: Vec<MechParam>,
    pub range: Vec<String>,
    pub global: Vec<String>,
    pub blocks: Vec<String>,
    pub verbatim: bool,
    /// Cell models inserting it.
    pub used_by: Vec<String>,
    /// Cells of the selection whose model inserts it.
    pub cells: u64,
}

/// One section list of a cell model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SectionListView {
    pub section_list: String,
    pub mechanisms: Vec<String>,
    /// Densities and other values set on the list (distance expressions
    /// kept verbatim).
    pub parameters: Vec<SectionParam>,
    pub reversal: Vec<SectionParam>,
}

/// One cell model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelView {
    pub key: String,
    pub template: Option<String>,
    pub format: String,
    pub cells: u64,
    pub cells_by_population: BTreeMap<String, u64>,
    pub section_lists: Vec<SectionListView>,
    pub celsius: Option<f64>,
    pub v_init: Option<f64>,
    /// Ion -> (read, written) by the model's inserted mechanisms.
    pub ions: BTreeMap<String, (Vec<String>, Vec<String>)>,
    pub missing: Vec<String>,
    pub procedures: Vec<String>,
}

/// The explorer's view of a channel index.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ChannelReport {
    pub mechanisms: Vec<MechanismView>,
    pub models: Vec<ModelView>,
    /// Simulation conditions (celsius, v_init) with their source.
    pub conditions: Vec<(String, f64, String)>,
    pub warnings: Vec<ChannelWarning>,
    pub cells_with_channels: u64,
    /// How these models run today.
    pub execution: String,
}

fn builtin(name: &str) -> bool {
    BUILTIN_MECHANISMS.contains(&name)
}

/// Build the report.
pub fn report(ix: &ChannelIndex) -> ChannelReport {
    let mut warnings = Vec::new();
    let by_name: BTreeMap<&str, usize> = ix
        .mechanisms
        .iter()
        .enumerate()
        .map(|(i, m)| (m.name.as_str(), i))
        .collect();
    let mut used_by: BTreeMap<&str, (BTreeSet<String>, u64)> = BTreeMap::new();
    let mut models = Vec::with_capacity(ix.models.len());
    for m in &ix.models {
        let cells: u64 = m.cells.values().sum();
        let mut lists: BTreeSet<&str> = m.inserted.keys().map(String::as_str).collect();
        lists.extend(m.parameters.iter().map(|p| p.section_list.as_str()));
        lists.extend(m.reversal.iter().map(|p| p.section_list.as_str()));
        let section_lists = lists
            .iter()
            .map(|l| SectionListView {
                section_list: l.to_string(),
                mechanisms: m.inserted.get(*l).cloned().unwrap_or_default(),
                parameters: m
                    .parameters
                    .iter()
                    .filter(|p| p.section_list == *l)
                    .cloned()
                    .collect(),
                reversal: m
                    .reversal
                    .iter()
                    .filter(|p| p.section_list == *l)
                    .cloned()
                    .collect(),
            })
            .collect();
        let mut ions: BTreeMap<String, (BTreeSet<String>, BTreeSet<String>)> = BTreeMap::new();
        let mut inserted: BTreeSet<&str> = BTreeSet::new();
        for mechs in m.inserted.values() {
            for name in mechs {
                inserted.insert(name.as_str());
            }
        }
        for name in &inserted {
            let e = used_by.entry(name).or_default();
            e.0.insert(m.key.clone());
            e.1 += cells;
            if let Some(&i) = by_name.get(name) {
                for u in &ix.mechanisms[i].ions {
                    let e = ions.entry(u.ion.clone()).or_default();
                    e.0.extend(u.read.iter().cloned());
                    e.1.extend(u.write.iter().cloned());
                }
            } else if !builtin(name)
                && !m
                    .mechanisms_missing
                    .iter()
                    .any(|x| x.split_whitespace().next() == Some(*name))
            {
                warnings.push(ChannelWarning {
                    severity: Severity::Missing,
                    subject: m.key.clone(),
                    text: format!("inserts {name}, which has no NMODL source in the circuit"),
                });
            }
        }
        for miss in &m.mechanisms_missing {
            warnings.push(ChannelWarning {
                severity: Severity::Missing,
                subject: m.key.clone(),
                text: format!("missing mechanism: {miss}"),
            });
        }
        for p in &m.parameters {
            if let Some(mech) = p.mechanism.as_deref()
                && !inserted.contains(mech)
                && !builtin(mech)
            {
                warnings.push(ChannelWarning {
                    severity: Severity::Warning,
                    subject: m.key.clone(),
                    text: format!(
                        "{} sets {} on {}, but {mech} is not inserted there",
                        m.key, p.name, p.section_list
                    ),
                });
            }
        }
        if m.format == "none" {
            warnings.push(ChannelWarning {
                severity: Severity::Warning,
                subject: m.key.clone(),
                text: "the model's template or parameter file is not in the circuit".into(),
            });
        }
        if !m.procedures.is_empty() {
            warnings.push(ChannelWarning {
                severity: Severity::Info,
                subject: m.key.clone(),
                text: format!(
                    "template procedures not interpreted: {}",
                    m.procedures.join(", ")
                ),
            });
        }
        models.push(ModelView {
            key: m.key.clone(),
            template: m.model_template.clone(),
            format: m.format.clone(),
            cells,
            cells_by_population: m.cells.clone(),
            section_lists,
            celsius: m.celsius,
            v_init: m.v_init,
            ions: ions
                .into_iter()
                .map(|(k, (r, w))| (k, (r.into_iter().collect(), w.into_iter().collect())))
                .collect(),
            missing: m.mechanisms_missing.clone(),
            procedures: m.procedures.clone(),
        });
    }
    models.sort_by(|a, b| b.cells.cmp(&a.cells).then(a.key.cmp(&b.key)));
    let mechanisms: Vec<MechanismView> = ix
        .mechanisms
        .iter()
        .map(|m| {
            let (users, cells) = used_by
                .get(m.name.as_str())
                .map(|(u, c)| (u.iter().cloned().collect(), *c))
                .unwrap_or_default();
            if m.verbatim {
                warnings.push(ChannelWarning {
                    severity: Severity::Info,
                    subject: m.name.clone(),
                    text: "embeds C code (VERBATIM): a native kernel needs it translated by hand"
                        .into(),
                });
            }
            MechanismView {
                name: m.name.clone(),
                kind: m.kind.clone(),
                title: m.title.clone(),
                file: m.rel_path.clone(),
                ions: m.ions.clone(),
                nonspecific_currents: m.nonspecific_currents.clone(),
                parameters: m.parameters.clone(),
                range: m.range.clone(),
                global: m.global.clone(),
                blocks: m.blocks.clone(),
                verbatim: m.verbatim,
                used_by: users,
                cells,
            }
        })
        .collect();
    for g in &ix.gaps {
        warnings.push(ChannelWarning {
            severity: Severity::Warning,
            subject: "index".into(),
            text: g.clone(),
        });
    }
    warnings.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.subject.cmp(&b.subject)));
    ChannelReport {
        mechanisms,
        models,
        conditions: ix
            .conditions
            .iter()
            .map(|c| (c.name.clone(), c.value, c.source.clone()))
            .collect(),
        warnings,
        cells_with_channels: ix.cells_with_channels(),
        execution: "Stored and indexed, not executed: cells run their e-type's spiking kernel until the conductance-based tier (dynamics depth 4, NMODL/HH kinetics, owner decision D1) runs.".into(),
    }
}

/// An index of loose NMODL files (the library's `.mod` entries): mechanisms
/// only, no cell models.
pub fn index_of_mod_files(files: &[(String, String)]) -> ChannelIndex {
    let mut ix = ChannelIndex {
        schema: aarnn_sonata::channels::CHANNELS_SCHEMA.into(),
        ..ChannelIndex::default()
    };
    for (rel, text) in files {
        let mut m = scan_nmodl(text);
        m.rel_path = rel.clone();
        m.sha256 = aarnn_sonata::channels::sha256_hex(text.as_bytes());
        m.bytes = text.len() as u64;
        if m.name.is_empty() {
            ix.gaps
                .push(format!("{rel}: no SUFFIX or POINT_PROCESS found"));
            continue;
        }
        ix.mechanisms.push(m);
    }
    ix
}
