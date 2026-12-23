// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The usefulness score (PROPOSED: a new, tunable metric) of every circuit
//! permutation AMES holds, and the circuit table it orders.
//!
//! Usefulness weighs the owner's five axes, each in `[0, 1]` and built from
//! fields that already exist (digest verdict counts, worst ratios and
//! resources; record measurements, evidence and BOM):
//!
//! - **possible**: the verdicts pass, no design rule is broken, and the
//!   circuit is hardware-validated rather than simulated;
//! - **effective**: the margin of the worst metric-to-threshold ratio;
//! - **practical**: host I/O per step, and whether it fits a chip at all
//!   (clock, converter and I/O-cell feasibility);
//! - **efficient**: instances per chip and op-amps;
//! - **cost**: chips per instance and the bill of materials where known.
//!
//! The score is the weighted mean of the axes (`AMES_USEFULNESS_WEIGHTS`).
//! It never changes a verdict, a threshold or the discovery ranking; it
//! orders the circuit table and decides which circuits storage pruning
//! drops first. `docs/ames/hub-retention-and-ranking.md` has the formulas.

use std::collections::BTreeMap;
use std::sync::Arc;

use aarnn_fpaa_orchestrator::catalogue::Catalogue;
use aarnn_fpaa_orchestrator::circuit::{CircuitRecord, Substrate};
use aarnn_fpaa_orchestrator::working::{self, DesignEvidence, Use};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::discovery::registry::CandidateDigest;
use crate::discovery::{Promotion, ResultEntry};
use crate::store::{CircuitEntry, substrate_name};

/// Shown with every score.
pub const LABEL: &str = "PROPOSED";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Weights {
    pub possible: f64,
    pub effective: f64,
    pub practical: f64,
    pub efficient: f64,
    pub cost: f64,
}

impl Default for Weights {
    fn default() -> Self {
        Self {
            possible: 0.30,
            effective: 0.30,
            practical: 0.15,
            efficient: 0.15,
            cost: 0.10,
        }
    }
}

impl Weights {
    /// `possible=0.3,effective=0.3,practical=0.15,efficient=0.15,cost=0.1`;
    /// axes left out keep their default. Weights are non-negative and at
    /// least one is positive.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut w = Self::default();
        for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let (k, v) = part
                .split_once('=')
                .ok_or_else(|| format!("weight '{part}': use axis=value"))?;
            let v: f64 = v
                .trim()
                .parse()
                .ok()
                .filter(|x: &f64| x.is_finite() && *x >= 0.0)
                .ok_or_else(|| format!("weight '{part}': a number >= 0"))?;
            match k.trim() {
                "possible" => w.possible = v,
                "effective" => w.effective = v,
                "practical" => w.practical = v,
                "efficient" => w.efficient = v,
                "cost" | "lowest_cost" => w.cost = v,
                other => return Err(format!("unknown usefulness axis '{other}'")),
            }
        }
        if w.sum() <= 0.0 {
            return Err("at least one usefulness weight must be positive".into());
        }
        Ok(w)
    }

    fn sum(&self) -> f64 {
        self.possible + self.effective + self.practical + self.efficient + self.cost
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Axes {
    pub possible: f64,
    pub effective: f64,
    pub practical: f64,
    pub efficient: f64,
    pub cost: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Usefulness {
    pub score: f64,
    pub axes: Axes,
    pub label: &'static str,
}

fn unit(x: f64) -> f64 {
    if x.is_finite() {
        x.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Margin of a metric-to-threshold ratio: 1 at zero error, 0.5 at the
/// threshold, towards 0 far beyond it.
fn margin(ratio: f64) -> f64 {
    if ratio.is_finite() && ratio >= 0.0 {
        1.0 / (1.0 + ratio)
    } else {
        0.0
    }
}

pub fn score(a: &Axes, w: &Weights) -> Usefulness {
    let s = (w.possible * unit(a.possible)
        + w.effective * unit(a.effective)
        + w.practical * unit(a.practical)
        + w.efficient * unit(a.efficient)
        + w.cost * unit(a.cost))
        / w.sum();
    Usefulness {
        score: (s * 1e6).round() / 1e6,
        axes: *a,
        label: LABEL,
    }
}

fn io_term(io: u32) -> f64 {
    1.0 / (1.0 + f64::from(io) / 4.0)
}

fn packing(per_chip: u32) -> f64 {
    let p = f64::from(per_chip);
    p / (p + 2.0)
}

fn opamp_term(opamps: u32) -> f64 {
    1.0 / (1.0 + f64::from(opamps) / 8.0)
}

fn chips_term(per_chip: u32) -> f64 {
    let p = f64::from(per_chip);
    p / (p + 1.0)
}

/// GBP 20 scores 0.5; unknown is neutral (0.5).
fn bom_term(gbp: Option<f64>) -> f64 {
    match gbp {
        Some(g) if g.is_finite() && g >= 0.0 => 1.0 / (1.0 + g / 20.0),
        _ => 0.5,
    }
}

pub fn design_evidence(c: &CandidateDigest) -> DesignEvidence {
    DesignEvidence {
        devices: c.devices,
        functional_pass: c.functional_pass,
        biological_pass: c.biological_pass,
        violations: c.violations,
        // A digest is SIMULATED: no design is hardware-validated by itself.
        hardware_validated: false,
    }
}

/// The axes of one kernel design (digest candidate).
pub fn design_axes(c: &CandidateDigest, hardware_validated: bool) -> Axes {
    let n = c.devices.max(1) as f64;
    let f = c.functional_pass as f64 / n;
    let b = c.biological_pass as f64 / n;
    let ok = c.violations == 0 && c.devices > 0;
    let hw = if hardware_validated { 1.0 } else { 0.0 };
    Axes {
        possible: if ok {
            0.35 * f + 0.35 * b + 0.3 * hw
        } else {
            0.0
        },
        effective: 0.75 * margin(c.worst_ratio_max) + 0.25 * margin(c.worst_ratio_median),
        practical: io_term(c.host_writes_per_step + c.host_reads_per_step)
            * if c.per_chip == 0 { 0.5 } else { 1.0 },
        efficient: 0.7 * packing(c.per_chip) + 0.3 * opamp_term(c.opamps),
        cost: 0.5 * chips_term(c.per_chip) + 0.5 * bom_term(None),
    }
}

/// Instances of a rhythm circuit one chip holds: the orchestrator's slot
/// table measures one oscillator output per chip.
pub const RECORD_PER_CHIP: u32 = 1;

fn record_opamps(r: &CircuitRecord) -> u32 {
    r.spice.as_ref().map_or(0, |s| {
        s.components
            .iter()
            .filter(|c| {
                let k = c.kind.to_ascii_lowercase();
                k.contains("op-amp") || k.contains("opamp")
            })
            .count() as u32
    })
}

/// The axes of one circuit provenance record (a rhythm circuit).
pub fn record_axes(r: &CircuitRecord, bom_gbp: Option<f64>) -> Axes {
    let e = working::RecordEvidence::of(r);
    let checks = [
        e.healthy,
        e.error_vs_requested_pct.is_finite()
            && e.tolerance_pct.is_finite()
            && e.error_vs_requested_pct.abs() <= e.tolerance_pct,
        e.bar.is_some_and(|b| e.reward > b + e.margin),
    ];
    let f = checks.iter().filter(|c| **c).count() as f64 / 3.0;
    let hw = if r.substrate == Substrate::FpaaHardware {
        1.0
    } else {
        0.0
    };
    let ratio = if e.tolerance_pct > 0.0 {
        e.error_vs_requested_pct.abs() / e.tolerance_pct
    } else {
        f64::INFINITY
    };
    Axes {
        // No biological verdict exists for a rhythm circuit.
        possible: 0.35 * f + 0.3 * hw,
        effective: margin(ratio),
        // A free-running oscillator: no host I/O per runner step; the CAB
        // clock must be known for its continuous-time equivalent.
        practical: io_term(0) * if r.fpaa.f_cab_hz.is_some() { 1.0 } else { 0.5 },
        efficient: 0.7 * packing(RECORD_PER_CHIP) + 0.3 * opamp_term(record_opamps(r)),
        cost: 0.5 * chips_term(RECORD_PER_CHIP) + 0.5 * bom_term(bom_gbp),
    }
}

/// The circuit type of a record: the circuit the catalogue says its kernel
/// holds (`sine_oscillator` for the FPAA rhythm), else the kernel.
pub fn record_type(kernel: &str) -> String {
    thread_local! {
        static TYPES: BTreeMap<String, String> = Catalogue::builtin(1.0, (0.5, 100.0))
            .kernels
            .into_iter()
            .filter_map(|k| {
                let c = k.resources.and_then(|r| r.circuit)?;
                Some((k.id.id().to_string(), c))
            })
            .collect();
    }
    TYPES.with(|t| t.get(kernel).cloned().unwrap_or_else(|| kernel.to_string()))
}

/// The circuit type of a design: its topology family, the first part of the
/// candidate name (`split/u-on-chip/16-bit/synced` is `split`).
pub fn design_type(candidate: &str) -> String {
    candidate
        .split('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(candidate)
        .to_string()
}

fn uses(v: &[Use]) -> Vec<&'static str> {
    v.iter().map(|u| u.name()).collect()
}

/// One row of the circuit table: a provenance record or a kernel design.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    /// `record` (a circuit provenance record) or `design` (a kernel design
    /// from a discovery result).
    pub kind: &'static str,
    /// The record id, or `<result id>:<candidate>`.
    pub id: String,
    pub kernel: String,
    pub circuit_type: String,
    pub title: String,
    /// `fpaa_hardware`, `fpaa_simulated` (records) or `simulated` (designs).
    pub substrate: &'static str,
    pub context: String,
    pub working_for: Vec<&'static str>,
    pub usefulness: Usefulness,
    pub logged_unix_s: f64,
    /// Promoted to best-known by discovery.
    pub promoted: bool,
    /// The run's heavy files were pruned under storage pressure (the digest
    /// stays).
    pub pruned: bool,
    /// Kind-specific fields.
    pub detail: Value,
    /// Position in the returned order (1 = first) and within its kernel.
    pub rank: usize,
    pub kernel_rank: usize,
}

impl Row {
    pub fn working(&self) -> bool {
        !self.working_for.is_empty()
    }

    pub fn works_for(&self, u: Use) -> bool {
        self.working_for.contains(&u.name())
    }
}

pub fn record_row(e: &CircuitEntry, w: &Weights) -> Row {
    let r = &e.record;
    let bom = r
        .spice
        .as_ref()
        .and_then(|s| crate::bom::bom(&e.id, s, r.interwoven.is_some()).ok())
        .map(|b| b.total_gbp);
    let ev = working::RecordEvidence::of(r);
    let refusals = working::record_refusals(&ev, Use::Functional);
    Row {
        kind: "record",
        id: e.id.clone(),
        kernel: r.aarnn.kernel.clone(),
        circuit_type: record_type(&r.aarnn.kernel),
        title: r.title.clone(),
        substrate: substrate_name(r.substrate),
        context: r.aarnn.context.clone(),
        working_for: uses(&working::record_uses(r)),
        usefulness: score(&record_axes(r, bom), w),
        logged_unix_s: r.logged_unix_s,
        promoted: false,
        pruned: false,
        detail: json!({
            "measured_hz": r.behaviour.measured_hz,
            "error_vs_requested_pct": r.behaviour.error_vs_requested_pct,
            "tolerance_pct": r.behaviour.tolerance_pct,
            "layer": r.aarnn.layer,
            "demand": r.aarnn.demand,
            "reward": r.evidence.reward,
            "chip": r.fpaa.chip,
            "cab": r.fpaa.cab,
            "board_id": r.fpaa.board_id,
            "spice_ok": r.spice_check.as_ref().map(|c| c.ok),
            "bom_cost_gbp": bom,
            "not_working_because": refusals,
        }),
        rank: 0,
        kernel_rank: 0,
    }
}

pub fn design_row(r: &ResultEntry, c: &CandidateDigest, promoted: bool, w: &Weights) -> Row {
    let ev = design_evidence(c);
    let verdict = crate::discovery::registry::Verdict::of(c);
    Row {
        kind: "design",
        id: format!("{}:{}", r.id, c.name),
        kernel: r.kernel.clone(),
        circuit_type: design_type(&c.name),
        title: c.name.clone(),
        substrate: "simulated",
        context: r.context.clone(),
        working_for: uses(&working::design_uses(&ev)),
        usefulness: score(&design_axes(c, ev.hardware_validated), w),
        logged_unix_s: r.ingested_unix_s,
        promoted,
        pruned: r.pruned.is_some(),
        detail: json!({
            "result_id": r.id,
            "candidate": c.name,
            "description": c.description,
            "device": r.device_profile,
            "seed": r.seed,
            "devices": c.devices,
            "functional_pass": c.functional_pass,
            "biological_pass": c.biological_pass,
            "violations": c.violations,
            "verdict": verdict,
            "verdict_label": verdict.label(),
            "worst_ratio_max": c.worst_ratio_max,
            "worst_ratio_median": c.worst_ratio_median,
            "per_chip": c.per_chip,
            "limited_by": c.limited_by,
            "opamps": c.opamps,
            "host_writes_per_step": c.host_writes_per_step,
            "host_reads_per_step": c.host_reads_per_step,
            "source": r.source,
            "not_working_because": working::design_refusals(&ev, Use::Functional),
        }),
        rank: 0,
        kernel_rank: 0,
    }
}

pub fn promoted_set(promotions: &[Promotion]) -> std::collections::BTreeSet<(String, String)> {
    promotions
        .iter()
        .map(|p| (p.result_id.clone(), p.candidate.clone()))
        .collect()
}

/// Every circuit permutation: each record, and each candidate of each
/// discovery result.
pub fn rows(
    records: &[Arc<CircuitEntry>],
    results: &[ResultEntry],
    promotions: &[Promotion],
    w: &Weights,
) -> Vec<Row> {
    let promoted = promoted_set(promotions);
    let mut out: Vec<Row> = records.iter().map(|e| record_row(e, w)).collect();
    for r in results {
        for c in &r.digest.candidates {
            let p = promoted.contains(&(r.id.clone(), c.name.clone()));
            out.push(design_row(r, c, p, w));
        }
    }
    out
}

fn by_score(a: &Row, b: &Row) -> std::cmp::Ordering {
    b.usefulness
        .score
        .total_cmp(&a.usefulness.score)
        .then(a.id.cmp(&b.id))
}

/// Round-robin merge of ranked lists: round `r` takes the `r`-th item of
/// every list, best first, so every list's best items come early.
fn fair_merge(lists: Vec<Vec<Row>>) -> Vec<Row> {
    let mut iters: Vec<std::vec::IntoIter<Row>> = lists.into_iter().map(Vec::into_iter).collect();
    let mut out = Vec::new();
    loop {
        let mut round: Vec<Row> = iters.iter_mut().filter_map(Iterator::next).collect();
        if round.is_empty() {
            return out;
        }
        round.sort_by(by_score);
        out.extend(round);
    }
}

/// How the table is ordered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    /// Usefulness, distributed across kernels and, within each kernel,
    /// across circuit types (the default).
    Interleaved,
    /// Usefulness, one global list.
    Global,
    /// Newest first.
    Newest,
}

impl Order {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "" | "usefulness" | "interleaved" | "distributed" => Some(Self::Interleaved),
            "global" | "usefulness_global" => Some(Self::Global),
            "newest" | "logged" => Some(Self::Newest),
            _ => None,
        }
    }
}

/// Orders rows and numbers them (`rank`, and `kernel_rank` within the
/// kernel's own usefulness order).
pub fn order(rows: Vec<Row>, how: Order) -> Vec<Row> {
    // Each kernel's own ranking, for kernel_rank.
    let mut kernel_lists: BTreeMap<String, Vec<Row>> = BTreeMap::new();
    for r in rows {
        kernel_lists.entry(r.kernel.clone()).or_default().push(r);
    }
    for list in kernel_lists.values_mut() {
        list.sort_by(by_score);
        for (i, r) in list.iter_mut().enumerate() {
            r.kernel_rank = i + 1;
        }
    }
    let mut out = match how {
        Order::Interleaved => {
            let per_kernel: Vec<Vec<Row>> = kernel_lists
                .into_values()
                .map(|list| {
                    let mut types: BTreeMap<String, Vec<Row>> = BTreeMap::new();
                    for r in list {
                        types.entry(r.circuit_type.clone()).or_default().push(r);
                    }
                    fair_merge(types.into_values().collect())
                })
                .collect();
            fair_merge(per_kernel)
        }
        Order::Global => {
            let mut all: Vec<Row> = kernel_lists.into_values().flatten().collect();
            all.sort_by(by_score);
            all
        }
        Order::Newest => {
            let mut all: Vec<Row> = kernel_lists.into_values().flatten().collect();
            all.sort_by(|a, b| {
                b.logged_unix_s
                    .total_cmp(&a.logged_unix_s)
                    .then(a.id.cmp(&b.id))
            });
            all
        }
    };
    for (i, r) in out.iter_mut().enumerate() {
        r.rank = i + 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::registry::CandidateDigest;

    pub(crate) fn cand(
        name: &str,
        f: usize,
        b: usize,
        ratio: f64,
        per_chip: u32,
    ) -> CandidateDigest {
        CandidateDigest {
            name: name.into(),
            description: "d".into(),
            devices: 8,
            functional_pass: f,
            biological_pass: b,
            worst_ratio_max: ratio,
            worst_ratio_median: ratio,
            violations: 0,
            opamps: 2,
            per_chip,
            limited_by: "opamps".into(),
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            notes: vec![],
        }
    }

    fn row(kernel: &str, ty: &str, id: &str, s: f64) -> Row {
        Row {
            kind: "design",
            id: id.into(),
            kernel: kernel.into(),
            circuit_type: ty.into(),
            title: id.into(),
            substrate: "simulated",
            context: String::new(),
            working_for: vec![],
            usefulness: Usefulness {
                score: s,
                axes: Axes {
                    possible: 0.0,
                    effective: 0.0,
                    practical: 0.0,
                    efficient: 0.0,
                    cost: 0.0,
                },
                label: LABEL,
            },
            logged_unix_s: 0.0,
            promoted: false,
            pruned: false,
            detail: Value::Null,
            rank: 0,
            kernel_rank: 0,
        }
    }

    #[test]
    fn axes_reward_verdicts_margins_packing_and_cost() {
        let w = Weights::default();
        let bio = score(&design_axes(&cand("a/x", 8, 8, 0.2, 3), false), &w).score;
        let func = score(&design_axes(&cand("a/x", 8, 3, 0.2, 3), false), &w).score;
        let fail = score(&design_axes(&cand("a/x", 2, 0, 3.0, 3), false), &w).score;
        assert!(bio > func && func > fail, "{bio} {func} {fail}");
        let packed = score(&design_axes(&cand("a/x", 8, 8, 0.2, 6), false), &w).score;
        assert!(packed > bio);
        let hw = score(&design_axes(&cand("a/x", 8, 8, 0.2, 3), true), &w).score;
        assert!(hw > bio, "hardware-validated over simulated");
        let mut v = cand("a/x", 8, 8, 0.2, 3);
        v.violations = 1;
        assert_eq!(design_axes(&v, false).possible, 0.0);
        let s = score(&design_axes(&cand("a/x", 8, 8, 0.2, 3), false), &w);
        assert_eq!(s.label, "PROPOSED");
        assert!((0.0..=1.0).contains(&s.score));
        // Infinite ratios (the digest's 1e9 sentinel) score no margin.
        assert!(design_axes(&cand("a/x", 0, 0, 1e9, 1), false).effective < 1e-6);
    }

    #[test]
    fn weights_parse() {
        let w = Weights::parse("possible=1, cost=0").unwrap();
        assert_eq!((w.possible, w.cost, w.effective), (1.0, 0.0, 0.30));
        assert!(Weights::parse("speed=1").is_err());
        assert!(Weights::parse("possible=-1").is_err());
        assert!(Weights::parse("possible=0,effective=0,practical=0,efficient=0,cost=0").is_err());
    }

    #[test]
    fn types() {
        assert_eq!(record_type("fpaa_rhythm"), "sine_oscillator");
        assert_eq!(record_type("other"), "other");
        assert_eq!(design_type("split/u-on-chip/16-bit/synced"), "split");
        assert_eq!(design_type("good"), "good");
    }

    #[test]
    fn interleaving_puts_every_kernel_and_type_near_the_top() {
        // One kernel with many strong circuits would crowd a global sort.
        let mut rows = Vec::new();
        for i in 0..10 {
            rows.push(row(
                "stp",
                "split",
                &format!("stp-split-{i}"),
                0.9 - i as f64 * 0.001,
            ));
        }
        rows.push(row("stp", "host-jump", "stp-hj", 0.5));
        rows.push(row("fpaa_rhythm", "sine_oscillator", "osc", 0.4));
        rows.push(row("nmda_gate", "ghk", "ng", 0.2));
        let global = order(rows.clone(), Order::Global);
        assert_eq!(global[0].kernel, "stp");
        assert!(global[..10].iter().all(|r| r.kernel == "stp"));
        let inter = order(rows, Order::Interleaved);
        let top3: Vec<&str> = inter[..3].iter().map(|r| r.kernel.as_str()).collect();
        assert_eq!(top3, vec!["stp", "fpaa_rhythm", "nmda_gate"]);
        // Within stp the second type comes before the rest of the first.
        let stp: Vec<&str> = inter
            .iter()
            .filter(|r| r.kernel == "stp")
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(&stp[..2], &["stp-split-0", "stp-hj"]);
        assert_eq!(inter[0].rank, 1);
        let hj = inter.iter().find(|r| r.id == "stp-hj").unwrap();
        assert_eq!(hj.kernel_rank, 11, "kernel_rank is the kernel's own order");
        // Deterministic.
        let again = order(inter.clone(), Order::Interleaved);
        let a: Vec<&str> = inter.iter().map(|r| r.id.as_str()).collect();
        let b: Vec<&str> = again.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(a, b);
    }
}
