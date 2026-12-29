// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A read-only view of an AARNN network for the explorer: one row per
//! neuron (population, type, region, position, topology class, imported
//! labels) plus borrowed views of the weight matrices.
//!
//! Built from a [`crate::runner::Snapshot`] (saved networks, web
//! workspaces, cluster snapshots) or from a live [`crate::runner::Runner`]
//! (desktop). The node table is small and owned; the matrices stay where
//! they are and are scanned in chunks by [`super::analytics`].

use std::ops::Range;

use ndarray::ArrayView2;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{AarnnBiomimicryProfile, NetworkConfig, infer_biomimicry_profile};
use crate::runner::{Matrix2, Runner, Snapshot};

/// A neuron population of the layered runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "layer", rename_all = "snake_case")]
pub enum Population {
    Sensory,
    Hidden(usize),
    Output,
}

impl Population {
    pub fn label(&self) -> String {
        match self {
            Population::Sensory => "sensory".into(),
            Population::Hidden(l) => format!("hidden L{l}"),
            Population::Output => "output".into(),
        }
    }
}

/// A weight matrix of the runner (rows = post, cols = pre).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "layer", rename_all = "snake_case")]
pub enum MatrixKind {
    /// Sensory -> sensory-target hidden layer.
    #[default]
    Input,
    /// Hidden `l` -> hidden `l + 1`.
    Forward(usize),
    /// Hidden `l + 1` -> hidden `l`.
    Backward(usize),
    /// Hidden `l` -> hidden `l`.
    Recurrent(usize),
    /// Readout hidden layer -> output.
    Output,
    /// Electrical synapses (gap junctions) within hidden `l`.
    Gap(usize),
}

impl MatrixKind {
    pub fn label(&self) -> String {
        match self {
            MatrixKind::Input => "input".into(),
            MatrixKind::Forward(l) => format!("forward L{l}->L{}", l + 1),
            MatrixKind::Backward(l) => format!("backward L{}->L{l}", l + 1),
            MatrixKind::Recurrent(l) => format!("recurrent L{l}"),
            MatrixKind::Output => "output".into(),
            MatrixKind::Gap(l) => format!("gap junction L{l}"),
        }
    }

    pub fn is_electrical(&self) -> bool {
        matches!(self, MatrixKind::Gap(_))
    }

    /// `(pre, post)` populations given the sensory-target and readout layers.
    pub fn endpoints(&self, io: (usize, usize)) -> (Population, Population) {
        match *self {
            MatrixKind::Input => (Population::Sensory, Population::Hidden(io.0)),
            MatrixKind::Forward(l) => (Population::Hidden(l), Population::Hidden(l + 1)),
            MatrixKind::Backward(l) => (Population::Hidden(l + 1), Population::Hidden(l)),
            MatrixKind::Recurrent(l) | MatrixKind::Gap(l) => {
                (Population::Hidden(l), Population::Hidden(l))
            }
            MatrixKind::Output => (Population::Hidden(io.1), Population::Output),
        }
    }
}

/// One neuron.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub population: Option<Population>,
    pub index: usize,
    /// Imported label (`"<pop>:<type>:<node_id>"`, BANC `region:type:side:id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Runner cell type (`Node3D::type_name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub type_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etype: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synapse_class: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub morphology: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<[f32; 3]>,
    /// Topology class name (`multipolar`, `unipolar`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology_confidence: Option<f64>,
    /// `morphology` when inferred from the cell's tree, `species default`
    /// when taken from the network's biomimicry profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topology_basis: Option<String>,
}

impl NodeInfo {
    /// Cell type for grouping: mtype, then runner type, then label type.
    pub fn cell_type(&self) -> Option<&str> {
        self.mtype.as_deref().or(self.type_name.as_deref())
    }
}

/// Network-level facts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkMeta {
    pub name: String,
    pub species: Option<String>,
    pub profile: Option<String>,
    pub licence: Option<String>,
    pub attribution: Option<String>,
    pub dataset: Option<String>,
    pub step: u64,
    pub t_ms: f64,
    pub depth: usize,
    /// Conduction velocity used for distance-derived delays (position units
    /// per ms), when the network uses AARNN delays.
    pub velocity: Option<f64>,
    pub hidden_layers: usize,
    pub io_layers: (usize, usize),
    /// Keys of `connectome_labels` present (for the provenance pane).
    pub label_keys: Vec<String>,
    /// IO digest of the body the network was trained for (`io_digest` or
    /// `embodiment.io_digest` in its labels), when pinned.
    #[serde(default)]
    pub pinned_io_digest: Option<String>,
}

/// Node table of a network.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NodeTable {
    pub meta: NetworkMeta,
    /// `(population, first node, count)` in node order.
    pub populations: Vec<(Population, usize, usize)>,
    pub nodes: Vec<NodeInfo>,
}

impl NodeTable {
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn range(&self, pop: Population) -> Option<Range<usize>> {
        self.populations
            .iter()
            .find(|p| p.0 == pop)
            .map(|p| p.1..p.1 + p.2)
    }

    pub fn index_of(&self, pop: Population, i: usize) -> Option<usize> {
        self.range(pop).and_then(|r| {
            let g = r.start + i;
            (g < r.end).then_some(g)
        })
    }

    fn push_population(&mut self, pop: Population, n: usize) {
        let start = self.nodes.len();
        self.populations.push((pop, start, n));
        self.nodes.extend((0..n).map(|i| NodeInfo {
            population: Some(pop),
            index: i,
            ..Default::default()
        }));
    }

    /// Fill per-node facts from a `connectome_labels` object.
    pub fn apply_labels(&mut self, labels: &Value) {
        let s = |k: &str| labels.get(k).and_then(Value::as_str).map(str::to_string);
        if let Some(sp) = s("species") {
            self.meta.species = Some(sp);
        }
        self.meta.dataset = s("dataset").or_else(|| self.meta.dataset.take());
        let lic = labels.get("licence").or_else(|| labels.get("license"));
        if let Some(l) = lic {
            // A string, or an object: the SONATA mapping writes
            // {licence, source, metadata, provenance, files}.
            self.meta.licence = match l {
                Value::String(x) => Some(x.clone()),
                Value::Null => None,
                other => ["licence", "license", "label", "name", "spdx"]
                    .iter()
                    .find_map(|k| other.get(*k).and_then(Value::as_str))
                    .map(str::to_string),
            };
            if self.meta.attribution.is_none()
                && let Some(src) = l.get("source").and_then(Value::as_str)
            {
                self.meta.attribution = Some(src.to_string());
            }
        }
        self.meta.attribution = s("attribution")
            .or_else(|| s("notice"))
            .or_else(|| s("notice_text"))
            .or_else(|| self.meta.attribution.take());
        if let Some(o) = labels.as_object() {
            self.meta.label_keys = o.keys().cloned().collect();
        }
        self.meta.pinned_io_digest = labels
            .get("io_digest")
            .or_else(|| labels.get("embodiment").and_then(|e| e.get("io_digest")))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.meta.pinned_io_digest.take());
        for (key, pop) in [
            ("sensory_nodes", Some(Population::Sensory)),
            ("output_nodes", Some(Population::Output)),
            ("hidden_nodes", None),
        ] {
            let Some(arr) = labels.get(key).and_then(Value::as_array) else {
                continue;
            };
            let targets: Vec<usize> = match pop {
                Some(p) => self.range(p).map(|r| r.collect()).unwrap_or_default(),
                None => self
                    .populations
                    .iter()
                    .filter(|p| matches!(p.0, Population::Hidden(_)))
                    .flat_map(|p| p.1..p.1 + p.2)
                    .collect(),
            };
            for (lbl, g) in arr.iter().zip(targets) {
                if let Some(t) = lbl.as_str() {
                    self.nodes[g].label = Some(t.to_string());
                }
            }
        }
        // Rows, or columns (the SONATA mapping: one array per attribute in
        // node_index order: population, node_id, role, dense_index,
        // type_name, mtype, etype, region, layer, synapse_class,
        // transmitter, morphology, model_type, model_template, topology,
        // topology_confidence, initiation_site_um).
        let rows: Vec<Value> = match labels.get("node_attributes") {
            Some(Value::Array(a)) => a.clone(),
            Some(Value::Object(cols)) => {
                let n = cols
                    .values()
                    .filter_map(Value::as_array)
                    .map(Vec::len)
                    .max()
                    .unwrap_or(0);
                (0..n)
                    .map(|i| {
                        Value::Object(
                            cols.iter()
                                .map(|(k, v)| (k.clone(), v.get(i).cloned().unwrap_or(Value::Null)))
                                .collect(),
                        )
                    })
                    .collect()
            }
            _ => Vec::new(),
        };
        {
            for a in &rows {
                let role = a
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("hidden")
                    .to_ascii_lowercase();
                let idx = ["dense_index", "index", "dense"]
                    .iter()
                    .find_map(|k| a.get(*k).and_then(Value::as_u64))
                    .map(|v| v as usize);
                let Some(idx) = idx else { continue };
                let g = match role.as_str() {
                    "sensory" => self.index_of(Population::Sensory, idx),
                    "output" => self.index_of(Population::Output, idx),
                    _ => {
                        // `layer` is an anatomical layer in SONATA, not
                        // the AARNN hidden layer.
                        let layer = a
                            .get("hidden_layer")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize);
                        match layer {
                            Some(l) => self.index_of(Population::Hidden(l), idx),
                            None => self
                                .populations
                                .iter()
                                .filter(|p| matches!(p.0, Population::Hidden(_)))
                                .flat_map(|p| p.1..p.1 + p.2)
                                .nth(idx),
                        }
                    }
                };
                let Some(g) = g else { continue };
                let n = &mut self.nodes[g];
                let txt = |k: &[&str]| {
                    k.iter()
                        .find_map(|x| a.get(*x).and_then(Value::as_str))
                        .map(str::to_string)
                };
                if let Some(v) = txt(&["type_name"]) {
                    n.type_name = Some(v);
                }
                if let Some(v) = txt(&["mtype", "cell_type", "type", "type_name"]) {
                    n.mtype = Some(v);
                }
                if let Some(v) = txt(&["etype"]) {
                    n.etype = Some(v);
                }
                if let Some(v) = txt(&["region", "layer_name", "neuropil"]) {
                    n.region = Some(v);
                } else if let Some(v) = txt(&["layer"]) {
                    n.region = Some(format!("layer {v}"));
                }
                if let Some(v) = txt(&["synapse_class", "transmitter", "nt"]) {
                    n.synapse_class = Some(v);
                }
                if let Some(v) = txt(&["morphology"]) {
                    n.morphology = Some(v);
                }
                let topo = a.get("topology");
                let class = topo
                    .and_then(|t| t.get("class").or(Some(t)))
                    .and_then(Value::as_str)
                    .or_else(|| a.get("topology_class").and_then(Value::as_str));
                if let Some(c) = class
                    && c != "unknown"
                {
                    n.topology = Some(c.to_string());
                    n.topology_basis = Some("morphology".into());
                }
                n.topology_confidence = topo
                    .and_then(|t| t.get("confidence"))
                    .or_else(|| a.get("topology_confidence"))
                    .and_then(Value::as_f64);
            }
        }
    }

    /// Give every node without a measured topology the default class of
    /// the network's species (marked `species default`).
    pub fn apply_species_topology_default(&mut self) {
        let Some(class) =
            default_topology_for(self.meta.species.as_deref(), self.meta.profile.as_deref())
        else {
            return;
        };
        for n in &mut self.nodes {
            if n.topology.is_none() {
                n.topology = Some(class.to_string());
                n.topology_basis = Some("species default".into());
            }
        }
    }
}

/// Default CNS neuron topology of a species/profile: vertebrate neurons are
/// multipolar (soma on the signal path, spikes at the axon initial
/// segment); insect and nematode neurons are unipolar (soma off the path,
/// spikes start on the neurite past the branch point).
pub fn default_topology_for(species: Option<&str>, profile: Option<&str>) -> Option<&'static str> {
    let hint = species.or(profile)?;
    match AarnnBiomimicryProfile::from_hint(hint) {
        Some(AarnnBiomimicryProfile::Drosophila)
        | Some(AarnnBiomimicryProfile::Hexapod)
        | Some(AarnnBiomimicryProfile::Celegans) => Some("unipolar"),
        Some(AarnnBiomimicryProfile::Human) | Some(AarnnBiomimicryProfile::ZebraFish) => {
            Some("multipolar")
        }
        None => {
            let h = hint.to_ascii_lowercase();
            if [
                "mus musculus",
                "rattus",
                "homo",
                "mouse",
                "rat",
                "human",
                "macaca",
                "felis",
            ]
            .iter()
            .any(|x| h.contains(x))
            {
                Some("multipolar")
            } else {
                None
            }
        }
    }
}

fn profile_name(p: AarnnBiomimicryProfile) -> &'static str {
    match p {
        AarnnBiomimicryProfile::Human => "human",
        AarnnBiomimicryProfile::Celegans => "c_elegans",
        AarnnBiomimicryProfile::Drosophila => "drosophila",
        AarnnBiomimicryProfile::Hexapod => "hexapod",
        AarnnBiomimicryProfile::ZebraFish => "zebrafish",
    }
}

fn base_meta(net: &NetworkConfig) -> NetworkMeta {
    NetworkMeta {
        profile: Some(profile_name(infer_biomimicry_profile(net)).to_string()),
        depth: net.aarnn_layer_depth,
        velocity: (net.use_aarnn_delays && net.aarnn_velocity > 0.0)
            .then_some(f64::from(net.aarnn_velocity)),
        ..Default::default()
    }
}

/// Size of hidden layer `l` from the matrices.
fn hidden_size(rec: &[Matrix2], fwd: &[Matrix2], l: usize) -> usize {
    if let Some(m) = rec.get(l)
        && m.rows > 0
    {
        return m.rows;
    }
    if let Some(m) = fwd.get(l)
        && m.cols > 0
    {
        return m.cols;
    }
    if l > 0
        && let Some(m) = fwd.get(l - 1)
    {
        return m.rows;
    }
    0
}

/// Layer whose size matches `n`, preferring `hint`, then `fallback`.
fn matching_layer(sizes: &[usize], n: usize, hint: Option<usize>, fallback: usize) -> usize {
    if let Some(h) = hint
        && sizes.get(h) == Some(&n)
    {
        return h;
    }
    if sizes.get(fallback) == Some(&n) {
        return fallback;
    }
    sizes.iter().position(|s| *s == n).unwrap_or(fallback)
}

/// Node table of a snapshot. `labels` is the snapshot's top-level
/// `connectome_labels` object (not part of [`Snapshot`]; pass it from the
/// raw JSON when available).
pub fn node_table_from_snapshot(s: &Snapshot, labels: Option<&Value>) -> NodeTable {
    let mut t = NodeTable {
        meta: base_meta(&s.net),
        ..Default::default()
    };
    t.meta.step = s.t as u64;
    t.meta.t_ms = s.t_ms;
    let layers = s
        .w_hh_rec
        .len()
        .max(s.w_hh_fwd.len() + usize::from(!s.w_hh_fwd.is_empty()));
    #[allow(unused_mut)]
    let mut layers = layers.max(usize::from(s.w_in.rows > 0));
    #[cfg(feature = "growth3d")]
    if let Some(topo) = &s.topo {
        layers = layers.max(topo.layers.len());
    }
    let mut sizes: Vec<usize> = (0..layers)
        .map(|l| hidden_size(&s.w_hh_rec, &s.w_hh_fwd, l))
        .collect();
    #[cfg(feature = "growth3d")]
    if let Some(topo) = &s.topo {
        for (l, sz) in sizes.iter_mut().enumerate() {
            if *sz == 0 {
                *sz = topo.layers.get(l).map_or(0, Vec::len);
            }
        }
    }
    if sizes.first() == Some(&0) && s.w_in.rows > 0 {
        sizes[0] = s.w_in.rows;
    }
    let io_in = matching_layer(&sizes, s.w_in.rows, s.net.sensory_target_layer, 0);
    let io_out = matching_layer(
        &sizes,
        s.w_out.cols,
        s.net.output_source_layer,
        layers.saturating_sub(1),
    );
    t.meta.hidden_layers = layers;
    t.meta.io_layers = (io_in, io_out);
    t.push_population(Population::Sensory, s.w_in.cols);
    for (l, n) in sizes.iter().enumerate() {
        t.push_population(Population::Hidden(l), *n);
    }
    t.push_population(Population::Output, s.w_out.rows);
    #[cfg(feature = "growth3d")]
    if let Some(topo) = &s.topo {
        apply_topology3d(&mut t, topo);
    }
    if let Some(l) = labels {
        t.apply_labels(l);
    }
    t.apply_species_topology_default();
    t
}

/// Node table of a live runner. Call with a read guard held; it copies only
/// per-node facts (no weights).
pub fn node_table_from_runner(r: &Runner, labels: Option<&Value>) -> NodeTable {
    let mut t = NodeTable {
        meta: base_meta(&r.net),
        ..Default::default()
    };
    t.meta.step = r.t as u64;
    t.meta.t_ms = r.t as f64 * r.lif.dt;
    let layers = r.net.num_hidden_layers;
    t.meta.hidden_layers = layers;
    t.meta.io_layers = r.get_io_layers();
    t.push_population(Population::Sensory, r.w_in.ncols());
    for l in 0..layers {
        t.push_population(Population::Hidden(l), r.layer_size(l));
    }
    t.push_population(Population::Output, r.w_out.nrows());
    #[cfg(feature = "growth3d")]
    apply_topology3d(&mut t, &r.topo);
    if let Some(l) = labels {
        t.apply_labels(l);
    }
    t.apply_species_topology_default();
    t
}

#[cfg(feature = "growth3d")]
fn apply_topology3d(t: &mut NodeTable, topo: &crate::topology::Topology3D) {
    let mut fill = |pop: Population, nodes: &[crate::topology::Node3D]| {
        if let Some(r) = t.range(pop) {
            for (g, n) in r.zip(nodes.iter()) {
                let info = &mut t.nodes[g];
                info.position = Some([n.x, n.y, n.z]);
                info.type_name = n.type_name.clone();
                info.region = n.region_name.clone();
            }
        }
    };
    fill(Population::Sensory, &topo.sensory_nodes);
    fill(Population::Output, &topo.output_nodes);
    for (l, layer) in topo.layers.iter().enumerate() {
        fill(Population::Hidden(l), layer);
    }
}

fn view(m: &Matrix2) -> Option<ArrayView2<'_, f64>> {
    if m.rows == 0 || m.cols == 0 {
        return None;
    }
    ArrayView2::from_shape((m.rows, m.cols), &m.data).ok()
}

/// Borrowed weight matrices of a snapshot.
pub fn snapshot_matrices(s: &Snapshot) -> Vec<(MatrixKind, ArrayView2<'_, f64>)> {
    let mut out = Vec::new();
    if let Some(v) = view(&s.w_in) {
        out.push((MatrixKind::Input, v));
    }
    for (l, m) in s.w_hh_fwd.iter().enumerate() {
        if let Some(v) = view(m) {
            out.push((MatrixKind::Forward(l), v));
        }
    }
    for (l, m) in s.w_hh_bwd.iter().enumerate() {
        if let Some(v) = view(m) {
            out.push((MatrixKind::Backward(l), v));
        }
    }
    for (l, m) in s.w_hh_rec.iter().enumerate() {
        if let Some(v) = view(m) {
            out.push((MatrixKind::Recurrent(l), v));
        }
    }
    if let Some(v) = view(&s.w_out) {
        out.push((MatrixKind::Output, v));
    }
    for (l, m) in s.w_gap.iter().enumerate() {
        if let Some(v) = view(m) {
            out.push((MatrixKind::Gap(l), v));
        }
    }
    out
}

/// Kinds and shapes of a runner's matrices (to plan a chunked scan).
pub fn runner_matrix_kinds(r: &Runner) -> Vec<(MatrixKind, usize, usize)> {
    let mut out = vec![(MatrixKind::Input, r.w_in.nrows(), r.w_in.ncols())];
    out.extend(
        r.w_hh_fwd
            .iter()
            .enumerate()
            .map(|(l, m)| (MatrixKind::Forward(l), m.nrows(), m.ncols())),
    );
    out.extend(
        r.w_hh_bwd
            .iter()
            .enumerate()
            .map(|(l, m)| (MatrixKind::Backward(l), m.nrows(), m.ncols())),
    );
    out.extend(
        r.w_hh_rec
            .iter()
            .enumerate()
            .map(|(l, m)| (MatrixKind::Recurrent(l), m.nrows(), m.ncols())),
    );
    out.push((MatrixKind::Output, r.w_out.nrows(), r.w_out.ncols()));
    out.extend(
        r.w_gap
            .iter()
            .enumerate()
            .map(|(l, m)| (MatrixKind::Gap(l), m.nrows(), m.ncols())),
    );
    out.retain(|k| k.1 > 0 && k.2 > 0);
    out
}

/// One matrix of a live runner.
pub fn runner_matrix(r: &Runner, kind: MatrixKind) -> Option<ArrayView2<'_, f64>> {
    let m = match kind {
        MatrixKind::Input => Some(&r.w_in),
        MatrixKind::Forward(l) => r.w_hh_fwd.get(l),
        MatrixKind::Backward(l) => r.w_hh_bwd.get(l),
        MatrixKind::Recurrent(l) => r.w_hh_rec.get(l),
        MatrixKind::Output => Some(&r.w_out),
        MatrixKind::Gap(l) => r.w_gap.get(l),
    }?;
    Some(m.view())
}

/// Read only the `connectome_labels` key of a snapshot JSON (other keys are
/// skipped without being built).
pub fn labels_from_snapshot_json(raw: &str) -> Option<Value> {
    #[derive(Deserialize)]
    struct LabelsOnly {
        #[serde(default)]
        connectome_labels: Option<Value>,
    }
    serde_json::from_str::<LabelsOnly>(raw)
        .ok()
        .and_then(|l| l.connectome_labels)
}

/// Decode a snapshot JSON and its labels.
pub fn decode_snapshot(raw: &str) -> anyhow::Result<(Snapshot, Option<Value>)> {
    let snap = crate::runner::decode_snapshot_with_profile_backfill(raw)?;
    Ok((snap, labels_from_snapshot_json(raw)))
}
