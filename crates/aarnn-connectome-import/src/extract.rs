// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Circuit selection and conversion to `aarnn-explorer-sparse-v1`
//! (docs/connectome-explorer/data-formats.md; drosophila.md section 2).
//!
//! Selection, in order (every step is configured and counted):
//! 1. outputs: motor neurons of the selected legs and sides;
//! 2. hidden: premotor neurons, i.e. cells of the configured super classes
//!    with an edge of at least `premotor_min_synapses` onto one of them
//!    (plus the motor neurons themselves in `hidden-with-readout` mode);
//! 3. inputs: descending neurons and leg sensory neurons with an edge of at
//!    least their threshold onto a hidden or motor cell.
//!
//! A cell whose transmitter maps to `exclude` is removed and counted. The
//! sign of every edge is its presynaptic cell's transmitter sign. Edges are
//! kept when both ends are selected, the count is at least `min_count` and
//! the native format has a slot for the pair; everything else is counted by
//! reason in the report.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::banc::{self, Cell, Edge, Meta};
use crate::config::{ExtractConfig, MotorMode, NtSource, SignRule};
use crate::feather;

pub const SPARSE_SCHEMA: &str = "aarnn-explorer-sparse-v1";
pub const REPORT_SCHEMA: &str = "aarnn-connectome-import-report-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    Sensory,
    Hidden,
    Output,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Sensory => "sensory",
            Role::Hidden => "hidden",
            Role::Output => "output",
        }
    }
}

/// What a selected neuron is in the circuit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Descending,
    Sensory,
    Premotor,
    Motor,
}

impl Group {
    fn name(self) -> &'static str {
        match self {
            Group::Descending => "descending",
            Group::Sensory => "sensory",
            Group::Premotor => "premotor",
            Group::Motor => "motor",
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

/// One selected neuron.
#[derive(Debug, Clone)]
pub struct Selected {
    pub id: u64,
    pub group: Group,
    pub role: Role,
    pub nt: NtDecision,
    /// Dynamics type (the key into `dynamics.cell_types`).
    pub dyn_type: String,
}

/// Counters by reason, with synapse sums.
#[derive(Debug, Default, Clone)]
pub struct Tally {
    pub edges: u64,
    pub synapses: u64,
}

impl Tally {
    fn add(&mut self, count: u32) {
        self.edges += 1;
        self.synapses += count as u64;
    }

    fn json(&self) -> Value {
        json!({"edges": self.edges, "synapses": self.synapses})
    }
}

/// The result of a conversion: the sparse document and the report.
pub struct Extract {
    pub doc: Value,
    pub report: Value,
    pub neurons: Vec<Selected>,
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

fn dyn_type(c: &Cell, group: Group, nt: &NtDecision) -> String {
    let n = nt_short(&nt.nt);
    match group {
        Group::Descending => format!("DN:{n}"),
        Group::Sensory => format!("SN:{}:{n}", c.cell_function.as_deref().unwrap_or("unknown")),
        Group::Premotor => {
            let p = match c.super_class.as_deref() {
                Some("ventral_nerve_cord_intrinsic") => "IN",
                Some("ascending") => "AN",
                Some(x) => x,
                None => "unknown",
            };
            format!("{p}:{n}")
        }
        Group::Motor => "MN:leg".into(),
    }
}

pub const READOUT_TYPE: &str = "MN-readout";

pub fn readout_id(mn: u64) -> String {
    format!("readout_{mn}")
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
    let min = cfg.edges.min_count;
    let mut strong: Vec<Edge> = Vec::new();
    let mut total_rows = 0u64;
    let rows = banc::scan_edges(src.edges, |e| {
        total_rows += 1;
        if e.count >= min {
            strong.push(e);
        }
    })?;
    debug_assert_eq!(rows, total_rows);
    let sel = select(cfg, &meta, &strong)?;
    // Second pass: per-cell total input (all counts, all presynaptic cells)
    // and below-threshold connections inside the selection.
    let ids: HashMap<u64, usize> = sel
        .neurons
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let mut total_in: HashMap<u64, u64> = HashMap::new();
    let mut below = Tally::default();
    banc::scan_edges(src.edges, |e| {
        if let Some(&i) = ids.get(&e.post) {
            if sel.neurons[i].role != Role::Sensory {
                *total_in.entry(e.post).or_insert(0) += e.count as u64;
            }
            if e.count < min && ids.contains_key(&e.pre) {
                below.add(e.count);
            }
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
    assemble(cfg, &meta, sel, files, total_in, below, rows)
}

/// Selection state before assembly.
pub struct Selection {
    pub neurons: Vec<Selected>,
    pub edges: Vec<(Edge, i8)>,
    pub dropped: BTreeMap<&'static str, Tally>,
    pub excluded: BTreeMap<String, u64>,
    pub unknown_ids: u64,
}

/// Select the circuit from the metadata and the edges at or above
/// `min_count` (pure; the I/O lives in [`run`]).
pub fn select(cfg: &ExtractConfig, meta: &Meta, strong: &[Edge]) -> Result<Selection> {
    let s = &cfg.selection;
    let eligible = |c: &Cell| !s.proofread_only || c.proofread;
    let mut excluded: BTreeMap<String, u64> = BTreeMap::new();
    // 1. Motor neurons.
    let motor: BTreeSet<u64> = meta
        .cells
        .iter()
        .filter(|c| {
            c.is(&c.super_class, &s.motor_super_class)
                && in_list(&c.body_part_effector, &s.legs)
                && in_list(&c.side, &s.sides)
                && eligible(c)
        })
        .map(|c| c.id)
        .collect();
    let keep_signed = |c: &Cell, group: Group, excluded: &mut BTreeMap<String, u64>| {
        let d = nt_decision(c, cfg);
        if d.rule == SignRule::Exclude {
            *excluded
                .entry(format!(
                    "{}: transmitter {} ({})",
                    group.name(),
                    d.nt,
                    d.source
                ))
                .or_insert(0) += 1;
            None
        } else {
            Some(d)
        }
    };
    // 2. Premotor.
    let mut premotor_c: BTreeSet<u64> = BTreeSet::new();
    for e in strong {
        if motor.contains(&e.post) && e.count >= s.hidden.premotor_min_synapses {
            match meta.get(e.pre) {
                Some(c)
                    if !motor.contains(&c.id)
                        && eligible(c)
                        && in_list(&c.super_class, &s.hidden.premotor_super_classes) =>
                {
                    premotor_c.insert(c.id);
                }
                _ => {}
            }
        }
    }
    let mut neurons: Vec<Selected> = Vec::new();
    let mut premotor: BTreeSet<u64> = BTreeSet::new();
    for &id in &premotor_c {
        let c = meta.get(id).context("premotor cell")?;
        if let Some(d) = keep_signed(c, Group::Premotor, &mut excluded) {
            premotor.insert(id);
            neurons.push(Selected {
                id,
                group: Group::Premotor,
                role: Role::Hidden,
                dyn_type: dyn_type(c, Group::Premotor, &d),
                nt: d,
            });
        }
    }
    let motor_role = match s.motor_mode {
        MotorMode::Output => Role::Output,
        MotorMode::HiddenWithReadout => Role::Hidden,
    };
    for &id in &motor {
        let c = meta.get(id).context("motor cell")?;
        let d = nt_decision(c, cfg);
        neurons.push(Selected {
            id,
            group: Group::Motor,
            role: motor_role,
            dyn_type: dyn_type(c, Group::Motor, &d),
            nt: d,
        });
    }
    // 3. Inputs onto the circuit (hidden and motor cells).
    let targets: HashSet<u64> = premotor.iter().chain(motor.iter()).copied().collect();
    let inp = &s.inputs;
    let mut dn_c: BTreeSet<u64> = BTreeSet::new();
    let mut sn_c: BTreeSet<u64> = BTreeSet::new();
    for e in strong {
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
            dn_c.insert(c.id);
        } else if in_list(&c.super_class, &inp.sensory_super_classes)
            && in_list(&c.cell_function, &inp.sensory_functions)
            && sensory_leg_ok(c, &s.legs)
            && in_list(&c.side, &s.sides)
            && e.count >= inp.sensory_min_synapses
        {
            sn_c.insert(c.id);
        }
    }
    let mut inputs: Vec<Selected> = Vec::new();
    for (set, group) in [(&dn_c, Group::Descending), (&sn_c, Group::Sensory)] {
        for &id in set {
            let c = meta.get(id).context("input cell")?;
            if let Some(d) = keep_signed(c, group, &mut excluded) {
                inputs.push(Selected {
                    id,
                    group,
                    role: Role::Sensory,
                    dyn_type: dyn_type(c, group, &d),
                    nt: d,
                });
            }
        }
    }
    inputs.append(&mut neurons);
    let neurons = inputs;
    // 4. Edges.
    let index: HashMap<u64, usize> = neurons.iter().enumerate().map(|(i, n)| (n.id, i)).collect();
    let mut dropped: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let mut edges: Vec<(Edge, i8)> = Vec::new();
    // Edges between a selected cell and an ID the metadata does not know.
    let mut unknown_ids = 0u64;
    for e in strong {
        let (Some(&a), Some(&b)) = (index.get(&e.pre), index.get(&e.post)) else {
            if (index.contains_key(&e.pre) && meta.get(e.post).is_none())
                || (index.contains_key(&e.post) && meta.get(e.pre).is_none())
            {
                unknown_ids += 1;
            }
            continue;
        };
        let (na, nb) = (&neurons[a], &neurons[b]);
        let reason = if na.group == Group::Motor {
            match (s.motor_mode, cfg.signs.motor_outputs.sign()) {
                (MotorMode::HiddenWithReadout, Some(_)) if nb.role != Role::Sensory => None,
                _ => Some("motor-neuron central output (not modelled)"),
            }
        } else if nb.role == Role::Sensory {
            Some("onto an input neuron (inputs are imposed)")
        } else if na.role == Role::Sensory && nb.role == Role::Output {
            Some("input -> output (no native slot in motor-mode output)")
        } else {
            None
        };
        if let Some(r) = reason {
            dropped.entry(r).or_default().add(e.count);
            continue;
        }
        let sign = if na.group == Group::Motor {
            cfg.signs.motor_outputs.sign()
        } else {
            na.nt.rule.sign()
        }
        .context("kept edge without a sign")?;
        edges.push((*e, sign));
    }
    edges.sort();
    Ok(Selection {
        neurons,
        edges,
        dropped,
        excluded,
        unknown_ids,
    })
}

fn assemble(
    cfg: &ExtractConfig,
    meta: &Meta,
    sel: Selection,
    files: Vec<Value>,
    total_in: HashMap<u64, u64>,
    below: Tally,
    edge_rows: u64,
) -> Result<Extract> {
    let s = &cfg.selection;
    let readout = s.motor_mode == MotorMode::HiddenWithReadout;
    let av = cfg.assumption_version();
    let mut neurons_j: Vec<Value> = Vec::new();
    let cell = |id: u64| meta.get(id).context("selected cell missing from metadata");
    for n in &sel.neurons {
        let c = cell(n.id)?;
        let mut o = json!({
            "id": n.id.to_string(),
            "role": n.role.name(),
            "type": n.dyn_type,
            "region": c.neuromere.clone().or(c.region.clone()).unwrap_or_default(),
            "position_kind": if c.position_nm.is_some() { "measured" } else { "unknown" },
            "group": n.group.name(),
            "super_class": c.super_class,
            "cell_class": c.cell_class,
            "cell_type": c.cell_type,
            "manc_cell_type": c.manc_cell_type,
            "side": c.side,
            "neuromere": c.neuromere,
            "nerve": c.nerve,
            "hemilineage": c.hemilineage,
            "cns_network": c.cns_network,
            "body_part": if n.group == Group::Sensory { c.body_part_sensory.clone() } else { c.body_part_effector.clone() },
            "peripheral_target_type": c.peripheral_target_type,
            "cell_function": c.cell_function,
            "nt": n.nt.nt,
            "nt_source": n.nt.source,
            "nt_score": n.nt.score,
            "sign": if n.group == Group::Motor { cfg.signs.motor_outputs.sign() } else { n.nt.rule.sign() },
            "sign_source": if n.group == Group::Motor {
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
        neurons_j.push(o);
    }
    let motors: Vec<u64> = sel
        .neurons
        .iter()
        .filter(|n| n.group == Group::Motor)
        .map(|n| n.id)
        .collect();
    if readout {
        for &m in &motors {
            let c = cell(m)?;
            let mut o = json!({
                "id": readout_id(m),
                "role": "output",
                "type": READOUT_TYPE,
                "region": "readout",
                "position_kind": if c.position_nm.is_some() { "inferred" } else { "unknown" },
                "group": "readout",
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
        }
    }
    let mut edges_j: Vec<Value> = sel
        .edges
        .iter()
        .map(|(e, sign)| {
            json!({"pre": e.pre.to_string(), "post": e.post.to_string(), "count": e.count, "sign": sign, "class": "chemical"})
        })
        .collect();
    if readout {
        for &m in &motors {
            edges_j.push(json!({"pre": m.to_string(), "post": readout_id(m), "weight": s.readout_weight, "class": "chemical"}));
        }
    }
    // Dynamics: one declared type per dynamics class present.
    let mut types: BTreeSet<String> = sel
        .neurons
        .iter()
        .filter(|n| n.role != Role::Sensory)
        .map(|n| n.dyn_type.clone())
        .collect();
    if readout {
        types.insert(READOUT_TYPE.into());
    }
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
    let groups = |g: Group| sel.neurons.iter().filter(|n| n.group == g).count();
    let (dn, sn, pm, mn) = (
        groups(Group::Descending),
        groups(Group::Sensory),
        groups(Group::Premotor),
        groups(Group::Motor),
    );
    let coverage = format!(
        "{} extract ({}): legs {} sides {}, proofread_only {}; outputs {} motor neurons ({}); hidden {} premotor ({} >= {} syn onto a motor neuron){}; inputs {} descending (>= {} syn), {} sensory {:?} (>= {} syn); edges >= {} synapses; {} kept",
        cfg.name,
        av,
        s.legs.join("+"),
        s.sides.join("+"),
        s.proofread_only,
        mn,
        match s.motor_mode {
            MotorMode::Output => "output neurons",
            MotorMode::HiddenWithReadout => "hidden, each with one output readout",
        },
        pm,
        s.hidden.premotor_super_classes.join("+"),
        s.hidden.premotor_min_synapses,
        if readout {
            format!(" + {mn} motor")
        } else {
            String::new()
        },
        dn,
        s.inputs.descending_min_synapses,
        sn,
        s.inputs.sensory_functions,
        s.inputs.sensory_min_synapses,
        cfg.edges.min_count,
        sel.edges.len()
    );
    let mut net_overrides = serde_json::Map::new();
    for (k, v) in &cfg.dynamics.net_overrides {
        net_overrides.insert(k.clone(), v.clone());
    }
    let doc = json!({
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
        "edges": edges_j,
        "dynamics": {
            "cell_types": cell_types,
            "weight_conversion": "count-sign-scale",
            "scale": cfg.dynamics.scale,
            "assumption_version": av,
            "net_overrides": net_overrides,
        },
    });
    // Report.
    let mut by: BTreeMap<String, u64> = BTreeMap::new();
    for n in &sel.neurons {
        let c = cell(n.id)?;
        *by.entry(format!(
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
    let mut by_type: BTreeMap<String, u64> = BTreeMap::new();
    for n in &sel.neurons {
        *by_type
            .entry(format!("{} {}", n.role.name(), n.dyn_type))
            .or_insert(0) += 1;
    }
    let mut modelled: HashMap<u64, u64> = HashMap::new();
    for (e, _) in &sel.edges {
        *modelled.entry(e.post).or_insert(0) += e.count as u64;
    }
    let cov = |g: Group| {
        quantiles(
            sel.neurons
                .iter()
                .filter(|n| n.group == g)
                .map(|n| {
                    let t = total_in.get(&n.id).copied().unwrap_or(0);
                    if t == 0 {
                        0.0
                    } else {
                        modelled.get(&n.id).copied().unwrap_or(0) as f64 / t as f64
                    }
                })
                .collect(),
        )
    };
    let kept_syn: u64 = sel.edges.iter().map(|(e, _)| e.count as u64).sum();
    let inh = sel.edges.iter().filter(|(_, s)| *s < 0).count();
    let dropped: serde_json::Map<String, Value> = sel
        .dropped
        .iter()
        .map(|(k, v)| (k.to_string(), v.json()))
        .collect();
    let report = json!({
        "schema": REPORT_SCHEMA,
        "config": cfg,
        "assumption_version": av,
        "source_files": doc["dataset"]["source_files"],
        "metadata_rows": meta.rows,
        "edge_rows": edge_rows,
        "counts": {
            "inputs": {"descending": dn, "sensory": sn, "total": dn + sn},
            "hidden": {"premotor": pm, "motor": if readout { mn } else { 0 }, "total": pm + if readout { mn } else { 0 }},
            "outputs": if readout { json!({"motor_readouts": mn}) } else { json!({"motor": mn}) },
            "neurons_total": sel.neurons.len() + if readout { mn } else { 0 },
            "by_group_leg_side": by,
            "by_role_type": by_type,
        },
        "edges": {
            "kept": {"edges": sel.edges.len(), "synapses": kept_syn, "inhibitory": inh, "excitatory": sel.edges.len() - inh,
                      "readout_relays": if readout { mn } else { 0 }},
            "dropped": dropped,
            "below_min_count_inside_selection": below.json(),
            "edges_referencing_unknown_ids": sel.unknown_ids,
        },
        "excluded_neurons": sel.excluded,
        "input_coverage_of_modelled_cells": {
            "definition": "per cell: synapses from kept edges / all input synapses in the edge list (any count, any presynaptic cell)",
            "premotor": cov(Group::Premotor),
            "motor": cov(Group::Motor),
        },
        "unused_type_bio": unused_type_bio,
    });
    Ok(Extract {
        doc,
        report,
        neurons: sel.neurons,
    })
}
