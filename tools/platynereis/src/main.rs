// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `platynereis`: the Platynereis dumerilii 72 hpf whole-body connectome
//! (Verasztó et al. 2025, eLife 13:RP97964) for the AARNN explorer.
//!
//! Dataset files are read from a local copy and never written into the
//! repository; every output goes to an explicit path.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

mod behave;
mod compare;
mod convert;
mod parse;
mod plans;
mod suite;

#[derive(Parser)]
#[command(name = "platynereis", about = "Platynereis 72 hpf connectome tools")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Convert the published graph to aarnn-explorer-sparse-v1.
    Convert {
        /// Conversion config (configs/connectomes/platynereis_72hpf.toml).
        #[arg(long)]
        config: PathBuf,
        /// Directory holding the compendium files named in the config.
        #[arg(long)]
        data: PathBuf,
        /// CATMAID root positions (JSON lines, see SOURCE.md).
        #[arg(long)]
        roots: PathBuf,
        /// CATMAID soma-tag positions (JSON lines, see SOURCE.md).
        #[arg(long)]
        soma: PathBuf,
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        report: Option<PathBuf>,
        /// Degree-preserving shuffle control with this seed.
        #[arg(long)]
        shuffle_seed: Option<u64>,
        /// Sign ensemble: fraction of peptidergic/unknown types made inhibitory.
        #[arg(long, default_value = "0")]
        unknown_inhibitory_fraction: f64,
        #[arg(long, default_value = "1")]
        ensemble_seed: u64,
        /// Sensitivity variant: keep developing neurons (type `developing`).
        #[arg(long)]
        include_developing: bool,
    },
    /// Write the behaviour-contract task suite for a converted network.
    Suite {
        #[arg(long)]
        sparse: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Intervention plans: GNAT-guided bulk reduction and random controls.
    Plan {
        #[command(subcommand)]
        cmd: plans::PlanCmd,
    },
    /// Closed-loop behaviour readouts of a trials file, optionally scored
    /// against a reference trials file.
    Behave {
        #[arg(long, value_delimiter = ',')]
        reference: Vec<PathBuf>,
        #[arg(long, value_delimiter = ',')]
        candidate: Vec<PathBuf>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Score a run (result record or worker result) against a reference run.
    Compare {
        #[arg(long)]
        suite: PathBuf,
        #[arg(long)]
        reference: PathBuf,
        #[arg(long)]
        candidate: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Convert {
            config,
            data,
            roots,
            soma,
            out,
            report,
            shuffle_seed,
            unknown_inhibitory_fraction,
            ensemble_seed,
            include_developing,
        } => {
            let mut cfg: convert::Config = toml::from_str(
                &std::fs::read_to_string(&config)
                    .with_context(|| format!("read {}", config.display()))?,
            )
            .context("conversion config")?;
            if include_developing {
                cfg.policy.include_developing = true;
                cfg.assumption_version += "+developing";
            }
            let variant = convert::Variant {
                shuffle_seed,
                unknown_inhibitory_fraction,
                ensemble_seed,
            };
            let o = convert::convert(&cfg, &data, &roots, &soma, &variant)?;
            std::fs::write(&out, serde_json::to_vec(&o.document)?)?;
            if let Some(r) = report {
                std::fs::write(&r, serde_json::to_vec_pretty(&o.report)?)?;
            }
            println!("{}", serde_json::to_string_pretty(&o.report["included"])?);
        }
        Cmd::Suite { sparse, out } => {
            let doc: serde_json::Value = serde_json::from_slice(&std::fs::read(&sparse)?)?;
            std::fs::write(&out, suite::suite(&doc)?)?;
        }
        Cmd::Plan { cmd } => plans::run(cmd)?,
        Cmd::Behave {
            reference,
            candidate,
            out,
        } => {
            let r = behave::behave(&reference, &candidate)?;
            if let Some(o) = out {
                std::fs::write(o, serde_json::to_vec_pretty(&r)?)?;
            }
            println!("{}", serde_json::to_string_pretty(&r)?);
        }
        Cmd::Compare {
            suite,
            reference,
            candidate,
            out,
        } => {
            let r = compare::compare(&suite, &reference, &candidate)?;
            if let Some(o) = out {
                std::fs::write(o, serde_json::to_vec_pretty(&r)?)?;
            }
            println!(
                "{}",
                serde_json::json!({"passed": r["passed"], "tasks_passed": r["tasks_passed"],
                                   "tasks": r["tasks"], "criteria_met_fraction": r["criteria_met_fraction"]})
            );
        }
    }
    Ok(())
}
