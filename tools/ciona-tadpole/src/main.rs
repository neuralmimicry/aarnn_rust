// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `ciona-connectome`: convert the Ryan et al. (2016) *Ciona* larval
//! connectome (eLife source-data workbooks) to `aarnn-explorer-sparse-v1`,
//! and build the degree-preserving shuffled control.
//!
//! ```text
//! ciona-connectome convert --raw DIR --assumptions FILE --out DIR
//! ciona-connectome shuffle --input FILE --seed N --output FILE [--swaps-per-edge 10]
//! ```

use std::path::PathBuf;

use ciona_tadpole::{dataset, sha256_file, sparse, write_json};

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn need(args: &[String], key: &str) -> Result<String, String> {
    arg(args, key).ok_or_else(|| format!("missing {key}"))
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("convert") => {
            let raw = PathBuf::from(need(&args, "--raw")?);
            let apath = PathBuf::from(need(&args, "--assumptions")?);
            let out = PathBuf::from(need(&args, "--out")?);
            let a: sparse::Assumptions = serde_json::from_str(
                &std::fs::read_to_string(&apath).map_err(|e| format!("{}: {e}", apath.display()))?,
            )
            .map_err(|e| format!("{}: {e}", apath.display()))?;
            let mut files = Vec::new();
            for f in [
                "elife-16962-fig16-data1-v1.xlsx",
                "elife-16962-fig16-data2-v1.xlsx",
                "elife-16962-fig3-data1-v1.xlsx",
                "elife-16962-fig1-data1-v1.xlsx",
            ] {
                files.push((f.to_string(), sha256_file(&raw.join(f))?));
            }
            let c = dataset::read(&raw)?;
            let conv = sparse::convert(&c, &a, &files)?;
            let exec = out.join(format!("ciona_ryan2016.{}.sparse.json", a.assumption_version));
            let structural = out.join("ciona_ryan2016.structural.sparse.json");
            let report = out.join(format!("ciona_ryan2016.{}.report.json", a.assumption_version));
            write_json(&exec, &conv.executable)?;
            write_json(&structural, &conv.structural)?;
            let mut rep = conv.report;
            rep["assumptions_file"] = serde_json::json!(apath.display().to_string());
            rep["assumptions_sha256"] = serde_json::json!(sha256_file(&apath)?);
            rep["executable_sha256"] = serde_json::json!(sha256_file(&exec)?);
            rep["structural_sha256"] = serde_json::json!(sha256_file(&structural)?);
            write_json(&report, &rep)?;
            println!(
                "{}",
                serde_json::json!({
                    "executable": exec, "structural": structural, "report": report,
                    "cells": rep["cells"], "receptor_cells": rep["receptor_cells"],
                    "chemical_pairs_signed": rep["chemical_pairs_signed"],
                    "chemical_pairs_unknown_sign_excluded": rep["chemical_pairs_unknown_sign_excluded"],
                    "nmj_pairs": rep["nmj_pairs"], "electrical_pairs": rep["electrical_pairs"],
                })
            );
            Ok(())
        }
        Some("shuffle") => {
            let input = PathBuf::from(need(&args, "--input")?);
            let output = PathBuf::from(need(&args, "--output")?);
            let seed: u64 = need(&args, "--seed")?
                .parse()
                .map_err(|_| "--seed must be an integer")?;
            let swaps: usize = arg(&args, "--swaps-per-edge")
                .map(|s| s.parse().map_err(|_| "--swaps-per-edge must be an integer"))
                .transpose()?
                .unwrap_or(10);
            let doc: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&input).map_err(|e| format!("{}: {e}", input.display()))?,
            )
            .map_err(|e| e.to_string())?;
            let (shuffled, stats) = sparse::shuffle(&doc, seed, swaps)?;
            write_json(&output, &shuffled)?;
            println!("{}", serde_json::json!({"output": output, "stats": stats}));
            Ok(())
        }
        _ => Err("usage: ciona-connectome convert --raw DIR --assumptions FILE --out DIR | shuffle --input FILE --seed N --output FILE [--swaps-per-edge K]".into()),
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ciona-connectome: {e}");
        std::process::exit(2);
    }
}
