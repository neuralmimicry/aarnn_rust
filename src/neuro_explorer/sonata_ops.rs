// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! SONATA circuits in the explorer, on top of `crate::sonata` and the
//! `aarnn-sonata` crate: conversion to a native network with progress and
//! cancel, the fidelity ladder (dynamics depth x morphological level, with
//! the conductance-based tier shown as planned), streamed edge statistics
//! at bounded memory, stored morphometrics and morphologies, the
//! ion-channel index, a body binding from the embodiment registry, and
//! plain-English messages for the crate's typed errors.
//!
//! Everything here reads files on the calling thread: run it on a worker
//! (a GUI job or `spawn_blocking`), never under a runner lock. A network
//! converted here reaches a running engine only as finished snapshot JSON.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use aarnn_sonata::error::{ErrorKind, SonataError};
use aarnn_sonata::fidelity::{
    CircuitSize, DEPTH_HH, DEPTH_HH_EXECUTABLE, DEPTH_MAX, FidelityRequest, LevelCost,
    MORPH_EXECUTABLE_MAX, ResourceBudget, choose, depth_executable_max, estimate,
};
use aarnn_sonata::morph::{Morphology, Morphometrics};
use aarnn_sonata::scan::EdgeStats;
use aarnn_sonata::{BodyBinding, ChannelIndex, CircuitStore, ImportOptions};

use super::Task;
use crate::sonata::{self as rt, SonataImportRequest};

/// Edge rows read per chunk when streaming statistics: memory stays at one
/// chunk of ids and requested columns whatever the circuit's size.
pub const EDGE_CHUNK_ROWS: u64 = 1 << 18;

/// One level of a fidelity axis.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Level {
    pub level: u8,
    pub name: &'static str,
    pub description: &'static str,
    /// The runner executes this level today.
    pub executable: bool,
    /// `available`, or why not (`planned`, `stored, not yet executed`).
    pub status: &'static str,
}

/// The two fidelity axes and this machine's resource budget.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ladder {
    pub depth: Vec<Level>,
    pub morph: Vec<Level>,
    pub depth_executable_max: u8,
    pub morph_executable_max: u8,
    /// What "auto" chooses from.
    pub budget: ResourceBudget,
    /// The circuit the costs below are for, and where its size came from.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<CircuitSize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size_basis: Option<String>,
    /// `fidelity::estimate` for every executable dynamics tier at every
    /// morphological level, on [`Ladder::budget`]: the reason auto mode
    /// picks what it picks. Empty without a circuit.
    pub costs: Vec<LevelCost>,
    /// What auto mode would choose for this circuit, and why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto: Option<AutoPick>,
}

/// Auto mode's pick for a circuit.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AutoPick {
    pub depth: u8,
    pub morph: u8,
    pub reason: String,
}

impl Ladder {
    /// Estimated cost of one pair (none for the planned tier).
    pub fn cost(&self, depth: u8, morph: u8) -> Option<&LevelCost> {
        self.costs
            .iter()
            .find(|c| c.depth == depth && c.morph == morph)
    }
}

/// Status text of the planned conductance-based tier.
pub const HH_PLANNED: &str = "planned (HH kinetics)";

/// The fidelity ladder without a circuit. Dynamics tier 4
/// (conductance-based membranes from the circuit's own NMODL kinetics) is
/// the planned deepest tier (owner decision D1): listed, never selectable
/// until the HH engine runs.
pub fn ladder() -> Ladder {
    ladder_for(None, None)
}

/// The fidelity ladder with each level's estimated step time and memory
/// for a circuit (`fidelity::estimate` on this machine's budget).
pub fn ladder_for(size: Option<CircuitSize>, basis: Option<String>) -> Ladder {
    let budget = rt::local_budget();
    let (costs, auto) = match &size {
        Some(sz) => {
            let mut costs = Vec::new();
            for morph in 0..=3u8 {
                for depth in 0..=depth_executable_max() {
                    costs.push(estimate(sz, depth, morph, &budget));
                }
            }
            let pick = choose(
                sz,
                &FidelityRequest::Auto {
                    budget: budget.clone(),
                },
            );
            (
                costs,
                Some(AutoPick {
                    depth: pick.depth,
                    morph: pick.morph,
                    reason: pick.reason,
                }),
            )
        }
        None => (Vec::new(), None),
    };
    let depth = vec![
        Level {
            level: 0,
            name: "point kernel",
            description: "the network's spiking kernel (Izhikevich preset per e-type), no synaptic filters",
            executable: true,
            status: "available",
        },
        Level {
            level: 1,
            name: "synaptic filters",
            description: "AMPA/NMDA/GABA decay, short-term plasticity and neuromodulated transmission; the minimum that keeps learning and growth",
            executable: true,
            status: "available",
        },
        Level {
            level: 2,
            name: "adaptation",
            description: "adaptive threshold, homeostasis, refractoriness and release modulation",
            executable: true,
            status: "available",
        },
        Level {
            level: DEPTH_MAX,
            name: "metabolic",
            description: "metabolic state and fatigue",
            executable: true,
            status: "available",
        },
        Level {
            level: DEPTH_HH,
            name: "conductance-based (HH)",
            description: "Hodgkin-Huxley kinetics from the circuit's NMODL mechanisms, per compartment (owner decision D1)",
            executable: DEPTH_HH_EXECUTABLE,
            status: if DEPTH_HH_EXECUTABLE {
                "available"
            } else {
                HH_PLANNED
            },
        },
    ];
    let morph_level = |level: u8, name, description| Level {
        level,
        name,
        description,
        executable: level <= MORPH_EXECUTABLE_MAX,
        status: if level <= MORPH_EXECUTABLE_MAX {
            "available"
        } else {
            "stored, not yet executed"
        },
    };
    let morph = vec![
        morph_level(0, "point neurons", "weight matrices; no geometry"),
        morph_level(
            1,
            "reduced compartments",
            "procedural arbours honouring the topology class, routes timed by the circuit's delays",
        ),
        morph_level(
            2,
            "reconstructed trees",
            "per-section kinetics, synapses at their afferent section and position",
        ),
        morph_level(
            3,
            "sub-cellular",
            "spines, organelles and channel densities",
        ),
    ];
    Ladder {
        depth,
        morph,
        depth_executable_max: depth_executable_max(),
        morph_executable_max: MORPH_EXECUTABLE_MAX,
        budget,
        size,
        size_basis: basis,
        costs,
        auto,
    }
}

/// Row counts of a circuit's files (HDF5 headers only; cheap).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RowCounts {
    /// Non-virtual cells of the chosen node populations.
    pub cells: u64,
    /// Virtual (input) cells of the chosen node populations.
    pub inputs: u64,
    /// Edge rows of every edge population.
    pub edges: u64,
}

/// Row counts of a circuit, restricted to `populations` when given.
pub fn row_counts(config: &Path, populations: &[String]) -> Result<RowCounts, String> {
    let s = aarnn_sonata::inspect(config).map_err(|e| user_message(&e))?;
    let chosen = |name: &str| populations.is_empty() || populations.iter().any(|p| p == name);
    let mut n = RowCounts::default();
    for p in &s.populations {
        if p.kind == "nodes" && chosen(&p.name) {
            if p.declared_type.as_deref() == Some("virtual") {
                n.inputs += p.rows;
            } else {
                n.cells += p.rows;
            }
        } else if p.kind == "edges" {
            n.edges += p.rows;
        }
    }
    Ok(n)
}

/// A circuit's size for the cost model, before conversion: virtual cells
/// are inputs, the rest are cells capped by `max_cells`, and edge rows
/// stand in for connections, scaled by the kept fraction of cells.
/// Morphology points and channel models are known only after conversion,
/// whose report carries the exact costs.
pub fn circuit_size(n: &RowCounts, opts: &ConvertOptions) -> (CircuitSize, String) {
    let kept = opts.max_cells.map_or(n.cells, |m| (m as u64).min(n.cells));
    let fraction = if n.cells == 0 {
        1.0
    } else {
        kept as f64 / n.cells as f64
    };
    let connections = (n.edges as f64 * fraction).round() as u64;
    let mut basis = format!(
        "estimated from row counts: {kept} cell(s), {} input(s), about {connections} connection(s)",
        n.inputs
    );
    if opts.node_set.is_some() {
        basis.push_str("; the node set is applied at conversion, so this may overstate it");
    }
    basis.push_str("; the conversion report gives the exact costs");
    (
        CircuitSize {
            sensory: n.inputs,
            hidden: kept,
            outputs: 0,
            connections,
            synapses: n.edges,
            morphology_points: 0,
            channel_cells: 0,
        },
        basis,
    )
}

/// The ladder with estimated costs for a circuit file and options.
pub fn estimate_ladder(config: &Path, opts: &ConvertOptions) -> Result<Ladder, String> {
    let n = row_counts(config, &opts.populations)?;
    let (size, basis) = circuit_size(&n, opts);
    Ok(ladder_for(Some(size), Some(basis)))
}

/// Fidelity of a conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Fidelity {
    /// The deepest levels this machine's resources fit.
    #[default]
    Auto,
    Fixed {
        depth: u8,
        morph: u8,
    },
}

impl Fidelity {
    /// Refuse levels the runner cannot execute: they are shown, not run.
    pub fn validate(&self) -> Result<(), String> {
        if let Fidelity::Fixed { depth, morph } = *self {
            if depth > depth_executable_max() {
                return Err(if depth >= DEPTH_HH {
                    format!(
                        "dynamics tier {DEPTH_HH} (conductance-based, NMODL/HH) is planned and not yet executable; choose 0-{}",
                        depth_executable_max()
                    )
                } else {
                    format!("dynamics tier {depth} does not exist")
                });
            }
            if morph > MORPH_EXECUTABLE_MAX {
                return Err(format!(
                    "morphological level {morph} is stored but not yet executed; choose 0-{MORPH_EXECUTABLE_MAX}"
                ));
            }
        }
        Ok(())
    }

    fn request(&self) -> FidelityRequest {
        match *self {
            Fidelity::Auto => FidelityRequest::Auto {
                budget: rt::local_budget(),
            },
            Fidelity::Fixed { depth, morph } => FidelityRequest::Fixed { depth, morph },
        }
    }
}

fn yes() -> bool {
    true
}

/// What to convert and how.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConvertOptions {
    #[serde(default)]
    pub fidelity: Fidelity,
    #[serde(default)]
    pub node_set: Option<String>,
    #[serde(default)]
    pub populations: Vec<String>,
    #[serde(default)]
    pub max_cells: Option<usize>,
    #[serde(default = "yes")]
    pub morphologies: bool,
    /// Embodiment profile whose ordered sensory and motor channels become
    /// the network's input and output layers, labelled with the body's
    /// neural names (cells bind by annotation).
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub species: Option<String>,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            fidelity: Fidelity::Auto,
            node_set: None,
            populations: Vec::new(),
            max_cells: None,
            morphologies: true,
            body: None,
            species: None,
        }
    }
}

/// A converted circuit.
#[derive(Clone, Debug)]
pub struct Converted {
    /// Native snapshot (`Runner::import_network_json` input).
    pub snapshot_json: String,
    /// The mapping report (counts, fidelity, body binding, gaps).
    pub report: Value,
    /// One line for status bars.
    pub summary: String,
}

impl Converted {
    /// Report fields the GUIs show.
    pub fn digest(&self) -> Value {
        json!({
            "summary": self.summary,
            "counts": self.report["counts"],
            "fidelity": self.report["fidelity"],
            "body_binding": self.report["body_binding"],
            "gaps": self.report["gaps"],
            "topology_classes": self.report["topology_classes"],
            "bytes": self.snapshot_json.len(),
        })
    }
}

/// What a user should read for a SONATA error: the problem in plain
/// words, the file, and what to do.
pub fn user_message(e: &SonataError) -> String {
    let what = match e.kind {
        ErrorKind::NotFound => "A file the circuit needs was not found",
        ErrorKind::Io => "A file could not be read (this may pass if retried)",
        ErrorKind::NotSonata => "This file is not a SONATA circuit or simulation configuration",
        ErrorKind::InvalidConfig => "The circuit configuration is malformed",
        ErrorKind::Hdf5 => "An HDF5 file could not be decoded",
        ErrorKind::InvalidData => "The circuit's data breaks the SONATA specification",
        ErrorKind::NodeSetNotFound => "The node set is not in the circuit's node_sets.json",
        ErrorKind::InvalidNodeSet => "A node set expression could not be evaluated",
        ErrorKind::PopulationNotFound => "The population does not exist in this circuit",
        ErrorKind::EmptySelection => "The selection holds no simulated neuron",
        ErrorKind::TooLarge => "The selection is larger than one network can hold",
        ErrorKind::Cancelled => "Cancelled",
        ErrorKind::OutsideRoot => "The circuit, or a file it names, is outside the library",
        ErrorKind::Disabled => "SONATA import is switched off on this host",
        ErrorKind::Unsupported => {
            "The circuit uses a SONATA feature the importer does not handle yet"
        }
        ErrorKind::Internal => "The import failed unexpectedly",
    };
    let mut out = format!("{what}: {}", e.message);
    if let Some(p) = &e.path {
        out.push_str(&format!(" ({})", p.display()));
    }
    if let Some(h) = &e.hint {
        out.push_str(&format!(". {h}"));
    }
    out
}

fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// The body binding of an embodiment profile: its graph's ordered neural
/// names; cells bind to a channel whose label equals their annotation.
pub fn body_binding(embodiments_dir: &Path, profile: &str) -> Result<BodyBinding, String> {
    if !plain_id(profile) {
        return Err(format!("not a body profile id: {profile:?}"));
    }
    let path = embodiments_dir
        .join("graphs")
        .join(format!("{profile}.json"));
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("no embodiment graph for {profile}: {e}"))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    BodyBinding::from_value(&v, &|g: &str| Ok(dir.join(g)))
        .map_err(|e| user_message(&SonataError::from_anyhow(e)))
}

fn outside(p: &Path) -> String {
    user_message(
        &SonataError::new(ErrorKind::OutsideRoot, "path is outside the library").with_path(p),
    )
}

/// The configuration, canonical and inside `root`, and every file it
/// names (that exists) inside `root` too: checked before anything is read.
pub fn confined_config(root: &Path, config: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(root).map_err(|e| format!("library unusable: {e}"))?;
    let c = std::fs::canonicalize(config).map_err(|e| format!("{}: {e}", config.display()))?;
    if !c.starts_with(&root) {
        return Err(outside(config));
    }
    let cfg = aarnn_sonata::config::CircuitConfig::load(&c)
        .map_err(|e| user_message(&SonataError::from_anyhow(e)))?;
    for p in cfg.referenced_paths() {
        if p.exists() {
            let pc = std::fs::canonicalize(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            if !pc.starts_with(&root) {
                return Err(outside(&p));
            }
        }
    }
    Ok(c)
}

/// Convert a circuit to a native network. `root` confines every file read
/// (servers); the body, if any, comes from the embodiment registry.
pub fn convert(
    config: &Path,
    root: Option<&Path>,
    opts: &ConvertOptions,
    embodiments_dir: &Path,
    task: &Task,
) -> Result<Converted, String> {
    opts.fidelity.validate()?;
    let mut req = SonataImportRequest::default();
    req.import.node_set = opts.node_set.clone().filter(|s| !s.is_empty());
    req.import.populations = opts.populations.clone();
    req.import.max_cells = opts.max_cells;
    req.import.morphologies = opts.morphologies;
    req.import.hooks = task.sonata_hooks();
    req.map.fidelity = opts.fidelity.request();
    req.map.species = opts.species.clone().filter(|s| !s.is_empty());
    if let Some(b) = opts.body.as_deref().filter(|b| !b.is_empty()) {
        req.map.body = Some(body_binding(embodiments_dir, b)?);
    }
    task.report("reading", 0, 0, config.display().to_string());
    let c = match root {
        Some(r) => rt::convert_confined(r, config, &req),
        None => rt::convert(config, &req),
    }
    .map_err(|e| user_message(&e))?;
    task.report("done", 1, 1, "");
    Ok(Converted {
        summary: rt::report_summary(&c.report),
        snapshot_json: c.snapshot_json,
        report: c.report,
    })
}

/// An edge population of a circuit.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EdgePopulation {
    pub name: String,
    pub source: Option<String>,
    pub target: Option<String>,
    pub rows: u64,
    pub indexed: bool,
}

/// Edge populations, from the circuit's headers (no edge data is read).
pub fn edge_populations(config: &Path) -> Result<Vec<EdgePopulation>, String> {
    let s = aarnn_sonata::inspect(config).map_err(|e| user_message(&e))?;
    Ok(s.populations
        .iter()
        .filter(|p| p.kind == "edges")
        .map(|p| EdgePopulation {
            name: p.name.clone(),
            source: p.source.clone(),
            target: p.target.clone(),
            rows: p.rows,
            indexed: !p.indices.is_empty(),
        })
        .collect())
}

/// Stream one edge population once: totals, column moments, degrees and
/// E/I rows, at one chunk of memory. Cancellable between chunks.
pub fn edge_stats(
    config: &Path,
    population: Option<&str>,
    columns: &[String],
    task: &Task,
) -> Result<EdgeStats, String> {
    let cols: Vec<&str> = columns.iter().map(String::as_str).collect();
    aarnn_sonata::scan::edge_stats(
        config,
        population,
        &cols,
        &[],
        EDGE_CHUNK_ROWS,
        &task.sonata_hooks(),
    )
    .map_err(|e| user_message(&e))
}

/// Read a circuit's nodes, morphologies and components (no edges): what
/// the morphology and ion-channel views need.
pub fn load_cells(config: &Path, root: Option<&Path>, task: &Task) -> Result<CircuitStore, String> {
    let config = match root {
        Some(r) => confined_config(r, config)?,
        None => config.to_path_buf(),
    };
    let opts = ImportOptions {
        edges: false,
        hooks: task.sonata_hooks(),
        ..ImportOptions::default()
    };
    let store = aarnn_sonata::import(&config, &opts).map_err(|e| user_message(&e))?;
    if let Some(r) = root {
        let root = std::fs::canonicalize(r).map_err(|e| e.to_string())?;
        let base = config.parent().map(Path::to_path_buf).unwrap_or_default();
        for rel in store.source_files() {
            let p = base.join(rel);
            if let Ok(c) = std::fs::canonicalize(&p)
                && !c.starts_with(&root)
            {
                return Err(outside(&p));
            }
        }
    }
    Ok(store)
}

/// One stored morphology, its inferred neuron topology and morphometrics.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct MorphRow {
    pub name: String,
    pub format: String,
    pub topology: Option<String>,
    pub metrics: Morphometrics,
}

/// Morphometrics of every stored morphology, by name.
pub fn morph_rows(store: &CircuitStore) -> Vec<MorphRow> {
    let metrics = store.morphometrics();
    let mut format: std::collections::BTreeMap<&str, &str> = Default::default();
    for r in &store.morphologies {
        format.entry(r.name.as_str()).or_insert(r.format.as_str());
    }
    let mut topology: std::collections::BTreeMap<&str, String> = Default::default();
    for t in &store.topologies {
        topology
            .entry(t.morphology.as_str())
            .or_insert_with(|| t.inference.class.name().to_string());
    }
    metrics
        .into_iter()
        .map(|(name, metrics)| MorphRow {
            format: format.get(name.as_str()).copied().unwrap_or("").to_string(),
            topology: topology.get(name.as_str()).cloned(),
            name,
            metrics,
        })
        .collect()
}

/// A stored morphology by name.
pub fn stored_morphology(store: &CircuitStore, name: &str) -> Option<Morphology> {
    store.morphology(name).first().map(|r| r.morphology.clone())
}

/// The ion-channel index of a store.
pub fn channel_index(store: &CircuitStore) -> ChannelIndex {
    aarnn_sonata::channels::index(store)
}

/// The channel index a converted network carries in its labels
/// (`sonata_channels`) and each node's model (`node_attributes.channel_model`,
/// in node_index order).
pub fn channels_from_labels(labels: &Value) -> Option<(ChannelIndex, Vec<Option<usize>>)> {
    let ix: ChannelIndex = serde_json::from_value(labels.get("sonata_channels")?.clone()).ok()?;
    let per_node = match labels.get("node_attributes") {
        Some(Value::Object(cols)) => cols
            .get("channel_model")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| v.as_u64().map(|x| x as usize)).collect())
            .unwrap_or_default(),
        Some(Value::Array(rows)) => rows
            .iter()
            .map(|r| {
                r.get("channel_model")
                    .and_then(Value::as_u64)
                    .map(|x| x as usize)
            })
            .collect(),
        _ => Vec::new(),
    };
    Some((ix, per_node))
}

/// Folder of the library that keeps converted networks (scanned like any
/// other network, so a conversion shows up in the library).
pub const CONVERTED_DIR: &str = "converted";

/// Where a converted network is kept: `<dir>/<circuit>-<hash>.json`, stable
/// for the same circuit and options (a repeat conversion replaces its file).
pub fn converted_path(dir: &Path, config: &Path, opts: &ConvertOptions) -> PathBuf {
    let stem: String = config
        .parent()
        .and_then(Path::file_name)
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "circuit".into())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    let key = format!(
        "{}\n{}",
        config.display(),
        serde_json::to_string(opts).unwrap_or_default()
    );
    // FNV-1a: a file name, not a security boundary.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    dir.join(format!("{stem}-{h:016x}.json"))
}

/// Write a converted network next to the library (`<root>/converted/`),
/// else under the temporary directory; returns the file written.
pub fn save_converted(
    lib_root: Option<&Path>,
    config: &Path,
    opts: &ConvertOptions,
    snapshot_json: &str,
    report: Option<&Value>,
) -> Result<PathBuf, String> {
    let mut dirs = Vec::new();
    if let Some(r) = lib_root.filter(|r| r.is_dir()) {
        dirs.push(r.join(CONVERTED_DIR));
    }
    dirs.push(std::env::temp_dir().join("aarnn-converted"));
    let mut last = String::new();
    for d in dirs {
        let p = converted_path(&d, config, opts);
        let tmp = p.with_extension("json.part");
        match std::fs::create_dir_all(&d)
            .and_then(|_| std::fs::write(&tmp, snapshot_json))
            .and_then(|_| std::fs::rename(&tmp, &p))
        {
            Ok(()) => {
                // The mapping report beside it (body binding, fidelity,
                // gaps): Embody reads it back. Best effort.
                if let Some(r) = report {
                    let rp = report_path(&p);
                    let rtmp = rp.with_extension("json.part");
                    let text = serde_json::to_string_pretty(r).unwrap_or_default();
                    if std::fs::write(&rtmp, text)
                        .and_then(|_| std::fs::rename(&rtmp, &rp))
                        .is_err()
                    {
                        let _ = std::fs::remove_file(&rtmp);
                    }
                }
                return Ok(p);
            }
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                last = format!("{}: {e}", d.display());
            }
        }
    }
    Err(format!("could not save the converted network ({last})"))
}

/// Where the conversion report of a converted snapshot is kept.
pub fn report_path(snapshot: &Path) -> PathBuf {
    snapshot.with_extension(REPORT_SUFFIX.trim_start_matches('.'))
}

/// File-name suffix of conversion reports (skipped by the library scan).
pub const REPORT_SUFFIX: &str = ".report.json";

/// The conversion report saved beside a converted snapshot, if any.
pub fn conversion_report(snapshot: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(report_path(snapshot)).ok()?;
    serde_json::from_str(&text).ok()
}

/// The cell binding a conversion made for a body, from the report saved
/// beside the snapshot (none for networks that are not conversions).
pub fn cell_binding_of(snapshot: &Path) -> Option<super::embody::CellBinding> {
    super::embody::CellBinding::from_report(&conversion_report(snapshot)?["body_binding"])
}

/// The ion-channel index a network snapshot file carries, if any.
pub fn channels_of_snapshot(path: &Path) -> Result<ChannelIndex, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    drop(text);
    channels_from_labels(&v["connectome_labels"])
        .map(|(ix, _)| ix)
        .ok_or_else(|| {
            "this network carries no ion-channel index (convert a SONATA circuit that has its components)"
                .into()
        })
}
