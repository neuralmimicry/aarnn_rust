// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Whole-circuit scans at bounded memory: edge statistics (streamed with
//! [`crate::stream::EdgeChunks`]) and the topology of every morphology
//! (one morphology in memory at a time). For circuits too large to import
//! whole, and for validating an import against its source.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};
use rayon::prelude::*;
use serde::Serialize;

use crate::config::CircuitConfig;
use crate::h5;
use crate::import::{Hooks, ImportOptions, import};
use crate::morph;
use crate::stream::EdgeChunks;
use crate::table::Kind;
use crate::topology::{self, TopologyHints};

#[derive(Clone, Debug, Default, Serialize)]
pub struct Moments {
    pub n: u64,
    pub sum: f64,
    pub min: f64,
    pub max: f64,
}

impl Moments {
    fn add(&mut self, x: f64) {
        if !x.is_finite() {
            return;
        }
        if self.n == 0 {
            self.min = x;
            self.max = x;
        }
        self.n += 1;
        self.sum += x;
        self.min = self.min.min(x);
        self.max = self.max.max(x);
    }
    pub fn mean(&self) -> Option<f64> {
        (self.n > 0).then(|| self.sum / self.n as f64)
    }

    fn merge(&mut self, o: &Moments) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = o.clone();
            return;
        }
        self.n += o.n;
        self.sum += o.sum;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
    }
}

const EXAMPLES: usize = 3;

fn merge_scan(a: &mut TopologyScan, b: TopologyScan) {
    a.morphologies_scanned += b.morphologies_scanned;
    a.missing += b.missing;
    let add = |x: &mut BTreeMap<String, u64>, y: BTreeMap<String, u64>| {
        for (k, v) in y {
            *x.entry(k).or_default() += v;
        }
    };
    add(&mut a.classes, b.classes);
    add(&mut a.cells_by_class, b.cells_by_class);
    for (dst, src) in [
        (&mut a.confidence, b.confidence),
        (&mut a.initiation_site_um, b.initiation_site_um),
        (&mut a.junction_um, b.junction_um),
    ] {
        for (k, m) in src {
            dst.entry(k).or_default().merge(&m);
        }
    }
    for (dst, src) in [(&mut a.stems, b.stems), (&mut a.neurites, b.neurites)] {
        for (k, h) in src {
            let e = dst.entry(k).or_default();
            for (n, c) in h {
                *e.entry(n).or_default() += c;
            }
        }
    }
    for (k, h) in b.by_soma_kind {
        add(a.by_soma_kind.entry(k).or_default(), h);
    }
    // Keep the alphabetically first examples per class (deterministic
    // whatever the thread schedule).
    for (k, mut ex) in b.examples {
        let e = a.examples.entry(k).or_default();
        e.append(&mut ex);
        e.sort_by(|x, y| {
            x["morphology"]
                .as_str()
                .unwrap_or("")
                .cmp(y["morphology"].as_str().unwrap_or(""))
        });
        e.truncate(EXAMPLES);
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct NodeEdgeStats {
    pub node_id: u64,
    pub in_synapses: u64,
    pub out_synapses: u64,
    pub in_connections: u64,
    pub out_connections: u64,
    pub in_conductance: f64,
    pub out_conductance: f64,
    /// Partner node id -> synapses, strongest first (at most 20).
    pub top_inputs: Vec<(u64, u64)>,
    pub top_outputs: Vec<(u64, u64)>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EdgeStats {
    pub population: String,
    pub source: Option<String>,
    pub target: Option<String>,
    pub rows: u64,
    /// Sum of `nsyns` where present, else rows.
    pub synapses: u64,
    /// Connections (distinct pre/post pairs): sum of 1/syn_count when the
    /// population carries syn_count, else counted.
    pub connections: f64,
    pub connections_basis: String,
    pub excitatory_rows: u64,
    pub inhibitory_rows: u64,
    pub columns: BTreeMap<String, Moments>,
    pub syn_type_ids: BTreeMap<i64, u64>,
    pub seconds: f64,
    pub sample: Vec<NodeEdgeStats>,
    pub top_in_degree: Vec<(u64, u64)>,
    pub top_out_degree: Vec<(u64, u64)>,
}

/// Stream an edge population once: totals, per-column moments, degrees and
/// per-node detail for `sample` node ids.
pub fn edge_stats(
    config: &Path,
    population: Option<&str>,
    columns: &[&str],
    sample: &[u64],
    chunk_rows: u64,
    hooks: &Hooks,
) -> crate::error::SonataResult<EdgeStats> {
    edge_stats_impl(config, population, columns, sample, chunk_rows, hooks)
        .map_err(crate::error::SonataError::from_anyhow)
}

fn edge_stats_impl(
    config: &Path,
    population: Option<&str>,
    columns: &[&str],
    sample: &[u64],
    chunk_rows: u64,
    hooks: &Hooks,
) -> Result<EdgeStats> {
    let t0 = std::time::Instant::now();
    let mut want: Vec<&str> = columns.to_vec();
    for c in ["syn_type_id", "syn_count", "nsyns", "conductance"] {
        if !want.contains(&c) {
            want.push(c);
        }
    }
    let chunks = EdgeChunks::open(config, population, &want, chunk_rows)?;
    let total = chunks.total;
    let mut st = EdgeStats {
        population: population.unwrap_or("").into(),
        source: chunks.source_population.clone(),
        target: chunks.target_population.clone(),
        ..Default::default()
    };
    let mut indeg: HashMap<u64, u64> = HashMap::new();
    let mut outdeg: HashMap<u64, u64> = HashMap::new();
    let sample_set: std::collections::HashSet<u64> = sample.iter().copied().collect();
    let mut s_in: HashMap<u64, HashMap<u64, (u64, f64)>> = HashMap::new();
    let mut s_out: HashMap<u64, HashMap<u64, (u64, f64)>> = HashMap::new();
    let mut have_syn_count = false;
    let mut pairs: Option<std::collections::HashSet<(u64, u64)>> = Some(Default::default());
    let mut conn_sum = 0.0f64;
    for chunk in chunks {
        hooks.check()?;
        let ch = chunk?;
        hooks.report("edge stats", ch.rows.end, total, "");
        let n = ch.source.len();
        st.rows += n as u64;
        let col = |name: &str| ch.columns.get(name);
        let sc = col("syn_count");
        let ns = col("nsyns");
        let g = col("conductance");
        let ty = col("syn_type_id");
        for k in 0..n {
            let (a, b) = (ch.source[k], ch.target[k]);
            let syn = ns
                .map(|v| v[k])
                .filter(|x| x.is_finite() && *x >= 0.0)
                .unwrap_or(1.0) as u64;
            st.synapses += syn;
            if let Some(c) = sc.map(|v| v[k]).filter(|x| x.is_finite() && *x > 0.0) {
                have_syn_count = true;
                conn_sum += 1.0 / c;
            }
            if let Some(p) = pairs.as_mut() {
                p.insert((a, b));
                if p.len() > 40_000_000 {
                    pairs = None;
                }
            }
            if let Some(t) = ty.map(|v| v[k]).filter(|x| x.is_finite()) {
                *st.syn_type_ids.entry(t as i64).or_default() += 1;
                if t < 100.0 {
                    st.inhibitory_rows += 1;
                } else {
                    st.excitatory_rows += 1;
                }
            }
            *indeg.entry(b).or_default() += syn;
            *outdeg.entry(a).or_default() += syn;
            let gk = g.map(|v| v[k]).unwrap_or(f64::NAN);
            if sample_set.contains(&b) {
                let e = s_in.entry(b).or_default().entry(a).or_default();
                e.0 += syn;
                if gk.is_finite() {
                    e.1 += gk;
                }
            }
            if sample_set.contains(&a) {
                let e = s_out.entry(a).or_default().entry(b).or_default();
                e.0 += syn;
                if gk.is_finite() {
                    e.1 += gk;
                }
            }
        }
        for (name, v) in &ch.columns {
            let m = st.columns.entry(name.clone()).or_default();
            for x in v {
                m.add(*x);
            }
        }
    }
    match (&pairs, have_syn_count) {
        (Some(p), _) => {
            st.connections = p.len() as f64;
            st.connections_basis = format!(
                "distinct (source, target) pairs{}",
                if have_syn_count {
                    format!("; sum of 1/syn_count = {conn_sum:.1}")
                } else {
                    String::new()
                }
            );
        }
        (None, true) => {
            st.connections = conn_sum;
            st.connections_basis = "sum of 1/syn_count (too many pairs to count)".into();
        }
        (None, false) => {
            st.connections = f64::NAN;
            st.connections_basis = "not counted (over 40 M pairs, no syn_count)".into();
        }
    }
    let top = |m: &HashMap<u64, u64>| -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = m.iter().map(|(k, x)| (*k, *x)).collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v.truncate(10);
        v
    };
    st.top_in_degree = top(&indeg);
    st.top_out_degree = top(&outdeg);
    for &id in sample {
        let summarise = |m: Option<&HashMap<u64, (u64, f64)>>| -> (u64, u64, f64, Vec<(u64, u64)>) {
            let Some(m) = m else {
                return (0, 0, 0.0, vec![]);
            };
            let syn: u64 = m.values().map(|x| x.0).sum();
            let g: f64 = m.values().map(|x| x.1).sum();
            let mut v: Vec<(u64, u64)> = m.iter().map(|(k, x)| (*k, x.0)).collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            v.truncate(20);
            (syn, m.len() as u64, g, v)
        };
        let (is, ic, ig, ti) = summarise(s_in.get(&id));
        let (os, oc, og, to) = summarise(s_out.get(&id));
        st.sample.push(NodeEdgeStats {
            node_id: id,
            in_synapses: is,
            out_synapses: os,
            in_connections: ic,
            out_connections: oc,
            in_conductance: ig,
            out_conductance: og,
            top_inputs: ti,
            top_outputs: to,
        });
    }
    st.seconds = t0.elapsed().as_secs_f64();
    Ok(st)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TopologyScan {
    pub cells: u64,
    pub morphologies_scanned: u64,
    pub missing: u64,
    pub classes: BTreeMap<String, u64>,
    /// Cells per class (a morphology used by several cells counts each).
    pub cells_by_class: BTreeMap<String, u64>,
    pub confidence: BTreeMap<String, Moments>,
    pub initiation_site_um: BTreeMap<String, Moments>,
    pub junction_um: BTreeMap<String, Moments>,
    pub stems: BTreeMap<String, BTreeMap<usize, u64>>,
    /// Stems that are neurites (stems minus soma-surface stubs), per class.
    pub neurites: BTreeMap<String, BTreeMap<usize, u64>>,
    pub by_soma_kind: BTreeMap<String, BTreeMap<String, u64>>,
    pub examples: BTreeMap<String, Vec<serde_json::Value>>,
    pub seconds: f64,
}

/// Infer the topology of every (or every `every`-th) morphology the
/// circuit's cells name, holding one morphology at a time.
pub fn topology_scan(
    config: &Path,
    every: usize,
    limit: Option<usize>,
    hooks: &Hooks,
) -> crate::error::SonataResult<TopologyScan> {
    topology_scan_impl(config, every, limit, hooks).map_err(crate::error::SonataError::from_anyhow)
}

fn topology_scan_impl(
    config: &Path,
    every: usize,
    limit: Option<usize>,
    hooks: &Hooks,
) -> Result<TopologyScan> {
    let t0 = std::time::Instant::now();
    let cfg = CircuitConfig::load(config)?;
    let store = import(
        config,
        &ImportOptions {
            morphologies: false,
            components: false,
            edges: false,
            hooks: hooks.clone(),
            ..ImportOptions::default()
        },
    )?;
    let species = cfg
        .raw
        .get("metadata")
        .and_then(|m| m.get("species"))
        .and_then(|s| s.as_str())
        .map(str::to_string);
    // name -> (cells, hints, components of its population)
    let mut names: BTreeMap<String, (u64, TopologyHints, crate::config::Components)> =
        BTreeMap::new();
    let empty = BTreeMap::new();
    let mut cells = 0u64;
    for p in store.populations(Kind::Nodes) {
        let v = store.view(&p, Kind::Nodes, &empty);
        let comps = cfg
            .nodes
            .iter()
            .flat_map(|n| n.populations.iter())
            .find(|e| e.name == p.name)
            .map(|e| e.components.clone())
            .unwrap_or_else(|| cfg.components.clone());
        for i in 0..v.n {
            let Some(m) = v.text(i, "morphology") else {
                continue;
            };
            cells += 1;
            let e = names.entry(m).or_insert_with(|| {
                (
                    0,
                    TopologyHints {
                        model_template: v.text(i, "model_template"),
                        soma_kind: v.text(i, "soma_kind"),
                        morph_class: v.text(i, "morph_class"),
                        cell_type: v.text(i, "mtype").or_else(|| v.text(i, "cell_type")),
                        species: species.clone(),
                    },
                    comps.clone(),
                )
            });
            e.0 += 1;
        }
    }
    drop(store);
    // Containers are opened once and shared (the reader is thread-safe);
    // morphologies are then read and classified in parallel, one per task,
    // so memory stays at one morphology per worker thread.
    let mut containers: HashMap<PathBuf, hdf5_reader::Hdf5File> = HashMap::new();
    for (_, _, comps) in names.values() {
        for p in comps.alternate_morphologies.values() {
            if p.is_file() && !containers.contains_key(p) {
                containers.insert(p.clone(), h5::open(p)?);
            }
        }
    }
    let total = names.len() as u64;
    let mut items: Vec<(&String, &(u64, TopologyHints, crate::config::Components))> = names
        .iter()
        .enumerate()
        .filter(|(k, _)| every <= 1 || k % every == 0)
        .map(|(_, x)| x)
        .collect();
    if let Some(l) = limit {
        items.truncate(l);
    }
    let done = AtomicU64::new(0);
    let partial = items
        .par_iter()
        .try_fold(
            TopologyScan::default,
            |mut acc, (name, (n_cells, hints, comps))| {
                hooks.check()?;
                let k = done.fetch_add(1, Ordering::Relaxed);
                if k % 1000 == 0 {
                    hooks.report("topology", k, total, (*name).clone());
                }
                let stem = name
                    .strip_suffix(".swc")
                    .or_else(|| name.strip_suffix(".asc"))
                    .or_else(|| name.strip_suffix(".h5"))
                    .unwrap_or(name);
                let mut src = None;
                for p in comps.alternate_morphologies.values() {
                    if let Some(c) = containers.get(p) {
                        if let Ok(s) = morph::read_container_in(c, stem) {
                            src = Some(s);
                            break;
                        }
                    } else {
                        for ext in ["h5", "asc", "swc"] {
                            let f = p.join(format!("{stem}.{ext}"));
                            if f.is_file() {
                                src = Some(morph::read_file(&f)?);
                                break;
                            }
                        }
                        if src.is_some() {
                            break;
                        }
                    }
                }
                if src.is_none() {
                    if let Some(d) = &comps.morphologies_dir {
                        for ext in ["swc", "asc", "h5"] {
                            let f = d.join(format!("{stem}.{ext}"));
                            if f.is_file() {
                                src = Some(morph::read_file(&f)?);
                                break;
                            }
                        }
                    }
                }
                let Some(src) = src else {
                    acc.missing += 1;
                    return Ok(acc);
                };
                let m = src
                    .morphology()
                    .with_context(|| format!("morphology {name}"))?;
                let inf = topology::infer(&m, hints);
                acc.morphologies_scanned += 1;
                let c = inf.class.name().to_string();
                *acc.classes.entry(c.clone()).or_default() += 1;
                *acc.cells_by_class.entry(c.clone()).or_default() += n_cells;
                acc.confidence
                    .entry(c.clone())
                    .or_default()
                    .add(inf.confidence);
                if let Some(s) = &inf.initiation_site {
                    acc.initiation_site_um
                        .entry(c.clone())
                        .or_default()
                        .add(s.path_distance_um);
                    acc.junction_um
                        .entry(c.clone())
                        .or_default()
                        .add(s.junction_distance_um);
                }
                *acc.stems
                    .entry(c.clone())
                    .or_default()
                    .entry(inf.stems)
                    .or_default() += 1;
                *acc.neurites
                    .entry(c.clone())
                    .or_default()
                    .entry(inf.stems - inf.stubs)
                    .or_default() += 1;
                *acc.by_soma_kind
                    .entry(hints.soma_kind.clone().unwrap_or_else(|| "-".into()))
                    .or_default()
                    .entry(c.clone())
                    .or_default() += 1;
                // Examples: the first names (in order) of each class.
                let ex = acc.examples.entry(c).or_default();
                if ex.len() < EXAMPLES {
                    ex.push(
                        serde_json::json!({"morphology": name, "cell_type": hints.cell_type,
                    "metrics": m.morphometrics(), "inference": inf}),
                    );
                }
                Ok::<_, anyhow::Error>(acc)
            },
        )
        .try_reduce(TopologyScan::default, |mut a, b| {
            merge_scan(&mut a, b);
            Ok(a)
        })?;
    let mut out = partial;
    out.cells = cells;
    out.seconds = t0.elapsed().as_secs_f64();
    Ok(out)
}
