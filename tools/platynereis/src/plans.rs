// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Intervention plans (`aarnn-explorer-plan-v1`) for the reduction study.
//!
//! - `gnat-bulk`: ablate every hidden cell whose GNAT participation (events
//!   inside GNATs, summed over the development traces of an explorer
//!   analysis) is at or below a threshold. The explorer's beam search adds
//!   one cell per round and evaluates every passing single ablation as a
//!   child, so on a connectome in which most single ablations pass it cannot
//!   remove more than a few cells within budget; the bulk step is the GNAT
//!   hypothesis tested as a whole by `experiment` against the intact
//!   reference.
//! - `random`: the same number of hidden cells drawn uniformly (seeded),
//!   explicit IDs so the control is exactly reproducible.
//! - `union`: one intervention ablating the union of removal lists (e.g. the
//!   bulk set plus a later optimiser candidate's removals).

use std::collections::BTreeSet;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum PlanCmd {
    GnatBulk {
        #[arg(long)]
        sparse: PathBuf,
        /// Analysis record: an explorer project directory plus
        /// `--analysis-label`, or the record's JSON file.
        #[arg(long)]
        analysis: PathBuf,
        #[arg(long)]
        analysis_label: Option<String>,
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "development")]
        split: String,
        /// Participation thresholds (events in GNATs); one intervention each.
        #[arg(long, value_delimiter = ',', default_value = "0")]
        thresholds: Vec<u64>,
        #[arg(long)]
        out: PathBuf,
        /// Also write the removal list of the first threshold (one ID per line).
        #[arg(long)]
        list: Option<PathBuf>,
    },
    Random {
        #[arg(long)]
        sparse: PathBuf,
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "development")]
        split: String,
        #[arg(long)]
        count: usize,
        #[arg(long, value_delimiter = ',')]
        seeds: Vec<u64>,
        #[arg(long)]
        out: PathBuf,
    },
    Union {
        #[arg(long)]
        source: String,
        #[arg(long, default_value = "development")]
        split: String,
        #[arg(long)]
        id: String,
        /// Files with one neuron ID per line.
        #[arg(long = "list", required = true)]
        lists: Vec<PathBuf>,
        #[arg(long)]
        out: PathBuf,
    },
}

fn hidden_ids(sparse: &PathBuf) -> Result<Vec<String>> {
    let doc: Value = serde_json::from_slice(&std::fs::read(sparse)?)?;
    Ok(doc["neurons"]
        .as_array()
        .context("sparse: neurons")?
        .iter()
        .filter(|n| n["role"] == "hidden")
        .filter_map(|n| n["id"].as_str().map(String::from))
        .collect())
}

fn plan(source: &str, split: &str, ivs: Vec<Value>) -> Value {
    json!({"schema": "aarnn-explorer-plan-v1", "source": source, "split": split, "interventions": ivs})
}

fn ablate(id: &str, ids: &[String]) -> Value {
    json!({"id": id, "selection": {"kind": "neurons", "ids": ids}, "action": {"kind": "neuron-ablation"}})
}

/// Path of a named record (`kind` = sources | analyses | results |
/// candidates) of an explorer project.
pub fn project_object(project: &std::path::Path, kind: &str, label: &str) -> Result<PathBuf> {
    let index: Value = serde_json::from_slice(&std::fs::read(project.join("index.json"))?)?;
    let h = index[kind][label]
        .as_str()
        .with_context(|| format!("{kind}.{label} not in {}", project.display()))?;
    if h.len() < 3 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("bad object hash {h}");
    }
    Ok(project.join("objects/sha256").join(&h[..2]).join(&h[2..]))
}

pub fn read_list(p: &PathBuf) -> Result<Vec<String>> {
    Ok(std::fs::read_to_string(p)?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(String::from)
        .collect())
}

pub fn run(cmd: PlanCmd) -> Result<()> {
    match cmd {
        PlanCmd::GnatBulk {
            sparse,
            analysis,
            analysis_label,
            source,
            split,
            thresholds,
            out,
            list,
        } => {
            let hidden: BTreeSet<String> = hidden_ids(&sparse)?.into_iter().collect();
            let path = match &analysis_label {
                Some(label) => project_object(&analysis, "analyses", label)?,
                None => analysis.clone(),
            };
            let a: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
            let part = a["participation"]
                .as_array()
                .context("analysis: participation")?;
            let mut ivs = Vec::new();
            let mut summary = Vec::new();
            for (k, t) in thresholds.iter().enumerate() {
                let ids: Vec<String> = part
                    .iter()
                    .filter(|p| p["id"].as_str().is_some_and(|i| hidden.contains(i)))
                    .filter(|p| p["events_in_gnats"].as_u64().unwrap_or(0) <= *t)
                    .filter_map(|p| p["id"].as_str().map(String::from))
                    .collect();
                if k == 0
                    && let Some(l) = &list
                {
                    std::fs::write(l, ids.join("\n") + "\n")?;
                }
                summary.push(json!({"threshold": t, "cells": ids.len()}));
                ivs.push(ablate(&format!("gnat-bulk-le{t}"), &ids));
            }
            std::fs::write(
                &out,
                serde_json::to_vec_pretty(&plan(&source, &split, ivs))?,
            )?;
            println!(
                "{}",
                json!({"hidden": hidden.len(), "interventions": summary})
            );
        }
        PlanCmd::Random {
            sparse,
            source,
            split,
            count,
            seeds,
            out,
        } => {
            let hidden = hidden_ids(&sparse)?;
            if count > hidden.len() {
                bail!("count {count} exceeds {} hidden cells", hidden.len());
            }
            let mut ivs = Vec::new();
            for s in &seeds {
                let mut rng = fastrand::Rng::with_seed(*s);
                let mut pool = hidden.clone();
                rng.shuffle(&mut pool);
                let mut ids: Vec<String> = pool.into_iter().take(count).collect();
                ids.sort();
                ivs.push(ablate(&format!("random-{count}-s{s}"), &ids));
            }
            std::fs::write(
                &out,
                serde_json::to_vec_pretty(&plan(&source, &split, ivs))?,
            )?;
            println!(
                "{}",
                json!({"hidden": hidden.len(), "count": count, "seeds": seeds})
            );
        }
        PlanCmd::Union {
            source,
            split,
            id,
            lists,
            out,
        } => {
            let mut all = BTreeSet::new();
            for l in &lists {
                all.extend(read_list(l)?);
            }
            let ids: Vec<String> = all.into_iter().collect();
            std::fs::write(
                &out,
                serde_json::to_vec_pretty(&plan(&source, &split, vec![ablate(&id, &ids)]))?,
            )?;
            println!("{}", json!({"cells": ids.len()}));
        }
    }
    Ok(())
}
