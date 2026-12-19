// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write a small BANC-format SOURCE dataset (a few hundred real BANC rows and
//! every edge among them) for tests that need a real fly network small
//! enough for both the dense and the CSR runner (the dense-vs-sparse parity
//! test). This is a test fixture source, not an import: the complete import
//! run on it keeps every neuron and synapse it holds.
//!
//! Rows: the motor neurons of one leg and side, every cell with at least
//! `--premotor-min` synapses onto one of them, and every sensory cell with at
//! least `--sensory-min` synapses onto that set. Edges: all of them between
//! two chosen rows, whatever their count.
//!
//! cargo run --release -p aarnn-connectome-import --example mini_banc_source -- \
//!   --meta banc_888_meta.feather --edges banc_888_edgelist_simple_v3.feather --out DIR

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::PathBuf;

use aarnn_connectome_import::{banc, feather};
use anyhow::{Context, Result};
use arrow_array::{BooleanArray, RecordBatch};
use arrow_ipc::writer::FileWriter;

fn arg(name: &str) -> Option<String> {
    let a: Vec<String> = std::env::args().collect();
    a.iter()
        .position(|x| x == name)
        .and_then(|i| a.get(i + 1).cloned())
}

fn main() -> Result<()> {
    let meta = PathBuf::from(arg("--meta").context("--meta")?);
    let edges = PathBuf::from(arg("--edges").context("--edges")?);
    let out = PathBuf::from(arg("--out").context("--out")?);
    let leg = arg("--leg").unwrap_or_else(|| "front_leg".into());
    let side = arg("--side").unwrap_or_else(|| "left".into());
    let pm_min: u32 = arg("--premotor-min").map_or(Ok(25), |s| s.parse())?;
    let sn_min: u32 = arg("--sensory-min").map_or(Ok(25), |s| s.parse())?;
    std::fs::create_dir_all(&out)?;

    // Rows: id -> (super class, effector, side).
    let mut info: HashMap<u64, (String, String, String)> = HashMap::new();
    feather::for_each_batch(&meta, |b| {
        let id = feather::strings(b, "banc_888_id")?;
        let sc = feather::strings(b, "super_class")?;
        let eff = feather::strings(b, "body_part_effector")?;
        let sd = feather::strings(b, "side")?;
        for i in 0..b.num_rows() {
            let Some(x) = id[i].as_deref() else { continue };
            info.insert(
                feather::parse_id(x)?,
                (
                    sc[i].clone().unwrap_or_default(),
                    eff[i].clone().unwrap_or_default(),
                    sd[i].clone().unwrap_or_default(),
                ),
            );
        }
        Ok(())
    })?;
    let mns: HashSet<u64> = info
        .iter()
        .filter(|(_, (sc, eff, sd))| sc == "motor" && *eff == leg && *sd == side)
        .map(|(id, _)| *id)
        .collect();
    let mut pm: HashSet<u64> = HashSet::new();
    banc::scan_edges(&edges, |e| {
        if mns.contains(&e.post) && e.count >= pm_min && !mns.contains(&e.pre) {
            pm.insert(e.pre);
        }
    })?;
    let core: HashSet<u64> = mns.union(&pm).copied().collect();
    let mut sn: HashSet<u64> = HashSet::new();
    banc::scan_edges(&edges, |e| {
        if core.contains(&e.post)
            && e.count >= sn_min
            && info
                .get(&e.pre)
                .is_some_and(|(sc, _, _)| sc.starts_with("sensory"))
        {
            sn.insert(e.pre);
        }
    })?;
    let keep: HashSet<u64> = core.union(&sn).copied().collect();
    eprintln!(
        "rows: {} MNs, {} premotor/other, {} sensory = {}",
        mns.len(),
        pm.len() - pm.intersection(&sn).count(),
        sn.len(),
        keep.len()
    );

    // Copy the chosen rows, every column, and every edge between two of them.
    let copy = |src: &PathBuf,
                name: &str,
                f: &dyn Fn(&RecordBatch) -> Result<BooleanArray>|
     -> Result<u64> {
        let reader = feather::open(src)?;
        let schema = reader.schema();
        let file = File::create(out.join(name))?;
        let mut w = FileWriter::try_new(file, &schema)?;
        let mut n = 0u64;
        for b in reader {
            let b = b?;
            let mask = f(&b)?;
            let kept = arrow_select::filter::filter_record_batch(&b, &mask)?;
            n += kept.num_rows() as u64;
            w.write(&kept)?;
        }
        w.finish()?;
        Ok(n)
    };
    let rows = copy(&meta, "banc_888_meta.feather", &|b| {
        let id = feather::strings(b, "banc_888_id")?;
        Ok(BooleanArray::from(
            id.iter()
                .map(|x| {
                    x.as_deref()
                        .and_then(|s| feather::parse_id(s).ok())
                        .is_some_and(|v| keep.contains(&v))
                })
                .collect::<Vec<bool>>(),
        ))
    })?;
    let edge_rows = copy(&edges, "banc_888_edgelist_simple_v3.feather", &|b| {
        let pre = feather::strings(b, "pre")?;
        let post = feather::strings(b, "post")?;
        Ok(BooleanArray::from(
            pre.iter()
                .zip(&post)
                .map(|(a, c)| {
                    let a = a.as_deref().and_then(|s| feather::parse_id(s).ok());
                    let c = c.as_deref().and_then(|s| feather::parse_id(s).ok());
                    matches!((a, c), (Some(a), Some(c)) if keep.contains(&a) && keep.contains(&c))
                })
                .collect::<Vec<bool>>(),
        ))
    })?;
    println!(
        "{}",
        serde_json::json!({"rows": rows, "edge_rows": edge_rows, "leg": leg, "side": side,
            "premotor_min": pm_min, "sensory_min": sn_min, "out": out.display().to_string()})
    );
    Ok(())
}
