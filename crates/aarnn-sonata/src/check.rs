// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The round trip SONATA -> store -> AARNN snapshot -> store -> SONATA ->
//! store, compared field by field.

use std::io::BufWriter;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;

use crate::import::{ImportOptions, import};
use crate::map::{MapOptions, write_snapshot};
use crate::store::CircuitStore;

#[derive(Debug, Serialize)]
pub struct RoundTrip {
    pub snapshot: PathBuf,
    pub snapshot_bytes: u64,
    pub exported_config: PathBuf,
    /// Store recovered from the snapshot vs the imported store.
    pub snapshot_diff: Vec<String>,
    /// Store re-imported from the exported SONATA vs the imported store.
    pub export_diff: Vec<String>,
    pub store_summary: Value,
    pub mapping: Value,
}

/// The store a snapshot carries (`connectome_labels.sonata_store`).
pub fn store_from_snapshot(v: &Value) -> Result<CircuitStore> {
    let s = v
        .get("connectome_labels")
        .and_then(|l| l.get("sonata_store"))
        .context("the snapshot carries no SONATA store (connectome_labels.sonata_store)")?;
    CircuitStore::from_json(s.clone())
}

pub fn store_from_snapshot_file(p: &Path) -> Result<CircuitStore> {
    let f = std::fs::File::open(p).with_context(|| format!("open {}", p.display()))?;
    let v: Value = serde_json::from_reader(std::io::BufReader::new(f))?;
    store_from_snapshot(&v)
}

pub fn roundtrip(
    config: &Path,
    opts: &ImportOptions,
    map: &MapOptions,
    work: &Path,
) -> crate::error::SonataResult<RoundTrip> {
    roundtrip_impl(config, opts, map, work).map_err(crate::error::SonataError::from_anyhow)
}

fn roundtrip_impl(
    config: &Path,
    opts: &ImportOptions,
    map: &MapOptions,
    work: &Path,
) -> Result<RoundTrip> {
    std::fs::create_dir_all(work)?;
    let a = import(config, opts)?;
    let snapshot = work.join("network.json");
    let mapping = {
        let f = std::fs::File::create(&snapshot)?;
        let mut w = BufWriter::new(f);
        write_snapshot(&a, map, &mut w)?
    };
    let b = store_from_snapshot_file(&snapshot)?;
    let mut snapshot_diff = a.diff(&b);
    if a != b && snapshot_diff.is_empty() {
        snapshot_diff.push("stores differ outside the compared fields".into());
    }
    let out = work.join("export");
    if out.exists() {
        std::fs::remove_dir_all(&out)?;
    }
    let exported_config = b.export(&out)?;
    let c = import(
        &exported_config,
        &ImportOptions {
            hooks: opts.hooks.clone(),
            ..ImportOptions::default()
        },
    )?;
    let export_diff = a.diff(&c);
    Ok(RoundTrip {
        snapshot_bytes: std::fs::metadata(&snapshot)?.len(),
        snapshot,
        exported_config,
        snapshot_diff,
        export_diff,
        store_summary: a.summary(),
        mapping,
    })
}
