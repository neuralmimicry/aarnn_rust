// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Reading a SONATA circuit into a [`CircuitStore`].
//!
//! Without a selection every file is captured whole. With one (node set,
//! populations, a sphere, a cell cap) the reader:
//!
//! 1. reads only the columns the selection needs (ids, types, groups,
//!    positions, the node set's attributes) and evaluates it;
//! 2. finds the edges onto the selected cells through the population's
//!    `indices/target_to_source` tables (or, without indices, by scanning
//!    `target_node_id` in chunks), reads their sources range by range and
//!    keeps edges whose source is selected or is a virtual (input) node;
//! 3. captures the selected rows of every dataset (all attributes, unknown
//!    extension columns included), renumbers node ids 0..n as SONATA
//!    requires, remaps group indices and edge endpoints, and rebuilds the
//!    edge indices.
//!
//! No edge file is ever read whole: the selection pass reads index ranges
//! or bounded chunks, and the capture reads only the kept rows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use hdf5_reader::Hdf5File;
use rayon::prelude::*;
use sha2::{Digest, Sha256};

use crate::config::{CircuitConfig, Components, NetworkFile};
use crate::csv::CsvTable;
use crate::h5::{self, Dtype, H5Dataset, H5Group, Values, ranges_of};
use crate::morph::{self, MorphologyRecord};
use crate::nodeset::{self, PopRows};
use crate::store::{
    CircuitStore, FileProvenance, PopulationSelection, STORE_SCHEMA, SelectionRecord, StoredH5,
    StoredJson, StoredText,
};
use crate::table::{Kind, TableView};

/// Progress of a long import: `stage` names the step, `done`/`total` count
/// its units (rows, files), `total` 0 when unknown.
#[derive(Clone, Debug)]
pub struct Progress {
    pub stage: &'static str,
    pub done: u64,
    pub total: u64,
    pub message: String,
}

/// Progress callback and cancel flag for callers that run an import in the
/// background (the GUIs). Cancelling makes `import` return an error at the
/// next checkpoint; nothing is half-written because the store is in memory.
#[derive(Clone, Default)]
pub struct Hooks {
    pub progress: Option<Arc<dyn Fn(&Progress) + Send + Sync>>,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks")
            .field("progress", &self.progress.is_some())
            .field("cancel", &self.cancel.is_some())
            .finish()
    }
}

impl Hooks {
    pub fn report(&self, stage: &'static str, done: u64, total: u64, message: impl Into<String>) {
        if let Some(p) = &self.progress {
            p(&Progress {
                stage,
                done,
                total,
                message: message.into(),
            });
        }
    }

    pub fn check(&self) -> Result<()> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|c| c.load(Ordering::Relaxed))
        {
            return Err(crate::error::err(
                crate::error::ErrorKind::Cancelled,
                "import cancelled",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ImportOptions {
    /// Name of a node set (from the circuit's `node_sets.json`).
    pub node_set: Option<String>,
    /// Only these node populations (empty: all).
    pub populations: Vec<String>,
    /// Only cells within this sphere (centre and radius in µm).
    pub sphere: Option<([f64; 3], f64)>,
    /// At most this many non-virtual cells (the ones nearest the centroid
    /// of the selection are kept, so local connectivity stays dense).
    pub max_cells: Option<usize>,
    /// Keep virtual (input) nodes that project onto selected cells.
    pub virtual_inputs: bool,
    pub morphologies: bool,
    pub components: bool,
    /// Read the edge populations (off: nodes only, e.g. to list cells).
    pub edges: bool,
    /// Files above this size are recorded without a checksum.
    pub hash_max_bytes: u64,
    /// Rows per read when scanning an edge population without indices.
    pub edge_chunk_rows: u64,
    pub hooks: Hooks,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            node_set: None,
            populations: vec![],
            sphere: None,
            max_cells: None,
            virtual_inputs: true,
            morphologies: true,
            components: true,
            edges: true,
            hash_max_bytes: 256 << 20,
            edge_chunk_rows: 1 << 20,
            hooks: Hooks::default(),
        }
    }
}

impl ImportOptions {
    fn whole(&self) -> bool {
        self.node_set.is_none()
            && self.populations.is_empty()
            && self.sphere.is_none()
            && self.max_cells.is_none()
    }
}

// ------------------------------------------------------------------ helpers

fn group_of(f: &Hdf5File, path: &str) -> Result<hdf5_reader::group::Group> {
    f.group(path)
        .map_err(|e| crate::error::h5(format!("{path}: {e}")))
}

fn ds_of(g: &hdf5_reader::group::Group, name: &str) -> Option<hdf5_reader::Dataset> {
    g.dataset(name).ok()
}

/// Map integer values through `f`, keeping the column's type.
fn map_ints(v: &Values, mut f: impl FnMut(i64) -> i64) -> Values {
    match v {
        Values::I8(x) => Values::I8(x.iter().map(|a| f(*a as i64) as i8).collect()),
        Values::I16(x) => Values::I16(x.iter().map(|a| f(*a as i64) as i16).collect()),
        Values::I32(x) => Values::I32(x.iter().map(|a| f(*a as i64) as i32).collect()),
        Values::I64(x) => Values::I64(x.iter().map(|a| f(*a)).collect()),
        Values::U8(x) => Values::U8(x.iter().map(|a| f(*a as i64) as u8).collect()),
        Values::U16(x) => Values::U16(x.iter().map(|a| f(*a as i64) as u16).collect()),
        Values::U32(x) => Values::U32(x.iter().map(|a| f(*a as i64) as u32).collect()),
        Values::U64(x) => Values::U64(x.iter().map(|a| f(*a as i64) as u64).collect()),
        other => other.clone(),
    }
}

fn ints(v: &Values) -> Vec<i64> {
    (0..v.len()).map(|i| v.i64_at(i).unwrap_or(-1)).collect()
}

fn hash_file(p: &Path, max: u64) -> Option<FileProvenance> {
    let bytes = std::fs::metadata(p).ok()?.len();
    let sha256 = if bytes <= max {
        let data = std::fs::read(p).ok()?;
        Some(hex::encode(Sha256::digest(&data)))
    } else {
        None
    };
    Some(FileProvenance {
        rel_path: String::new(),
        bytes,
        sha256,
    })
}

/// Rows of a population: number and node ids (`node_id` or implicit).
fn population_rows(kind: Kind, g: &hdf5_reader::group::Group) -> Result<(u64, Option<Vec<u64>>)> {
    let len_ds = match kind {
        Kind::Nodes => "node_type_id",
        Kind::Edges => "source_node_id",
    };
    let d = ds_of(g, len_ds).with_context(|| format!("population without {len_ds}"))?;
    let n = d.shape().first().copied().unwrap_or(0);
    let ids = match kind {
        Kind::Nodes => ds_of(g, "node_id")
            .map(|d| {
                h5::read_rows(&d, None)
                    .map(|(_, v)| ints(&v).into_iter().map(|x| x as u64).collect())
            })
            .transpose()?,
        Kind::Edges => None,
    };
    Ok((n, ids))
}

/// Capture a population: all rows (`rows = None`) or the given sorted rows.
/// `only` limits the group columns (selection pass); `skip_indices` leaves
/// the edge indices out (they are rebuilt for a subset).
fn capture_population(
    f: &Hdf5File,
    kind: Kind,
    pop: &str,
    rows: Option<&[u64]>,
    only: Option<&[String]>,
) -> Result<H5Group> {
    let root = match kind {
        Kind::Nodes => "nodes",
        Kind::Edges => "edges",
    };
    let g = group_of(f, &format!("/{root}/{pop}"))?;
    let p = kind.prefix();
    let (n, _) = population_rows(kind, &g)?;
    let mut out = H5Group::new(pop);
    out.attrs = g
        .attributes()
        .map_err(crate::error::h5)?
        .iter()
        .map(h5::capture_attr)
        .collect();
    let ranges = rows.map(ranges_of);
    let (groups, datasets) = g.members().map_err(crate::error::h5)?;
    let id_names = [
        format!("{p}_type_id"),
        format!("{p}_group_id"),
        format!("{p}_group_index"),
        format!("{p}_id"),
        "source_node_id".to_string(),
        "target_node_id".to_string(),
    ];
    for d in &datasets {
        let name = d.name().rsplit('/').next().unwrap_or("").to_string();
        if only.is_some() && !id_names.contains(&name) {
            continue;
        }
        let row_shaped = d.shape().first().copied() == Some(n);
        let sel = if row_shaped { ranges.as_deref() } else { None };
        out.datasets.push(h5::capture_dataset(d, sel)?);
    }
    // Group membership of the kept rows.
    let gid = out
        .dataset(&format!("{p}_group_id"))
        .map(|d| ints(&d.values));
    let gix = out
        .dataset(&format!("{p}_group_index"))
        .map(|d| ints(&d.values));
    let kept = out
        .dataset(&format!("{p}_type_id"))
        .or_else(|| out.dataset("source_node_id"))
        .map(|d| d.rows())
        .unwrap_or(0);
    let row_index = |k: usize| -> i64 {
        match rows {
            Some(r) => r[k] as i64,
            None => k as i64,
        }
    };
    let mut new_gix: Vec<i64> = vec![0; kept];
    for sub in &groups {
        let gname = sub.name().rsplit('/').next().unwrap_or("").to_string();
        let Ok(gnum) = gname.parse::<i64>() else {
            if gname == "indices" && rows.is_some() {
                continue;
            }
            out.groups.push(h5::capture_group(sub, &gname)?);
            continue;
        };
        // Rows of this group (sorted unique group-local indices).
        let members: Vec<(usize, i64)> = (0..kept)
            .filter(|&k| gid.as_ref().map(|g| g[k]).unwrap_or(0) == gnum)
            .map(|k| (k, gix.as_ref().map(|g| g[k]).unwrap_or(row_index(k))))
            .collect();
        let mut local: Vec<u64> = members.iter().map(|(_, i)| *i as u64).collect();
        local.sort_unstable();
        local.dedup();
        let pos: HashMap<u64, i64> = local
            .iter()
            .enumerate()
            .map(|(i, x)| (*x, i as i64))
            .collect();
        for (k, i) in &members {
            new_gix[*k] = pos[&(*i as u64)];
        }
        let (sgroups, sdatasets) = sub.members().map_err(crate::error::h5)?;
        // Group size: the longest dataset in the group.
        let gsize = sdatasets
            .iter()
            .filter_map(|d| d.shape().first().copied())
            .max()
            .unwrap_or(0);
        let whole_group = rows.is_none()
            || local.len() as u64 == gsize && local.iter().enumerate().all(|(i, x)| *x == i as u64);
        let granges = ranges_of(&local);
        let mut gout = H5Group::new(&gname);
        gout.attrs = sub
            .attributes()
            .map_err(crate::error::h5)?
            .iter()
            .map(h5::capture_attr)
            .collect();
        let want = |name: &str| only.is_none_or(|o| o.iter().any(|x| x == name));
        for d in &sdatasets {
            let name = d.name().rsplit('/').next().unwrap_or("").to_string();
            if !want(&name) {
                continue;
            }
            let row_shaped = d.shape().first().copied() == Some(gsize);
            let sel = if row_shaped && !whole_group {
                Some(granges.as_slice())
            } else {
                None
            };
            gout.datasets.push(h5::capture_dataset(d, sel)?);
        }
        for ss in &sgroups {
            let sname = ss.name().rsplit('/').next().unwrap_or("").to_string();
            if sname == "@library" {
                gout.groups.push(h5::capture_group(ss, &sname)?);
                continue;
            }
            if only.is_some() && sname != "dynamics_params" {
                continue;
            }
            // dynamics_params (and any other row-shaped subgroup).
            let mut sg = H5Group::new(&sname);
            sg.attrs = ss
                .attributes()
                .map_err(crate::error::h5)?
                .iter()
                .map(h5::capture_attr)
                .collect();
            let (_, sd) = ss.members().map_err(crate::error::h5)?;
            for d in &sd {
                let name = d.name().rsplit('/').next().unwrap_or("").to_string();
                if only.is_some() && !want(&name) {
                    continue;
                }
                let row_shaped = d.shape().first().copied() == Some(gsize);
                let sel = if row_shaped && !whole_group {
                    Some(granges.as_slice())
                } else {
                    None
                };
                sg.datasets.push(h5::capture_dataset(d, sel)?);
            }
            gout.groups.push(sg);
        }
        out.groups.push(gout);
    }
    if rows.is_some() {
        if let Some(d) = out
            .datasets
            .iter_mut()
            .find(|d| d.name == format!("{p}_group_index"))
        {
            let mut it = new_gix.iter();
            d.values = map_ints(&d.values, |_| *it.next().unwrap_or(&0));
        }
    }
    h5::sort_group(&mut out);
    Ok(out)
}

/// Edge rows whose target is in `targets`, through the indices or a
/// chunked scan of `target_node_id`.
fn edges_onto(
    g: &hdf5_reader::group::Group,
    n_edges: u64,
    targets: &BTreeSet<u64>,
    chunk: u64,
    hooks: &Hooks,
) -> Result<Vec<u64>> {
    let mut rows: Vec<u64> = Vec::new();
    let idx = g
        .group("indices")
        .ok()
        .and_then(|i| i.group("target_to_source").ok());
    if let Some(t2s) = idx {
        let n2r = ds_of(&t2s, "node_id_to_ranges").context("node_id_to_ranges")?;
        let r2e = ds_of(&t2s, "range_to_edge_id")
            .or_else(|| ds_of(&t2s, "range_id_edge_id"))
            .context("range_to_edge_id")?;
        let n_nodes = n2r.shape().first().copied().unwrap_or(0);
        let wanted: Vec<u64> = targets.iter().copied().filter(|t| *t < n_nodes).collect();
        let (_, nr) = h5::read_rows(&n2r, Some(&ranges_of(&wanted)))?;
        let mut range_rows: Vec<u64> = Vec::new();
        for k in 0..wanted.len() {
            let a = nr.i64_at(2 * k).unwrap_or(-1);
            let b = nr.i64_at(2 * k + 1).unwrap_or(-1);
            if a >= 0 && b > a {
                range_rows.extend(a as u64..b as u64);
            }
        }
        range_rows.sort_unstable();
        range_rows.dedup();
        let (_, re) = h5::read_rows(&r2e, Some(&ranges_of(&range_rows)))?;
        for k in 0..range_rows.len() {
            let a = re.i64_at(2 * k).unwrap_or(0).max(0) as u64;
            let b = re.i64_at(2 * k + 1).unwrap_or(0).max(0) as u64;
            rows.extend(a..b.min(n_edges));
        }
    } else {
        let t = ds_of(g, "target_node_id").context("target_node_id")?;
        let mut start = 0u64;
        while start < n_edges {
            hooks.check()?;
            hooks.report("edge scan", start, n_edges, "target_node_id");
            let end = (start + chunk).min(n_edges);
            let (_, v) = h5::read_rows(&t, Some(&[start..end]))?;
            for k in 0..(end - start) as usize {
                if let Some(x) = v.i64_at(k) {
                    if targets.contains(&(x as u64)) {
                        rows.push(start + k as u64);
                    }
                }
            }
            start = end;
        }
    }
    rows.sort_unstable();
    rows.dedup();
    Ok(rows)
}

/// Read a 1-D id column at the given rows, in bounded batches of ranges.
fn ids_at(d: &hdf5_reader::Dataset, rows: &[u64]) -> Result<Vec<u64>> {
    let mut out = Vec::with_capacity(rows.len());
    let ranges = ranges_of(rows);
    for batch in ranges.chunks(4096) {
        let (_, v) = h5::read_rows(d, Some(batch))?;
        out.extend((0..v.len()).map(|i| v.i64_at(i).unwrap_or(-1) as u64));
    }
    Ok(out)
}

/// Rebuild `indices/source_to_target` and `target_to_source` for edges
/// whose endpoints are `src`/`dst` over `n_src`/`n_dst` nodes.
fn build_indices(src: &[u64], dst: &[u64], n_src: u64, n_dst: u64, dtype: &Dtype) -> H5Group {
    fn one(ids: &[u64], n: u64, dtype: &Dtype, name: &str) -> H5Group {
        // Runs of equal ids in edge order, grouped by node.
        let mut runs: BTreeMap<u64, Vec<(u64, u64)>> = BTreeMap::new();
        let mut k = 0usize;
        while k < ids.len() {
            let mut e = k + 1;
            while e < ids.len() && ids[e] == ids[k] {
                e += 1;
            }
            runs.entry(ids[k]).or_default().push((k as u64, e as u64));
            k = e;
        }
        let signed = matches!(dtype, Dtype::Int { signed: true, .. });
        let empty = if signed { -1i64 } else { 0 };
        let mut n2r: Vec<i64> = Vec::with_capacity(2 * n as usize);
        let mut r2e: Vec<i64> = Vec::new();
        for node in 0..n {
            match runs.get(&node) {
                Some(rs) => {
                    let a = (r2e.len() / 2) as i64;
                    for (s, e) in rs {
                        r2e.push(*s as i64);
                        r2e.push(*e as i64);
                    }
                    n2r.push(a);
                    n2r.push((r2e.len() / 2) as i64);
                }
                None => {
                    n2r.push(empty);
                    n2r.push(empty);
                }
            }
        }
        let col = |v: Vec<i64>| -> Values {
            if signed {
                Values::I64(v)
            } else {
                Values::U64(v.into_iter().map(|x| x.max(0) as u64).collect())
            }
        };
        let dt = if signed {
            Dtype::Int {
                size: 8,
                signed: true,
                big_endian: false,
            }
        } else {
            Dtype::Int {
                size: 8,
                signed: false,
                big_endian: false,
            }
        };
        let nr = r2e.len() as u64 / 2;
        let mut g = H5Group::new(name);
        g.datasets.push(H5Dataset {
            name: "node_id_to_ranges".into(),
            dtype: dt.clone(),
            shape: vec![n, 2],
            chunks: None,
            resizable: false,
            attrs: vec![],
            values: col(n2r),
        });
        g.datasets.push(H5Dataset {
            name: "range_to_edge_id".into(),
            dtype: dt,
            shape: vec![nr, 2],
            chunks: None,
            resizable: false,
            attrs: vec![],
            values: col(r2e),
        });
        g
    }
    let mut idx = H5Group::new("indices");
    idx.groups.push(one(src, n_src, dtype, "source_to_target"));
    idx.groups.push(one(dst, n_dst, dtype, "target_to_source"));
    idx
}

// ------------------------------------------------------------------ import

struct NodePop {
    file: usize,
    name: String,
    kind: String,
    virtual_: bool,
    n: u64,
    ids: Vec<u64>,
    mask: Vec<bool>,
    positions: Option<Vec<[f64; 3]>>,
    components: Components,
}

/// Read a SONATA circuit (whole, or the selected part) into a store.
/// Read a circuit (or a selection of it) into the lossless store. Errors
/// are typed ([`crate::error::SonataError`]).
pub fn import(
    config_path: &Path,
    opts: &ImportOptions,
) -> crate::error::SonataResult<CircuitStore> {
    import_impl(config_path, opts).map_err(crate::error::SonataError::from_anyhow)
}

fn import_impl(config_path: &Path, opts: &ImportOptions) -> Result<CircuitStore> {
    let cfg = CircuitConfig::load(config_path)?;
    let whole = opts.whole();
    let mut provenance: Vec<FileProvenance> = Vec::new();
    let mut prov = |p: &Path, cfg: &CircuitConfig| {
        if let Some(mut r) = hash_file(p, opts.hash_max_bytes) {
            r.rel_path = cfg.rel(p);
            provenance.push(r);
        }
    };
    prov(&cfg.path, &cfg);
    let node_sets: Option<serde_json::Value> = match &cfg.node_sets_file {
        Some(p) if p.exists() => {
            prov(p, &cfg);
            Some(
                serde_json::from_str(&std::fs::read_to_string(p)?)
                    .with_context(|| format!("parse {}", p.display()))?,
            )
        }
        _ => None,
    };
    if opts.node_set.is_some() && node_sets.is_none() {
        return Err(crate::error::err(
            crate::error::ErrorKind::NodeSetNotFound,
            "a node set was requested but the circuit has no node_sets.json",
        ));
    }

    // Type tables and dynamics JSON (needed to evaluate selections).
    let mut csvs: Vec<CsvTable> = Vec::new();
    let mut load_csv = |p: &Option<PathBuf>, cfg: &CircuitConfig| -> Result<Option<String>> {
        let Some(p) = p else { return Ok(None) };
        let rel = cfg.rel(p);
        if !csvs.iter().any(|c| c.rel_path == rel) {
            let text =
                std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
            csvs.push(CsvTable::parse(&rel, &text)?);
        }
        Ok(Some(rel))
    };
    let mut node_csv: Vec<Option<String>> = Vec::new();
    for nf in &cfg.nodes {
        node_csv.push(load_csv(&nf.types_csv, &cfg)?);
        if let Some(p) = &nf.types_csv {
            prov(p, &cfg);
        }
    }
    let mut edge_csv: Vec<Option<String>> = Vec::new();
    for ef in &cfg.edges {
        edge_csv.push(load_csv(&ef.types_csv, &cfg)?);
        if let Some(p) = &ef.types_csv {
            prov(p, &cfg);
        }
    }
    let empty_dyn: BTreeMap<String, serde_json::Value> = BTreeMap::new();

    // ---------------------------------------------------------- node pass
    let node_files: Vec<Hdf5File> = cfg
        .nodes
        .iter()
        .map(|nf| h5::open(&nf.h5))
        .collect::<Result<_>>()?;
    for nf in &cfg.nodes {
        prov(&nf.h5, &cfg);
    }
    let ns_attrs: Vec<String> = match (&opts.node_set, &node_sets) {
        (Some(name), Some(sets)) => nodeset::referenced_attributes(sets, name),
        _ => vec![],
    };
    let mut only: Vec<String> = vec!["x".into(), "y".into(), "z".into(), "model_type".into()];
    only.extend(ns_attrs.iter().cloned());
    // Populations are read in parallel (one task per population).
    let mut jobs: Vec<(usize, String, Option<String>)> = Vec::new();
    for (fi, (nf, f)) in cfg.nodes.iter().zip(&node_files).enumerate() {
        for (name, declared) in population_names(f, "nodes", nf)? {
            if !opts.populations.is_empty() && !opts.populations.contains(&name) {
                continue;
            }
            jobs.push((fi, name, declared));
        }
    }
    let read: Vec<(NodePop, H5Group)> = jobs
        .into_par_iter()
        .map(|(fi, name, declared)| -> Result<(NodePop, H5Group)> {
            opts.hooks.check()?;
            let (nf, f) = (&cfg.nodes[fi], &node_files[fi]);
            let g = group_of(f, &format!("/nodes/{name}"))?;
            let (n, ids) = population_rows(Kind::Nodes, &g)?;
            let ids = ids.unwrap_or_else(|| (0..n).collect());
            let partial = if whole {
                H5Group::new(&name)
            } else {
                capture_population(f, Kind::Nodes, &name, None, Some(&only))?
            };
            let entry = nf.populations.iter().find(|p| p.name == name);
            let components = entry
                .map(|p| p.components.clone())
                .unwrap_or_else(|| cfg.components.clone());
            let csv = node_csv[fi]
                .as_deref()
                .and_then(|r| csvs.iter().find(|c| c.rel_path == r));
            let view = TableView::new(Kind::Nodes, &partial, csv, &empty_dyn);
            let mtype = (0..view.n).find_map(|i| view.text(i, "model_type"));
            let kind = declared
                .clone()
                .or(mtype)
                .unwrap_or_else(|| "biophysical".into());
            let positions = if whole {
                None
            } else {
                let p: Vec<[f64; 3]> = (0..view.n)
                    .map(|i| {
                        [
                            view.num(i, "x").unwrap_or(f64::NAN),
                            view.num(i, "y").unwrap_or(f64::NAN),
                            view.num(i, "z").unwrap_or(f64::NAN),
                        ]
                    })
                    .collect();
                p.iter().any(|x| x[0].is_finite()).then_some(p)
            };
            drop(view);
            Ok((
                NodePop {
                    file: fi,
                    virtual_: kind == "virtual",
                    kind,
                    n,
                    mask: vec![true; n as usize],
                    ids,
                    name,
                    positions,
                    components,
                },
                partial,
            ))
        })
        .collect::<Result<_>>()?;
    let (mut pops, partials): (Vec<NodePop>, Vec<H5Group>) = read.into_iter().unzip();
    for want in &opts.populations {
        if !pops.iter().any(|p| &p.name == want) {
            return Err(crate::error::err(
                crate::error::ErrorKind::PopulationNotFound,
                format!("node population {want:?} is not in the circuit"),
            ));
        }
    }

    // ---------------------------------------------------------- selection
    if !whole {
        if let (Some(set), Some(sets)) = (&opts.node_set, &node_sets) {
            let views: Vec<TableView> = pops
                .iter()
                .zip(&partials)
                .map(|(p, g)| {
                    let csv = node_csv[p.file]
                        .as_deref()
                        .and_then(|r| csvs.iter().find(|c| c.rel_path == r));
                    TableView::new(Kind::Nodes, g, csv, &empty_dyn)
                })
                .collect();
            let rows: Vec<PopRows> = pops
                .iter()
                .zip(&views)
                .map(|(p, v)| PopRows {
                    name: &p.name,
                    view: v,
                    ids: &p.ids,
                })
                .collect();
            let masks = nodeset::evaluate(sets, set, &rows)?;
            for p in &mut pops {
                if let Some(m) = masks.get(&p.name) {
                    p.mask = m.clone();
                }
            }
        }
        if let Some((c, r)) = opts.sphere {
            for p in &mut pops {
                if let Some(pos) = &p.positions {
                    for (m, x) in p.mask.iter_mut().zip(pos) {
                        let d2 = crate::sq(x[0] - c[0])
                            + crate::sq(x[1] - c[1])
                            + crate::sq(x[2] - c[2]);
                        *m &= d2 <= r * r;
                    }
                }
            }
        }
        if let Some(cap) = opts.max_cells {
            let mut cand: Vec<(usize, usize, [f64; 3])> = Vec::new();
            for (pi, p) in pops.iter().enumerate().filter(|(_, p)| !p.virtual_) {
                for (i, m) in p.mask.iter().enumerate() {
                    if *m {
                        let x = p.positions.as_ref().map(|v| v[i]).unwrap_or([f64::NAN; 3]);
                        cand.push((pi, i, x));
                    }
                }
            }
            if cand.len() > cap {
                let finite: Vec<&[f64; 3]> = cand
                    .iter()
                    .map(|c| &c.2)
                    .filter(|x| x[0].is_finite())
                    .collect();
                if finite.len() == cand.len() {
                    let n = finite.len() as f64;
                    let c = [0, 1, 2].map(|k| finite.iter().map(|x| x[k]).sum::<f64>() / n);
                    cand.sort_by(|a, b| {
                        let da = (0..3).map(|k| crate::sq(a.2[k] - c[k])).sum::<f64>();
                        let db = (0..3).map(|k| crate::sq(b.2[k] - c[k])).sum::<f64>();
                        da.total_cmp(&db).then(a.0.cmp(&b.0)).then(a.1.cmp(&b.1))
                    });
                }
                for (pi, i, _) in cand.drain(cap..) {
                    pops[pi].mask[i] = false;
                }
            }
        }
        // Virtual populations keep only what projects onto selected cells
        // (decided by the edge pass) unless the node set named them.
        if opts.node_set.is_none() {
            for p in &mut pops {
                if p.virtual_ {
                    p.mask.iter_mut().for_each(|m| *m = false);
                }
            }
        }
    }
    drop(partials);

    // ---------------------------------------------------------- edge pass
    let edge_files: Vec<Hdf5File> = cfg
        .edges
        .iter()
        .map(|ef| h5::open(&ef.h5))
        .collect::<Result<_>>()?;
    for ef in &cfg.edges {
        prov(&ef.h5, &cfg);
    }
    let pop_index = |name: &str, pops: &[NodePop]| pops.iter().position(|p| p.name == name);
    // (file, population, declared type, kept rows or None = all)
    let mut edge_sel: Vec<(usize, String, Option<String>, Option<Vec<u64>>, u64)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    #[allow(clippy::type_complexity)]
    let mut jobs: Vec<(
        usize,
        String,
        Option<String>,
        u64,
        usize,
        BTreeSet<u64>,
        String,
    )> = Vec::new();
    for (fi, (ef, f)) in cfg.edges.iter().zip(&edge_files).enumerate() {
        if !opts.edges {
            break;
        }
        for (name, declared) in population_names(f, "edges", ef)? {
            let g = group_of(f, &format!("/edges/{name}"))?;
            let (n, _) = population_rows(Kind::Edges, &g)?;
            let endpoint = |which: &str| -> Option<String> {
                let d = ds_of(&g, which)?;
                d.attributes()
                    .iter()
                    .find(|a| a.name == "node_population")
                    .map(h5::capture_attr)
                    .and_then(|a| a.values.str_at(0).map(str::to_string))
            };
            let (Some(src_pop), Some(dst_pop)) =
                (endpoint("source_node_id"), endpoint("target_node_id"))
            else {
                notes.push(format!(
                    "edge population {name}: endpoints without node_population; skipped"
                ));
                continue;
            };
            let (Some(si), Some(ti)) = (pop_index(&src_pop, &pops), pop_index(&dst_pop, &pops))
            else {
                notes.push(format!(
                    "edge population {name}: {src_pop} -> {dst_pop} not selected"
                ));
                continue;
            };
            if whole {
                edge_sel.push((fi, name, declared, None, n));
                continue;
            }
            let targets: BTreeSet<u64> = pops[ti]
                .ids
                .iter()
                .zip(&pops[ti].mask)
                .filter(|(_, m)| **m)
                .map(|(id, _)| *id)
                .collect();
            if targets.is_empty() {
                continue;
            }
            jobs.push((fi, name, declared, n, si, targets, src_pop));
        }
    }
    // The candidate edges of every population are found in parallel (the
    // I/O); the selection is then applied in order, as virtual sources
    // join the selection.
    let found: Vec<(Vec<u64>, Vec<u64>)> = jobs
        .par_iter()
        .map(
            |(fi, name, _, n, _, targets, _)| -> Result<(Vec<u64>, Vec<u64>)> {
                opts.hooks.check()?;
                opts.hooks.report("edge selection", 0, *n, name.clone());
                let g = group_of(&edge_files[*fi], &format!("/edges/{name}"))?;
                let cand = edges_onto(&g, *n, targets, opts.edge_chunk_rows, &opts.hooks)?;
                let src_ds = ds_of(&g, "source_node_id").context("source_node_id")?;
                let srcs = ids_at(&src_ds, &cand)?;
                Ok((cand, srcs))
            },
        )
        .collect::<Result<_>>()?;
    for ((fi, name, declared, n, si, _, src_pop), (cand, srcs)) in jobs.into_iter().zip(found) {
        let src_row: HashMap<u64, usize> = pops[si]
            .ids
            .iter()
            .enumerate()
            .map(|(i, id)| (*id, i))
            .collect();
        let mut kept = Vec::new();
        let mut outside = 0u64;
        for (row, s) in cand.iter().zip(srcs) {
            let Some(&r) = src_row.get(&s) else { continue };
            if pops[si].mask[r] {
                kept.push(*row);
            } else if pops[si].virtual_ && opts.virtual_inputs {
                pops[si].mask[r] = true;
                kept.push(*row);
            } else {
                outside += 1;
            }
        }
        if outside > 0 {
            notes.push(format!(
                "edge population {name}: {outside} edges onto selected cells come from unselected {src_pop} cells (left out)"
            ));
        }
        edge_sel.push((fi, name, declared, Some(kept), n));
    }

    // ---------------------------------------------------------- capture
    let mut selection = SelectionRecord {
        whole_circuit: whole,
        node_set: opts.node_set.clone(),
        sphere_um: opts.sphere,
        max_cells: opts.max_cells,
        populations: vec![],
        notes,
    };
    let mut h5_files: Vec<StoredH5> = Vec::new();
    let mut id_maps: HashMap<String, HashMap<u64, u64>> = HashMap::new();
    let mut new_sizes: HashMap<String, u64> = HashMap::new();
    for (fi, (nf, f)) in cfg.nodes.iter().zip(&node_files).enumerate() {
        let mut root = file_skeleton(f, "nodes")?;
        let mut declared = BTreeMap::new();
        for p in pops.iter().filter(|p| p.file == fi) {
            opts.hooks.check()?;
            opts.hooks.report("capture nodes", 0, p.n, p.name.clone());
            let rows: Vec<u64> = (0..p.n).filter(|&r| p.mask[r as usize]).collect();
            if rows.is_empty() && !whole {
                continue;
            }
            declared.insert(p.name.clone(), p.kind.clone());
            let subset = !whole && rows.len() as u64 != p.n;
            let mut g = capture_population(
                f,
                Kind::Nodes,
                &p.name,
                subset.then_some(rows.as_slice()),
                None,
            )?;
            let map: HashMap<u64, u64> = rows
                .iter()
                .enumerate()
                .map(|(k, r)| (p.ids[*r as usize], k as u64))
                .collect();
            if subset {
                if let Some(d) = g.datasets.iter_mut().find(|d| d.name == "node_id") {
                    let mut k = -1i64;
                    d.values = map_ints(&d.values, |_| {
                        k += 1;
                        k
                    });
                }
            }
            new_sizes.insert(p.name.clone(), rows.len() as u64);
            id_maps.insert(p.name.clone(), map);
            selection.populations.push(PopulationSelection {
                name: p.name.clone(),
                kind: "nodes".into(),
                rel_path: cfg.rel(&nf.h5),
                total: p.n,
                selected: rows.len() as u64,
                source_ids: subset.then(|| rows.iter().map(|r| p.ids[*r as usize]).collect()),
            });
            root.path_mut("nodes").groups.push(g);
        }
        h5::sort_group(&mut root);
        let mut decl: BTreeMap<String, String> = BTreeMap::new();
        for e in &nf.populations {
            if let Some(k) = &e.kind {
                decl.insert(e.name.clone(), k.clone());
            }
        }
        let _ = declared;
        h5_files.push(StoredH5 {
            rel_path: cfg.rel(&nf.h5),
            kind: "nodes".into(),
            types_csv: node_csv[fi].clone(),
            declared: decl,
            root,
        });
    }
    // Edge populations are captured in parallel, then assembled per file
    // in order.
    let captured: Vec<(PopulationSelection, H5Group)> = edge_sel
        .par_iter()
        .map(
            |(fi, name, _, rows, total)| -> Result<(PopulationSelection, H5Group)> {
                opts.hooks.check()?;
                opts.hooks.report("capture edges", 0, *total, name.clone());
                let f = &edge_files[*fi];
                let subset = rows.as_ref().is_some_and(|r| r.len() as u64 != *total);
                let mut g = capture_population(
                    f,
                    Kind::Edges,
                    name,
                    if subset { rows.as_deref() } else { None },
                    None,
                )?;
                if subset {
                    remap_edges(&mut g, f, name, &id_maps, &new_sizes)?;
                }
                Ok((
                    PopulationSelection {
                        name: name.clone(),
                        kind: "edges".into(),
                        rel_path: cfg.rel(&cfg.edges[*fi].h5),
                        total: *total,
                        selected: rows.as_ref().map(|r| r.len() as u64).unwrap_or(*total),
                        source_ids: if subset { rows.clone() } else { None },
                    },
                    g,
                ))
            },
        )
        .collect::<Result<_>>()?;
    let mut captured: Vec<Option<(PopulationSelection, H5Group)>> =
        captured.into_iter().map(Some).collect();
    for (fi, (ef, f)) in cfg.edges.iter().zip(&edge_files).enumerate() {
        if !opts.edges {
            break;
        }
        let mut root = file_skeleton(f, "edges")?;
        for (k, _) in edge_sel.iter().enumerate().filter(|(_, e)| e.0 == fi) {
            let (sel, g) = captured[k].take().expect("captured once");
            selection.populations.push(sel);
            root.path_mut("edges").groups.push(g);
        }
        h5::sort_group(&mut root);
        let mut decl: BTreeMap<String, String> = BTreeMap::new();
        for e in &ef.populations {
            if let Some(k) = &e.kind {
                decl.insert(e.name.clone(), k.clone());
            }
        }
        h5_files.push(StoredH5 {
            rel_path: cfg.rel(&ef.h5),
            kind: "edges".into(),
            types_csv: edge_csv[fi].clone(),
            declared: decl,
            root,
        });
    }

    let mut store = CircuitStore {
        schema: STORE_SCHEMA.into(),
        base_tail: base_tail(&cfg.base_dir),
        config_rel_path: cfg.rel(&cfg.path),
        circuit_config: cfg.raw.clone(),
        circuit_config_text: std::fs::read_to_string(&cfg.path).ok(),
        simulation_config: cfg.simulation.as_ref().map(|(p, v)| StoredJson {
            rel_path: cfg.rel(p),
            value: v.clone(),
            text: std::fs::read_to_string(p).ok(),
        }),
        node_sets: match (&cfg.node_sets_file, node_sets) {
            (Some(p), Some(v)) => Some(StoredJson {
                rel_path: cfg.rel(p),
                value: v,
                text: std::fs::read_to_string(p).ok(),
            }),
            _ => None,
        },
        h5_files,
        csv_files: csvs,
        json_files: vec![],
        text_files: vec![],
        morphologies: vec![],
        selection,
        provenance,
        topologies: vec![],
        channels: None,
    };
    // A provenance record beside the configuration (OBI circuits) is part
    // of the circuit's documentation: kept with it.
    let provenance_file = cfg.base_dir.join("provenance.json");
    if provenance_file.is_file() {
        push_json(&mut store, &cfg, &provenance_file)?;
    }
    if opts.components {
        collect_components(&cfg, &pops, &mut store, opts)?;
        store.channels = Some(crate::channels::index(&store));
    }
    if opts.morphologies {
        collect_morphologies(&cfg, &pops, &mut store, &opts.hooks)?;
        store.topologies = infer_topologies(&cfg, &store);
    }
    Ok(store)
}

fn base_tail(base: &Path) -> Vec<String> {
    let canon = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_path_buf());
    let mut v: Vec<String> = canon
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(x) => Some(x.to_string_lossy().to_string()),
            _ => None,
        })
        .collect();
    let keep = v.len().saturating_sub(8);
    v.drain(..keep);
    v
}

/// Populations of a file: the declared ones (version 2) or all.
fn population_names(
    f: &Hdf5File,
    root: &str,
    nf: &NetworkFile,
) -> Result<Vec<(String, Option<String>)>> {
    let g = group_of(f, &format!("/{root}"))?;
    let (groups, _) = g.member_names().map_err(crate::error::h5)?;
    let mut out = Vec::new();
    for name in groups {
        let declared = nf.populations.iter().find(|p| p.name == name);
        if !nf.populations.is_empty() && declared.is_none() {
            continue;
        }
        out.push((name, declared.and_then(|p| p.kind.clone())));
    }
    Ok(out)
}

/// The file's root attributes, `/nodes` or `/edges` attributes and any
/// group that is not a population root, captured whole.
fn file_skeleton(f: &Hdf5File, root: &str) -> Result<H5Group> {
    let r = f.root_group().map_err(crate::error::h5)?;
    let mut out = H5Group::new("");
    out.attrs = r
        .attributes()
        .map_err(crate::error::h5)?
        .iter()
        .map(h5::capture_attr)
        .collect();
    let (groups, datasets) = r.members().map_err(crate::error::h5)?;
    for d in &datasets {
        out.datasets.push(h5::capture_dataset(d, None)?);
    }
    for g in &groups {
        let name = g.name().rsplit('/').next().unwrap_or("").to_string();
        if name == root {
            let mut pg = H5Group::new(root);
            pg.attrs = g
                .attributes()
                .map_err(crate::error::h5)?
                .iter()
                .map(h5::capture_attr)
                .collect();
            let (_, ds) = g.members().map_err(crate::error::h5)?;
            for d in &ds {
                pg.datasets.push(h5::capture_dataset(d, None)?);
            }
            out.groups.push(pg);
        } else {
            out.groups.push(h5::capture_group(g, &name)?);
        }
    }
    Ok(out)
}

/// Renumber a captured edge subset's endpoints and rebuild its indices.
fn remap_edges(
    g: &mut H5Group,
    f: &Hdf5File,
    name: &str,
    id_maps: &HashMap<String, HashMap<u64, u64>>,
    sizes: &HashMap<String, u64>,
) -> Result<()> {
    let pop_of = |g: &H5Group, which: &str| -> Option<String> {
        g.dataset(which)
            .and_then(|d| d.attr("node_population"))
            .and_then(|a| a.values.str_at(0).map(str::to_string))
    };
    let sp = pop_of(g, "source_node_id").unwrap_or_default();
    let tp = pop_of(g, "target_node_id").unwrap_or_default();
    for (which, pop) in [("source_node_id", &sp), ("target_node_id", &tp)] {
        let map = id_maps.get(pop).cloned().unwrap_or_default();
        if let Some(d) = g.datasets.iter_mut().find(|d| d.name == which) {
            d.values = map_ints(&d.values, |x| {
                map.get(&(x as u64)).map(|v| *v as i64).unwrap_or(-1)
            });
        }
    }
    if let Some(d) = g.datasets.iter_mut().find(|d| d.name == "edge_id") {
        let mut k = -1i64;
        d.values = map_ints(&d.values, |_| {
            k += 1;
            k
        });
    }
    // Indices, with the original's datatype.
    let orig = group_of(f, &format!("/edges/{name}"))?;
    let dtype = orig
        .group("indices")
        .ok()
        .and_then(|i| i.group("source_to_target").ok())
        .and_then(|s| s.dataset("node_id_to_ranges").ok())
        .map(|d| Dtype::from_hdf5(d.dtype()));
    if let Some(dtype) = dtype {
        let src: Vec<u64> = g
            .dataset("source_node_id")
            .map(|d| ints(&d.values).into_iter().map(|x| x as u64).collect())
            .unwrap_or_default();
        let dst: Vec<u64> = g
            .dataset("target_node_id")
            .map(|d| ints(&d.values).into_iter().map(|x| x as u64).collect())
            .unwrap_or_default();
        let ns = sizes.get(&sp).copied().unwrap_or(0);
        let nt = sizes.get(&tp).copied().unwrap_or(0);
        g.groups.retain(|x| x.name != "indices");
        g.groups.push(build_indices(&src, &dst, ns, nt, &dtype));
        h5::sort_group(g);
    }
    Ok(())
}

// ------------------------------------------------------------------ components

fn push_json(store: &mut CircuitStore, cfg: &CircuitConfig, p: &Path) -> Result<()> {
    let rel = cfg.rel(p);
    if store.json_files.iter().any(|j| j.rel_path == rel) {
        return Ok(());
    }
    let text = std::fs::read_to_string(p)?;
    let v: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", p.display()))?;
    record_provenance(store, &rel, text.as_bytes());
    store.json_files.push(StoredJson {
        rel_path: rel,
        value: v,
        text: Some(text),
    });
    Ok(())
}

/// Size and SHA-256 of a component file the store keeps verbatim.
fn record_provenance(store: &mut CircuitStore, rel: &str, bytes: &[u8]) {
    if !store.provenance.iter().any(|p| p.rel_path == rel) {
        store.provenance.push(FileProvenance {
            rel_path: rel.to_string(),
            bytes: bytes.len() as u64,
            sha256: Some(hex::encode(Sha256::digest(bytes))),
        });
    }
}

fn push_text(store: &mut CircuitStore, cfg: &CircuitConfig, p: &Path, kind: &str) -> Result<()> {
    let rel = cfg.rel(p);
    if store.text_files.iter().any(|t| t.rel_path == rel) {
        return Ok(());
    }
    let text = std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))?;
    record_provenance(store, &rel, text.as_bytes());
    // A NeuroML cell names its channel files: kept with it.
    let includes: Vec<PathBuf> = if kind == "nml" {
        text.split("<include")
            .skip(1)
            .filter_map(|c| {
                let i = c.find("href=\"")? + 6;
                let j = c[i..].find('"')? + i;
                Some(p.parent()?.join(&c[i..j]))
            })
            .filter(|q| q.is_file())
            .collect()
    } else {
        Vec::new()
    };
    store.text_files.push(StoredText {
        rel_path: rel,
        kind: kind.into(),
        text,
    });
    for q in includes {
        push_text(store, cfg, &q, "nml")?;
    }
    Ok(())
}

fn find_in(dirs: &[&Option<PathBuf>], file: &str) -> Option<PathBuf> {
    dirs.iter()
        .filter_map(|d| d.as_ref())
        .map(|d| d.join(file))
        .find(|p| p.is_file())
}

/// Dynamics JSON, model templates and mechanisms the stored rows use.
fn collect_components(
    cfg: &CircuitConfig,
    pops: &[NodePop],
    store: &mut CircuitStore,
    opts: &ImportOptions,
) -> Result<()> {
    let empty = BTreeMap::new();
    let mut wanted_json: BTreeSet<(String, usize)> = BTreeSet::new(); // (file, pops idx or MAX for edges)
    let mut templates: BTreeSet<(String, usize)> = BTreeSet::new();
    for p in store.populations(Kind::Nodes) {
        let v = store.view(&p, Kind::Nodes, &empty);
        let pi = pops
            .iter()
            .position(|x| x.name == p.name)
            .unwrap_or(usize::MAX);
        for i in 0..v.n {
            if let Some(d) = v.csv(i, "dynamics_params").map(|x| x.text()) {
                wanted_json.insert((d, pi));
            }
            if let Some(t) = v.text(i, "model_template") {
                templates.insert((t, pi));
            }
        }
    }
    let mut edge_json: BTreeSet<String> = BTreeSet::new();
    for p in store.populations(Kind::Edges) {
        let v = store.view(&p, Kind::Edges, &empty);
        let mut seen = BTreeSet::new();
        for i in 0..v.n {
            if seen.insert(v.type_ids[i]) {
                if let Some(d) = v.csv(i, "dynamics_params").map(|x| x.text()) {
                    edge_json.insert(d);
                }
            }
        }
    }
    let comps = |pi: usize| -> &Components {
        pops.get(pi)
            .map(|p| &p.components)
            .unwrap_or(&cfg.components)
    };
    for (file, pi) in &wanted_json {
        let c = comps(*pi);
        if let Some(p) = find_in(
            &[
                &c.point_neuron_models_dir,
                &c.biophysical_neuron_models_dir,
                &c.templates_dir,
            ],
            file,
        ) {
            push_json(store, cfg, &p)?;
        } else {
            store
                .selection
                .notes
                .push(format!("dynamics_params file {file} not found"));
        }
    }
    for file in &edge_json {
        if let Some(p) = find_in(&[&cfg.components.synaptic_models_dir], file) {
            push_json(store, cfg, &p)?;
        } else {
            store
                .selection
                .notes
                .push(format!("synaptic dynamics file {file} not found"));
        }
    }
    for (t, pi) in &templates {
        let c = comps(*pi);
        let Some((schema, res)) = t.split_once(':') else {
            continue;
        };
        let candidates: Vec<String> = match schema {
            "hoc" => vec![format!("{res}.hoc"), res.to_string()],
            "nml" => vec![res.to_string()],
            "ctdb" => vec![res.to_string()],
            _ => vec![],
        };
        for cand in candidates {
            if let Some(p) = find_in(
                &[
                    &c.biophysical_neuron_models_dir,
                    &c.templates_dir,
                    &cfg.components.templates_dir,
                ],
                &cand,
            ) {
                push_text(store, cfg, &p, schema)?;
                break;
            }
        }
    }
    // NMODL mechanisms (bounded): the circuit's and every population's
    // mechanisms directory.
    let mut mech_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    mech_dirs.extend(cfg.components.mechanisms_dir.iter().cloned());
    for p in pops {
        mech_dirs.extend(p.components.mechanisms_dir.iter().cloned());
    }
    let mut budget: u64 = 64 << 20;
    let mut count = 0usize;
    let mut skipped = 0usize;
    for dir in mech_dirs.into_iter().filter(|d| d.is_dir()) {
        let mut stack = vec![dir];
        while let Some(d) = stack.pop() {
            let Ok(rd) = std::fs::read_dir(&d) else {
                continue;
            };
            let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for p in entries {
                if p.is_dir() {
                    stack.push(p);
                } else if p.extension().is_some_and(|e| e == "mod") {
                    let sz = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    if sz <= budget && count < 4096 {
                        budget -= sz;
                        count += 1;
                        push_text(store, cfg, &p, "mod")?;
                    } else {
                        skipped += 1;
                    }
                }
            }
        }
    }
    if skipped > 0 {
        store.selection.notes.push(format!(
            "{skipped} .mod files beyond the 64 MiB / 4096-file bound were not stored"
        ));
    }
    let _ = opts;
    Ok(())
}

/// Every format available for each morphology the stored cells name.
fn collect_morphologies(
    cfg: &CircuitConfig,
    pops: &[NodePop],
    store: &mut CircuitStore,
    hooks: &Hooks,
) -> Result<()> {
    let empty = BTreeMap::new();
    let mut wanted: BTreeMap<String, usize> = BTreeMap::new();
    for p in store.populations(Kind::Nodes) {
        let v = store.view(&p, Kind::Nodes, &empty);
        let pi = pops
            .iter()
            .position(|x| x.name == p.name)
            .unwrap_or(usize::MAX);
        for i in 0..v.n {
            if let Some(m) = v.text(i, "morphology") {
                if !m.is_empty() && m != "None" && m != "NULL" {
                    wanted.entry(m).or_insert(pi);
                }
            }
        }
    }
    // Open each merged container once (shared: the reader is thread-safe),
    // then read the morphologies in parallel; results keep name order.
    let comps_of = |pi: usize| {
        pops.get(pi)
            .map(|p| p.components.clone())
            .unwrap_or_else(|| cfg.components.clone())
    };
    let mut open_containers: HashMap<PathBuf, Hdf5File> = HashMap::new();
    let distinct: std::collections::BTreeSet<usize> = wanted.values().copied().collect();
    for &pi in &distinct {
        for p in comps_of(pi).alternate_morphologies.values() {
            if p.is_file() && !open_containers.contains_key(p) {
                open_containers.insert(p.clone(), h5::open(p)?);
            }
        }
    }
    let wanted: Vec<(String, usize)> = wanted.into_iter().collect();
    let n_wanted = wanted.len() as u64;
    let done = std::sync::atomic::AtomicU64::new(0);
    type Found = (Vec<MorphologyRecord>, Vec<String>);
    let per_name: Vec<Found> = wanted
        .par_iter()
        .map(|(name, pi)| -> Result<Found> {
            hooks.check()?;
            let k = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if k % 64 == 0 {
                hooks.report("morphologies", k, n_wanted, name.clone());
            }
            let c = comps_of(*pi);
            let stem = name
                .strip_suffix(".swc")
                .or_else(|| name.strip_suffix(".asc"))
                .or_else(|| name.strip_suffix(".h5"))
                .unwrap_or(name)
                .to_string();
            let mut records: Vec<MorphologyRecord> = Vec::new();
            let mut missing: Vec<String> = Vec::new();
            let mut sources: Vec<(String, PathBuf)> = Vec::new();
            if let Some(d) = &c.morphologies_dir {
                for ext in ["swc", "asc", "h5"] {
                    sources.push((ext.into(), d.join(format!("{stem}.{ext}"))));
                }
            }
            for (key, p) in &c.alternate_morphologies {
                let ext = if key.contains("asc") { "asc" } else { "h5" };
                if let Some(f) = open_containers.get(p) {
                    match morph::read_container_in(f, &stem) {
                        Ok(src) => {
                            let morphology = src.morphology()?;
                            records.push(MorphologyRecord {
                                name: name.clone(),
                                format: "h5".into(),
                                rel_path: cfg.rel(p),
                                container_group: Some(stem.clone()),
                                source: src,
                                morphology,
                            });
                        }
                        Err(e) => missing.push(format!("{name} in {}: {e}", p.display())),
                    }
                } else {
                    sources.push((ext.into(), p.join(format!("{stem}.{ext}"))));
                }
            }
            for (ext, p) in sources {
                if !p.is_file() || records.iter().any(|r| r.rel_path == cfg.rel(&p)) {
                    continue;
                }
                let src =
                    morph::read_file(&p).with_context(|| format!("morphology {}", p.display()))?;
                let morphology = src.morphology()?;
                records.push(MorphologyRecord {
                    name: name.clone(),
                    format: ext,
                    rel_path: cfg.rel(&p),
                    container_group: None,
                    source: src,
                    morphology,
                });
            }
            if records.is_empty() {
                missing.push(name.clone());
            }
            Ok((records, missing))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut records: Vec<MorphologyRecord> = Vec::new();
    let mut missing = Vec::new();
    for (r, m) in per_name {
        records.extend(r);
        missing.extend(m);
    }
    if !missing.is_empty() {
        store.selection.notes.push(format!(
            "{} morphologies not found: {}",
            missing.len(),
            missing
                .iter()
                .take(8)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    store.morphologies = records;
    Ok(())
}

/// Topology of every stored morphology, with the first cell that uses it
/// as the source of hints (e-model, soma placement, type).
pub fn infer_topologies(
    cfg: &CircuitConfig,
    store: &CircuitStore,
) -> Vec<crate::topology::TopologyRecord> {
    use crate::topology::{TopologyHints, TopologyRecord, infer};
    let species = cfg
        .raw
        .get("metadata")
        .and_then(|m| m.get("species"))
        .and_then(|s| s.as_str())
        .map(str::to_string);
    let empty = BTreeMap::new();
    let mut hints: HashMap<String, TopologyHints> = HashMap::new();
    for p in store.populations(Kind::Nodes) {
        let v = store.view(&p, Kind::Nodes, &empty);
        for i in 0..v.n {
            let Some(m) = v.text(i, "morphology") else {
                continue;
            };
            hints.entry(m).or_insert_with(|| TopologyHints {
                model_template: v.text(i, "model_template"),
                soma_kind: v.text(i, "soma_kind"),
                morph_class: v.text(i, "morph_class"),
                cell_type: v.text(i, "mtype").or_else(|| v.text(i, "cell_type")),
                species: species.clone(),
            });
        }
    }
    let mut out: Vec<TopologyRecord> = Vec::new();
    let rank = |f: &str| match f {
        "h5" => 0,
        "asc" => 1,
        _ => 2,
    };
    let mut recs: Vec<&MorphologyRecord> = store.morphologies.iter().collect();
    recs.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then(rank(&a.format).cmp(&rank(&b.format)))
    });
    recs.dedup_by(|b, a| a.name == b.name);
    out.par_extend(recs.par_iter().map(|r| {
        let h = hints.get(&r.name).cloned().unwrap_or_default();
        TopologyRecord {
            morphology: r.name.clone(),
            source: r.rel_path.clone(),
            inference: infer(&r.morphology, &h),
        }
    }));
    out
}
