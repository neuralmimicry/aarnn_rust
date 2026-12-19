// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Scientific topology: stable neuron/synapse identities, classes, signs,
//! weights and delays, with their provenance (brief Section 6).
//!
//! Neuron order (generation-bound dense index used by traces): sensory
//! channels, then hidden cells, then outputs. Stable identities are the
//! source's names (`connectome_labels`), carried as strings so large dataset
//! IDs never pass through a float.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{ExplorerError, Result, invalid};
use crate::gnat::{Adjacency, Norm};

pub use aarnn_rust::topology::CoordinateFrame;

pub const TOPOLOGY_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Sensory,
    Hidden,
    Output,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SynClass {
    Chemical,
    Electrical,
    /// A modulatory (metabotropic, partly volume) transmitter's synapse,
    /// kept in the topology but not compiled into the fast weight matrices
    /// (docs/connectome-explorer/data-formats.md, `class = "modulatory"`).
    Modulatory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Neuron {
    pub id: String,
    pub role: Role,
    /// Index within its role (row/column in the native matrices).
    pub dense: u32,
    pub type_name: String,
    pub region: String,
    pub graded: bool,
    pub position: Option<[f64; 3]>,
    /// `procedural` (designed layout), `measured`, `inferred` or `unknown`.
    pub position_kind: String,
    /// The cell's transmitter tag (sparse `transmitter`), when the source
    /// gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transmitter: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Synapse {
    pub id: String,
    /// Global neuron indices.
    pub pre: u32,
    pub post: u32,
    pub class: SynClass,
    pub weight: f64,
    pub delay_ticks: u32,
}

/// What the source supports (brief Section 6: never silently equated).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    /// Exact continuation of a running state (not available for the legacy
    /// runner; D-002).
    ExactResume,
    /// Executable from a declared initial state.
    DeclaredColdStart,
    /// Anatomy only: no dynamics are declared.
    StructuralOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Topology {
    pub schema_version: u32,
    pub source_format: String,
    pub generation: u64,
    pub dt_ms: f64,
    pub neurons: Vec<Neuron>,
    pub synapses: Vec<Synapse>,
    pub capability: Capability,
    /// Versioned modelling assumptions (delay rule, sign rule, ...).
    pub assumptions: Vec<String>,
    /// Model facts that matter for interpretation (plasticity, growth,
    /// neuromodulation switches as declared by the source).
    pub model_flags: BTreeMap<String, Value>,
    pub limitations: Vec<String>,
    /// Physical scale of the neuron positions, when the source records one
    /// (`topo.coordinate_frame` of a snapshot, `units.position` of a sparse
    /// document); positions are kept in the source's own units.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinate_frame: Option<CoordinateFrame>,
}

impl Topology {
    pub fn count(&self, role: Role) -> usize {
        self.neurons.iter().filter(|n| n.role == role).count()
    }

    pub fn index_of(&self, id: &str) -> Option<u32> {
        self.neurons
            .iter()
            .position(|n| n.id == id)
            .map(|i| i as u32)
    }

    /// Global index of (role, dense).
    pub fn global(&self, role: Role, dense: u32) -> u32 {
        let s = self.count(Role::Sensory) as u32;
        let h = self.count(Role::Hidden) as u32;
        match role {
            Role::Sensory => dense,
            Role::Hidden => s + dense,
            Role::Output => s + h + dense,
        }
    }

    pub fn adjacency(&self, norm: Norm) -> Adjacency {
        let chem: Vec<(u32, u32, f64, u32)> = self
            .synapses
            .iter()
            .filter(|s| s.class == SynClass::Chemical)
            .map(|s| (s.pre, s.post, s.weight, s.delay_ticks))
            .collect();
        Adjacency::build(self.neurons.len(), &chem, norm)
    }

    pub fn summary(&self) -> Value {
        let chem = self
            .synapses
            .iter()
            .filter(|s| s.class == SynClass::Chemical);
        let mut v = serde_json::json!({
            "source_format": self.source_format,
            "capability": self.capability,
            "sensory": self.count(Role::Sensory),
            "hidden": self.count(Role::Hidden),
            "outputs": self.count(Role::Output),
            "graded_cells": self.neurons.iter().filter(|n| n.graded).count(),
            "chemical_synapses": chem.clone().count(),
            "excitatory": chem.clone().filter(|s| s.weight > 0.0).count(),
            "inhibitory": chem.filter(|s| s.weight < 0.0).count(),
            "electrical": self.synapses.iter().filter(|s| s.class == SynClass::Electrical).count(),
            "modulatory": self.synapses.iter().filter(|s| s.class == SynClass::Modulatory).count(),
            "assumptions": self.assumptions,
            "limitations": self.limitations,
        });
        if let Some(f) = &self.coordinate_frame {
            v["coordinate_frame"] = serde_json::to_value(f).unwrap_or(Value::Null);
        }
        v
    }
}

pub fn mat(v: &Value, key: &str) -> Result<(usize, usize, Vec<f64>)> {
    let m = &v[key];
    let m = if m.is_array() { &m[0] } else { m };
    if m.is_null() {
        return Ok((0, 0, Vec::new()));
    }
    let rows = m["rows"]
        .as_u64()
        .ok_or_else(|| ExplorerError::InvalidInput(format!("{key}.rows missing")))?
        as usize;
    let cols = m["cols"]
        .as_u64()
        .ok_or_else(|| ExplorerError::InvalidInput(format!("{key}.cols missing")))?
        as usize;
    let data: Vec<f64> = m["data"]
        .as_array()
        .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
        .unwrap_or_default();
    if !data.is_empty() && data.len() != rows * cols {
        return invalid(format!(
            "{key}: {} values for {rows}x{cols} (truncated or corrupt)",
            data.len()
        ));
    }
    Ok((rows, cols, data))
}

fn names(labels: &Value, key: &str, n: usize, prefix: &str) -> Vec<String> {
    let given: Vec<String> = labels[key]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    _ => String::new(),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = Vec::with_capacity(n);
    let mut seen: HashMap<String, u32> = HashMap::new();
    for i in 0..n {
        let base = given
            .get(i)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("{prefix}:{i}"));
        let k = seen.entry(base.clone()).or_insert(0);
        out.push(if *k == 0 {
            base.clone()
        } else {
            format!("{base}#{k}")
        });
        *k += 1;
    }
    out
}

/// Bio parameters of a type name (graded flag and so on).
fn type_bio<'a>(net: &'a Value, type_name: &str) -> Option<&'a Value> {
    net["neuron_types"]
        .as_array()?
        .iter()
        .find(|t| t["name"].as_str() == Some(type_name))
        .map(|t| &t["bio_params"])
}

/// Import a native AARNN snapshot (designed circuit or imported connectome).
pub fn from_native(raw: &str) -> Result<(Topology, Value)> {
    let v: Value = serde_json::from_str(raw)?;
    let t = native_topology(&v, &ValueMatrices::new(&v)?)?;
    Ok((t, v))
}

/// The weight matrices of a native snapshot, as [`native_topology`] reads
/// them: `w_in`, `w_hh_rec`, `w_out` and `w_gap`.
trait Matrices {
    /// (rows, cols); (0, 0) when the matrix is absent.
    fn dims(&self, key: &str) -> (usize, usize);
    /// Every non-zero entry (row, col, value) in row-major order.
    fn nonzero(&self, key: &str, f: &mut dyn FnMut(usize, usize, f64));
}

/// Matrices of a parsed snapshot value.
struct ValueMatrices(BTreeMap<&'static str, (usize, usize, Vec<f64>)>);

impl ValueMatrices {
    fn new(v: &Value) -> Result<Self> {
        let mut m = BTreeMap::new();
        for k in ["w_in", "w_hh_rec", "w_out", "w_gap"] {
            m.insert(k, mat(v, k)?);
        }
        Ok(ValueMatrices(m))
    }
}

impl Matrices for ValueMatrices {
    fn dims(&self, key: &str) -> (usize, usize) {
        self.0.get(key).map(|m| (m.0, m.1)).unwrap_or((0, 0))
    }

    fn nonzero(&self, key: &str, f: &mut dyn FnMut(usize, usize, f64)) {
        if let Some((_, cols, data)) = self.0.get(key) {
            for (k, &w) in data.iter().enumerate() {
                if w != 0.0 {
                    f(k / cols, k % cols, w);
                }
            }
        }
    }
}

/// The topology of a native snapshot: `v` holds its settings, layout and
/// labels (the matrices may be absent from it), `m` its matrices.
fn native_topology(v: &Value, m: &dyn Matrices) -> Result<Topology> {
    let net = &v["net"];
    if !net.is_object() || !v["topo"].is_object() {
        return invalid("not an AARNN network snapshot: missing `net` or `topo`");
    }
    let layers = v["topo"]["layers"].as_array().map(|a| a.len()).unwrap_or(0);
    if layers != 1 || v["w_hh_fwd"].as_array().is_some_and(|a| !a.is_empty()) {
        return Err(ExplorerError::Unsupported(format!(
            "{layers} hidden layers: the explorer lowers single-layer recurrent networks (designed circuits, imported connectomes); multi-layer snapshots are structural-only in this version"
        )));
    }
    let (h_in, s) = m.dims("w_in");
    let (h_r, h_c) = m.dims("w_hh_rec");
    let (o, h_out) = m.dims("w_out");
    let (gr, _) = m.dims("w_gap");
    let cells = v["topo"]["layers"][0]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let h = cells.len();
    if h_in != h || h_r != h || h_c != h || h_out != h || (gr != 0 && gr != h) {
        return invalid(format!(
            "inconsistent hidden size: topo {h}, w_in rows {h_in}, w_hh_rec {h_r}x{h_c}, w_out cols {h_out}, w_gap {gr}"
        ));
    }
    let labels = &v["connectome_labels"];
    let sn = names(labels, "sensory_nodes", s, "sensory");
    let hn = names(labels, "hidden_nodes", h, "hidden");
    let on = names(labels, "output_nodes", o, "output");
    let mut neurons = Vec::with_capacity(s + h + o);
    let sens_nodes = v["topo"]["sensory_nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let out_nodes = v["topo"]["output_nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let base_graded = net["aarnn_bio"]["graded_enabled"]
        .as_bool()
        .unwrap_or(false);
    let mut push = |role: Role, dense: usize, id: &str, node: Option<&Value>| {
        let type_name = node
            .and_then(|n| n["type_name"].as_str())
            .unwrap_or("")
            .to_string();
        let graded = type_bio(net, &type_name)
            .and_then(|b| b["graded_enabled"].as_bool())
            .unwrap_or(base_graded)
            && role != Role::Sensory;
        let pos = node.and_then(|n| Some([n["x"].as_f64()?, n["y"].as_f64()?, n["z"].as_f64()?]));
        neurons.push(Neuron {
            id: id.to_string(),
            role,
            dense: dense as u32,
            type_name,
            region: node
                .and_then(|n| n["region_name"].as_str())
                .unwrap_or("")
                .to_string(),
            graded,
            position: pos,
            position_kind: if labels["schema"].as_str() == Some("aarnn-designed-circuit-v1") {
                "procedural".into()
            } else if pos.is_some() {
                "inferred".into()
            } else {
                "unknown".into()
            },
            transmitter: None,
        });
    };
    for (i, id) in sn.iter().enumerate() {
        push(Role::Sensory, i, id, sens_nodes.get(i));
    }
    for (i, id) in hn.iter().enumerate() {
        push(Role::Hidden, i, id, cells.get(i));
    }
    for (i, id) in on.iter().enumerate() {
        push(Role::Output, i, id, out_nodes.get(i));
    }
    let use_delays = net["use_aarnn_delays"].as_bool().unwrap_or(false);
    let use_morph = net["use_morphology"].as_bool().unwrap_or(false);
    let mut limitations = Vec::new();
    if use_delays {
        limitations.push(
            "use_aarnn_delays = true: per-synapse distance delays are not reproduced by the explorer's delay rule; GNAT timing for this source is approximate".to_string(),
        );
    }
    let (s32, h32) = (s as u32, h as u32);
    let mut synapses = Vec::new();
    let mut add = |pre: u32, post: u32, w: f64, d: u32, class: SynClass, ids: (&str, &str)| {
        synapses.push(Synapse {
            id: format!(
                "{}->{}{}",
                ids.0,
                ids.1,
                if class == SynClass::Electrical {
                    ":gap"
                } else {
                    ""
                }
            ),
            pre,
            post,
            class,
            weight: w,
            delay_ticks: d,
        });
    };
    // Delay rule `legacy-runner-stage-delay-v1` (runner.rs: hist_len = 1
    // without use_aarnn_delays): sensory->hidden 0 ticks (same step, earlier
    // stage), hidden->hidden 1 tick, hidden->output 0 ticks.
    m.nonzero("w_in", &mut |j, i, w| {
        add(
            i as u32,
            s32 + j as u32,
            w,
            0,
            SynClass::Chemical,
            (&sn[i], &hn[j]),
        )
    });
    m.nonzero("w_hh_rec", &mut |post, pre, w| {
        add(
            s32 + pre as u32,
            s32 + post as u32,
            w,
            1,
            SynClass::Chemical,
            (&hn[pre], &hn[post]),
        )
    });
    m.nonzero("w_out", &mut |k, j, w| {
        add(
            s32 + j as u32,
            s32 + h32 + k as u32,
            w,
            0,
            SynClass::Chemical,
            (&hn[j], &on[k]),
        )
    });
    if gr == h {
        m.nonzero("w_gap", &mut |a, b, g| {
            if b > a && b < h {
                add(
                    s32 + a as u32,
                    s32 + b as u32,
                    g,
                    0,
                    SynClass::Electrical,
                    (&hn[a], &hn[b]),
                )
            }
        });
    }
    let coordinate_frame = match &v["topo"]["coordinate_frame"] {
        Value::Null => None,
        f => Some(
            serde_json::from_value::<CoordinateFrame>(f.clone())
                .map_err(|e| ExplorerError::InvalidInput(format!("topo.coordinate_frame: {e}")))?,
        ),
    };
    let mut model_flags = BTreeMap::new();
    for k in [
        "aarnn_plasticity_enabled",
        "growth_enabled",
        "morpho_growth_enabled",
        "use_morphology",
        "use_aarnn_delays",
        "aarnn_neuromod_transmission_enabled",
        "aarnn_neuromod_env_enabled",
        "neuromodulation_enabled",
        "max_total_neurons",
        "aarnn_layer_depth",
    ] {
        model_flags.insert(
            k.to_string(),
            net.get(k)
                .cloned()
                .unwrap_or(Value::String("default".into())),
        );
    }
    if v["runtime_state"].is_object() {
        limitations.push(
            "runtime_state present: the legacy runner does not persist every transient (graded output phase, STP release history, neuromodulator EMAs), so continuation is declared-cold-start, not exact-resume".into(),
        );
    }
    let topo = Topology {
        schema_version: TOPOLOGY_SCHEMA,
        source_format: "aarnn-native-snapshot".into(),
        generation: 1,
        dt_ms: 1.0,
        neurons,
        synapses,
        capability: Capability::DeclaredColdStart,
        assumptions: vec![
            "delay rule legacy-runner-stage-delay-v1: sensory->hidden 0, hidden->hidden 1, hidden->output 0 ticks; same-step order by stage microstep (sensory 0, hidden 1, output 2)".into(),
            format!("use_morphology = {use_morph}, use_aarnn_delays = {use_delays} as declared by the source"),
            "weights are the source's native units (runner current scale)".into(),
        ],
        model_flags,
        limitations,
        coordinate_frame,
    };
    Ok(topo)
}

// ---------------------------------------------------------------------------
// Sparse interchange `aarnn-explorer-sparse-v1` (docs/connectome-explorer/data-formats.md)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SparseDataset {
    pub name: String,
    pub version: String,
    pub specimen: String,
    pub coverage: String,
    pub licence: String,
    #[serde(default)]
    pub source_files: Vec<SparseFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SparseFile {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SparseDynamics {
    /// Bio-parameter overrides per cell type (AARNN `bio_params` keys).
    pub cell_types: BTreeMap<String, BTreeMap<String, Value>>,
    /// `explicit-weight` (edges carry `weight`) or `count-sign-scale`
    /// (weight = count x sign x scale; sign must be known).
    pub weight_conversion: String,
    #[serde(default)]
    pub scale: Option<f64>,
    /// Version label of the assumption set, stored in every result.
    pub assumption_version: String,
    /// Network-level settings (NetworkConfig fields). Unless overridden, a
    /// compiled network has neuromodulator transmission and environmental
    /// drive off: an imported wiring diagram declares no modulator biology.
    #[serde(default)]
    pub net_overrides: BTreeMap<String, Value>,
}

/// Import budgets of `explorer import --format sparse`: large enough for a
/// complete fly connectome (BANC 188,508, male CNS 211,577 neurons). They
/// are checked while the document is read: the reader stops at the first
/// neuron or edge past a budget.
pub const IMPORT_MAX_NEURONS: usize = 1_000_000;
pub const IMPORT_MAX_EDGES: usize = 200_000_000;

/// Largest dense native snapshot compiled from a sparse document, in
/// [`dense_snapshot_bytes`] (about 8,190 hidden cells). The native runner's
/// matrices are dense (hidden x hidden f64) until row-sparse runner storage
/// lands; past this the topology is imported complete but structural-only,
/// with the reason in its limitations.
///
/// Calibrated from measured peaks (synthetic networks of 2,000, 4,000 and
/// 8,000 hidden cells, 10 recurrent inputs per cell, one gap per 4 cells).
/// The import itself streams the matrices, so its peak no longer depends on
/// the dense size (22, 33, 55 MB; the old value-tree compile took 0.90 GB,
/// 3.5 GB and was killed at a 12 GiB cap). What binds is reading the
/// snapshot back as one JSON value, which every analysis, lesion and
/// optimisation step does: 6.5 x [`dense_snapshot_bytes`] (0.43, 1.67,
/// 6.66 GB), so this limit keeps that near 7 GB. The written snapshot is
/// 0.63 x the dense size, so at the limit it stays within the store's
/// whole-object read ([`crate::store::MAX_OBJECT_BYTES`]).
pub const DENSE_SNAPSHOT_MAX_BYTES: u64 = 1 << 30;

/// Dense matrix bytes of a compiled snapshot (`w_in`, `w_hh_rec`, `w_gap`
/// and `w_out` as f64), the size measure of [`DENSE_SNAPSHOT_MAX_BYTES`].
pub fn dense_snapshot_bytes(t: &Topology) -> u64 {
    let (s, h, o) = (
        t.count(Role::Sensory) as u64,
        t.count(Role::Hidden) as u64,
        t.count(Role::Output) as u64,
    );
    8 * (h * s + 2 * h * h + o * h)
}

/// A parsed sparse document: its topology and, when it is executable, the
/// compiled native snapshot (streamed by [`NativeSnapshot::write_json`]).
pub struct SparseImport {
    pub topology: Topology,
    pub snapshot: Option<NativeSnapshot>,
}

/// Parse and validate a sparse interchange document. Returns the topology
/// (structural-only unless `dynamics` is present) and, with dynamics, an
/// executable native snapshot compiled from it (small documents and tests;
/// `explorer import` streams with [`read_sparse`]).
pub fn from_sparse(
    raw: &str,
    max_neurons: usize,
    max_edges: usize,
) -> Result<(Topology, Option<Value>)> {
    let imp = read_sparse(raw.as_bytes(), max_neurons, max_edges)?;
    let snap = imp.snapshot.as_ref().map(|s| s.to_value()).transpose()?;
    Ok((imp.topology, snap))
}

/// Read a sparse interchange document from a stream. The document is never
/// held as one JSON value: each neuron and edge is parsed, checked against
/// the budgets and reduced as it is read, so memory follows the network
/// (about 0.2 KB per edge for a 13.6 M-edge connectome), not the file.
pub fn read_sparse<R: std::io::Read>(
    r: R,
    max_neurons: usize,
    max_edges: usize,
) -> Result<SparseImport> {
    let mut st = SparseReader {
        max_neurons,
        max_edges,
        ..Default::default()
    };
    let mut de = serde_json::Deserializer::from_reader(r);
    let parsed = serde::Deserializer::deserialize_map(&mut de, &mut st).and_then(|()| de.end());
    if let Some(e) = st.fail.take() {
        return Err(e);
    }
    parsed?;
    st.finish()
}

fn id_of(x: &Value) -> Option<String> {
    match x {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.is_u64() || n.is_i64() => Some(n.to_string()),
        _ => None,
    }
}

/// An edge as read, before its ends are resolved and its weight converted
/// (the neurons or the dynamics may come later in the document).
struct PendingEdge {
    pre: End,
    post: End,
    class: SynClass,
    weight: Option<f64>,
    count: Option<f64>,
    sign: Option<i64>,
    delay: u32,
}

enum End {
    Index(u32),
    Id(Box<str>),
}

struct NeuronTable {
    neurons: Vec<Neuron>,
    index: HashMap<String, u32>,
}

/// Streaming state of [`read_sparse`].
#[derive(Default)]
struct SparseReader {
    max_neurons: usize,
    max_edges: usize,
    seen: std::collections::BTreeSet<String>,
    unknown_key: Option<String>,
    schema: Value,
    dataset: Value,
    units: Value,
    dynamics: Value,
    neurons: Option<NeuronTable>,
    edges: Option<Vec<PendingEdge>>,
    /// The typed error that stopped the reader (returned instead of the
    /// serde error that carried it out of the parser).
    fail: Option<ExplorerError>,
}

impl SparseReader {
    fn abort<E: serde::de::Error>(&mut self, e: ExplorerError) -> E {
        let msg = e.to_string();
        self.fail.get_or_insert(e);
        E::custom(msg)
    }

    fn budget(&self, what: &str) -> ExplorerError {
        ExplorerError::Budget(format!(
            "{what} exceed the import budget ({} neurons / {} edges); stopped while reading",
            self.max_neurons, self.max_edges
        ))
    }

    fn neuron(k: usize, n: &Value, seen: &mut HashSet<String>) -> Result<Neuron> {
        let id = id_of(&n["id"]).ok_or_else(|| {
            ExplorerError::InvalidInput(format!("neurons[{k}].id must be a string or integer"))
        })?;
        if n["id"].is_f64() {
            return invalid(format!(
                "neurons[{k}].id is a float: IDs must be integers or strings"
            ));
        }
        let role = match n["role"].as_str() {
            Some("sensory") => Role::Sensory,
            Some("hidden") => Role::Hidden,
            Some("output") => Role::Output,
            r => {
                return invalid(format!(
                    "neurons[{k}].role = {r:?}: sensory, hidden or output"
                ));
            }
        };
        if !seen.insert(id.clone()) {
            return invalid(format!("duplicate neuron id {id}"));
        }
        let pos = n["position"].as_array().and_then(|a| {
            Some([
                a.first()?.as_f64()?,
                a.get(1)?.as_f64()?,
                a.get(2)?.as_f64()?,
            ])
        });
        Ok(Neuron {
            id,
            role,
            dense: 0,
            type_name: n["type"].as_str().unwrap_or("").to_string(),
            region: n["region"].as_str().unwrap_or("").to_string(),
            graded: false,
            position: pos,
            position_kind: n["position_kind"]
                .as_str()
                .unwrap_or(if pos.is_some() { "measured" } else { "unknown" })
                .to_string(),
            transmitter: n["transmitter"].as_str().map(str::to_string),
        })
    }

    fn edge(k: usize, e: &Value, table: Option<&NeuronTable>) -> Result<PendingEdge> {
        let unknown =
            || ExplorerError::InvalidInput(format!("edges[{k}]: unknown pre/post neuron"));
        let end = |x: &Value| -> Result<End> {
            let id = id_of(x).ok_or_else(unknown)?;
            match table {
                Some(t) => t.index.get(&id).map(|&i| End::Index(i)).ok_or_else(unknown),
                None => Ok(End::Id(id.into_boxed_str())),
            }
        };
        let (pre, post) = (end(&e["pre"])?, end(&e["post"])?);
        let class = match e["class"].as_str().unwrap_or("chemical") {
            "chemical" => SynClass::Chemical,
            "electrical" => SynClass::Electrical,
            "modulatory" => SynClass::Modulatory,
            c => return invalid(format!("edges[{k}].class = {c:?}")),
        };
        Ok(PendingEdge {
            pre,
            post,
            class,
            weight: e["weight"].as_f64(),
            count: e["count"].as_f64(),
            sign: e["sign"].as_i64(),
            delay: e["delay_ticks"].as_u64().map(|d| d as u32).unwrap_or(1),
        })
    }

    /// Validate what was read and build the topology (and the snapshot).
    fn finish(mut self) -> Result<SparseImport> {
        if self.schema.as_str() != Some("aarnn-explorer-sparse-v1") {
            return Err(ExplorerError::Unsupported(format!(
                "sparse schema {:?} (expected \"aarnn-explorer-sparse-v1\")",
                self.schema
            )));
        }
        if let Some(k) = &self.unknown_key {
            return invalid(format!("sparse: unknown top-level field {k:?}"));
        }
        let dataset: SparseDataset = serde_json::from_value(self.dataset.take())
            .map_err(|e| ExplorerError::InvalidInput(format!("sparse dataset manifest: {e}")))?;
        let wu = self.units["weight"]
            .as_str()
            .ok_or_else(|| ExplorerError::InvalidInput("units.weight is required".into()))?
            .to_string();
        let du = self.units["delay"]
            .as_str()
            .ok_or_else(|| ExplorerError::InvalidInput("units.delay is required".into()))?;
        if du != "ticks" {
            return invalid(format!(
                "units.delay = {du:?}: only \"ticks\" (1 ms) is supported"
            ));
        }
        let position_um = match &self.units["position"] {
            Value::Null => None,
            Value::String(u) if u == "nm" => Some(("nm", 0.001)),
            Value::String(u) if u == "um" => Some(("um", 1.0)),
            u => {
                return invalid(format!(
                    "units.position = {u}: \"nm\" or \"um\" (or absent: no stated scale)"
                ));
            }
        };
        let table = self
            .neurons
            .take()
            .ok_or_else(|| ExplorerError::InvalidInput("neurons[] is required".into()))?;
        let pending = self
            .edges
            .take()
            .ok_or_else(|| ExplorerError::InvalidInput("edges[] is required".into()))?;
        let dynamics: Option<SparseDynamics> = if self.dynamics.is_null() {
            None
        } else {
            Some(
                serde_json::from_value(self.dynamics.take())
                    .map_err(|e| ExplorerError::InvalidInput(format!("dynamics: {e}")))?,
            )
        };
        let conversion = dynamics.as_ref().map(|d| d.weight_conversion.as_str());
        let scale = dynamics.as_ref().and_then(|d| d.scale).unwrap_or(1.0);
        let NeuronTable { neurons, index } = table;
        let mut synapses = Vec::with_capacity(pending.len());
        let mut unknown_weights = 0usize;
        let mut unknown_signs = 0usize;
        let mut modulatory = 0usize;
        let mut modulatory_unknown = 0usize;
        for (k, e) in pending.into_iter().enumerate() {
            let resolve = |x: End| match x {
                End::Index(i) => Some(i),
                End::Id(id) => index.get(&*id).copied(),
            };
            let (Some(pre), Some(post)) = (resolve(e.pre), resolve(e.post)) else {
                return invalid(format!("edges[{k}]: unknown pre/post neuron"));
            };
            let weight = match (e.weight, conversion) {
                (Some(w), _) => Some(w),
                // A modulatory edge has no fast sign: its weight is the
                // unsigned release strength count x scale.
                (None, Some("count-sign-scale")) if e.class == SynClass::Modulatory => {
                    e.count.map(|c| c * scale)
                }
                (None, Some("count-sign-scale")) => match (e.count, e.sign) {
                    (Some(c), Some(sg)) if sg == 1 || sg == -1 => Some(c * sg as f64 * scale),
                    (Some(_), _) => {
                        unknown_signs += 1;
                        None
                    }
                    _ => None,
                },
                _ => None,
            };
            if e.class == SynClass::Modulatory {
                modulatory += 1;
                if weight.is_none() {
                    modulatory_unknown += 1;
                }
            } else if weight.is_none() {
                unknown_weights += 1;
            }
            let (pr, po) = (neurons[pre as usize].role, neurons[post as usize].role);
            if pr == Role::Output || po == Role::Sensory {
                return invalid(format!(
                    "edges[{k}]: {pr:?} -> {po:?} is not a feed-forward/recurrent edge"
                ));
            }
            synapses.push(Synapse {
                id: format!(
                    "{}->{}{}",
                    neurons[pre as usize].id,
                    neurons[post as usize].id,
                    if e.class == SynClass::Modulatory {
                        ":mod"
                    } else {
                        ""
                    }
                ),
                pre,
                post,
                class: e.class,
                weight: weight.unwrap_or(f64::NAN),
                delay_ticks: e.delay,
            });
        }
        drop(index);
        let mut limitations = vec![format!(
            "dataset {} {} ({}, coverage {}), licence {}",
            dataset.name, dataset.version, dataset.specimen, dataset.coverage, dataset.licence
        )];
        if unknown_weights > 0 {
            limitations.push(format!("{unknown_weights} edges have unknown weights ({unknown_signs} with unknown sign): kept as unknown (NaN), excluded from GNAT edges"));
        }
        if modulatory > 0 {
            limitations.push(format!(
                "{modulatory} modulatory synapses (class modulatory{}): kept in the topology, \
                 not compiled into the fast weight matrices and not GNAT edges; the native \
                 runner has no per-synapse modulator release (data-formats.md, modulatory \
                 transmission)",
                if modulatory_unknown > 0 {
                    format!(", {modulatory_unknown} without a strength")
                } else {
                    String::new()
                }
            ));
        }
        let executable = dynamics.is_some() && unknown_weights == 0;
        let mut topo = Topology {
            schema_version: TOPOLOGY_SCHEMA,
            source_format: "aarnn-explorer-sparse-v1".into(),
            generation: 1,
            dt_ms: 1.0,
            neurons,
            synapses,
            capability: if executable {
                Capability::DeclaredColdStart
            } else {
                Capability::StructuralOnly
            },
            assumptions: vec![
                format!("weight units: {wu}"),
                "delay units: ticks (1 ms)".into(),
            ],
            model_flags: BTreeMap::new(),
            limitations,
            coordinate_frame: None,
        };
        if let Some((units, um_per_unit)) = position_um {
            let measured = topo.neurons.iter().filter(|n| n.position.is_some()).count() as u64;
            topo.coordinate_frame = Some(CoordinateFrame {
                units: units.into(),
                um_per_unit,
                source_space: format!(
                    "{} {} positions as supplied ({units})",
                    dataset.name, dataset.version
                ),
                method: "source coordinates, not rescaled".into(),
                measured_cells: measured,
                out_of_bounds_cells: topo
                    .neurons
                    .iter()
                    .filter(|n| n.position_kind == "out_of_bounds")
                    .count() as u64,
                imputation: "none: a neuron without a position has none".into(),
                ..CoordinateFrame::default()
            });
        }
        let dense = dense_snapshot_bytes(&topo);
        let snapshot = match (&dynamics, executable) {
            (Some(_), true) if dense > DENSE_SNAPSHOT_MAX_BYTES => {
                topo.capability = Capability::StructuralOnly;
                topo.limitations.push(format!(
                    "not compiled to a native snapshot: {} hidden cells need {:.1} GB of dense \
                     matrices (limit {:.1} GB); the native runner has no row-sparse weight storage \
                     in this build. Every neuron and synapse is in the topology.",
                    topo.count(Role::Hidden),
                    dense as f64 / 1e9,
                    DENSE_SNAPSHOT_MAX_BYTES as f64 / 1e9
                ));
                None
            }
            (Some(d), true) => {
                topo.assumptions.push(format!(
                    "dynamics {}: weight conversion {} (scale {:?}); declared cold start",
                    d.assumption_version, d.weight_conversion, d.scale
                ));
                Some(compile(&topo, d)?)
            }
            (Some(_), false) => {
                topo.limitations
                    .push("dynamics declared but some weights are unknown: structural-only".into());
                None
            }
            _ => None,
        };
        let Some(snap) = snapshot else {
            return Ok(SparseImport {
                topology: topo,
                snapshot: None,
            });
        };
        // Re-derive the topology from the compiled matrices so the executed
        // stage delays (not the dataset's declared ones) are what analyses
        // use.
        let mut compiled = snap.topology()?;
        compiled.source_format = topo.source_format.clone();
        compiled.assumptions.extend(topo.assumptions.clone());
        compiled.limitations.extend(topo.limitations.clone());
        compiled.limitations.push(
            "compiled to the legacy runner: declared per-edge delays are replaced by the stage delay rule (hidden->hidden 1 tick)".into(),
        );
        let by_id: HashMap<&str, &Neuron> =
            topo.neurons.iter().map(|n| (n.id.as_str(), n)).collect();
        for n in compiled.neurons.iter_mut() {
            if let Some(src) = by_id.get(n.id.as_str()) {
                n.position_kind = src.position_kind.clone();
                n.position = src.position;
                n.transmitter = src.transmitter.clone();
            }
        }
        // Modulatory synapses have no native slot: carried over unchanged
        // (the compiled neuron order is the declared role order).
        compiled.synapses.extend(
            topo.synapses
                .iter()
                .filter(|s| s.class == SynClass::Modulatory)
                .cloned(),
        );
        Ok(SparseImport {
            topology: compiled,
            snapshot: Some(snap),
        })
    }
}

impl<'de> serde::de::Visitor<'de> for &mut SparseReader {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("an aarnn-explorer-sparse-v1 document (a JSON object)")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            if !self.seen.insert(key.clone()) {
                return Err(self.abort(ExplorerError::InvalidInput(format!(
                    "sparse: duplicate top-level field {key:?}"
                ))));
            }
            match key.as_str() {
                "schema" => self.schema = map.next_value()?,
                "dataset" => self.dataset = map.next_value()?,
                "units" => self.units = map.next_value()?,
                "dynamics" => self.dynamics = map.next_value()?,
                "neurons" => map.next_value_seed(NeuronsSeed(&mut *self))?,
                "edges" => map.next_value_seed(EdgesSeed(&mut *self))?,
                _ => {
                    if self.unknown_key.is_none() {
                        self.unknown_key = Some(key.clone());
                    }
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

struct NeuronsSeed<'a>(&'a mut SparseReader);

impl<'de> serde::de::DeserializeSeed<'de> for NeuronsSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for NeuronsSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("neurons[], an array of neuron objects")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<(), A::Error> {
        let st = self.0;
        let mut neurons: Vec<Neuron> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        while let Some(n) = seq.next_element::<Value>()? {
            if neurons.len() >= st.max_neurons {
                let e = st.budget(&format!("more than {} neurons", st.max_neurons));
                return Err(st.abort(e));
            }
            match SparseReader::neuron(neurons.len(), &n, &mut seen) {
                Ok(x) => neurons.push(x),
                Err(e) => return Err(st.abort(e)),
            }
        }
        drop(seen);
        // Generation-bound order: sensory, hidden, output (stable).
        neurons.sort_by_key(|n| n.role);
        let mut dense: BTreeMap<Role, u32> = BTreeMap::new();
        let mut index = HashMap::with_capacity(neurons.len());
        for (i, n) in neurons.iter_mut().enumerate() {
            let d = dense.entry(n.role).or_insert(0);
            n.dense = *d;
            *d += 1;
            index.insert(n.id.clone(), i as u32);
        }
        st.neurons = Some(NeuronTable { neurons, index });
        Ok(())
    }
}

struct EdgesSeed<'a>(&'a mut SparseReader);

impl<'de> serde::de::DeserializeSeed<'de> for EdgesSeed<'_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for EdgesSeed<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("edges[], an array of edge objects")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<(), A::Error> {
        let st = self.0;
        let mut edges: Vec<PendingEdge> = Vec::new();
        while let Some(e) = seq.next_element::<Value>()? {
            if edges.len() >= st.max_edges {
                let e = st.budget(&format!("more than {} edges", st.max_edges));
                return Err(st.abort(e));
            }
            match SparseReader::edge(edges.len(), &e, st.neurons.as_ref()) {
                Ok(x) => edges.push(x),
                Err(e) => return Err(st.abort(e)),
            }
        }
        st.edges = Some(edges);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Compiled native snapshot
// ---------------------------------------------------------------------------

/// A weight matrix as sorted rows (row-major; entries of one cell summed in
/// topology order, starting from 0.0, exactly as a dense accumulation).
struct RowMatrix {
    rows: usize,
    cols: usize,
    start: Vec<usize>,
    col: Vec<u32>,
    val: Vec<f64>,
}

impl RowMatrix {
    fn build(rows: usize, cols: usize, mut e: Vec<(u32, u32, f64)>) -> Self {
        // Stable: entries of one cell keep their topology order.
        e.sort_by_key(|x| (x.0, x.1));
        let mut m = RowMatrix {
            rows,
            cols,
            start: Vec::with_capacity(rows + 1),
            col: Vec::with_capacity(e.len()),
            val: Vec::with_capacity(e.len()),
        };
        m.start.push(0);
        let mut row = 0usize;
        let mut last: Option<(u32, u32)> = None;
        for (r, c, w) in e {
            if last == Some((r, c)) {
                *m.val.last_mut().expect("entry") += w;
                continue;
            }
            while row < r as usize {
                m.start.push(m.col.len());
                row += 1;
            }
            m.col.push(c);
            m.val.push(0.0 + w);
            last = Some((r, c));
        }
        while row < rows {
            m.start.push(m.col.len());
            row += 1;
        }
        m
    }

    /// The value at every position, row-major (`0.0` where absent).
    fn dense(&self, f: &mut dyn FnMut(f64) -> Result<()>) -> Result<()> {
        for r in 0..self.rows {
            let (mut k, end) = (self.start[r], self.start[r + 1]);
            for c in 0..self.cols {
                let x = if k < end && self.col[k] as usize == c {
                    k += 1;
                    self.val[k - 1]
                } else {
                    0.0
                };
                f(x)?;
            }
        }
        Ok(())
    }

    /// The dense JSON value (`bin`: the presence pattern), built directly
    /// from the stored doubles: small networks and tests.
    fn to_value(&self, bin: bool) -> Value {
        let mut d = Vec::with_capacity(self.rows * self.cols);
        let _ = self.dense(&mut |x| {
            d.push(if bin {
                Value::from(u32::from(x != 0.0))
            } else {
                Value::from(x)
            });
            Ok(())
        });
        serde_json::json!({"rows": self.rows, "cols": self.cols, "data": d})
    }

    fn nonzero(&self, f: &mut dyn FnMut(usize, usize, f64)) {
        for r in 0..self.rows {
            for k in self.start[r]..self.start[r + 1] {
                if self.val[k] != 0.0 {
                    f(r, self.col[k] as usize, self.val[k]);
                }
            }
        }
    }

    /// `{"rows":R,"cols":C,"data":[R*C]}`, the dense form, written row by
    /// row (`bin`: the u32 presence pattern), byte for byte what serialising
    /// the equivalent JSON value writes.
    fn write(&self, w: &mut dyn std::io::Write, bin: bool) -> Result<()> {
        let mut m = serde_json::Map::new();
        m.insert("rows".into(), self.rows.into());
        m.insert("cols".into(), self.cols.into());
        m.insert("data".into(), Value::Null);
        w.write_all(b"{")?;
        for (i, (k, v)) in m.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut *w, k)?;
            w.write_all(b":")?;
            if k != "data" {
                serde_json::to_writer(&mut *w, v)?;
                continue;
            }
            w.write_all(b"[")?;
            let mut first = true;
            self.dense(&mut |x| {
                if !first {
                    w.write_all(b",")?;
                }
                first = false;
                if bin {
                    w.write_all(if x != 0.0 { b"1" } else { b"0" })?;
                } else if x == 0.0 && x.is_sign_positive() {
                    w.write_all(b"0.0")?;
                } else {
                    serde_json::to_writer(&mut *w, &Value::from(x))?;
                }
                Ok(())
            })?;
            w.write_all(b"]")?;
        }
        w.write_all(b"}")?;
        Ok(())
    }
}

/// A native single-layer snapshot compiled from a sparse document. Its
/// matrices are kept as sorted rows and written densely straight to the
/// output, so compiling and storing it never builds a JSON value tree of
/// the matrices (`32 B` per entry): the peak is the rows plus the writer's
/// buffer.
pub struct NativeSnapshot {
    /// Every top-level field, in output order; the matrix fields are
    /// placeholders that [`NativeSnapshot::write_json`] fills.
    head: Value,
    w_in: RowMatrix,
    w_rec: RowMatrix,
    w_out: RowMatrix,
    w_gap: Option<RowMatrix>,
}

impl NativeSnapshot {
    /// Write the snapshot: the same bytes as serialising the equivalent
    /// JSON value ([`NativeSnapshot::to_value`]).
    pub fn write_json<W: std::io::Write>(&self, mut w: W) -> Result<()> {
        let head = self
            .head
            .as_object()
            .ok_or_else(|| ExplorerError::Internal("snapshot head is not an object".into()))?;
        w.write_all(b"{")?;
        for (i, (k, v)) in head.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            serde_json::to_writer(&mut w, k)?;
            w.write_all(b":")?;
            let one = |w: &mut W, m: &RowMatrix, bin: bool| -> Result<()> {
                w.write_all(b"[")?;
                m.write(w, bin)?;
                w.write_all(b"]")?;
                Ok(())
            };
            match k.as_str() {
                "w_in" => self.w_in.write(&mut w, false)?,
                "p_in" => self.w_in.write(&mut w, true)?,
                "w_hh_rec" => one(&mut w, &self.w_rec, false)?,
                "p_rec" => one(&mut w, &self.w_rec, true)?,
                "w_out" => self.w_out.write(&mut w, false)?,
                "p_out" => self.w_out.write(&mut w, true)?,
                "w_gap" => match &self.w_gap {
                    Some(g) => one(&mut w, g, false)?,
                    None => w.write_all(b"[]")?,
                },
                _ => serde_json::to_writer(&mut w, v)?,
            }
        }
        w.write_all(b"}")?;
        Ok(())
    }

    /// The snapshot as one JSON value, built from the stored doubles (small
    /// networks and tests): serialising it gives the bytes
    /// [`NativeSnapshot::write_json`] writes.
    pub fn to_value(&self) -> Result<Value> {
        let mut v = self.head.clone();
        let head = v
            .as_object_mut()
            .ok_or_else(|| ExplorerError::Internal("snapshot head is not an object".into()))?;
        head.insert("w_in".into(), self.w_in.to_value(false));
        head.insert("p_in".into(), self.w_in.to_value(true));
        head.insert(
            "w_hh_rec".into(),
            Value::Array(vec![self.w_rec.to_value(false)]),
        );
        head.insert(
            "p_rec".into(),
            Value::Array(vec![self.w_rec.to_value(true)]),
        );
        head.insert("w_out".into(), self.w_out.to_value(false));
        head.insert("p_out".into(), self.w_out.to_value(true));
        let gap = self.w_gap.iter().map(|g| g.to_value(false)).collect();
        head.insert("w_gap".into(), Value::Array(gap));
        Ok(v)
    }

    /// The topology of the compiled snapshot: what [`from_native`] reads
    /// back from its written form. Every value is taken as the parser reads
    /// the written text (serde_json's default float parsing is best-effort,
    /// not always the exact inverse of its printing), so the stored
    /// topology is the one every reader of the snapshot sees.
    pub fn topology(&self) -> Result<Topology> {
        let head: Value = serde_json::from_str(&self.head.to_string())?;
        native_topology(&head, &AsWritten(self))
    }

    fn matrix(&self, key: &str) -> Option<&RowMatrix> {
        match key {
            "w_in" => Some(&self.w_in),
            "w_hh_rec" => Some(&self.w_rec),
            "w_out" => Some(&self.w_out),
            "w_gap" => self.w_gap.as_ref(),
            _ => None,
        }
    }
}

/// A compiled snapshot's matrices as a reader of its written text sees
/// them.
struct AsWritten<'a>(&'a NativeSnapshot);

impl Matrices for AsWritten<'_> {
    fn dims(&self, key: &str) -> (usize, usize) {
        self.0.dims(key)
    }

    fn nonzero(&self, key: &str, f: &mut dyn FnMut(usize, usize, f64)) {
        self.0.nonzero(key, &mut |r, c, x| {
            let y = serde_json::to_string(&x)
                .ok()
                .and_then(|t| serde_json::from_str::<f64>(&t).ok())
                .unwrap_or(x);
            if y != 0.0 {
                f(r, c, y);
            }
        });
    }
}

impl Matrices for NativeSnapshot {
    fn dims(&self, key: &str) -> (usize, usize) {
        self.matrix(key).map(|m| (m.rows, m.cols)).unwrap_or((0, 0))
    }

    fn nonzero(&self, key: &str, f: &mut dyn FnMut(usize, usize, f64)) {
        if let Some(m) = self.matrix(key) {
            m.nonzero(f);
        }
    }
}

/// Compile a topology with declared dynamics into a native single-layer
/// AARNN snapshot value (the designed-circuit layout of
/// `scripts/aarnn_circuit.py`). Builds the whole JSON value: small networks
/// and tests; [`compile`] streams.
pub fn compile_native(t: &Topology, d: &SparseDynamics) -> Result<Value> {
    compile(t, d)?.to_value()
}

/// Compile a topology with declared dynamics into a native single-layer
/// AARNN snapshot (the designed-circuit layout of
/// `scripts/aarnn_circuit.py`). Modulatory synapses have no native slot and
/// are left out of the matrices.
pub fn compile(t: &Topology, d: &SparseDynamics) -> Result<NativeSnapshot> {
    let base = serde_json::to_value(aarnn_rust::config::NetworkConfig::default())
        .map_err(|e| ExplorerError::Internal(format!("default config: {e}")))?;
    let by_role = |r: Role| {
        t.neurons
            .iter()
            .filter(move |n| n.role == r)
            .collect::<Vec<_>>()
    };
    let (sens, hid, out) = (
        by_role(Role::Sensory),
        by_role(Role::Hidden),
        by_role(Role::Output),
    );
    let (s, h, o) = (sens.len(), hid.len(), out.len());
    if h == 0 || s == 0 || o == 0 {
        return invalid(
            "an executable network needs at least one sensory, hidden and output neuron",
        );
    }
    let mut net = base;
    let set = |net: &mut Value, k: &str, v: Value| {
        net[k] = v;
    };
    set(&mut net, "num_sensory_neurons", s.into());
    set(&mut net, "num_hidden_layers", 1.into());
    set(&mut net, "num_hidden_per_layer_initial", h.into());
    set(&mut net, "num_output_neurons", o.into());
    set(&mut net, "max_total_neurons", (h + o).into());
    for (k, v) in [
        ("growth_enabled", false),
        ("morpho_growth_enabled", false),
        ("use_morphology", false),
        ("use_aarnn_delays", false),
        ("aarnn_plasticity_enabled", false),
        ("sleep_enabled", false),
        ("io_channels_are_biological", false),
    ] {
        set(&mut net, k, v.into());
    }
    set(&mut net, "max_layers", 1.into());
    set(&mut net, "development_stage_mode", "manual".into());
    // The designed-circuit overrides of scripts/aarnn_circuit.py::_net: whole-
    // network subsystems that would otherwise rewire, rescale or drive the
    // declared circuit (import rewiring, synaptic-energy randomness, ambient
    // energy, rhythms, sleep, volume transmission, scaling, myelination).
    for (k, v) in [
        ("development_pruning_interval_ms", json_f(1.0e12)),
        ("new_edge_prob", json_f(0.0)),
        ("aarnn_layer_depth", Value::from(0)),
        ("world_model_enabled", Value::Bool(false)),
        ("theta_rhythm_enabled", Value::Bool(false)),
        ("thalamic_gating_enabled", Value::Bool(false)),
        ("aarnn_dale_strictness", json_f(0.0)),
        ("aarnn_gap_junction_strength", json_f(0.0)),
        ("volume_transmission_enabled", Value::Bool(false)),
        ("aarnn_synaptic_scaling_strength", json_f(0.0)),
        ("aarnn_myelination_enabled", Value::Bool(false)),
        ("aarnn_import_topology_rewire_enabled", Value::Bool(false)),
        ("aarnn_import_topology_rewire_keep_fraction", json_f(1.0)),
        ("aarnn_output_gain_floor_enabled", Value::Bool(false)),
        ("aarnn_synaptic_energy_randomness", json_f(0.0)),
        ("perceptual_loop_enabled", Value::Bool(false)),
        ("aarnn_resonance_gain", json_f(0.0)),
        ("aarnn_ambient_energy_level", json_f(0.0)),
        // Reliable release as in the designed-circuit template (network.json:
        // 1.0; the NetworkConfig default 0.7 makes 30 % of releases fail).
        // Transmission failure is a separately declared fault, never implicit.
        ("p_release_default", json_f(1.0)),
        ("clumping_design", Value::from("None")),
        ("brain_regions", Value::Array(vec![])),
    ] {
        if net.get(k).is_none() {
            return Err(ExplorerError::Internal(format!(
                "designed-circuit override {k} is not a NetworkConfig field in this runtime"
            )));
        }
        net[k] = v;
    }
    net["aarnn_neuromod_transmission_enabled"] = Value::Bool(false);
    net["aarnn_neuromod_env_enabled"] = Value::Bool(false);
    for (k, val) in &d.net_overrides {
        if net.get(k).is_none() {
            return invalid(format!(
                "dynamics.net_overrides.{k}: not a NetworkConfig field"
            ));
        }
        net[k] = val.clone();
    }
    let mut spike_io = net["spike_io"].clone();
    spike_io["profile"] = "generic".into();
    spike_io["input_strategy"] = "threshold".into();
    spike_io["threshold"] = 0.5.into();
    net["spike_io"] = spike_io;
    let bio_base = net["aarnn_bio"].clone();
    let mut types: Vec<Value> = Vec::new();
    for (name, over) in &d.cell_types {
        let mut b = bio_base.clone();
        for (k, v) in over {
            if b.get(k).is_none() {
                return invalid(format!(
                    "dynamics.cell_types.{name}.{k}: not an AARNN bio parameter"
                ));
            }
            b[k] = v.clone();
        }
        types.push(serde_json::json!({"name": name, "bio_params": b}));
    }
    for n in t.neurons.iter().filter(|n| n.role != Role::Sensory) {
        if !d.cell_types.contains_key(&n.type_name) {
            return invalid(format!(
                "neuron {} has type {:?} without declared dynamics",
                n.id, n.type_name
            ));
        }
    }
    net["neuron_types"] = Value::Array(types);
    let mut e_in: Vec<(u32, u32, f64)> = Vec::new();
    let mut e_rec: Vec<(u32, u32, f64)> = Vec::new();
    let mut e_out: Vec<(u32, u32, f64)> = Vec::new();
    let mut e_gap: Vec<(u32, u32, f64)> = Vec::new();
    let mut has_gap = false;
    for syn in &t.synapses {
        let (a, b) = (&t.neurons[syn.pre as usize], &t.neurons[syn.post as usize]);
        let (ad, bd) = (a.dense, b.dense);
        match (syn.class, a.role, b.role) {
            (SynClass::Chemical, Role::Sensory, Role::Hidden) => e_in.push((bd, ad, syn.weight)),
            (SynClass::Chemical, Role::Hidden, Role::Hidden) => e_rec.push((bd, ad, syn.weight)),
            (SynClass::Chemical, Role::Hidden, Role::Output) => e_out.push((bd, ad, syn.weight)),
            (SynClass::Electrical, Role::Hidden, Role::Hidden) => {
                e_gap.push((ad, bd, syn.weight.abs()));
                e_gap.push((bd, ad, syn.weight.abs()));
                has_gap = true;
            }
            (SynClass::Modulatory, _, _) => {}
            (c, ra, rb) => {
                return invalid(format!(
                    "edge {} ({c:?} {ra:?}->{rb:?}) has no native slot",
                    syn.id
                ));
            }
        }
    }
    let node = |n: &Neuron| {
        let p = n.position.unwrap_or([0.0, 0.0, 0.0]);
        serde_json::json!({"x": p[0], "y": p[1], "z": p[2], "layer": 0, "region_name": n.region, "type_name": n.type_name})
    };
    // Same fields, in the same order, as the snapshot value this compiler
    // has always produced; the matrix fields are filled by `write_json`.
    let head = serde_json::json!({
        "net": net,
        "topo": {
            "layers": [hid.iter().map(|n| node(n)).collect::<Vec<_>>()],
            "sensory_nodes": sens.iter().map(|n| node(n)).collect::<Vec<_>>(),
            "output_nodes": out.iter().map(|n| node(n)).collect::<Vec<_>>(),
        },
        "w_in": null, "w_hh_fwd": [], "w_hh_bwd": [], "w_hh_rec": null,
        "w_out": null, "w_gap": null,
        "p_in": null, "p_fwd": [], "p_bwd": [], "p_rec": null,
        "p_out": null, "layer_range": null, "rng_seed": 7,
        "connectome_labels": {
            "schema": "aarnn-explorer-compiled-v1",
            "sensory_nodes": sens.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
            "hidden_nodes": hid.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
            "output_nodes": out.iter().map(|n| n.id.clone()).collect::<Vec<_>>(),
            "assumption_version": d.assumption_version,
        },
    });
    let mut head = head;
    if let Some(f) = &t.coordinate_frame {
        // The positions are written as they are, so the frame is too.
        head["topo"]["coordinate_frame"] = serde_json::to_value(f)
            .map_err(|e| ExplorerError::Internal(format!("coordinate frame: {e}")))?;
    }
    Ok(NativeSnapshot {
        head,
        w_in: RowMatrix::build(h, s, e_in),
        w_rec: RowMatrix::build(h, h, e_rec),
        w_out: RowMatrix::build(o, h, e_out),
        w_gap: has_gap.then(|| RowMatrix::build(h, h, e_gap)),
    })
}

fn json_f(x: f64) -> Value {
    serde_json::Number::from_f64(x)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}
