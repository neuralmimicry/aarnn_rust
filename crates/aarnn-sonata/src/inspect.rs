// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A circuit's structure without its data: populations, row counts,
//! attribute names and datatypes, node sets, components. Reads only HDF5
//! metadata (object headers), so it is instant on a 20 GB edges file.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use crate::config::CircuitConfig;
use crate::h5::{self, Dtype};

#[derive(Clone, Debug, Serialize)]
pub struct ColumnSummary {
    pub name: String,
    pub dtype: String,
    pub shape: Vec<u64>,
    /// `@library` enumeration size when the column is one.
    pub library: Option<u64>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GroupSummary {
    pub group: String,
    pub columns: Vec<ColumnSummary>,
    pub dynamics_params: Vec<ColumnSummary>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PopulationSummary {
    pub name: String,
    pub kind: String,
    pub file: String,
    pub declared_type: Option<String>,
    pub rows: u64,
    pub groups: Vec<GroupSummary>,
    /// Edge populations: endpoint node populations and index presence.
    pub source: Option<String>,
    pub target: Option<String>,
    pub indices: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct CircuitSummary {
    pub config: String,
    pub version: String,
    pub populations: Vec<PopulationSummary>,
    pub node_sets: Vec<String>,
    pub components: serde_json::Value,
    pub metadata: Option<serde_json::Value>,
}

fn columns(g: &hdf5_reader::group::Group) -> Result<Vec<ColumnSummary>> {
    let lib = g.group("@library").ok();
    let (_, ds) = g.members().map_err(crate::error::h5)?;
    let mut out: Vec<ColumnSummary> = ds
        .iter()
        .map(|d| {
            let name = d.name().rsplit('/').next().unwrap_or("").to_string();
            let library = lib
                .as_ref()
                .and_then(|l| l.dataset(&name).ok())
                .map(|l| l.shape().first().copied().unwrap_or(0));
            ColumnSummary {
                dtype: Dtype::from_hdf5(d.dtype()).short(),
                shape: d.shape().to_vec(),
                library,
                name,
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Summarise a circuit from its configuration.
pub fn inspect(config_path: &Path) -> crate::error::SonataResult<CircuitSummary> {
    inspect_impl(config_path).map_err(crate::error::SonataError::from_anyhow)
}

fn inspect_impl(config_path: &Path) -> Result<CircuitSummary> {
    let cfg = CircuitConfig::load(config_path)?;
    let mut pops = Vec::new();
    for (kind, files) in [("nodes", &cfg.nodes), ("edges", &cfg.edges)] {
        for nf in files {
            let f = h5::open(&nf.h5)?;
            let root = f
                .group(&format!("/{kind}"))
                .map_err(|e| crate::error::h5(format!("{}: /{kind}: {e}", nf.h5.display())))?;
            let (names, _) = root.member_names().map_err(crate::error::h5)?;
            for name in names {
                let g = root.group(&name).map_err(crate::error::h5)?;
                let declared = nf
                    .populations
                    .iter()
                    .find(|p| p.name == name)
                    .and_then(|p| p.kind.clone());
                let len_ds = if kind == "nodes" {
                    "node_type_id"
                } else {
                    "source_node_id"
                };
                let rows = g
                    .dataset(len_ds)
                    .map(|d| d.shape().first().copied().unwrap_or(0))
                    .unwrap_or(0);
                let mut groups = Vec::new();
                let (subs, _) = g.members().map_err(crate::error::h5)?;
                let mut indices = Vec::new();
                for sub in &subs {
                    let gname = sub.name().rsplit('/').next().unwrap_or("").to_string();
                    if gname == "indices" {
                        let (ix, _) = sub.member_names().map_err(crate::error::h5)?;
                        indices = ix;
                        continue;
                    }
                    let dynamics_params = match sub.group("dynamics_params") {
                        Ok(d) => columns(&d)?,
                        Err(_) => vec![],
                    };
                    groups.push(GroupSummary {
                        group: gname,
                        columns: columns(sub)?,
                        dynamics_params,
                    });
                }
                let endpoint = |which: &str| {
                    g.dataset(which).ok().and_then(|d| {
                        d.attributes()
                            .iter()
                            .find(|a| a.name == "node_population")
                            .map(h5::capture_attr)
                            .and_then(|a| a.values.str_at(0).map(str::to_string))
                    })
                };
                pops.push(PopulationSummary {
                    kind: kind.into(),
                    file: cfg.rel(&nf.h5),
                    declared_type: declared,
                    rows,
                    groups,
                    source: endpoint("source_node_id"),
                    target: endpoint("target_node_id"),
                    indices,
                    name,
                });
            }
        }
    }
    let node_sets = match &cfg.node_sets_file {
        Some(p) if p.exists() => {
            let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(p)?)?;
            v.as_object()
                .map(|m| m.keys().cloned().collect())
                .unwrap_or_default()
        }
        _ => vec![],
    };
    Ok(CircuitSummary {
        config: cfg.path.display().to_string(),
        version: cfg.version.clone(),
        populations: pops,
        node_sets,
        components: cfg.raw.get("components").cloned().unwrap_or_default(),
        metadata: cfg.raw.get("metadata").cloned(),
    })
}
