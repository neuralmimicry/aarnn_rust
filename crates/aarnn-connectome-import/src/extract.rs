// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The complete BANC release in `aarnn-explorer-sparse-v1`, with a regional
//! view (docs/connectome-explorer/data-formats.md; drosophila.md section 2).
//!
//! Every neuron of the release is a hidden cell, in release order, and every
//! edge-list row with a non-zero count is an edge (rows naming the same pair
//! are summed), signed by its presynaptic cell's transmitter:
//! weight = count x sign x scale. Nothing is selected out: the import fails
//! if the document holds fewer neurons, connections or synapses than the
//! source ([`crate::retention`]).
//!
//! The view only says what an experiment touches:
//! 1. record: motor neurons of the view's legs and sides, each driving one
//!    output readout through the declared relay weight;
//! 2. show: premotor neurons, cells of the configured super classes with an
//!    edge of at least `premotor_min_synapses` onto a recorded motor neuron;
//! 3. stimulate: descending neurons and leg sensory neurons with an edge of
//!    at least their threshold onto a shown or recorded cell. Each gets one
//!    electrode input `stim_<id>` (role sensory) that drives the real cell
//!    through the declared electrode weight, so the stimulated cell keeps
//!    every one of its own inputs.
//!
//! Every other cell is a `context` cell: simulated with all its synapses,
//! not stimulated or recorded by the view's tasks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::banc::{self, Cell, Edge, Meta};
use crate::config::{ExtractConfig, NtSource, SignRule};
use crate::feather;
use crate::retention::Ledger;

pub const SPARSE_SCHEMA: &str = "aarnn-explorer-sparse-v1";
pub const REPORT_SCHEMA: &str = "aarnn-connectome-import-report-v2";

/// What a cell is in the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Descending,
    Sensory,
    Premotor,
    Motor,
    Context,
}

impl Group {
    pub fn name(self) -> &'static str {
        match self {
            Group::Descending => "descending",
            Group::Sensory => "sensory",
            Group::Premotor => "premotor",
            Group::Motor => "motor",
            Group::Context => "context",
        }
    }

    /// The view's use of the cell.
    pub fn view(self) -> &'static str {
        match self {
            Group::Descending | Group::Sensory => "stimulate",
            Group::Premotor => "show",
            Group::Motor => "record",
            Group::Context => "context",
        }
    }
}

/// The transmitter a cell's sign derives from, and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct NtDecision {
    /// Lower-case transmitter name, or `unknown`.
    pub nt: String,
    /// `verified`, `predicted`, `predicted-below-min-score` or `missing`.
    pub source: &'static str,
    pub score: Option<f64>,
    pub rule: SignRule,
}

const FAST: &[&str] = &["acetylcholine", "gaba", "glutamate", "glycine"];

pub fn nt_decision(c: &Cell, cfg: &ExtractConfig) -> NtDecision {
    let s = &cfg.signs;
    let rule_of = |nt: &str| match nt {
        "acetylcholine" => s.acetylcholine,
        "gaba" => s.gaba,
        "glutamate" => s.glutamate,
        "glycine" => s.glycine,
        _ => s.other,
    };
    if s.nt_source == NtSource::VerifiedThenPredicted {
        if let Some(v) = &c.nt_verified {
            let fast: BTreeSet<String> = v
                .split(',')
                .map(|x| x.trim().to_ascii_lowercase())
                .filter(|x| FAST.contains(&x.as_str()))
                .collect();
            if fast.len() == 1 {
                let nt = fast.into_iter().next().unwrap_or_default();
                return NtDecision {
                    rule: rule_of(&nt),
                    nt,
                    source: "verified",
                    score: c.nt_score,
                };
            }
        }
    }
    match &c.nt_predicted {
        Some(p) => {
            let nt = p.trim().to_ascii_lowercase();
            if c.nt_score.unwrap_or(0.0) < s.min_nt_score {
                NtDecision {
                    nt,
                    source: "predicted-below-min-score",
                    score: c.nt_score,
                    rule: s.other,
                }
            } else {
                NtDecision {
                    rule: rule_of(&nt),
                    nt,
                    source: "predicted",
                    score: c.nt_score,
                }
            }
        }
        None => NtDecision {
            nt: "unknown".into(),
            source: "missing",
            score: None,
            rule: s.other,
        },
    }
}

fn nt_short(nt: &str) -> String {
    match nt {
        "acetylcholine" => "ACh".into(),
        "gaba" => "GABA".into(),
        "glutamate" => "Glu".into(),
        "glycine" => "Gly".into(),
        x => x.to_string(),
    }
}

/// One imported neuron.
#[derive(Debug, Clone)]
pub struct Neuron {
    pub id: u64,
    pub group: Group,
    pub nt: NtDecision,
    /// Sign of every synapse the cell makes.
    pub sign: i8,
    /// Dynamics type (the key into `dynamics.cell_types`).
    pub dyn_type: String,
}

/// The result of a conversion: the document (without its edges, which are
/// streamed by [`Extract::write_doc`]), the edges and the report.
pub struct Extract {
    pub head: Value,
    /// Every connection, sorted by (pre, post), with its sign.
    pub edges: Vec<(Edge, i8)>,
    /// Electrode -> cell and motor neuron -> readout relays.
    pub relays: Vec<Value>,
    pub report: Value,
    pub neurons: Vec<Neuron>,
}

impl Extract {
    fn edge_json(e: &Edge, sign: i8) -> Value {
        json!({"pre": e.pre.to_string(), "post": e.post.to_string(), "count": e.count, "sign": sign, "class": "chemical"})
    }

    /// The whole document as one value (small networks and tests; use
    /// [`Extract::write_doc`] for a release).
    pub fn doc(&self) -> Value {
        let mut d = self.head.clone();
        let mut edges: Vec<Value> = self
            .edges
            .iter()
            .map(|(e, s)| Self::edge_json(e, *s))
            .collect();
        edges.extend(self.relays.iter().cloned());
        d["edges"] = Value::Array(edges);
        d
    }

    /// Stream the document (same content as [`Extract::doc`]).
    pub fn write_doc(&self, mut w: impl Write) -> Result<()> {
        let head = self.head.as_object().context("document head")?;
        w.write_all(b"{")?;
        for (k, v) in head {
            serde_json::to_writer(&mut w, k)?;
            w.write_all(b":")?;
            serde_json::to_writer(&mut w, v)?;
            w.write_all(b",")?;
        }
        w.write_all(b"\"edges\":[")?;
        let mut first = true;
        for (e, s) in &self.edges {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            serde_json::to_writer(&mut w, &Self::edge_json(e, *s))?;
        }
        for r in &self.relays {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            serde_json::to_writer(&mut w, r)?;
        }
        w.write_all(b"]}")?;
        Ok(())
    }
}

/// Source files of a conversion.
pub struct Sources<'a> {
    pub meta: &'a Path,
    pub edges: &'a Path,
}

fn in_list(v: &Option<String>, list: &[String]) -> bool {
    v.as_deref().is_some_and(|x| list.iter().any(|l| l == x))
}

fn sensory_leg_ok(c: &Cell, legs: &[String]) -> bool {
    // `body_part_sensory` can name several parts ("coxa,front_leg").
    c.body_part_sensory
        .as_deref()
        .is_some_and(|b| b.split(',').any(|p| legs.iter().any(|l| l == p.trim())))
}

fn class_short(c: &Cell) -> &str {
    match c.super_class.as_deref() {
        Some("ventral_nerve_cord_intrinsic") => "IN",
        Some("ascending") => "AN",
        Some("descending") => "DN",
        Some("motor") => "MN",
        Some(x) => x,
        None => "unknown",
    }
}

fn dyn_type(c: &Cell, group: Group, nt: &NtDecision) -> String {
    let n = nt_short(&nt.nt);
    match group {
        Group::Descending => format!("DN:{n}"),
        Group::Sensory => format!("SN:{}:{n}", c.cell_function.as_deref().unwrap_or("unknown")),
        Group::Premotor | Group::Context => format!("{}:{n}", class_short(c)),
        Group::Motor => "MN:leg".into(),
    }
}

pub const READOUT_TYPE: &str = "MN-readout";
pub const ELECTRODE_TYPE: &str = "electrode";

pub fn readout_id(mn: u64) -> String {
    format!("readout_{mn}")
}

pub fn electrode_id(cell: u64) -> String {
    format!("stim_{cell}")
}

fn quantiles(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return json!({"n": 0});
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    json!({"n": v.len(), "mean": mean, "p10": q(0.1), "median": q(0.5), "p90": q(0.9), "min": v[0], "max": v[v.len() - 1]})
}

/// Run the conversion over the two BANC files.
pub fn run(cfg: &ExtractConfig, src: &Sources) -> Result<Extract> {
    let meta = banc::load_meta(src.meta)?;
    let mut rows: Vec<Edge> = Vec::new();
    let mut zero = 0u64;
    let total = banc::scan_edges(src.edges, |e| {
        if e.count == 0 {
            zero += 1;
        } else {
            rows.push(e);
        }
    })?;
    let files = [src.meta, src.edges]
        .iter()
        .map(|p| -> Result<Value> {
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .context("source file name")?;
            Ok(json!({"path": format!("{}{}", cfg.dataset.source_prefix, name), "sha256": feather::sha256_file(p)?}))
        })
        .collect::<Result<Vec<_>>>()?;
    convert(cfg, &meta, rows, zero, total, files)
}

/// The view: which cells the experiment records, shows and stimulates
/// (pure; every other cell is context).
pub fn view(cfg: &ExtractConfig, meta: &Meta, edges: &[Edge]) -> HashMap<u64, Group> {
    let s = &cfg.view;
    let eligible = |c: &Cell| !s.proofread_only || c.proofread;
    let mut out: HashMap<u64, Group> = HashMap::new();
    for c in &meta.cells {
        if c.is(&c.super_class, &s.motor_super_class)
            && in_list(&c.body_part_effector, &s.legs)
            && in_list(&c.side, &s.sides)
            && eligible(c)
        {
            out.insert(c.id, Group::Motor);
        }
    }
    let mut premotor: Vec<u64> = Vec::new();
    for e in edges {
        if out.get(&e.post) == Some(&Group::Motor) && e.count >= s.hidden.premotor_min_synapses {
            if let Some(c) = meta.get(e.pre) {
                if !out.contains_key(&c.id)
                    && eligible(c)
                    && in_list(&c.super_class, &s.hidden.premotor_super_classes)
                {
                    premotor.push(c.id);
                }
            }
        }
    }
    for id in premotor {
        out.insert(id, Group::Premotor);
    }
    let targets: HashSet<u64> = out.keys().copied().collect();
    let inp = &s.inputs;
    let mut inputs: Vec<(u64, Group)> = Vec::new();
    for e in edges {
        if !targets.contains(&e.post) || targets.contains(&e.pre) {
            continue;
        }
        let Some(c) = meta.get(e.pre) else {
            continue;
        };
        if !eligible(c) {
            continue;
        }
        if c.is(&c.super_class, &inp.descending_super_class)
            && e.count >= inp.descending_min_synapses
        {
            inputs.push((c.id, Group::Descending));
        } else if in_list(&c.super_class, &inp.sensory_super_classes)
            && in_list(&c.cell_function, &inp.sensory_functions)
            && sensory_leg_ok(c, &s.legs)
            && in_list(&c.side, &s.sides)
            && e.count >= inp.sensory_min_synapses
        {
            inputs.push((c.id, Group::Sensory));
        }
    }
    for (id, g) in inputs {
        out.insert(id, g);
    }
    out
}

/// Sum rows that name the same (pre, post) pair; sorted by (pre, post).
fn merge_pairs(mut rows: Vec<Edge>) -> Result<Vec<Edge>> {
    rows.sort_unstable_by_key(|e| (e.pre, e.post));
    let mut out: Vec<Edge> = Vec::with_capacity(rows.len());
    for e in rows {
        match out.last_mut() {
            Some(l) if l.pre == e.pre && l.post == e.post => {
                l.count = l
                    .count
                    .checked_add(e.count)
                    .context("summed synapse count overflows u32")?;
            }
            _ => out.push(e),
        }
    }
    Ok(out)
}

/// Convert the loaded release (pure apart from the inputs; the I/O lives in
/// [`run`]). `rows` are the edge-list rows with a non-zero count, `zero`
/// the number of rows with count 0 and `total` all rows.
pub fn convert(
    cfg: &ExtractConfig,
    meta: &Meta,
    rows: Vec<Edge>,
    zero: u64,
    total: u64,
    files: Vec<Value>,
) -> Result<Extract> {
    cfg.validate()?;
    let s = &cfg.view;
    let av = cfg.assumption_version();
    let super_of = |id: u64| -> String {
        meta.get(id)
            .map(|c| c.super_class.clone().unwrap_or_else(|| "(none)".into()))
            .unwrap_or_else(|| "(id not in the metadata)".into())
    };
    let mut ledger = Ledger::new();
    for c in &meta.cells {
        ledger.source(
            format!("neurons: {}", c.super_class.as_deref().unwrap_or("(none)")),
            1,
        );
    }
    let raw_rows = rows.len() as u64;
    ledger.source("edge rows with a non-zero count", raw_rows);
    for e in &rows {
        ledger.source(format!("synapses from {}", super_of(e.pre)), e.count as u64);
    }
    let groups = view(cfg, meta, &rows);
    // Neurons, in release order.
    let mut neurons: Vec<Neuron> = Vec::with_capacity(meta.cells.len());
    for c in &meta.cells {
        let group = groups.get(&c.id).copied().unwrap_or(Group::Context);
        let nt = nt_decision(c, cfg);
        let rule = if c.is(&c.super_class, &s.motor_super_class) {
            cfg.signs.motor_outputs
        } else {
            nt.rule
        };
        let sign = rule
            .sign()
            .with_context(|| format!("cell {}: no sign (exclude is refused)", c.id))?;
        neurons.push(Neuron {
            id: c.id,
            group,
            dyn_type: dyn_type(c, group, &nt),
            nt,
            sign,
        });
    }
    let index: HashMap<u64, usize> = neurons.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    // Edges: every row whose two ends are known; rows naming the same pair
    // are summed into one connection.
    let mut rows = rows;
    rows.sort_unstable_by_key(|e| (e.pre, e.post));
    let distinct = rows
        .iter()
        .enumerate()
        .filter(|(i, e)| *i == 0 || (rows[i - 1].pre, rows[i - 1].post) != (e.pre, e.post))
        .count() as u64;
    ledger.source("connections (distinct pre -> post)", distinct);
    let known: Vec<Edge> = rows
        .into_iter()
        .filter(|e| index.contains_key(&e.pre) && index.contains_key(&e.post))
        .collect();
    let known_rows = known.len() as u64;
    let merged = merge_pairs(known)?;
    let edges: Vec<(Edge, i8)> = merged
        .into_iter()
        .map(|e| (e, neurons[index[&e.pre]].sign))
        .collect();
    ledger.placed("edge rows with a non-zero count", known_rows);
    ledger.placed("connections (distinct pre -> post)", edges.len() as u64);
    for (e, _) in &edges {
        ledger.placed(format!("synapses from {}", super_of(e.pre)), e.count as u64);
    }
    // Neurons placed: counted from the document's cells below.
    let mut neurons_j: Vec<Value> = Vec::with_capacity(neurons.len());
    let cell = |id: u64| meta.get(id).context("cell missing from metadata");
    for n in &neurons {
        let c = cell(n.id)?;
        let body_part = if n.group == Group::Sensory
            || (n.group == Group::Context && c.body_part_effector.is_none())
        {
            c.body_part_sensory.clone()
        } else {
            c.body_part_effector.clone()
        };
        let mut o = json!({
            "id": n.id.to_string(),
            "role": "hidden",
            "type": n.dyn_type,
            "region": c.neuromere.clone().or(c.region.clone()).unwrap_or_default(),
            "position_kind": if c.position_nm.is_some() { "measured" } else { "unknown" },
            "group": n.group.name(),
            "view": n.group.view(),
            "proofread": c.proofread,
            "super_class": c.super_class,
            "cell_class": c.cell_class,
            "cell_sub_class": c.cell_sub_class,
            "cell_type": c.cell_type,
            "manc_cell_type": c.manc_cell_type,
            "fafb_cell_type": c.fafb_cell_type,
            "side": c.side,
            "neuromere": c.neuromere,
            "nerve": c.nerve,
            "hemilineage": c.hemilineage,
            "cns_network": c.cns_network,
            "body_part": body_part,
            "peripheral_target_type": c.peripheral_target_type,
            "cell_function": c.cell_function,
            "nt": n.nt.nt,
            "nt_source": n.nt.source,
            "nt_score": n.nt.score,
            "sign": n.sign,
            "sign_source": if c.is(&c.super_class, &s.motor_super_class) {
                format!("motor outputs: {:?} ({})", cfg.signs.motor_outputs, cfg.signs.rule_set)
            } else {
                format!("{} {}{} -> {:?} ({})", n.nt.source, n.nt.nt,
                    n.nt.score.map(|x| format!(" (score {x:.4})")).unwrap_or_default(),
                    n.nt.rule, cfg.signs.rule_set)
            },
        });
        if let Some(p) = c.position_nm {
            o["position"] = json!(p);
        }
        ledger.placed(
            format!("neurons: {}", c.super_class.as_deref().unwrap_or("(none)")),
            1,
        );
        neurons_j.push(o);
    }
    // View nodes: one electrode per stimulated cell, one readout per
    // recorded motor neuron.
    let mut relays: Vec<Value> = Vec::new();
    let mut electrodes = 0usize;
    for n in neurons
        .iter()
        .filter(|n| matches!(n.group, Group::Descending | Group::Sensory))
    {
        let c = cell(n.id)?;
        let mut o = json!({
            "id": electrode_id(n.id),
            "role": "sensory",
            "type": ELECTRODE_TYPE,
            "region": "electrode",
            "position_kind": if c.position_nm.is_some() { "inferred" } else { "unknown" },
            "group": n.group.name(),
            "view": "electrode",
            "stim_of": n.id.to_string(),
            "super_class": c.super_class,
            "cell_type": c.cell_type,
            "manc_cell_type": c.manc_cell_type,
            "side": c.side,
            "nerve": c.nerve,
            "body_part": if n.group == Group::Sensory { c.body_part_sensory.clone() } else { c.body_part_effector.clone() },
            "peripheral_target_type": c.peripheral_target_type,
            "cell_function": c.cell_function,
        });
        if let Some(p) = c.position_nm {
            o["position"] = json!(p);
        }
        neurons_j.push(o);
        relays.push(json!({"pre": electrode_id(n.id), "post": n.id.to_string(), "weight": s.electrode_weight, "class": "chemical", "relay": "electrode"}));
        electrodes += 1;
    }
    let motors: Vec<u64> = neurons
        .iter()
        .filter(|n| n.group == Group::Motor)
        .map(|n| n.id)
        .collect();
    for &m in &motors {
        let c = cell(m)?;
        let mut o = json!({
            "id": readout_id(m),
            "role": "output",
            "type": READOUT_TYPE,
            "region": "readout",
            "position_kind": if c.position_nm.is_some() { "inferred" } else { "unknown" },
            "group": "readout",
            "view": "readout",
            "readout_of": m.to_string(),
            "cell_type": c.cell_type,
            "manc_cell_type": c.manc_cell_type,
            "side": c.side,
            "nerve": c.nerve,
            "body_part": c.body_part_effector,
            "peripheral_target_type": c.peripheral_target_type,
        });
        if let Some(p) = c.position_nm {
            o["position"] = json!(p);
        }
        neurons_j.push(o);
        relays.push(json!({"pre": m.to_string(), "post": readout_id(m), "weight": s.readout_weight, "class": "chemical", "relay": "readout"}));
    }
    // Retention: every neuron, row and synapse of the source is placed.
    let retention = ledger.check()?;
    // Dynamics: one declared type per dynamics class present.
    let mut types: BTreeSet<String> = neurons.iter().map(|n| n.dyn_type.clone()).collect();
    types.insert(READOUT_TYPE.into());
    let mut cell_types = serde_json::Map::new();
    for t in &types {
        let mut b: serde_json::Map<String, Value> = cfg
            .dynamics
            .default_bio
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if let Some(o) = cfg.dynamics.type_bio.get(t) {
            for (k, v) in o {
                b.insert(k.clone(), v.clone());
            }
        }
        cell_types.insert(t.clone(), Value::Object(b));
    }
    let unused_type_bio: Vec<&String> = cfg
        .dynamics
        .type_bio
        .keys()
        .filter(|k| !types.contains(*k))
        .collect();
    let count = |g: Group| neurons.iter().filter(|n| n.group == g).count();
    let (dn, sn, pm, mn, ctx) = (
        count(Group::Descending),
        count(Group::Sensory),
        count(Group::Premotor),
        count(Group::Motor),
        count(Group::Context),
    );
    let syn: u64 = edges.iter().map(|(e, _)| e.count as u64).sum();
    let inh = edges.iter().filter(|(_, s)| *s < 0).count();
    let selfs = edges.iter().filter(|(e, _)| e.pre == e.post).count();
    let coverage = format!(
        "complete release: {} neurons, {} connections ({} synapses); view {} ({}): legs {} sides {}, proofread_only {}; records {} motor neurons (one readout each), shows {} premotor ({} >= {} syn onto a recorded motor neuron), stimulates {} descending (>= {} syn) and {} sensory {:?} (>= {} syn) through one electrode each; {} context cells",
        neurons.len(),
        edges.len(),
        syn,
        cfg.name,
        av,
        s.legs.join("+"),
        s.sides.join("+"),
        s.proofread_only,
        mn,
        pm,
        s.hidden.premotor_super_classes.join("+"),
        s.hidden.premotor_min_synapses,
        dn,
        s.inputs.descending_min_synapses,
        sn,
        s.inputs.sensory_functions,
        s.inputs.sensory_min_synapses,
        ctx
    );
    let mut net_overrides = serde_json::Map::new();
    for (k, v) in &cfg.dynamics.net_overrides {
        net_overrides.insert(k.clone(), v.clone());
    }
    let head = json!({
        "schema": SPARSE_SCHEMA,
        "dataset": {
            "name": cfg.dataset.name,
            "version": cfg.dataset.version,
            "specimen": cfg.dataset.specimen,
            "coverage": coverage,
            "licence": cfg.dataset.licence,
            "source_files": files,
        },
        "units": {"weight": "synapse-count", "delay": "ticks", "position": "nm"},
        "neurons": neurons_j,
        "dynamics": {
            "cell_types": cell_types,
            "weight_conversion": "count-sign-scale",
            "scale": cfg.dynamics.scale,
            "assumption_version": av,
            "net_overrides": net_overrides,
        },
    });
    // Report.
    let mut by_super: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_view: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_type: BTreeMap<String, u64> = BTreeMap::new();
    for n in &neurons {
        let c = cell(n.id)?;
        *by_super
            .entry(c.super_class.clone().unwrap_or_else(|| "(none)".into()))
            .or_insert(0) += 1;
        *by_type.entry(n.dyn_type.clone()).or_insert(0) += 1;
        if n.group != Group::Context {
            *by_view
                .entry(format!(
                    "{} {} {}",
                    n.group.name(),
                    c.body_part_effector
                        .as_deref()
                        .or(c.neuromere.as_deref())
                        .unwrap_or("-"),
                    c.side.as_deref().unwrap_or("-")
                ))
                .or_insert(0) += 1;
        }
    }
    // How much of each viewed cell's input comes from other viewed cells
    // (the rest arrives from context cells, which the old extract dropped).
    let in_view: HashSet<u64> = groups.keys().copied().collect();
    let mut all_in: HashMap<u64, u64> = HashMap::new();
    let mut view_in: HashMap<u64, u64> = HashMap::new();
    for (e, _) in &edges {
        if in_view.contains(&e.post) {
            *all_in.entry(e.post).or_insert(0) += e.count as u64;
            if in_view.contains(&e.pre) {
                *view_in.entry(e.post).or_insert(0) += e.count as u64;
            }
        }
    }
    let share = |g: Group| {
        quantiles(
            neurons
                .iter()
                .filter(|n| n.group == g)
                .map(|n| {
                    let t = all_in.get(&n.id).copied().unwrap_or(0);
                    if t == 0 {
                        0.0
                    } else {
                        view_in.get(&n.id).copied().unwrap_or(0) as f64 / t as f64
                    }
                })
                .collect(),
        )
    };
    let report = json!({
        "schema": REPORT_SCHEMA,
        "config": cfg,
        "assumption_version": av,
        "source_files": head["dataset"]["source_files"],
        "metadata_rows": meta.rows,
        "edge_rows": total,
        "retention": retention,
        "counts": {
            "neurons": neurons.len(),
            "by_super_class": by_super,
            "view": {"record_motor": mn, "show_premotor": pm, "stimulate_descending": dn,
                     "stimulate_sensory": sn, "context": ctx},
            "nodes": {"cells": neurons.len(), "electrodes": electrodes, "readouts": mn,
                      "total": neurons.len() + electrodes + mn},
            "view_by_group_leg_side": by_view,
            "by_type": by_type,
        },
        "edges": {
            "rows": total,
            "zero_count_rows": zero,
            "rows_with_synapses": raw_rows,
            "connections": edges.len(),
            "synapses": syn,
            "inhibitory": inh,
            "excitatory": edges.len() - inh,
            "self_connections": selfs,
            "relays": {"electrodes": electrodes, "readouts": mn,
                       "electrode_weight": s.electrode_weight, "readout_weight": s.readout_weight},
        },
        "view_input_share": {
            "definition": "per viewed cell: input synapses from other viewed cells / all its input synapses (the rest come from context cells, which are imported and simulated)",
            "premotor": share(Group::Premotor),
            "motor": share(Group::Motor),
        },
        "unused_type_bio": unused_type_bio,
    });
    Ok(Extract {
        head,
        edges,
        relays,
        report,
        neurons,
    })
}
