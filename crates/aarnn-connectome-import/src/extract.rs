// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The complete BANC release in `aarnn-explorer-sparse-v1`, with a regional
//! view (docs/connectome-explorer/data-formats.md; drosophila.md section 2).
//!
//! Every neuron of the release is a hidden cell, in release order, and every
//! edge-list row with a non-zero count is an edge (rows naming the same pair
//! are summed), typed by its presynaptic cell ([`SignClass`]):
//! - fast transmitters (acetylcholine, GABA, glutamate, glycine, histamine)
//!   give signed chemical edges, weight = count x sign x scale;
//! - modulatory transmitters (`signs.modulatory`: the monoamines dopamine,
//!   serotonin, octopamine, tyramine) give `class = "modulatory"` edges
//!   with the count and the transmitter tag and no sign: they are
//!   metabotropic, not fast synapses. A predicted monoamine counts only at
//!   `signs.modulatory_min_score` or above; below it the transmitter is
//!   unknown;
//! - an unknown transmitter takes `signs.other`, marked provisional.
//!
//! Motor neurons ([`crate::config::MotorSigns`]): their central synapses
//! take the verified transmitter, a confident monoamine prediction
//! (an aminergic efferent, modulatory) or the assumed transmitter
//! (provisional), and their neuromuscular junction sign is recorded
//! separately (`nmj_sign`, the readout relay's sign; none for an
//! aminergic efferent, which has no fast junction). Non-neurons
//! (glia, trachea, `not_a_neuron`: [`crate::config::PassiveClass`]) are
//! passive graded cells that never fire. Nothing is selected out: the import
//! fails if the document holds fewer neurons, connections or synapses than
//! the source ([`crate::retention`]).
//!
//! The view only says what an experiment touches. Its synapse thresholds
//! apply to connections (edge-list rows of one pair summed):
//! 1. record: motor neurons of the view's legs and sides, each driving one
//!    output readout through the declared relay weight;
//! 2. show: premotor neurons, cells of the configured super classes with a
//!    connection of at least `premotor_min_synapses` onto a recorded motor
//!    neuron;
//! 3. stimulate: descending neurons and leg sensory neurons with a
//!    connection of at least their threshold onto a shown or recorded cell.
//!    Each gets one electrode input `stim_<id>` (role sensory) that drives
//!    the real cell through the declared electrode weight, so the
//!    stimulated cell keeps every one of its own inputs.
//!
//! Every other cell is a `context` cell: simulated with all its synapses,
//! not stimulated or recorded by the view's tasks.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::banc::{self, Cell, Edge, Meta};
use crate::config::{ExtractConfig, NtSource, PassiveClass, SignRule};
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

/// What a cell's transmitter selects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NtRule {
    /// A fast transmitter with its own sign rule (signs.acetylcholine ...).
    Fast(SignRule),
    /// A modulatory transmitter (`signs.modulatory`): no fast sign.
    Modulatory,
    /// Unknown, missing, below-score or unlisted: `signs.other`, provisional.
    Other(SignRule),
    /// A motor neuron with no verified transmitter and no confident
    /// monoamine prediction: `signs.motor.assumed_transmitter`'s rule,
    /// provisional.
    Assumed(SignRule),
}

/// The transmitter a cell's sign derives from, and where it came from.
#[derive(Debug, Clone, PartialEq)]
pub struct NtDecision {
    /// Lower-case transmitter name, or `unknown`.
    pub nt: String,
    /// `verified`, `predicted`, `predicted-below-min-score`,
    /// `predicted-monoamine-below-score`, `missing`, or for a motor neuron
    /// `predicted-aminergic` or `assumed-motor-neuron`.
    pub source: &'static str,
    pub score: Option<f64>,
    pub rule: NtRule,
}

/// Transmitters with a fast (ionotropic) sign rule of their own. Histamine
/// is one: in the fly its receptors (ort, HisCl1) are chloride channels.
pub const FAST: &[&str] = &["acetylcholine", "gaba", "glutamate", "glycine", "histamine"];

/// How a cell's synapses act, after the transmitter and motor rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SignClass {
    Excitatory,
    Inhibitory,
    /// A modulatory transmitter: written as `class = "modulatory"` edges
    /// without a sign, never as fast synapses.
    Modulatory,
    /// `signs.other` for a cell whose transmitter is unknown: kept with
    /// that sign, marked provisional.
    ProvisionalExcitatory,
    ProvisionalInhibitory,
}

impl SignClass {
    pub const ALL: [SignClass; 5] = [
        SignClass::Excitatory,
        SignClass::Inhibitory,
        SignClass::Modulatory,
        SignClass::ProvisionalExcitatory,
        SignClass::ProvisionalInhibitory,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SignClass::Excitatory => "excitatory",
            SignClass::Inhibitory => "inhibitory",
            SignClass::Modulatory => "modulatory",
            SignClass::ProvisionalExcitatory => "excitatory-provisional",
            SignClass::ProvisionalInhibitory => "inhibitory-provisional",
        }
    }

    /// The sign of the cell's synapses, 0 for a modulatory cell.
    pub fn sign(self) -> i8 {
        match self {
            SignClass::Excitatory | SignClass::ProvisionalExcitatory => 1,
            SignClass::Inhibitory | SignClass::ProvisionalInhibitory => -1,
            SignClass::Modulatory => 0,
        }
    }

    pub fn provisional(self) -> bool {
        matches!(
            self,
            SignClass::ProvisionalExcitatory | SignClass::ProvisionalInhibitory
        )
    }

    fn of(rule: SignRule, provisional: bool) -> Option<SignClass> {
        Some(match (rule.sign()?, provisional) {
            (1, false) => SignClass::Excitatory,
            (_, false) => SignClass::Inhibitory,
            (1, true) => SignClass::ProvisionalExcitatory,
            (_, true) => SignClass::ProvisionalInhibitory,
        })
    }
}

fn fast_rule(s: &crate::config::Signs, nt: &str) -> Option<SignRule> {
    Some(match nt {
        "acetylcholine" => s.acetylcholine,
        "gaba" => s.gaba,
        "glutamate" => s.glutamate,
        "glycine" => s.glycine,
        "histamine" => s.histamine,
        _ => return None,
    })
}

pub fn nt_decision(c: &Cell, cfg: &ExtractConfig) -> NtDecision {
    let s = &cfg.signs;
    let is_modulatory = |nt: &str| s.modulatory.iter().any(|m| m == nt);
    // A monoamine prediction is taken at signs.modulatory_min_score or above
    // (at 0, every prediction is, with or without a score).
    let confident = |score: Option<f64>| {
        s.modulatory_min_score <= 0.0 || score.is_some_and(|x| x >= s.modulatory_min_score)
    };
    let rule_of = |nt: &str| match fast_rule(s, nt) {
        Some(r) => NtRule::Fast(r),
        None if is_modulatory(nt) => NtRule::Modulatory,
        None => NtRule::Other(s.other),
    };
    if s.nt_source == NtSource::VerifiedThenPredicted
        && let Some(v) = &c.nt_verified
    {
        let named: BTreeSet<String> = v
            .split(',')
            .map(|x| x.trim().to_ascii_lowercase())
            .filter(|x| !x.is_empty())
            .collect();
        let fast: Vec<&String> = named
            .iter()
            .filter(|x| FAST.contains(&x.as_str()))
            .collect();
        let modulatory: Vec<&String> = named.iter().filter(|x| is_modulatory(x)).collect();
        let verified = match (fast.as_slice(), modulatory.as_slice()) {
            ([nt], _) => Some((*nt).clone()),
            ([], [nt]) => Some((*nt).clone()),
            _ => None,
        };
        if let Some(nt) = verified {
            return NtDecision {
                rule: rule_of(&nt),
                nt,
                source: "verified",
                score: c.nt_score,
            };
        }
    }
    let predicted = c
        .nt_predicted
        .as_deref()
        .map(|p| p.trim().to_ascii_lowercase());
    if c.is(&c.super_class, &cfg.view.motor_super_class) {
        // A motor neuron's prediction is not used for a fast sign (see
        // MotorSigns); only a confident monoamine prediction counts.
        let m = &s.motor;
        if let Some(p) = predicted.as_deref()
            && is_modulatory(p)
            && confident(c.nt_score)
        {
            return NtDecision {
                nt: p.to_string(),
                source: "predicted-aminergic",
                score: c.nt_score,
                rule: NtRule::Modulatory,
            };
        }
        let rule = fast_rule(s, &m.assumed_transmitter).unwrap_or(s.other);
        return NtDecision {
            nt: m.assumed_transmitter.clone(),
            source: "assumed-motor-neuron",
            score: c.nt_score,
            rule: NtRule::Assumed(rule),
        };
    }
    match predicted {
        Some(nt) => {
            if c.nt_score.unwrap_or(0.0) < s.min_nt_score {
                NtDecision {
                    nt,
                    source: "predicted-below-min-score",
                    score: c.nt_score,
                    rule: NtRule::Other(s.other),
                }
            } else if is_modulatory(&nt) && !confident(c.nt_score) {
                // A monoamine prediction names no fast transmitter: below
                // the score the transmitter is unknown (`nt_predicted` keeps
                // the prediction), so the cell is neither modulatory nor
                // named after the monoamine.
                NtDecision {
                    nt: "unknown".into(),
                    source: "predicted-monoamine-below-score",
                    score: c.nt_score,
                    rule: NtRule::Other(s.other),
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
            rule: NtRule::Other(s.other),
        },
    }
}

/// The sign class of a cell, from its transmitter decision (a motor
/// neuron's decision already applies [`crate::config::MotorSigns`]).
pub fn sign_class(c: &Cell, nt: &NtDecision) -> Result<SignClass> {
    let refused = || format!("cell {}: no sign (exclude is refused)", c.id);
    match nt.rule {
        NtRule::Fast(r) => SignClass::of(r, false).with_context(refused),
        NtRule::Modulatory => Ok(SignClass::Modulatory),
        NtRule::Other(r) | NtRule::Assumed(r) => SignClass::of(r, true).with_context(refused),
    }
}

/// The passive (non-spiking) class of a non-neuron, if any.
pub fn passive_class<'a>(c: &Cell, cfg: &'a ExtractConfig) -> Option<&'a PassiveClass> {
    let sc = c.super_class.as_deref()?;
    cfg.passive
        .iter()
        .find(|p| p.super_classes.iter().any(|x| x == sc))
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
    pub class: SignClass,
    /// Sign of every synapse the cell makes; 0 for a modulatory cell (its
    /// synapses are modulatory edges).
    pub sign: i8,
    /// Dynamics type (the key into `dynamics.cell_types`).
    pub dyn_type: String,
    /// Passive (non-spiking) class of a non-neuron.
    pub passive: Option<String>,
}

/// The result of a conversion: the document (without its edges, which are
/// streamed by [`Extract::write_doc`]), the edges and the report.
pub struct Extract {
    pub head: Value,
    /// Every connection, sorted by (pre, post), with its presynaptic sign
    /// (0: a modulatory edge).
    pub edges: Vec<(Edge, i8)>,
    /// Electrode -> cell and motor neuron -> readout relays.
    pub relays: Vec<Value>,
    pub report: Value,
    pub neurons: Vec<Neuron>,
    /// Cell ID -> index into `neurons`.
    pub index: HashMap<u64, usize>,
}

impl Extract {
    /// One edge: a signed chemical synapse, or a modulatory edge (no sign,
    /// the presynaptic transmitter as its tag).
    fn edge_json(&self, e: &Edge, sign: i8) -> Value {
        if sign == 0 {
            let nt = self
                .index
                .get(&e.pre)
                .map(|&i| self.neurons[i].nt.nt.as_str())
                .unwrap_or("unknown");
            json!({"pre": e.pre.to_string(), "post": e.post.to_string(), "count": e.count, "class": "modulatory", "transmitter": nt})
        } else {
            json!({"pre": e.pre.to_string(), "post": e.post.to_string(), "count": e.count, "sign": sign, "class": "chemical"})
        }
    }

    /// The whole document as one value (small networks and tests; use
    /// [`Extract::write_doc`] for a release).
    pub fn doc(&self) -> Value {
        let mut d = self.head.clone();
        let mut edges: Vec<Value> = self
            .edges
            .iter()
            .map(|(e, s)| self.edge_json(e, *s))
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
            serde_json::to_writer(&mut w, &self.edge_json(e, *s))?;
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
/// (pure; every other cell is context). `edges` are connections (rows of
/// one pair summed, [`merge_pairs`]), so the thresholds see whole
/// connections.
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
        if out.get(&e.post) == Some(&Group::Motor)
            && e.count >= s.hidden.premotor_min_synapses
            && let Some(c) = meta.get(e.pre)
            && !out.contains_key(&c.id)
            && eligible(c)
            && in_list(&c.super_class, &s.hidden.premotor_super_classes)
        {
            premotor.push(c.id);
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
    // Transmitter, sign class and passive class of every cell (pure
    // functions of the metadata and the configuration).
    let mut decided: Vec<(NtDecision, SignClass, Option<&PassiveClass>)> =
        Vec::with_capacity(meta.cells.len());
    for c in &meta.cells {
        let nt = nt_decision(c, cfg);
        let class = sign_class(c, &nt)?;
        decided.push((nt, class, passive_class(c, cfg)));
    }
    let index: HashMap<u64, usize> = meta
        .cells
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id, i))
        .collect();
    let mut ledger = Ledger::new();
    for (c, (_, class, passive)) in meta.cells.iter().zip(&decided) {
        ledger.source(
            format!("neurons: {}", c.super_class.as_deref().unwrap_or("(none)")),
            1,
        );
        if class.provisional() {
            ledger.source(PROVISIONAL_CELLS, 1);
        }
        if *class == SignClass::Modulatory {
            ledger.source(MODULATORY_CELLS, 1);
        }
        if passive.is_some() {
            ledger.source(PASSIVE_CELLS, 1);
        }
    }
    let raw_rows = rows.len() as u64;
    ledger.source("edge rows with a non-zero count", raw_rows);
    for e in &rows {
        ledger.source(format!("synapses from {}", super_of(e.pre)), e.count as u64);
        if index.get(&e.pre).map(|&i| decided[i].1) == Some(SignClass::Modulatory) {
            ledger.source(MODULATORY_SYNAPSES, e.count as u64);
        }
    }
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
    // The view's synapse thresholds apply to connections (summed rows),
    // never to single edge-list rows.
    let groups = view(cfg, meta, &merged);
    // Neurons, in release order.
    let mut neurons: Vec<Neuron> = Vec::with_capacity(meta.cells.len());
    for (c, (nt, class, passive)) in meta.cells.iter().zip(decided) {
        let group = groups.get(&c.id).copied().unwrap_or(Group::Context);
        neurons.push(Neuron {
            id: c.id,
            group,
            dyn_type: match passive {
                Some(p) => p.name.clone(),
                None => dyn_type(c, group, &nt),
            },
            nt,
            class,
            sign: class.sign(),
            passive: passive.map(|p| p.name.clone()),
        });
    }
    let edges: Vec<(Edge, i8)> = merged
        .into_iter()
        .map(|e| (e, neurons[index[&e.pre]].sign))
        .collect();
    ledger.placed("edge rows with a non-zero count", known_rows);
    ledger.placed("connections (distinct pre -> post)", edges.len() as u64);
    for (e, sign) in &edges {
        ledger.placed(format!("synapses from {}", super_of(e.pre)), e.count as u64);
        if *sign == 0 {
            ledger.placed(MODULATORY_SYNAPSES, e.count as u64);
        }
    }
    ledger.note(
        PROVISIONAL_CELLS,
        format!(
            "kept; transmitter unknown, so their synapses carry signs.other ({:?}), or a motor \
             neuron's central synapses carry its assumed transmitter's rule ({}): provisional",
            cfg.signs.other, cfg.signs.motor.assumed_transmitter
        ),
    );
    ledger.note(
        MODULATORY_CELLS,
        format!(
            "kept with their transmitter tag ({}): metabotropic, recorded modulatory, not as fast synapses",
            cfg.signs.modulatory.join(", ")
        ),
    );
    ledger.note(
        MODULATORY_SYNAPSES,
        "kept as class = \"modulatory\" edges (count and transmitter, no sign)",
    );
    ledger.note(
        PASSIVE_CELLS,
        "non-neurons kept with every synapse as passive graded cells: they never fire an action potential (AARNN has no glia model)",
    );
    // Positions outside the plausible envelope count as missing
    // (crate::positions); the cell records the source value as
    // `position_out_of_bounds_nm`.
    let envelope = crate::positions::Envelope::of(
        &meta
            .cells
            .iter()
            .filter_map(|c| c.position_nm)
            .collect::<Vec<_>>(),
    );
    let placed = |c: &Cell| {
        c.position_nm
            .filter(|p| envelope.is_none_or(|e| e.contains(*p)))
    };
    let out_of_bounds: Vec<String> = meta
        .cells
        .iter()
        .filter(|c| c.position_nm.is_some() && placed(c).is_none())
        .map(|c| c.id.to_string())
        .collect();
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
        let motor = c.is(&c.super_class, &s.motor_super_class);
        let rule = match n.nt.rule {
            NtRule::Fast(r) => format!("{r:?}"),
            NtRule::Modulatory if motor => "Modulatory (aminergic efferent)".to_string(),
            NtRule::Modulatory => "Modulatory".to_string(),
            NtRule::Other(r) if n.nt.source == "predicted-monoamine-below-score" => format!(
                "{r:?} (signs.other, provisional; prediction {} below signs.modulatory_min_score)",
                c.nt_predicted.as_deref().unwrap_or("none")
            ),
            NtRule::Other(r) => format!("{r:?} (signs.other, provisional)"),
            NtRule::Assumed(r) => format!(
                "{r:?} (signs.motor.assumed_transmitter, provisional; prediction {} not used)",
                c.nt_predicted.as_deref().unwrap_or("none")
            ),
        };
        let sign_source = format!(
            "{}{} {}{} -> {rule} ({})",
            if motor {
                "motor neuron, central synapses: "
            } else {
                ""
            },
            n.nt.source,
            n.nt.nt,
            n.nt.score
                .map(|x| format!(" (score {x:.4})"))
                .unwrap_or_default(),
            cfg.signs.rule_set
        );
        let mut o = json!({
            "id": n.id.to_string(),
            "role": "hidden",
            "type": n.dyn_type,
            "region": c.neuromere.clone().or(c.region.clone()).unwrap_or_default(),
            "position_kind": match (placed(c), c.position_nm) {
                (Some(_), _) => "measured",
                (None, Some(_)) => "out_of_bounds",
                (None, None) => "unknown",
            },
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
            "nt_predicted": c.nt_predicted,
            "nt_verified": c.nt_verified,
            "transmitter": n.nt.nt,
            "transmission": if n.class == SignClass::Modulatory { "modulatory" } else { "fast" },
            "sign": if n.sign == 0 { Value::Null } else { n.sign.into() },
            "sign_class": n.class.name(),
            "sign_provisional": n.class.provisional(),
            "sign_source": sign_source,
        });
        if let Some(p) = &n.passive {
            o["passive"] = p.clone().into();
        }
        if motor {
            // The central sign above; the neuromuscular junction separately.
            if n.class == SignClass::Modulatory {
                // An aminergic efferent releases its monoamine at the
                // periphery too: no fast glutamatergic junction.
                o["nmj_sign"] = Value::Null;
                o["nmj"] = format!(
                    "aminergic efferent: peripheral release of {} (modulatory, no fast \
                     neuromuscular sign); a readout records its spikes",
                    n.nt.nt
                )
                .into();
            } else {
                o["nmj_sign"] = cfg.signs.motor.nmj.sign().unwrap_or(0).into();
                o["nmj"] = "glutamatergic neuromuscular junction (signs.motor.nmj)".into();
            }
        }
        if let Some(p) = placed(c) {
            o["position"] = json!(p);
        } else if let Some(p) = c.position_nm {
            o["position_out_of_bounds_nm"] = json!(p);
        }
        ledger.placed(
            format!("neurons: {}", c.super_class.as_deref().unwrap_or("(none)")),
            1,
        );
        if n.class.provisional() {
            ledger.placed(PROVISIONAL_CELLS, 1);
        }
        if n.class == SignClass::Modulatory {
            ledger.placed(MODULATORY_CELLS, 1);
        }
        if n.passive.is_some() {
            ledger.placed(PASSIVE_CELLS, 1);
        }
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
            "position_kind": if placed(c).is_some() { "inferred" } else { "unknown" },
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
        if let Some(p) = placed(c) {
            o["position"] = json!(p);
        }
        neurons_j.push(o);
        relays.push(json!({"pre": electrode_id(n.id), "post": n.id.to_string(), "weight": s.electrode_weight, "class": "chemical", "relay": "electrode"}));
        electrodes += 1;
    }
    let motors: Vec<(u64, bool)> = neurons
        .iter()
        .filter(|n| n.group == Group::Motor)
        .map(|n| (n.id, n.class == SignClass::Modulatory))
        .collect();
    for &(m, aminergic) in &motors {
        let c = cell(m)?;
        let mut o = json!({
            "id": readout_id(m),
            "role": "output",
            "type": READOUT_TYPE,
            "region": "readout",
            "position_kind": if placed(c).is_some() { "inferred" } else { "unknown" },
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
        if let Some(p) = placed(c) {
            o["position"] = json!(p);
        }
        neurons_j.push(o);
        // The relay stands for the junction: signs.motor.nmj, or a plain
        // spike recording for an aminergic efferent (no fast junction).
        let nmj = if aminergic {
            1
        } else {
            cfg.signs.motor.nmj.sign().unwrap_or(1)
        };
        let w = s.readout_weight * f64::from(nmj);
        relays.push(json!({"pre": m.to_string(), "post": readout_id(m), "weight": w, "class": "chemical", "relay": "readout"}));
    }
    for p in &cfg.passive {
        for sc in &p.super_classes {
            ledger.note(
                format!("neurons: {sc}"),
                format!(
                    "imported as {} (passive graded, non-spiking): {}",
                    p.name, p.why
                ),
            );
        }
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
        if let Some(p) = cfg.passive.iter().find(|p| &p.name == t) {
            // Graded membrane, release from the resting potential; never an
            // action potential (as the bio import's passive classes).
            for (k, v) in [
                ("graded_enabled", json!(true)),
                ("graded_tau_ms", json!(p.tau_ms)),
                ("graded_release_max_hz", json!(p.release_max_hz)),
                ("graded_release_v_half_mv", json!(-50.0)),
                ("graded_release_slope_mv", json!(5.0)),
                ("tonic_current", json!(p.tonic_current)),
            ] {
                b.insert(k.to_string(), v);
            }
        }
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
    let modulatory_edges = edges.iter().filter(|(_, s)| *s == 0).count();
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
    let mut by_nt: BTreeMap<String, (u64, BTreeSet<&'static str>)> = BTreeMap::new();
    let mut unclassed: Vec<String> = Vec::new();
    for n in &neurons {
        let c = cell(n.id)?;
        *by_super
            .entry(c.super_class.clone().unwrap_or_else(|| "(none)".into()))
            .or_insert(0) += 1;
        *by_type.entry(n.dyn_type.clone()).or_insert(0) += 1;
        let t = by_nt.entry(n.nt.nt.clone()).or_default();
        t.0 += 1;
        t.1.insert(n.class.name());
        if c.super_class.is_none() {
            unclassed.push(n.id.to_string());
        }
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
    // Per sign class: cells, the connections they make and their synapses.
    let slot = |k: SignClass| SignClass::ALL.iter().position(|x| *x == k).unwrap_or(0);
    let mut per = [(0u64, 0u64, 0u64); SignClass::ALL.len()];
    for n in &neurons {
        per[slot(n.class)].0 += 1;
    }
    for (e, _) in &edges {
        let p = &mut per[slot(neurons[index[&e.pre]].class)];
        p.1 += 1;
        p.2 += e.count as u64;
    }
    let mut classes = serde_json::Map::new();
    for (k, (cells, conn, sy)) in SignClass::ALL.iter().zip(per) {
        classes.insert(
            k.name().into(),
            json!({"neurons": cells, "connections": conn, "synapses": sy}),
        );
    }
    let mut passive_j = serde_json::Map::new();
    for p in &cfg.passive {
        let cells: BTreeMap<&str, usize> = p
            .super_classes
            .iter()
            .map(|sc| {
                (
                    sc.as_str(),
                    neurons
                        .iter()
                        .filter(|n| n.passive.as_deref() == Some(p.name.as_str()))
                        .filter(|n| {
                            meta.get(n.id).and_then(|c| c.super_class.as_deref()) == Some(sc)
                        })
                        .count(),
                )
            })
            .collect();
        passive_j.insert(
            p.name.clone(),
            json!({"cells": cells.values().sum::<usize>(), "by_super_class": cells,
                   "tonic_current": p.tonic_current, "tau_ms": p.tau_ms,
                   "release_max_hz": p.release_max_hz, "why": p.why}),
        );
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
    // Motor neurons: what their central sign rests on.
    let mut motor_basis: BTreeMap<&str, BTreeMap<String, u64>> = BTreeMap::new();
    let mut motor_classes: BTreeMap<&str, u64> = BTreeMap::new();
    let mut motor_unused: BTreeMap<String, u64> = BTreeMap::new();
    let mut motor_cells = 0u64;
    for (c, n) in meta.cells.iter().zip(&neurons) {
        if !c.is(&c.super_class, &s.motor_super_class) {
            continue;
        }
        motor_cells += 1;
        *motor_basis
            .entry(n.nt.source)
            .or_default()
            .entry(n.nt.nt.clone())
            .or_insert(0) += 1;
        *motor_classes.entry(n.class.name()).or_insert(0) += 1;
        if matches!(n.nt.rule, NtRule::Assumed(_)) {
            let p = c.nt_predicted.clone().unwrap_or_else(|| "none".into());
            *motor_unused.entry(p).or_insert(0) += 1;
        }
    }
    // Modulatory cells by the basis of their transmitter, and the monoamine
    // predictions left below signs.modulatory_min_score.
    let mut modulatory_basis: BTreeMap<&str, BTreeMap<String, u64>> = BTreeMap::new();
    let mut monoamine_below: BTreeMap<String, u64> = BTreeMap::new();
    for (c, n) in meta.cells.iter().zip(&neurons) {
        if n.class == SignClass::Modulatory {
            *modulatory_basis
                .entry(n.nt.source)
                .or_default()
                .entry(n.nt.nt.clone())
                .or_insert(0) += 1;
        } else if n.nt.source == "predicted-monoamine-below-score" {
            let p = c.nt_predicted.as_deref().unwrap_or("none");
            *monoamine_below
                .entry(p.trim().to_ascii_lowercase())
                .or_insert(0) += 1;
        }
    }
    let provisional_other = neurons
        .iter()
        .filter(|n| matches!(n.nt.rule, NtRule::Other(_)))
        .count();
    let provisional_motor = neurons
        .iter()
        .filter(|n| matches!(n.nt.rule, NtRule::Assumed(_)))
        .count();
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
        "sign_classes": {
            "definition": "per sign class: the cells (by transmitter; motor neurons by signs.motor), the connections they make and the synapses on them. modulatory: signs.modulatory transmitters, written as class = \"modulatory\" edges without a sign. *-provisional: transmitter unknown (signs.other), or a motor neuron's assumed transmitter",
            "classes": classes,
            "by_transmitter": by_nt.iter().map(|(k, (n, c))| (k.clone(), json!({"neurons": n, "sign_classes": c}))).collect::<serde_json::Map<_, _>>(),
            "provisional": {"rule": cfg.signs.other, "neurons": neurons.iter().filter(|n| n.class.provisional()).count(),
                            "transmitter_unknown": provisional_other, "motor_assumed": provisional_motor,
                            "note": "transmitter unknown (no prediction, a prediction of unknown, below min_nt_score, a monoamine prediction below modulatory_min_score or an unlisted transmitter): these cells keep signs.other, provisionally; motor neurons with no verified transmitter and no confident monoamine prediction take signs.motor.assumed_transmitter's rule, provisionally"},
            "modulatory": {"transmitters": cfg.signs.modulatory, "connections": modulatory_edges,
                           "cells_by_basis": modulatory_basis,
                           "min_score": cfg.signs.modulatory_min_score,
                           "predictions_below_min_score": monoamine_below,
                           "note": "a predicted monoamine counts at signs.modulatory_min_score or above; below it the cell's transmitter is unknown (signs.other, provisional) and its nt_predicted keeps the prediction. Verified transmitters are taken whatever the score"},
        },
        "motor": {
            "definition": "motor neurons (super_class = view.motor_super_class). Central synapses: the verified transmitter, else a predicted monoamine with score >= signs.modulatory_min_score (an aminergic efferent: modulatory), else assumed_transmitter's rule (provisional); a motor neuron's other predictions are not used. The neuromuscular junction (readout relay) sign is signs.motor.nmj, recorded separately on each cell as nmj_sign; an aminergic efferent has no fast junction (nmj_sign null, its readout relay records its spikes)",
            "cells": motor_cells,
            "assumed_transmitter": cfg.signs.motor.assumed_transmitter,
            "modulatory_min_score": cfg.signs.modulatory_min_score,
            "nmj": {"rule": cfg.signs.motor.nmj, "sign": cfg.signs.motor.nmj.sign()},
            "by_basis": motor_basis,
            "sign_classes": motor_classes,
            "predictions_not_used": motor_unused,
        },
        "passive": passive_j,
        "positions": {
            "rule": crate::positions::Envelope::rule(),
            "envelope_nm": envelope,
            "out_of_bounds": out_of_bounds,
        },
        "cells_without_class": {
            "definition": "cells with no super_class in the metadata: imported as neurons (context cells) with every synapse",
            "count": unclassed.len(),
            "ids": unclassed,
        },
        "edges": {
            "rows": total,
            "zero_count_rows": zero,
            "rows_with_synapses": raw_rows,
            "connections": edges.len(),
            "synapses": syn,
            "inhibitory": inh,
            "excitatory": edges.len() - inh - modulatory_edges,
            "modulatory": modulatory_edges,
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
        index,
    })
}

const PROVISIONAL_CELLS: &str = "neurons with a provisional sign (transmitter unknown or assumed)";
const MODULATORY_CELLS: &str = "neurons recorded modulatory (signs.modulatory)";
const MODULATORY_SYNAPSES: &str = "synapses from modulatory cells (modulatory edges)";
const PASSIVE_CELLS: &str = "non-neurons imported as passive graded cells";
