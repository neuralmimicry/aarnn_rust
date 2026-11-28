// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-connectome-import`: BANC release files -> `aarnn-explorer-sparse-v1`
//! extract, report and open-loop contract.

use std::io::Write;
use std::path::{Path, PathBuf};

use aarnn_connectome_import::config::{ExtractConfig, SignRule};
use aarnn_connectome_import::{body, extract, feather, suite};
use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "aarnn-connectome-import",
    about = "Convert published connectome releases into the explorer's sparse interchange"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Select a circuit from BANC metadata + edge list and write the sparse file and report.
    Extract {
        #[arg(long)]
        config: PathBuf,
        /// banc_888_meta.feather
        #[arg(long)]
        meta: PathBuf,
        /// banc_888_edgelist_simple_v3.feather
        #[arg(long)]
        edges: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        report: PathBuf,
        /// Ensemble override of the glutamate sign rule.
        #[arg(long, value_parser = parse_rule)]
        glutamate: Option<SignRule>,
        /// Ensemble override of the count -> weight scale.
        #[arg(long)]
        scale: Option<f64>,
        /// Ensemble override of the minimum synapse count (raises the
        /// selection thresholds that are below it).
        #[arg(long)]
        min_count: Option<u32>,
    },
    /// Resolve a contract spec against an extract and write the explorer task suite.
    Suite {
        #[arg(long)]
        sparse: PathBuf,
        #[arg(long)]
        contract: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Map an extract's motor-neuron readouts onto a body profile's leg actuators.
    BodyMap {
        #[arg(long)]
        sparse: PathBuf,
        /// Embodiment profile JSON (e.g. sim/content/embodiments/generated/drosophila_banc.json).
        #[arg(long)]
        profile: PathBuf,
        #[arg(long, default_value_t = 1.0)]
        gain: f64,
        #[arg(long)]
        out: PathBuf,
    },
}

fn parse_rule(s: &str) -> Result<SignRule, String> {
    match s {
        "excitatory" => Ok(SignRule::Excitatory),
        "inhibitory" => Ok(SignRule::Inhibitory),
        "exclude" => Ok(SignRule::Exclude),
        _ => Err(format!("{s:?}: excitatory, inhibitory or exclude")),
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::Extract {
            config,
            meta,
            edges,
            out,
            report,
            glutamate,
            scale,
            min_count,
        } => {
            let text = std::fs::read_to_string(&config)
                .with_context(|| format!("read {}", config.display()))?;
            let mut cfg = ExtractConfig::parse(&text)?;
            if let Some(g) = glutamate {
                cfg.signs.glutamate = g;
            }
            if let Some(s) = scale {
                cfg.dynamics.scale = s;
            }
            if let Some(m) = min_count {
                cfg.edges.min_count = m;
                let s = &mut cfg.selection;
                for v in [
                    &mut s.hidden.premotor_min_synapses,
                    &mut s.inputs.descending_min_synapses,
                    &mut s.inputs.sensory_min_synapses,
                ] {
                    *v = (*v).max(m);
                }
            }
            cfg.validate()?;
            let x = extract::run(
                &cfg,
                &extract::Sources {
                    meta: &meta,
                    edges: &edges,
                },
            )?;
            let doc = serde_json::to_vec(&x.doc)?;
            write_atomic(&out, &doc)?;
            let mut rep = x.report;
            rep["sparse_sha256"] = feather::sha256_file(&out)?.into();
            rep["sparse_path"] = out.display().to_string().into();
            write_atomic(&report, &serde_json::to_vec_pretty(&rep)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "assumption_version": rep["assumption_version"],
                    "counts": rep["counts"],
                    "edges": rep["edges"],
                    "excluded_neurons": rep["excluded_neurons"],
                    "sparse": out.display().to_string(),
                    "sparse_sha256": rep["sparse_sha256"],
                }))?
            );
        }
        Cmd::Suite {
            sparse,
            contract,
            out,
        } => {
            let raw = std::fs::read(&sparse)?;
            let doc: serde_json::Value = serde_json::from_slice(&raw)?;
            let spec = suite::ContractSpec::parse(&std::fs::read_to_string(&contract)?)?;
            let sha = feather::sha256_file(&sparse)?;
            let (text, resolved) = suite::generate(&spec, &doc, &sha)?;
            write_atomic(&out, text.as_bytes())?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "suite": out.display().to_string(), "tasks": resolved,
                }))?
            );
        }
        Cmd::BodyMap {
            sparse,
            profile,
            gain,
            out,
        } => {
            let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&sparse)?)?;
            let prof: serde_json::Value = serde_json::from_slice(&std::fs::read(&profile)?)?;
            let mut map = body::build(&doc, &prof, gain)?;
            map["extract"]["sha256"] = feather::sha256_file(&sparse)?.into();
            write_atomic(&out, &serde_json::to_vec_pretty(&map)?)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "body_map": out.display().to_string(), "counts": map["counts"],
                }))?
            );
        }
    }
    Ok(())
}
