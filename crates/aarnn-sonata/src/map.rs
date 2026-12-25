// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A SONATA circuit (a [`CircuitStore`]) as an AARNN network snapshot.
//!
//! Roles: virtual (input) nodes become sensory channels, every other neuron
//! a hidden cell of the single hidden layer, and the cells of an optional
//! output node set additionally drive one output neuron each (a readout, so
//! no connection of the circuit is cut). Astrocytes and vasculature are kept
//! in the store but are not neurons of the runner.
//!
//! Every SONATA value is kept: the whole store rides in
//! `connectome_labels.sonata_store`, so exporting the network gives the
//! circuit back. What the runner simulates from it is listed in the mapping
//! report (`connectome_labels.sonata_mapping`) together with the gaps.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

use crate::body::BodyBinding;
use crate::fidelity::{CircuitSize, FidelityRequest, choose};
use crate::nodeset::{self, PopRows};
use crate::store::{CircuitStore, PopRef};
use crate::table::{Kind, TableView};
use crate::topology::NeuronTopology;

pub const LABEL_SCHEMA: &str = "aarnn-sonata-labels-v1";
pub const MAPPING_SCHEMA: &str = "aarnn-sonata-mapping-v1";

#[derive(Clone, Debug)]
pub struct MapOptions {
    /// Cells that also drive an output (readout) neuron.
    pub output_node_set: Option<String>,
    /// Cells that each receive a stimulus channel (one sensory neuron per
    /// cell): the AARNN form of a SONATA simulation input aimed at a node
    /// set, for circuits without a virtual population.
    pub input_node_set: Option<String>,
    /// Weight of a stimulus channel onto its cell.
    pub stimulus_weight: f64,
    /// AARNN weight of one synapse of the circuit's median strength
    /// (the explorer's connectome calibration: 0.05 per synapse).
    pub synapse_weight: f64,
    /// Largest hidden layer the dense runner is given.
    pub max_hidden: usize,
    /// Embed the whole store (lossless round trip). Off only for previews.
    pub embed_store: bool,
    /// Species/profile hint (default: inferred).
    pub species: Option<String>,
    pub seed: u64,
    /// What is simulated (dynamics and morphological depth).
    pub fidelity: FidelityRequest,
    /// Robot body whose ordered sensory and motor channels become the
    /// network's sensory and output layers (replaces the input and output
    /// node sets; virtual cells feed the channels they are bound to).
    pub body: Option<BodyBinding>,
}

impl Default for MapOptions {
    fn default() -> Self {
        Self {
            output_node_set: None,
            input_node_set: None,
            stimulus_weight: 1.0,
            synapse_weight: 0.05,
            max_hidden: 12_000,
            embed_store: true,
            species: None,
            seed: 7,
            fidelity: FidelityRequest::default(),
            body: None,
        }
    }
}

/// Population kinds that are cells of the runner.
fn is_neuron_kind(kind: &str) -> bool {
    !matches!(
        kind,
        "astrocyte" | "vasculature" | "microglia" | "endfoot" | "glia"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Sensory,
    Hidden,
}

struct Cell {
    pop: usize,
    row: usize,
    id: u64,
    role: Role,
    index: usize,
}

/// Running mean.
#[derive(Default, Clone, Copy)]
struct Mean {
    sum: f64,
    n: u64,
}

impl Mean {
    fn add(&mut self, x: Option<f64>) {
        if let Some(x) = x.filter(|x| x.is_finite()) {
            self.sum += x;
            self.n += 1;
        }
    }
    fn get(&self) -> Option<f64> {
        (self.n > 0).then(|| self.sum / self.n as f64)
    }
}

#[derive(Default)]
struct TypeAcc {
    cells: u64,
    stp_u: Mean,
    stp_d: Mean,
    stp_f: Mean,
    nrrp: Mean,
    ampa_tau: Mean,
    gaba_tau: Mean,
    nmda_ratio: Mean,
    refractory: Mean,
    holding_current: Mean,
    threshold_current: Mean,
    input_resistance: Mean,
    izh: BTreeMap<String, u64>,
    topology: BTreeMap<String, u64>,
    topology_basis: BTreeSet<String>,
    siz_um: Mean,
    junction_um: Mean,
    topology_confidence: Mean,
    model_types: BTreeSet<String>,
    templates: BTreeSet<String>,
}

#[derive(Default, Clone, Copy)]
struct Pair {
    strength: f64,
    synapses: u64,
    delay: Mean,
}

struct Row {
    pre: usize,
    post: usize,
    strength: f64,
    synapses: u64,
    sign: Option<f64>,
    delay: Option<f64>,
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c == ':' || c.is_whitespace() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Sign from a transmitter name (fly connectomes and the like).
pub fn transmitter_sign(nt: &str) -> Option<f64> {
    let n = nt.to_ascii_lowercase();
    if n.contains("gaba") || n.contains("glycine") || n.starts_with("inh") {
        Some(-1.0)
    } else if n.contains("glut") || n.contains("histamine") {
        // Glutamate and histamine act through chloride channels in insects;
        // vertebrate circuits name their class (synapse_class EXC) instead.
        Some(-1.0)
    } else if n.contains("acetylcholine")
        || n.starts_with("exc")
        || n.contains("dopamine")
        || n.contains("serotonin")
        || n.contains("octopamine")
        || n.contains("tyramine")
    {
        Some(1.0)
    } else {
        None
    }
}

/// Izhikevich preset nearest an e-type / model name (Markram et al. 2015
/// e-type classes; Allen cell models).
fn izh_for(etype: Option<&str>, name: &str, sign: f64) -> &'static str {
    let e = etype.unwrap_or("").to_ascii_lowercase();
    let n = name.to_ascii_lowercase();
    if e.contains("adpyr") {
        return "RS";
    }
    if e.starts_with('b') && (e.contains("ac") || e.contains("stut")) {
        return "IB";
    }
    if e.contains("nac") || e.contains("stut") {
        return "FS";
    }
    if e.contains("ir") {
        return "LTS";
    }
    if e.contains("cac") || e.contains("dac") {
        return "RS";
    }
    if n.contains("pvalb") || n.contains("_pv") || n.starts_with("pv") || n.contains("basket") {
        return "FS";
    }
    if n.contains("sst") || n.contains("som") || n.contains("martinotti") {
        return "LTS";
    }
    if n.contains("thalam") || n.contains("vpm") || n.contains("pom") {
        return "TC";
    }
    if sign < 0.0 { "FS" } else { "RS" }
}

fn num_attr(v: &TableView<'_>, i: usize, names: &[&str]) -> Option<f64> {
    names
        .iter()
        .find_map(|n| {
            v.num(i, n)
                .or_else(|| v.dyn_param(i, n).and_then(|x| x.num()))
        })
        .filter(|x| x.is_finite())
}

fn text_attr(v: &TableView<'_>, i: usize, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| v.text(i, n))
        .filter(|s| !s.is_empty() && s != "None" && s != "NULL")
}

/// Node ids of a population (positional when it has no `node_id`).
fn node_ids(p: &PopRef<'_>, n: usize) -> Vec<u64> {
    match p.group.dataset("node_id") {
        Some(d) => (0..n)
            .map(|i| d.values.i64_at(i).unwrap_or(i as i64) as u64)
            .collect(),
        None => (0..n as u64).collect(),
    }
}

fn write_dense<W: Write>(
    w: &mut W,
    rows: usize,
    cols: usize,
    entries: &HashMap<(usize, usize), f64>,
) -> Result<()> {
    let mut v: Vec<(&(usize, usize), &f64)> = entries.iter().collect();
    v.sort_by_key(|(k, _)| **k);
    write!(w, "{{\"rows\":{rows},\"cols\":{cols},\"data\":[")?;
    let mut it = v.into_iter().peekable();
    let mut first = true;
    for r in 0..rows {
        for c in 0..cols {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            match it.peek() {
                Some((k, val)) if k.0 == r && k.1 == c => {
                    write!(w, "{}", **val)?;
                    it.next();
                }
                _ => w.write_all(b"0")?,
            }
        }
    }
    w.write_all(b"]}")?;
    Ok(())
}

fn median(mut v: Vec<f64>) -> Option<f64> {
    v.retain(|x| x.is_finite() && *x > 0.0);
    if v.is_empty() {
        return None;
    }
    v.sort_by(f64::total_cmp);
    Some(v[v.len() / 2])
}

fn infer_species(store: &CircuitStore) -> String {
    let mut text = store.config_rel_path.to_ascii_lowercase();
    text.push(' ');
    text.push_str(&store.base_tail.join("/").to_ascii_lowercase());
    for f in &store.h5_files {
        text.push(' ');
        text.push_str(&f.rel_path.to_ascii_lowercase());
    }
    if [
        "drosophila",
        "malecns",
        "male_cns",
        "male-cns",
        "flywire",
        "banc",
        "hemibrain",
    ]
    .iter()
    .any(|k| text.contains(k))
    {
        "drosophila_melanogaster".into()
    } else if text.contains("elegans") {
        "caenorhabditis_elegans".into()
    } else if text.contains("human") {
        "homo_sapiens".into()
    } else {
        // SONATA's public circuits are rodent cortex, hippocampus and
        // thalamus; the runner's nearest profile is the mammalian (human) one.
        "mammal (rodent; nearest AARNN profile: human)".into()
    }
}

/// Map a store to a native AARNN snapshot written to `w`; returns the
/// mapping report (also embedded in the snapshot).
pub fn write_snapshot<W: Write>(
    store: &CircuitStore,
    opts: &MapOptions,
    w: &mut W,
) -> crate::error::SonataResult<Value> {
    write_snapshot_impl(store, opts, w).map_err(crate::error::SonataError::from_anyhow)
}

fn write_snapshot_impl<W: Write>(
    store: &CircuitStore,
    opts: &MapOptions,
    w: &mut W,
) -> Result<Value> {
    let dyn_files = store.dyn_files();
    let node_pops = store.populations(Kind::Nodes);
    let views: Vec<TableView<'_>> = node_pops
        .iter()
        .map(|p| store.view(p, Kind::Nodes, &dyn_files))
        .collect();
    let kinds: Vec<String> = node_pops
        .iter()
        .map(|p| store.population_type(p, Kind::Nodes))
        .collect();
    let ids: Vec<Vec<u64>> = node_pops
        .iter()
        .zip(&views)
        .map(|(p, v)| node_ids(p, v.n))
        .collect();

    // ------------------------------------------------------------ roles
    let mut cells: Vec<Cell> = Vec::new();
    let mut cell_of: HashMap<(usize, u64), usize> = HashMap::new();
    let (mut s, mut h) = (0usize, 0usize);
    let mut not_simulated_pops: Vec<Value> = Vec::new();
    for (pi, v) in views.iter().enumerate() {
        let kind = &kinds[pi];
        if !is_neuron_kind(kind) {
            not_simulated_pops
                .push(json!({"population": node_pops[pi].name, "type": kind, "nodes": v.n}));
            continue;
        }
        let role = if kind == "virtual" {
            Role::Sensory
        } else {
            Role::Hidden
        };
        for row in 0..v.n {
            let index = match role {
                Role::Sensory => {
                    s += 1;
                    s - 1
                }
                Role::Hidden => {
                    h += 1;
                    h - 1
                }
            };
            cell_of.insert((pi, ids[pi][row]), cells.len());
            cells.push(Cell {
                pop: pi,
                row,
                id: ids[pi][row],
                role,
                index,
            });
        }
    }
    if h == 0 {
        return Err(crate::error::err(
            crate::error::ErrorKind::EmptySelection,
            "the selection holds no (non-virtual) neuron",
        ));
    }
    if h > opts.max_hidden {
        return Err(crate::error::err(
            crate::error::ErrorKind::TooLarge,
            format!(
                "{h} cells exceed the dense runner limit of {} (select a node set, population, sphere or --max-cells)",
                opts.max_hidden
            ),
        ));
    }
    let hidden_cells: Vec<usize> = (0..cells.len())
        .filter(|&c| cells[c].role == Role::Hidden)
        .collect();
    let sensory_cells: Vec<usize> = (0..cells.len())
        .filter(|&c| cells[c].role == Role::Sensory)
        .collect();

    // Readouts.
    let mut outputs: Vec<usize> = Vec::new(); // hidden index per output
    if let Some(set) = &opts.output_node_set {
        let Some(sets) = store.node_sets.as_ref().map(|j| &j.value) else {
            return Err(crate::error::err(
                crate::error::ErrorKind::NodeSetNotFound,
                "an output node set was named but the circuit has no node sets",
            ));
        };
        let rows: Vec<PopRows<'_>> = node_pops
            .iter()
            .zip(&views)
            .zip(&ids)
            .map(|((p, v), ids)| PopRows {
                name: p.name,
                view: v,
                ids,
            })
            .collect();
        let masks = nodeset::evaluate(sets, set, &rows)?;
        for &c in &hidden_cells {
            let cell = &cells[c];
            if masks
                .get(node_pops[cell.pop].name)
                .is_some_and(|m| m.get(cell.row).copied().unwrap_or(false))
            {
                outputs.push(cell.index);
            }
        }
    }
    let mut o = outputs.len();

    // Stimulus channels (hidden index per channel), after the virtual
    // inputs in the sensory layer.
    let mut stimuli: Vec<usize> = Vec::new();
    if let Some(set) = &opts.input_node_set {
        let Some(sets) = store.node_sets.as_ref().map(|j| &j.value) else {
            return Err(crate::error::err(
                crate::error::ErrorKind::NodeSetNotFound,
                "an input node set was named but the circuit has no node sets",
            ));
        };
        let rows: Vec<PopRows<'_>> = node_pops
            .iter()
            .zip(&views)
            .zip(&ids)
            .map(|((p, v), ids)| PopRows {
                name: p.name,
                view: v,
                ids,
            })
            .collect();
        let masks = nodeset::evaluate(sets, set, &rows)?;
        for &c in &hidden_cells {
            let cell = &cells[c];
            if masks
                .get(node_pops[cell.pop].name)
                .is_some_and(|m| m.get(cell.row).copied().unwrap_or(false))
            {
                stimuli.push(cell.index);
            }
        }
    }
    let s_virtual = s;
    s += stimuli.len();

    // Body binding: the body's channels, in its order, are the sensory and
    // output layers.
    let bound = match &opts.body {
        Some(b) => {
            if opts.input_node_set.is_some() || opts.output_node_set.is_some() {
                return Err(crate::error::err(
                    crate::error::ErrorKind::Unsupported,
                    "a body binding replaces the input and output node sets: select those cells in the binding's map",
                ));
            }
            // A binding names cells by the circuit's node ids (its node
            // sets and `nodes` lists); a store of a selection renumbers
            // them, so compare with the ids the selection came from.
            let source_ids: Vec<Vec<u64>> = node_pops
                .iter()
                .zip(&ids)
                .map(|(p, own)| {
                    store
                        .selection
                        .populations
                        .iter()
                        .find(|s| s.kind == "nodes" && s.name == p.name)
                        .and_then(|s| s.source_ids.clone())
                        .filter(|v| v.len() == own.len())
                        .unwrap_or_else(|| own.clone())
                })
                .collect();
            let rows: Vec<PopRows<'_>> = node_pops
                .iter()
                .zip(&views)
                .zip(&source_ids)
                .map(|((p, v), ids)| PopRows {
                    name: p.name,
                    view: v,
                    ids,
                })
                .collect();
            let sets = store.node_sets.as_ref().map(|j| &j.value);
            let pop_names: Vec<&str> = node_pops.iter().map(|p| p.name).collect();
            let bb = bind_body(b, &cells, &pop_names, &views, sets, &rows)?;
            s = bb.inputs.len();
            o = bb.outputs.len();
            Some(bb)
        }
        None => None,
    };

    // ------------------------------------------------------------ declared signs
    let mut cell_sign: Vec<Option<f64>> = vec![None; cells.len()];
    let mut cell_nt: Vec<Option<String>> = vec![None; cells.len()];
    for (c, cell) in cells.iter().enumerate() {
        let v = &views[cell.pop];
        if let Some(sc) = text_attr(v, cell.row, &["synapse_class"]) {
            let u = sc.to_ascii_uppercase();
            if u.starts_with("EXC") {
                cell_sign[c] = Some(1.0);
                cell_nt[c] = Some("glutamate".into());
            } else if u.starts_with("INH") {
                cell_sign[c] = Some(-1.0);
                cell_nt[c] = Some("GABA".into());
            }
        }
        if cell_sign[c].is_none() {
            if let Some(ei) = text_attr(v, cell.row, &["ei"]) {
                match ei.to_ascii_lowercase().as_str() {
                    "e" => {
                        cell_sign[c] = Some(1.0);
                        cell_nt[c] = Some("glutamate".into());
                    }
                    "i" => {
                        cell_sign[c] = Some(-1.0);
                        cell_nt[c] = Some("GABA".into());
                    }
                    _ => {}
                }
            }
        }
        if cell_sign[c].is_none() {
            if let Some(nt) = text_attr(
                v,
                cell.row,
                &[
                    "neurotransmitter",
                    "predicted_nt",
                    "consensus_nt",
                    "top_nt",
                    "nt",
                    "transmitter",
                ],
            ) {
                cell_sign[c] = transmitter_sign(&nt);
                cell_nt[c] = Some(nt.to_ascii_lowercase());
            }
        }
    }

    // ------------------------------------------------------------ edges
    let edge_pops = store.populations(Kind::Edges);
    let mut chem_rows: Vec<Row> = Vec::new();
    let mut gap_rows: Vec<Row> = Vec::new();
    let mut per_syn: Vec<f64> = Vec::new();
    let mut edge_report: Vec<Value> = Vec::new();
    let mut acc: BTreeMap<String, TypeAcc> = BTreeMap::new();
    let mut pre_stp: Vec<(usize, [Option<f64>; 4])> = Vec::new();
    let mut post_tau: Vec<(usize, bool, Option<f64>, Option<f64>)> = Vec::new();
    let mut sign_votes: Vec<(f64, f64)> = vec![(0.0, 0.0); cells.len()];
    let mut compartments: BTreeMap<String, u64> = BTreeMap::new();
    for ep in &edge_pops {
        let ekind = store.population_type(ep, Kind::Edges);
        let v = store.view(ep, Kind::Edges, &dyn_files);
        let sp = CircuitStore::edge_endpoint(ep, "source_node_id").unwrap_or_default();
        let tp = CircuitStore::edge_endpoint(ep, "target_node_id").unwrap_or_default();
        let spi = node_pops.iter().position(|p| p.name == sp);
        let tpi = node_pops.iter().position(|p| p.name == tp);
        let (Some(spi), Some(tpi)) = (spi, tpi) else {
            edge_report.push(json!({"population": ep.name, "type": ekind, "rows": v.n,
                "mapped": 0, "note": format!("endpoints {sp} -> {tp} not in the store")}));
            continue;
        };
        if !matches!(ekind.as_str(), "chemical" | "electrical" | "") {
            edge_report.push(
                json!({"population": ep.name, "type": ekind, "rows": v.n, "mapped": 0,
                "note": "kept in the store; not a synaptic projection of the runner (see gaps)"}),
            );
            continue;
        }
        let (Some(src), Some(dst)) = (
            ep.group.dataset("source_node_id"),
            ep.group.dataset("target_node_id"),
        ) else {
            continue;
        };
        let mut mapped = 0u64;
        let mut skipped = 0u64;
        let mut dyn_sign: HashMap<i64, Option<f64>> = HashMap::new();
        for i in 0..v.n {
            let a = src.values.i64_at(i).unwrap_or(-1) as u64;
            let b = dst.values.i64_at(i).unwrap_or(-1) as u64;
            let (Some(&ca), Some(&cb)) = (cell_of.get(&(spi, a)), cell_of.get(&(tpi, b))) else {
                skipped += 1;
                continue;
            };
            if cells[cb].role != Role::Hidden {
                skipped += 1;
                continue;
            }
            let g = num_attr(&v, i, &["conductance", "syn_weight", "weight", "gsyn"]);
            let nsyn = v.num(i, "nsyns").filter(|x| *x >= 0.0).map(|x| x as u64);
            let csf = v
                .num(i, "conductance_scale_factor")
                .filter(|x| x.is_finite() && *x > 0.0);
            let delay = num_attr(&v, i, &["delay"]);
            if ekind == "electrical" {
                gap_rows.push(Row {
                    pre: ca,
                    post: cb,
                    strength: g.unwrap_or(1.0).abs(),
                    synapses: 1,
                    sign: None,
                    delay,
                });
                mapped += 1;
                continue;
            }
            let mut sign: Option<f64> = g.filter(|x| *x < 0.0).map(|_| -1.0);
            if sign.is_none() {
                if let Some(t) = v.num(i, "syn_type_id") {
                    sign = Some(if t < 100.0 { -1.0 } else { 1.0 });
                }
            }
            if sign.is_none() {
                sign = cell_sign[ca];
            }
            if sign.is_none() {
                let tid = v.type_ids[i];
                sign = *dyn_sign
                    .entry(tid)
                    .or_insert_with(|| edge_model_sign(&v, i));
            }
            let base = g.map(f64::abs).unwrap_or(1.0) * csf.unwrap_or(1.0);
            let k = nsyn.unwrap_or(1).max(1);
            per_syn.push(base);
            if let Some(sg) = sign {
                let e = &mut sign_votes[ca];
                if sg > 0.0 {
                    e.0 += 1.0;
                } else {
                    e.1 += 1.0;
                }
            }
            chem_rows.push(Row {
                pre: ca,
                post: cb,
                strength: base * k as f64,
                synapses: k,
                sign,
                delay,
            });
            // STP (presynaptic type), decay (postsynaptic type).
            let stp = [
                num_attr(&v, i, &["u_syn", "U", "u0", "U_se"]),
                num_attr(&v, i, &["depression_time", "tau_rec", "D"]),
                num_attr(&v, i, &["facilitation_time", "tau_fac", "tau_facil", "F"]),
                num_attr(&v, i, &["n_rrp_vesicles", "Nrrp"]),
            ];
            if stp.iter().any(Option::is_some) {
                pre_stp.push((ca, stp));
            }
            let tau = num_attr(&v, i, &["decay_time", "tau2", "tau_syn", "tau_decay"]);
            let ratio = num_attr(&v, i, &["conductance_ratio", "NMDA_ratio"]);
            post_tau.push((cb, sign.unwrap_or(1.0) < 0.0, tau, ratio));
            if let Some(st) = v.num(i, "afferent_section_type") {
                let name = match st as i64 {
                    1 => "soma",
                    2 => "axon",
                    3 => "basal",
                    4 => "apical",
                    _ => "other",
                };
                *compartments.entry(name.into()).or_default() += 1;
            }
            mapped += 1;
        }
        edge_report.push(
            json!({"population": ep.name, "type": ekind, "source": sp, "target": tp,
            "rows": v.n, "mapped": mapped, "outside_selection": skipped}),
        );
    }

    // Cell signs: declared, else the majority of its outgoing synapses.
    for c in 0..cells.len() {
        if cell_sign[c].is_none() {
            let (e, i) = sign_votes[c];
            if e + i > 0.0 {
                cell_sign[c] = Some(if i > e { -1.0 } else { 1.0 });
            }
        }
    }

    // ------------------------------------------------------------ types
    let species = opts.species.clone().unwrap_or_else(|| infer_species(store));
    let invertebrate = species.contains("drosophila") || species.contains("elegans");
    let default_topology = if invertebrate {
        NeuronTopology::Unipolar
    } else {
        NeuronTopology::Multipolar
    };
    let topo_by_morph: HashMap<&str, &crate::topology::TopologyInference> = store
        .topologies
        .iter()
        .map(|r| (r.morphology.as_str(), &r.inference))
        .collect();
    let mut base_of: Vec<String> = vec![String::new(); cells.len()];
    let mut nt_of: Vec<String> = vec![String::new(); cells.len()];
    let mut topo_of: Vec<(NeuronTopology, Option<&crate::topology::TopologyInference>)> =
        Vec::with_capacity(cells.len());
    let mut mtype_of: Vec<String> = vec![String::new(); cells.len()];
    let mut etype_of: Vec<Option<String>> = vec![None; cells.len()];
    for (c, cell) in cells.iter().enumerate() {
        let v = &views[cell.pop];
        let pop = node_pops[cell.pop].name;
        let mtype = text_attr(
            v,
            cell.row,
            &[
                "mtype",
                "pop_name",
                "model_name",
                "cell_type",
                "type",
                "instance",
            ],
        )
        .unwrap_or_else(|| format!("type{}", v.type_ids[cell.row]));
        let etype = text_attr(v, cell.row, &["etype"]);
        nt_of[c] = cell_nt[c].clone().unwrap_or_else(|| match cell_sign[c] {
            Some(x) if x < 0.0 => "GABA".into(),
            Some(_) => "glutamate".into(),
            None => "unknown".into(),
        });
        let mut name = format!("{}.{}", clean(pop), clean(&mtype));
        if let Some(e) = &etype {
            name.push('.');
            name.push_str(&clean(e));
        }
        if cell.role == Role::Sensory {
            name = format!("Sensory.{name}");
        }
        base_of[c] = name;
        let inf = text_attr(v, cell.row, &["morphology"])
            .and_then(|m| topo_by_morph.get(m.as_str()).copied());
        topo_of.push(match inf {
            Some(i) if i.class != NeuronTopology::Unknown => (i.class, Some(i)),
            _ => (default_topology, None),
        });
        mtype_of[c] = mtype;
        etype_of[c] = etype;
    }
    // A type whose cells differ in topology is split by topology, so each
    // cell keeps its own (per-neuron override through its type).
    let mut classes_of_base: HashMap<(&str, &str), BTreeSet<NeuronTopology>> = HashMap::new();
    for c in 0..cells.len() {
        classes_of_base
            .entry((base_of[c].as_str(), nt_of[c].as_str()))
            .or_default()
            .insert(topo_of[c].0);
    }
    let mut type_of: Vec<String> = vec![String::new(); cells.len()];
    for (c, cell) in cells.iter().enumerate() {
        let v = &views[cell.pop];
        let mixed = classes_of_base
            .get(&(base_of[c].as_str(), nt_of[c].as_str()))
            .is_some_and(|k| k.len() > 1);
        let mut name = base_of[c].clone();
        if mixed {
            name.push('.');
            name.push_str(topo_of[c].0.name());
        }
        name.push(':');
        name.push_str(&clean(&nt_of[c]));
        let mtype = &mtype_of[c];
        let etype = &etype_of[c];
        let a = acc.entry(name.clone()).or_default();
        a.cells += 1;
        let preset = izh_for(etype.as_deref(), mtype, cell_sign[c].unwrap_or(1.0));
        *a.izh.entry(preset.into()).or_default() += 1;
        *a.topology.entry(topo_of[c].0.name().into()).or_default() += 1;
        match topo_of[c].1 {
            Some(i) => {
                a.topology_basis
                    .insert("inferred from the morphology".into());
                a.topology_confidence.add(Some(i.confidence));
                if let Some(site) = &i.initiation_site {
                    a.siz_um.add(Some(site.path_distance_um));
                    a.junction_um.add(Some(site.junction_distance_um));
                }
            }
            None => {
                a.topology_basis
                    .insert(format!("species default ({species})"));
            }
        }
        if let Some(m) = text_attr(v, cell.row, &["model_type"]) {
            a.model_types.insert(m);
        }
        if let Some(m) = text_attr(v, cell.row, &["model_template"]) {
            a.templates.insert(m);
        }
        a.refractory.add(num_attr(
            v,
            cell.row,
            &["t_ref", "tau_ref", "refractory_period", "refrac"],
        ));
        a.holding_current
            .add(num_attr(v, cell.row, &["holding_current"]));
        a.threshold_current
            .add(num_attr(v, cell.row, &["threshold_current"]));
        a.input_resistance
            .add(num_attr(v, cell.row, &["input_resistance"]));
        type_of[c] = name;
    }
    for (c, stp) in &pre_stp {
        if let Some(a) = acc.get_mut(&type_of[*c]) {
            a.stp_u.add(stp[0]);
            a.stp_d.add(stp[1]);
            a.stp_f.add(stp[2]);
            a.nrrp.add(stp[3]);
        }
    }
    for (c, inh, tau, ratio) in &post_tau {
        if let Some(a) = acc.get_mut(&type_of[*c]) {
            if *inh {
                a.gaba_tau.add(*tau);
            } else {
                a.ampa_tau.add(*tau);
                a.nmda_ratio.add(*ratio);
            }
        }
    }

    // ------------------------------------------------------------ weights
    let reference = median(per_syn).unwrap_or(1.0);
    let mut pairs_in: HashMap<(usize, usize), Pair> = HashMap::new();
    let mut pairs_rec: HashMap<(usize, usize), Pair> = HashMap::new();
    let mut unsigned_rows = 0u64;
    for r in &chem_rows {
        let sign = match r.sign.or(cell_sign[r.pre]) {
            Some(x) => x,
            None => {
                unsigned_rows += 1;
                1.0
            }
        };
        let key = (cells[r.post].index, cells[r.pre].index);
        let map = match cells[r.pre].role {
            Role::Sensory => &mut pairs_in,
            Role::Hidden => &mut pairs_rec,
        };
        let p = map.entry(key).or_default();
        p.strength += sign * r.strength / reference * opts.synapse_weight;
        p.synapses += r.synapses;
        p.delay.add(r.delay);
    }
    // Gap junctions: the coupling coefficient against the cell's input
    // conductance (from input_resistance, else 10 nS), in the runner's
    // Izhikevich units (rest input conductance ~0.6 per ms).
    let mut gaps: HashMap<(usize, usize), f64> = HashMap::new();
    for r in &gap_rows {
        if cells[r.pre].role != Role::Hidden {
            continue;
        }
        let rin = |c: usize| {
            num_attr(&views[cells[c].pop], cells[c].row, &["input_resistance"]).filter(|x| *x > 0.0)
        };
        let g_in = match (rin(r.pre), rin(r.post)) {
            (Some(a), Some(b)) => 1000.0 / ((a + b) / 2.0),
            (Some(a), None) | (None, Some(a)) => 1000.0 / a,
            _ => 10.0,
        };
        let g = 0.6 * r.strength / g_in;
        let (a, b) = (cells[r.pre].index, cells[r.post].index);
        if a != b {
            // A junction is listed once per direction or once in total; the
            // symmetric matrix takes the larger record.
            for k in [(a, b), (b, a)] {
                let e = gaps.entry(k).or_insert(0.0);
                *e = e.max(g);
            }
        }
    }
    let mut w_in: HashMap<(usize, usize), f64> =
        pairs_in.iter().map(|(k, p)| (*k, p.strength)).collect();
    for (k, &hidx) in stimuli.iter().enumerate() {
        w_in.insert((hidx, s_virtual + k), opts.stimulus_weight);
    }
    let w_rec: HashMap<(usize, usize), f64> =
        pairs_rec.iter().map(|(k, p)| (*k, p.strength)).collect();
    let mut w_out: HashMap<(usize, usize), f64> = outputs
        .iter()
        .enumerate()
        .map(|(k, &hidx)| ((k, hidx), 1.0))
        .collect();
    if let Some(b) = &bound {
        // Virtual cells feed the channels they are bound to; unbound ones
        // (and their edges) leave the network. Hidden cells bound to a
        // sensory channel receive it at the stimulus weight.
        let mut remapped: HashMap<(usize, usize), f64> = HashMap::new();
        for (&(hidx, sidx), &w) in &w_in {
            for &k in b
                .channels_of_virtual
                .get(sidx)
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                *remapped.entry((hidx, k)).or_default() += w;
            }
        }
        for (k, ch) in b.inputs.iter().enumerate() {
            for &hidx in &ch.hidden_cells {
                *remapped.entry((hidx, k)).or_default() += opts.stimulus_weight;
            }
        }
        w_in = remapped;
        w_out = b
            .outputs
            .iter()
            .enumerate()
            .flat_map(|(k, ch)| ch.hidden_cells.iter().map(move |&hidx| (k, hidx)))
            .map(|key| (key, b.output_weight))
            .collect();
    }
    let max_abs = w_rec
        .values()
        .chain(w_in.values())
        .fold(0.0f64, |m, x| m.max(x.abs()));
    let above_one = w_rec
        .values()
        .chain(w_in.values())
        .filter(|x| x.abs() > 1.0)
        .count();
    let delays: Vec<f64> = pairs_rec
        .values()
        .chain(pairs_in.values())
        .filter_map(|p| p.delay.get())
        .collect();
    let synapses_total: u64 = pairs_rec
        .values()
        .chain(pairs_in.values())
        .map(|p| p.synapses)
        .sum();

    // ------------------------------------------------------------ positions
    let mut raw: Vec<Option<[f64; 3]>> = Vec::with_capacity(cells.len());
    for cell in &cells {
        let v = &views[cell.pop];
        let p = [
            v.num(cell.row, "x"),
            v.num(cell.row, "y"),
            v.num(cell.row, "z"),
        ];
        raw.push(match p {
            [Some(x), Some(y), Some(z)] if x.is_finite() && y.is_finite() && z.is_finite() => {
                Some([x, y, z])
            }
            _ => None,
        });
    }
    let known: Vec<[f64; 3]> = raw.iter().flatten().copied().collect();
    let (centre, half) = if known.is_empty() {
        ([0.0; 3], 1.0)
    } else {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for p in &known {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let c = [0, 1, 2].map(|k| (lo[k] + hi[k]) / 2.0);
        let half = (0..3)
            .map(|k| (hi[k] - lo[k]) / 2.0)
            .fold(0.0f64, f64::max)
            .max(1e-9);
        (c, half)
    };
    let scale = 0.95 / half;
    let n_cells = cells.len().max(1) as f64;
    let pos: Vec<[f64; 3]> = raw
        .iter()
        .enumerate()
        .map(|(k, p)| match p {
            Some(p) => [0, 1, 2].map(|i| (p[i] - centre[i]) * scale),
            // Unknown (virtual inputs, point models without positions): a
            // ring around the circuit, deterministic by index.
            None => {
                let a = k as f64 / n_cells * std::f64::consts::TAU;
                [0.97 * libm::cos(a), 0.97 * libm::sin(a), 0.0]
            }
        })
        .collect();

    // ------------------------------------------------------------ topology
    let region_of = |c: usize| -> String {
        let cell = &cells[c];
        let v = &views[cell.pop];
        if let Some(r) = text_attr(v, cell.row, &["region"]) {
            r
        } else if let Some(l) = text_attr(v, cell.row, &["layer"]) {
            format!("layer{l}")
        } else if let Some(l) = text_attr(v, cell.row, &["location", "pop_name"]) {
            l
        } else {
            node_pops[cell.pop].name.to_string()
        }
    };
    let regions_of: Vec<String> = (0..cells.len()).map(region_of).collect();
    let node_json = |c: usize| -> Value {
        json!({"x": pos[c][0], "y": pos[c][1], "z": pos[c][2], "layer": 0,
               "region_name": regions_of[c], "type_name": type_of[c]})
    };
    let topo_hidden: Vec<Value> = hidden_cells.iter().map(|&c| node_json(c)).collect();
    let mut topo_sensory: Vec<Value> = sensory_cells.iter().map(|&c| node_json(c)).collect();
    topo_sensory.extend(stimuli.iter().map(|&hidx| {
        let c = hidden_cells[hidx];
        let mut v = node_json(c);
        v["type_name"] = json!(format!("Stimulus.{}", type_of[c]));
        v
    }));
    let topo_out: Vec<Value> = outputs
        .iter()
        .map(|&hidx| {
            let c = hidden_cells[hidx];
            let mut v = node_json(c);
            v["type_name"] = json!(format!("Readout.{}", type_of[c]));
            v
        })
        .collect();
    let (topo_sensory, topo_out) = match &bound {
        Some(b) => {
            let at = |ch: &BoundChannel| -> Value {
                let mut v = match ch.first_cell {
                    Some(c) => node_json(c),
                    None => json!({"x": 0.0, "y": 0.0, "z": 0.0, "layer": 0,
                                   "region_name": "body", "type_name": ""}),
                };
                v["type_name"] = json!(format!("Body.{}", clean(&ch.label)));
                v
            };
            (
                b.inputs.iter().map(at).collect(),
                b.outputs.iter().map(at).collect(),
            )
        }
        None => (topo_sensory, topo_out),
    };

    // Regions: 2 sd ellipsoids of the cells carrying the region name.
    let mut reg: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for &c in &hidden_cells {
        reg.entry(regions_of[c].as_str()).or_default().push(c);
    }
    let regions: Vec<Value> = reg
        .iter()
        .filter(|(_, v)| v.len() >= 3)
        .map(|(name, v)| {
            let nn = v.len() as f64;
            let c: Vec<f64> = (0..3)
                .map(|k| v.iter().map(|&p| pos[p][k]).sum::<f64>() / nn)
                .collect();
            let r: Vec<f64> = (0..3)
                .map(|k| {
                    let var = v.iter().map(|&p| crate::sq(pos[p][k] - c[k])).sum::<f64>() / nn;
                    (2.0 * var.sqrt()).max(0.02)
                })
                .collect();
            let mut td: BTreeMap<&str, u64> = BTreeMap::new();
            for cell in v {
                *td.entry(type_of[*cell].as_str()).or_default() += 1;
            }
            let td: Vec<Value> = td.iter().map(|(t, k)| json!([t, *k as f64 / nn])).collect();
            json!({"name": name, "shape": {"shape": "ellipsoid", "center": c, "radii": r},
                   "center": c, "radii": r, "type_distribution": td})
        })
        .collect();

    // ------------------------------------------------------------ neuron types
    let mut neuron_types: Vec<Value> = Vec::new();
    let mut type_report: Vec<Value> = Vec::new();
    let mut topology_specs: BTreeMap<String, Value> = BTreeMap::new();
    for (name, a) in &acc {
        let preset = a
            .izh
            .iter()
            .max_by_key(|(_, k)| **k)
            .map(|(p, _)| p.clone())
            .unwrap_or_else(|| "RS".into());
        let mut bio = json!({"izh_preset": preset, "synaptic_gain": 1.0});
        if let (Some(u), Some(d)) = (a.stp_u.get(), a.stp_d.get()) {
            bio["stp_enabled"] = json!(true);
            bio["stp_u"] = json!(u.clamp(0.0, 1.0));
            bio["stp_tau_rec_ms"] = json!(d.max(0.0));
            bio["stp_tau_facil_ms"] = json!(a.stp_f.get().unwrap_or(0.0).max(0.0));
        }
        if let Some(t) = a.ampa_tau.get() {
            bio["ampa_tau_ms"] = json!(t);
        }
        if let Some(t) = a.gaba_tau.get() {
            bio["gaba_tau_ms"] = json!(t);
        }
        if let Some(r) = a.nmda_ratio.get() {
            // SONATA's conductance_ratio is g_NMDA / g_AMPA; the runner's
            // nmda_ratio is the NMDA share of the excitatory drive.
            bio["nmda_ratio"] = json!((r / (1.0 + r)).clamp(0.0, 1.0));
        }
        if let Some(t) = a.refractory.get() {
            bio["izh_refractory_ms"] = json!(t);
        }
        neuron_types.push(json!({"name": name, "bio_params": bio}));
        let class = a
            .topology
            .iter()
            .max_by_key(|(_, k)| **k)
            .map(|(t, _)| t.clone())
            .unwrap_or_else(|| default_topology.name().into());
        topology_specs.insert(
            name.clone(),
            json!({"class": class, "initiation_site_um": a.siz_um.get(),
                   "junction_um": a.junction_um.get(),
                   "confidence": a.topology_confidence.get(),
                   "basis": a.topology_basis.iter().cloned().collect::<Vec<_>>().join("; ")}),
        );
        type_report.push(json!({
            "type": name, "cells": a.cells, "izh_preset": preset,
            "izh_votes": a.izh, "topology": a.topology, "topology_basis": a.topology_basis,
            "initiation_site_um": a.siz_um.get(), "junction_um": a.junction_um.get(),
            "model_types": a.model_types, "model_templates": a.templates,
            "stp": {"u": a.stp_u.get(), "depression_ms": a.stp_d.get(),
                    "facilitation_ms": a.stp_f.get(), "n_rrp_vesicles": a.nrrp.get()},
            "decay_ms": {"excitatory": a.ampa_tau.get(), "inhibitory": a.gaba_tau.get()},
            "nmda_over_ampa": a.nmda_ratio.get(),
            "holding_current_nA": a.holding_current.get(),
            "threshold_current_nA": a.threshold_current.get(),
            "input_resistance_MOhm": a.input_resistance.get(),
        }));
    }
    let newborn = "Growth:newborn";
    neuron_types
        .push(json!({"name": newborn, "bio_params": {"izh_preset": "RS", "synaptic_gain": 1.0}}));

    // ------------------------------------------------------------ channels
    // Ion-channel models per cell (for the conductance-based tier).
    let channels = store
        .channels
        .clone()
        .unwrap_or_else(|| crate::channels::index(store));
    let channel_model: Vec<Option<usize>> = cells
        .iter()
        .map(|c| match c.role {
            Role::Hidden => channels.model_of(&views[c.pop], c.row),
            Role::Sensory => None,
        })
        .collect();
    let channel_cells = channel_model
        .iter()
        .filter(|m| m.is_some_and(|i| channels.models[i].inserted.values().any(|v| !v.is_empty())))
        .count() as u64;

    // ------------------------------------------------------------ fidelity
    let size = CircuitSize {
        channel_cells,
        sensory: s as u64,
        hidden: h as u64,
        outputs: o as u64,
        connections: (w_in.len() + w_rec.len()) as u64,
        synapses: synapses_total,
        morphology_points: store
            .morphologies
            .iter()
            .map(|m| m.morphology.point_count() as u64)
            .sum(),
    };
    let fidelity = choose(&size, &opts.fidelity);
    let morph_on = fidelity.morph >= 1;

    // ------------------------------------------------------------ net
    let profile_hint = if species.contains("drosophila") {
        "drosophila"
    } else if species.contains("elegans") {
        "celegans"
    } else {
        "human"
    };
    let total = (s + h + o) as f64;
    let max_total = (total * 1.05).ceil().max(total + 4.0) as u64;
    let plasticity = above_one == 0;
    let mut net = json!({
        "num_sensory_neurons": s,
        "num_hidden_layers": 1,
        "num_hidden_per_layer_initial": h,
        "num_output_neurons": o,
        "io_channels_are_biological": true,
        "max_total_neurons": max_total,
        "sensory_target_layer": 0,
        "output_source_layer": 0,
        "max_layers": 1,
        "brain_regions": regions,
        "neuron_types": neuron_types,
        // Growth is on for every AARNN network, at every fidelity level.
        "growth_enabled": true,
        "aarnn_layer_depth": fidelity.depth,
        "morpho_growth_enabled": morph_on,
        "use_morphology": morph_on,
        "use_aarnn_delays": morph_on,
        // Neuron topology (soma on or off the signal path) per type; growth
        // builds new cells of the network's default class.
        "aarnn_neuron_topology_default": default_topology.name(),
        "aarnn_neuron_topologies": topology_specs,
        "new_edge_prob": 0.002,
        "growth_new_synapse_scale": 0.0025,
        "migrate_in_prob": 0.0,
        "migrate_out_prob": 0.0,
        "growth_io_floor_enabled": false,
        "growth_newborn_type": newborn,
        "initial_synaptic_weight": 0.15 * 0.0025,
        // Long-term plasticity bounds |w| <= 1 (D54): on unless the circuit
        // has stronger connections, which plasticity would ratchet.
        "aarnn_plasticity_enabled": plasticity,
        "morpho_synapse_migration_enabled": false,
        "aarnn_import_topology_rewire_enabled": false,
        "aarnn_import_topology_rewire_keep_fraction": 1.0,
        "aarnn_import_topology_rewire_region_bias": 0.0,
        // The circuit fixes each synapse's sign; Dale enforcement from type
        // names and row scaling would rewrite it after import (D38, D51).
        "aarnn_dale_strictness": 0.0,
        "aarnn_synaptic_scaling_strength": 0.0,
        // Pruning counts morphology boutons only (D55): off until it counts
        // matrix synapses.
        "development_pruning_interval_ms": 1.0e12,
    });
    // The species selects the runner's biomimicry profile (IO, growth
    // layout, topology defaults) the way the connectome importer does.
    let (clumping, io_profile) = match profile_hint {
        "drosophila" => (Some("FruitFly"), Some("drosophila")),
        "celegans" => (Some("NematodeWorm"), Some("celegans")),
        _ => (None, None),
    };
    if let Some(c) = clumping {
        net["clumping_design"] = json!(c);
    }
    if let Some(p) = io_profile {
        net["spike_io"] = json!({"profile": p, "input_strategy": "profile_default",
                                 "output_strategy": "profile_default"});
    }

    // ------------------------------------------------------------ labels
    let label = |c: usize| -> String {
        let cell = &cells[c];
        format!(
            "{}:{}:{}",
            clean(node_pops[cell.pop].name),
            clean(&type_of[c]),
            cell.id
        )
    };
    let mut sensory_labels: Vec<String> = sensory_cells.iter().map(|&c| label(c)).collect();
    sensory_labels.extend(
        stimuli
            .iter()
            .map(|&hidx| format!("stimulus:{}", label(hidden_cells[hidx]))),
    );
    let hidden_labels: Vec<String> = hidden_cells.iter().map(|&c| label(c)).collect();
    let mut output_labels: Vec<String> = outputs
        .iter()
        .map(|&hidx| format!("readout:{}", label(hidden_cells[hidx])))
        .collect();
    if let Some(b) = &bound {
        // The body's neural names, so its bridge binds the network as is.
        sensory_labels = b.inputs.iter().map(|c| c.label.clone()).collect();
        output_labels = b.outputs.iter().map(|c| c.label.clone()).collect();
    }
    let morph_names: Vec<Option<String>> = hidden_cells
        .iter()
        .map(|&c| text_attr(&views[cells[c].pop], cells[c].row, &["morphology"]))
        .collect();
    let node_index: Vec<Value> = cells
        .iter()
        .map(|c| {
            // Under a body binding a virtual cell feeds the channels it is
            // bound to (none: it left the network).
            let index = match (&bound, c.role) {
                (Some(b), Role::Sensory) => json!(b.channels_of_virtual[c.index]),
                _ => json!(c.index),
            };
            json!([
                node_pops[c.pop].name,
                c.id,
                if c.role == Role::Sensory {
                    "sensory"
                } else {
                    "hidden"
                },
                index
            ])
        })
        .collect();

    // Per-node attributes for analytics (column per attribute, node order
    // of node_index).
    let col = |names: &[&str]| -> Vec<Option<String>> {
        cells
            .iter()
            .map(|c| text_attr(&views[c.pop], c.row, names))
            .collect()
    };
    let node_attributes = json!({
        "population": cells.iter().map(|c| node_pops[c.pop].name).collect::<Vec<_>>(),
        "node_id": cells.iter().map(|c| c.id).collect::<Vec<_>>(),
        "role": cells.iter().map(|c| if c.role == Role::Sensory { "sensory" } else { "hidden" }).collect::<Vec<_>>(),
        "dense_index": cells.iter().map(|c| c.index).collect::<Vec<_>>(),
        "type_name": type_of,
        "mtype": mtype_of,
        "etype": etype_of,
        "region": col(&["region"]),
        "layer": col(&["layer"]),
        "synapse_class": col(&["synapse_class", "ei"]),
        "transmitter": nt_of,
        "morphology": col(&["morphology"]),
        "model_type": col(&["model_type"]),
        "model_template": col(&["model_template"]),
        "topology": topo_of.iter().map(|t| t.0.name()).collect::<Vec<_>>(),
        "topology_confidence": topo_of.iter().map(|t| t.1.map(|i| i.confidence)).collect::<Vec<_>>(),
        "initiation_site_um": topo_of.iter().map(|t| t.1.and_then(|i| i.initiation_site.as_ref().map(|s| s.path_distance_um))).collect::<Vec<_>>(),
        // Index into sonata_channels.models (the cell's ion-channel model).
        "channel_model": channel_model,
    });
    let meta = store.circuit_config.get("metadata");
    let provenance_json = store
        .json_files
        .iter()
        .find(|j| j.rel_path.ends_with("provenance.json"))
        .map(|j| j.value.clone());
    let licence = json!({
        "licence": meta.and_then(|m| m.get("license").or_else(|| m.get("licence"))).cloned(),
        "source": meta.and_then(|m| m.get("connectome").or_else(|| m.get("release"))).cloned(),
        "metadata": meta.cloned(),
        "provenance": provenance_json,
        "files": store.provenance,
    });

    let q = |mut v: Vec<f64>| -> Value {
        v.retain(|x| x.is_finite());
        if v.is_empty() {
            return Value::Null;
        }
        v.sort_by(f64::total_cmp);
        let at = |f: f64| v[((v.len() - 1) as f64 * f) as usize];
        json!({"n": v.len(), "min": v[0], "median": at(0.5), "max": v[v.len() - 1]})
    };
    let report = json!({
        "schema": MAPPING_SCHEMA,
        "counts": {"sensory": s, "stimulus_channels": stimuli.len(), "hidden": h, "outputs": o,
                   "chemical_rows": chem_rows.len(), "electrical_rows": gap_rows.len(),
                   "w_in_entries": w_in.len(), "w_hh_rec_entries": w_rec.len(),
                   "w_gap_entries": gaps.len(), "synapses": synapses_total,
                   "unsigned_rows_defaulted_excitatory": unsigned_rows},
        "edge_populations": edge_report,
        "node_populations_not_simulated": not_simulated_pops,
        "assumptions": {
            "weight": format!("sign x sum(strength x nsyns) / median per-synapse strength ({reference}) x {}", opts.synapse_weight),
            "strength": "conductance (nS) or syn_weight or weight, x conductance_scale_factor when > 0",
            "sign": "negative strength, else syn_type_id (<100 inhibitory), else presynaptic synapse_class / ei / transmitter, else edge model name, else the presynaptic cell's majority",
            "gap": "0.6 x g / G_in (G_in from input_resistance, else 10 nS): the coupling coefficient against the Izhikevich rest conductance",
            "stp": "Tsodyks-Markram u_syn, depression_time, facilitation_time averaged per presynaptic type",
            "decay": "decay_time averaged per postsynaptic type (excitatory -> ampa_tau_ms, inhibitory -> gaba_tau_ms)",
            "izh_preset": "nearest preset per e-type / model name (cADpyr RS, b* IB, c/d/bNAC FS, IR LTS, thalamic TC)",
            "positions": {"centre_um": centre, "um_per_unit": 1.0 / scale},
            "readouts": "an output node set adds one readout neuron per cell (weight 1.0), keeping all of the circuit's connections",
            "stimuli": format!("an input node set adds one sensory (stimulus) channel per cell, weight {} onto that cell, after the virtual inputs", opts.stimulus_weight),
            "plasticity": if plasticity { "on" } else { "off: connections above |w| = 1 (D54)" },
            "body": "a body binding makes the body's channels the sensory and output layers, in its order: virtual cells feed the channels they are bound to (unbound virtual cells leave the network), hidden cells bound to a sensory channel receive it at the stimulus weight, and each motor output reads its bound hidden cells at the binding's output weight",
        },
        "body_binding": bound.as_ref().map(|b| b.report.clone()),
        "channels": {
            "mechanisms": channels.mechanisms.iter().map(|m| &m.name).collect::<Vec<_>>(),
            "models": channels.models.len(),
            "cells_with_channel_models": channel_cells,
            "conditions": channels.conditions,
            "gaps": channels.gaps,
            "tier": format!("dynamics depth {} (conductance-based, NMODL/HH): reserved; executable = {}", crate::fidelity::DEPTH_HH, crate::fidelity::DEPTH_HH_EXECUTABLE),
        },
        "weights": {"max_abs": max_abs, "above_one": above_one, "reference_strength": reference},
        "delays_ms": q(delays),
        "afferent_compartments": compartments,
        "types": type_report,
        "fidelity": fidelity,
        "topology_classes": crate::topology::class_counts(&store.topologies),
        "gaps": gap_list(store, &compartments),
    });
    let dataset = format!(
        "SONATA {}",
        store.base_tail.last().cloned().unwrap_or_default()
    );
    let mut labels = json!({
        "schema": LABEL_SCHEMA,
        // Marks an imported circuit: the runtime never rewires it at import.
        "provenance": {"kind": "connectome", "importer": "aarnn-sonata map", "dataset": dataset},
        "species": species,
        "dataset": dataset,
        "source_file": store.config_rel_path,
        "source_files": store.provenance,
        "sensory_nodes": sensory_labels,
        "hidden_nodes": hidden_labels,
        "output_nodes": output_labels,
        "hidden_layer_sizes": [h],
        "hidden_morphologies": morph_names,
        "node_index": node_index,
        "bio_profile": {"species": profile_hint, "dataset": "sonata", "growth3d": true, "morphology": morph_on},
        "licence": licence,
        "fidelity": fidelity,
        "node_attributes": node_attributes,
        "sonata_channels": channels,
        "generator": "aarnn-sonata map",
        "sonata_mapping": report,
    });
    if opts.embed_store {
        labels["sonata_store"] = serde_json::to_value(store)?;
    }

    write!(w, "{{\"net\":{},", serde_json::to_string(&net)?)?;
    write!(
        w,
        "\"topo\":{},",
        serde_json::to_string(
            &json!({"layers": [topo_hidden], "sensory_nodes": topo_sensory, "output_nodes": topo_out})
        )?
    )?;
    w.write_all(b"\"w_in\":")?;
    write_dense(w, h, s, &w_in)?;
    w.write_all(b",\"w_hh_fwd\":[],\"w_hh_bwd\":[],\"w_hh_rec\":[")?;
    write_dense(w, h, h, &w_rec)?;
    w.write_all(b"],\"w_out\":")?;
    write_dense(w, o, h, &w_out)?;
    w.write_all(b",\"w_gap\":[")?;
    if !gaps.is_empty() {
        write_dense(w, h, h, &gaps)?;
    }
    write!(
        w,
        "],\"p_in\":null,\"p_fwd\":null,\"p_bwd\":null,\"p_rec\":null,\"p_out\":null,\
         \"layer_range\":null,\"rng_seed\":{},\"connectome_labels\":{}}}",
        opts.seed,
        serde_json::to_string(&labels)?
    )?;
    w.flush()?;
    Ok(report)
}

/// A body channel and the cells bound to it.
struct BoundChannel {
    label: String,
    /// Sensory (virtual cell) indices; inputs only.
    virtual_cells: Vec<usize>,
    /// Hidden indices.
    hidden_cells: Vec<usize>,
    /// A bound cell (for the channel's position).
    first_cell: Option<usize>,
}

struct BoundBody {
    inputs: Vec<BoundChannel>,
    outputs: Vec<BoundChannel>,
    /// Channels each virtual cell (sensory index) feeds.
    channels_of_virtual: Vec<Vec<usize>>,
    output_weight: f64,
    report: Value,
}

/// Resolve a body binding against the selected cells: explicit selectors
/// first, then label = annotation matches, else the channel stays unbound.
fn bind_body(
    b: &BodyBinding,
    cells: &[Cell],
    pop_names: &[&str],
    views: &[TableView<'_>],
    sets: Option<&Value>,
    rows: &[PopRows<'_>],
) -> Result<BoundBody> {
    b.validate()?;
    let n_virtual = cells.iter().filter(|c| c.role == Role::Sensory).count();
    // Lazily built per attribute: value -> cells.
    let mut by_attr: HashMap<&str, HashMap<String, Vec<usize>>> = HashMap::new();
    let mut set_masks: HashMap<&str, nodeset::Masks> = HashMap::new();
    let mut select = |label: &str, inputs: bool| -> Result<(Vec<usize>, String)> {
        let virtual_pop = if inputs {
            b.virtual_population(label)
        } else {
            None
        };
        if let Some(vp) = virtual_pop
            && vp.targets.is_none()
        {
            return Ok((Vec::new(), format!("virtual population {}", vp.name)));
        }
        let explicit = match virtual_pop {
            Some(vp) => vp.targets.as_ref(),
            None => b.map.get(label),
        };
        if let Some(sel) = explicit {
            let mut keep: Vec<bool> = vec![true; cells.len()];
            if let Some(name) = &sel.node_set {
                let Some(sets) = sets else {
                    return Err(crate::error::err(
                        crate::error::ErrorKind::NodeSetNotFound,
                        format!(
                            "body channel {label:?} names node set {name:?} but the circuit has no node sets"
                        ),
                    ));
                };
                if !set_masks.contains_key(name.as_str()) {
                    set_masks.insert(name.as_str(), nodeset::evaluate(sets, name, rows)?);
                }
                let masks = &set_masks[name.as_str()];
                for (c, cell) in cells.iter().enumerate() {
                    keep[c] &= masks
                        .get(pop_names[cell.pop])
                        .is_some_and(|m| m.get(cell.row).copied().unwrap_or(false));
                }
            }
            for (attr, values) in sel.attribute_conditions() {
                for (c, cell) in cells.iter().enumerate() {
                    if keep[c] {
                        keep[c] = views[cell.pop]
                            .exact_text(cell.row, attr)
                            .is_some_and(|v| values.iter().any(|x| *x == v));
                    }
                }
            }
            if !sel.nodes.is_empty() {
                let listed: BTreeSet<(&str, u64)> = sel
                    .nodes
                    .iter()
                    .filter_map(|n| {
                        let (p, id) = n.rsplit_once(':')?;
                        Some((p, id.trim().parse().ok()?))
                    })
                    .collect();
                for (c, cell) in cells.iter().enumerate() {
                    let id = rows
                        .get(cell.pop)
                        .and_then(|r| r.ids.get(cell.row).copied())
                        .unwrap_or(cell.id);
                    keep[c] &= listed.contains(&(pop_names[cell.pop], id));
                }
            }
            if let Some(vp) = virtual_pop {
                // A virtual projection reaches real cells only.
                let picked = (0..cells.len())
                    .filter(|&c| keep[c] && cells[c].role == Role::Hidden)
                    .collect();
                return Ok((
                    picked,
                    format!(
                        "virtual population {} projecting onto {}",
                        vp.name,
                        sel.describe()
                    ),
                ));
            }
            let picked = (0..cells.len()).filter(|&c| keep[c]).collect();
            return Ok((picked, sel.describe()));
        }
        for attr in &b.match_attributes {
            let index = by_attr.entry(attr.as_str()).or_insert_with(|| {
                let mut m: HashMap<String, Vec<usize>> = HashMap::new();
                for (c, cell) in cells.iter().enumerate() {
                    if let Some(v) = views[cell.pop].exact_text(cell.row, attr) {
                        m.entry(v).or_default().push(c);
                    }
                }
                m
            });
            if let Some(found) = index.get(label) {
                let found: Vec<usize> = found
                    .iter()
                    .copied()
                    .filter(|&c| inputs || cells[c].role == Role::Hidden)
                    .collect();
                if !found.is_empty() {
                    return Ok((found, format!("{attr} = label")));
                }
            }
        }
        Ok((Vec::new(), "unmatched".into()))
    };
    let mut channel_report: Vec<Value> = Vec::new();
    // Cells bound per channel label (inputs and outputs), for the groups.
    let mut bound_cells: HashMap<String, usize> = HashMap::new();
    let mut side = |labels: &[String], inputs: bool| -> Result<(Vec<BoundChannel>, Vec<String>)> {
        let mut out = Vec::with_capacity(labels.len());
        let mut unmatched = Vec::new();
        for label in labels {
            let (picked, basis) = select(label, inputs)?;
            let is_virtual = inputs && b.virtual_population(label).is_some();
            let mut ch = BoundChannel {
                label: label.clone(),
                virtual_cells: Vec::new(),
                hidden_cells: Vec::new(),
                first_cell: picked.first().copied(),
            };
            let mut virtual_ignored = 0usize;
            for &c in &picked {
                match (cells[c].role, inputs) {
                    (Role::Sensory, true) => ch.virtual_cells.push(cells[c].index),
                    (Role::Sensory, false) => virtual_ignored += 1,
                    (Role::Hidden, _) => ch.hidden_cells.push(cells[c].index),
                }
            }
            bound_cells.insert(
                label.clone(),
                ch.virtual_cells.len() + ch.hidden_cells.len(),
            );
            if is_virtual {
                // Reported with its population, not as matched or unmatched.
            } else if ch.virtual_cells.is_empty() && ch.hidden_cells.is_empty() {
                unmatched.push(label.clone());
            } else {
                channel_report.push(json!({
                    "label": label, "direction": if inputs { "input" } else { "output" },
                    "basis": basis, "virtual_cells": ch.virtual_cells.len(),
                    "hidden_cells": ch.hidden_cells.len(),
                    "virtual_cells_ignored": virtual_ignored,
                }));
            }
            out.push(ch);
        }
        Ok((out, unmatched))
    };
    let (inputs, in_unmatched) = side(&b.inputs, true)?;
    let (outputs, out_unmatched) = side(&b.outputs, false)?;
    let mut channels_of_virtual: Vec<Vec<usize>> = vec![Vec::new(); n_virtual];
    for (k, ch) in inputs.iter().enumerate() {
        for &sidx in &ch.virtual_cells {
            channels_of_virtual[sidx].push(k);
        }
    }
    let unbound_virtual = channels_of_virtual.iter().filter(|c| c.is_empty()).count();
    let virtual_channels: usize = b.virtual_populations.iter().map(|v| v.channels.len()).sum();
    let virtual_report: Vec<Value> = b
        .virtual_populations
        .iter()
        .map(|vp| {
            let cells: usize = vp
                .channels
                .iter()
                .map(|l| bound_cells.get(l).copied().unwrap_or(0))
                .sum();
            json!({
                "name": vp.name, "reason": vp.reason, "channels": vp.channels.len(),
                "kind": "virtual sensory population (not connectome data)",
                "targets": vp.targets.as_ref().map(|t| t.describe()),
                "target_cells": cells,
            })
        })
        .collect();
    let in_set: BTreeSet<&str> = b.inputs.iter().map(String::as_str).collect();
    let unmatched_set: BTreeSet<&str> = in_unmatched
        .iter()
        .chain(&out_unmatched)
        .map(String::as_str)
        .collect();
    let groups: BTreeMap<&str, Value> = b
        .groups
        .iter()
        .map(|(g, labels)| {
            let virtual_n = labels
                .iter()
                .filter(|l| in_set.contains(l.as_str()) && b.virtual_population(l).is_some())
                .count();
            let unmatched: Vec<&str> = labels
                .iter()
                .map(String::as_str)
                .filter(|l| unmatched_set.contains(l))
                .collect();
            let cells: usize = labels
                .iter()
                .map(|l| bound_cells.get(l).copied().unwrap_or(0))
                .sum();
            (
                g.as_str(),
                json!({
                    "channels": labels.len(),
                    "matched": labels.len() - virtual_n - unmatched.len(),
                    "virtual": virtual_n,
                    "unmatched": unmatched.len(),
                    "unmatched_labels": unmatched,
                    "cells": cells,
                }),
            )
        })
        .collect();
    let report = json!({
        "profile": b.profile, "graph": b.graph,
        "inputs": {"channels": inputs.len(),
                   "matched": inputs.len() - in_unmatched.len() - virtual_channels,
                   "virtual": virtual_channels,
                   "unmatched": in_unmatched},
        "outputs": {"channels": outputs.len(), "matched": outputs.len() - out_unmatched.len(),
                    "unmatched": out_unmatched},
        "matched_channels": channel_report,
        "virtual_cells": n_virtual,
        "virtual_cells_unbound": unbound_virtual,
        "match_attributes": b.match_attributes,
        "output_weight": b.output_weight,
        "groups": groups,
        "virtual_populations": virtual_report,
        "provenance": b.provenance,
    });
    Ok(BoundBody {
        inputs,
        outputs,
        channels_of_virtual,
        output_weight: b.output_weight,
        report,
    })
}

/// Sign from an edge type's model (Allen names `e2i.json`, `i2e.json`,
/// `instanteneousInh.json`, ...): presynaptic class first.
fn edge_model_sign(v: &TableView<'_>, i: usize) -> Option<f64> {
    let name = v
        .csv(i, "dynamics_params")
        .map(|x| x.text().to_ascii_lowercase())
        .unwrap_or_default();
    let model = v
        .text(i, "model_template")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let stem = name.trim_end_matches(".json");
    if stem.contains("inh") || stem.contains("gaba") || model.contains("gaba") {
        Some(-1.0)
    } else if stem.contains("exc") || model.contains("ampa") {
        Some(1.0)
    } else if let Some((a, _)) = stem.split_once('2') {
        match a.chars().last() {
            Some('i') => Some(-1.0),
            Some('e') => Some(1.0),
            _ => None,
        }
    } else {
        None
    }
}

/// What the runner does not (yet) simulate from what the store holds.
fn gap_list(store: &CircuitStore, compartments: &BTreeMap<String, u64>) -> Vec<String> {
    let mut g = vec![
        "per-connection delays: kept in the store; the dense runner uses its stage delay (1 tick) unless morphology routes are on".to_string(),
        "STP is per presynaptic type in the runner; SONATA's per-synapse u_syn/depression/facilitation spread is kept in the store".to_string(),
        "n_rrp_vesicles (multi-vesicular release) has no runner counterpart; stored".to_string(),
        "detailed conductance models (HOC templates, NMODL mechanisms, NeuroML) are stored verbatim and indexed per cell (sonata_channels), not executed: cells run as Izhikevich presets until the conductance-based tier (dynamics depth 4) runs".to_string(),
        "holding_current / threshold_current / input_resistance are stored and reported; not converted to tonic current".to_string(),
    ];
    if !compartments.is_empty() {
        g.push("afferent section/segment placement is stored; dendritic compartment classes need the morphology fidelity level".into());
    }
    if !store.morphologies.is_empty() {
        g.push("reconstructed morphologies (section trees, diameters, spines, organelles) are stored; the runner grows its own procedural morphology".into());
    }
    g
}
