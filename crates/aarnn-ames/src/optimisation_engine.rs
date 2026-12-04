// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Optimisation engine (AMES module `optimisation-engine`).
//!
//! Constrained multi-objective search over circuit genomes, NSGA-II style
//! (Deb, Pratap, Agarwal and Meyarivan 2002, IEEE TEC 6:182):
//!
//! - five objectives, minimised together and never collapsed into one score:
//!   `E_bio` (worst normalised biological mismatch on the *training* split),
//!   `P_energy` (J per biological second), `A_area` (device equivalents +
//!   FPGA fraction), `L_latency` (spike-time error + pipeline resolution, ms)
//!   and `C_hardware` (US$);
//! - constrained domination: feasible beats infeasible, smaller violation
//!   beats larger; violations are device fit, clock realisability, signal
//!   range and, by [`ConstraintMode`], the biological-fidelity or
//!   functional-equivalence acceptance thresholds;
//! - fast non-dominated sorting, crowding distance, binary tournaments,
//!   simulated binary crossover / polynomial mutation for continuous genes,
//!   uniform crossover / resampling for discrete genes;
//! - an archive of every non-dominated evaluation (bounded by crowding);
//! - a [`Surrogate`] hook for Bayesian / surrogate pre-screening (no
//!   surrogate ships in phase 1; [`NoSurrogate`] passes everything through).
//!
//! Long searches are jobs: generation `g` draws from `mix(seed, g)`, so a
//! search resumed from its checkpoint produces exactly the same front as an
//! uninterrupted one. A checkpoint is written atomically after every
//! generation; cancellation stops at the next evaluation and keeps the last
//! complete checkpoint. Memory is bounded by population + archive.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::circuit_generator::{GateMode, Genome, Placement, SomaMode, SynapseMode};
use crate::distributed_scheduler::LocalScheduler;
use crate::error::{AmesError, Result};
use crate::util::{self, CancelToken};

pub const OBJECTIVES: [&str; 5] = ["E_bio", "P_energy", "A_area", "L_latency", "C_hardware"];
pub const CHECKPOINT_SCHEMA: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum ConstraintMode {
    /// Only hardware feasibility constrains; fidelity is an objective.
    HardwareOnly,
    /// Biological fidelity on the training split is a hard constraint.
    Biological,
    /// Functional (I/O) equivalence on the training split is a hard constraint.
    Functional,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evaluation {
    pub objectives: [f64; 5],
    /// Hardware constraint violation (0 = satisfied).
    pub hardware_violation: f64,
    pub bio_mismatch: f64,
    pub functional_mismatch: f64,
    pub chips: u32,
    pub notes: Vec<String>,
}

/// Evaluates one genome. Implementations must be deterministic.
pub trait Evaluator: Sync {
    fn evaluate(&self, genome: &Genome) -> Result<Evaluation>;
}

/// Surrogate / Bayesian pre-screening hook.
pub trait Surrogate: Send + Sync {
    fn name(&self) -> &'static str;
    /// Predicted objectives, or None to force a real evaluation.
    fn predict(&self, genome: &Genome) -> Option<[f64; 5]>;
    fn observe(&mut self, genome: &Genome, evaluation: &Evaluation);
}

#[derive(Debug, Default, Clone)]
pub struct NoSurrogate;

impl Surrogate for NoSurrogate {
    fn name(&self) -> &'static str {
        "none"
    }
    fn predict(&self, _: &Genome) -> Option<[f64; 5]> {
        None
    }
    fn observe(&mut self, _: &Genome, _: &Evaluation) {}
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Individual {
    pub genome: Genome,
    pub key: String,
    pub eval: Option<Evaluation>,
    pub violation: f64,
    pub rank: u32,
    pub crowding: f64,
}

impl Individual {
    fn new(genome: Genome) -> Result<Self> {
        Ok(Self {
            key: util::content_hash(&genome)?,
            genome,
            eval: None,
            violation: f64::MAX,
            rank: u32::MAX,
            crowding: 0.0,
        })
    }

    pub fn objectives(&self) -> [f64; 5] {
        self.eval
            .as_ref()
            .map(|e| e.objectives)
            .unwrap_or([f64::MAX; 5])
    }

    pub fn feasible(&self) -> bool {
        self.violation <= 0.0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimiserConfig {
    pub population: usize,
    pub generations: u32,
    pub seed: u64,
    pub threads: usize,
    pub archive_max: usize,
    pub constraint: ConstraintMode,
    pub checkpoint_dir: Option<PathBuf>,
    pub crossover_prob: f64,
    pub eta_crossover: f64,
    pub eta_mutation: f64,
}

impl OptimiserConfig {
    pub fn new(population: usize, generations: u32, seed: u64) -> Self {
        Self {
            population,
            generations,
            seed,
            threads: 0,
            archive_max: 64,
            constraint: ConstraintMode::Biological,
            checkpoint_dir: None,
            crossover_prob: 0.9,
            eta_crossover: 15.0,
            eta_mutation: 20.0,
        }
    }

    fn validate(&self) -> Result<()> {
        if !(4..=1024).contains(&self.population) || !self.population.is_multiple_of(2) {
            return Err(AmesError::invalid(
                "population must be even and in 4..=1024",
            ));
        }
        if self.generations > 100_000 || !(1..=10_000).contains(&self.archive_max) {
            return Err(AmesError::Limit("generations/archive out of range".into()));
        }
        Ok(())
    }

    /// Hash of everything that must match for a resume.
    fn identity(&self, context: &str) -> Result<String> {
        util::content_hash(&serde_json::json!({
            "population": self.population, "seed": self.seed,
            "constraint": self.constraint, "archive_max": self.archive_max,
            "crossover_prob": self.crossover_prob, "eta_c": self.eta_crossover,
            "eta_m": self.eta_mutation, "context": context,
        }))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GenerationStats {
    pub generation: u32,
    pub feasible: usize,
    pub front_size: usize,
    pub best_bio_mismatch: f64,
    pub best_functional_mismatch: f64,
    pub min_chips_feasible: Option<u32>,
    pub evaluations: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub schema: u32,
    pub identity: String,
    pub generation: u32,
    pub population: Vec<Individual>,
    pub archive: Vec<Individual>,
    pub evaluations: u64,
    pub history: Vec<GenerationStats>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OptimiserResult {
    pub archive: Vec<Individual>,
    pub history: Vec<GenerationStats>,
    pub evaluations: u64,
    pub generations_run: u32,
    pub resumed_from: Option<u32>,
    pub surrogate: String,
}

/// Constrained domination (Deb 2000).
pub fn dominates(a: &Individual, b: &Individual) -> bool {
    match (a.feasible(), b.feasible()) {
        (true, false) => true,
        (false, true) => false,
        (false, false) => a.violation < b.violation,
        (true, true) => {
            let (x, y) = (a.objectives(), b.objectives());
            x.iter().zip(&y).all(|(p, q)| p <= q) && x.iter().zip(&y).any(|(p, q)| p < q)
        }
    }
}

/// Fast non-dominated sort; sets `rank` and returns the fronts.
pub fn non_dominated_sort(pop: &mut [Individual]) -> Vec<Vec<usize>> {
    let n = pop.len();
    let mut dominated: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut count = vec![0usize; n];
    let mut fronts: Vec<Vec<usize>> = vec![Vec::new()];
    for p in 0..n {
        for q in 0..n {
            if p == q {
                continue;
            }
            if dominates(&pop[p], &pop[q]) {
                dominated[p].push(q);
            } else if dominates(&pop[q], &pop[p]) {
                count[p] += 1;
            }
        }
        if count[p] == 0 {
            pop[p].rank = 0;
            fronts[0].push(p);
        }
    }
    let mut i = 0;
    while i < fronts.len() && !fronts[i].is_empty() {
        let mut next = Vec::new();
        for &p in &fronts[i] {
            for &q in &dominated[p] {
                count[q] -= 1;
                if count[q] == 0 {
                    pop[q].rank = (i + 1) as u32;
                    next.push(q);
                }
            }
        }
        i += 1;
        fronts.push(next);
    }
    fronts.retain(|f| !f.is_empty());
    fronts
}

/// Crowding distance within one front (objectives normalised by range).
pub fn crowding(pop: &mut [Individual], front: &[usize]) {
    for &i in front {
        pop[i].crowding = 0.0;
    }
    if front.len() <= 2 {
        for &i in front {
            pop[i].crowding = f64::MAX;
        }
        return;
    }
    for m in 0..5 {
        let vals: Vec<(usize, f64)> = front
            .iter()
            .map(|&i| {
                let v = pop[i].objectives()[m];
                (i, if v.is_finite() { v } else { f64::MAX })
            })
            .collect();
        let mut idx = vals;
        idx.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let (lo, hi) = (idx[0].1, idx[idx.len() - 1].1);
        pop[idx[0].0].crowding = f64::MAX;
        pop[idx[idx.len() - 1].0].crowding = f64::MAX;
        if hi - lo <= 0.0 || !(hi - lo).is_finite() {
            continue;
        }
        for k in 1..idx.len() - 1 {
            let d = (idx[k + 1].1 - idx[k - 1].1) / (hi - lo);
            pop[idx[k].0].crowding += d;
        }
    }
}

fn better(a: &Individual, b: &Individual) -> bool {
    (a.rank, std::cmp::Reverse(ordered(a.crowding)), &a.key)
        < (b.rank, std::cmp::Reverse(ordered(b.crowding)), &b.key)
}

fn ordered(x: f64) -> u64 {
    // Total order for non-negative crowding (inf largest).
    if x.is_nan() { 0 } else { x.to_bits() }
}

fn tournament<'a>(pop: &'a [Individual], rng: &mut fastrand::Rng) -> &'a Individual {
    let a = &pop[rng.usize(..pop.len())];
    let b = &pop[rng.usize(..pop.len())];
    if better(a, b) { a } else { b }
}

/// Continuous gene bounds (name, lo, hi).
const REAL_GENES: [(&str, f64, f64); 9] = [
    ("log10_time_scale", -3.0, 0.0),
    ("membrane_mv_per_volt", 20.0, 100.0),
    ("tau_corr", 0.5, 2.0),
    ("coupling_corr", 0.5, 2.0),
    ("syn_gain_corr", 0.5, 2.0),
    ("lif_threshold_mv", -60.0, -45.0),
    ("membrane_offset_mv", -60.0, -10.0),
    ("signal_headroom", 0.5, 4.0),
    ("log2_oversampling", 0.0, 4.0),
];

fn get_real(g: &Genome, k: usize) -> f64 {
    match k {
        0 => g.log10_time_scale,
        1 => g.membrane_mv_per_volt,
        2 => g.tau_corr,
        3 => g.coupling_corr,
        4 => g.syn_gain_corr,
        5 => g.lif_threshold_mv,
        6 => g.membrane_offset_mv,
        7 => g.signal_headroom,
        _ => g.log2_oversampling,
    }
}

fn set_real(g: &mut Genome, k: usize, v: f64) {
    let (_, lo, hi) = REAL_GENES[k];
    let v = v.clamp(lo, hi);
    match k {
        0 => g.log10_time_scale = v,
        1 => g.membrane_mv_per_volt = v,
        2 => g.tau_corr = v,
        3 => g.coupling_corr = v,
        4 => g.syn_gain_corr = v,
        5 => g.lif_threshold_mv = v,
        6 => g.membrane_offset_mv = v,
        7 => g.signal_headroom = v,
        _ => g.log2_oversampling = v,
    }
}

fn pick<T: Copy>(rng: &mut fastrand::Rng, xs: &[T]) -> T {
    xs[rng.usize(..xs.len())]
}

/// A random genome within the reference's structure.
pub fn random_genome(base: &Genome, max_per_branch: &[u8], rng: &mut fastrand::Rng) -> Genome {
    let mut g = base.clone();
    g.comps_per_branch = max_per_branch.iter().map(|&m| rng.u8(1..=m)).collect();
    g.share_branches = rng.bool();
    g.synapse_mode = pick(
        rng,
        &[
            SynapseMode::Separate,
            SynapseMode::MergedExcitatory,
            SynapseMode::Bipolar,
        ],
    );
    g.nmda_gate = pick(
        rng,
        &[GateMode::Lut, GateMode::Linearised, GateMode::Ungated],
    );
    g.active_dendrite = pick(
        rng,
        &[Placement::Analogue, Placement::Digital, Placement::Omit],
    );
    g.adaptive_threshold = pick(
        rng,
        &[Placement::Analogue, Placement::Digital, Placement::Omit],
    );
    g.traces = pick(rng, &[Placement::Analogue, Placement::Digital]);
    g.soma = pick(
        rng,
        &[
            SomaMode::IzhMultiplier,
            SomaMode::IzhLut,
            SomaMode::AdaptiveLif,
        ],
    );
    g.event_path_fpga = rng.bool();
    g.driving_force = rng.bool();
    g.autonull = rng.bool();
    for (k, &(_, lo, hi)) in REAL_GENES.iter().enumerate() {
        let v = if (2..=4).contains(&k) || k == 7 {
            // Corrections start near 1.
            (1.0 + 0.2 * (rng.f64() * 2.0 - 1.0)).clamp(lo, hi)
        } else {
            lo + (hi - lo) * rng.f64()
        };
        set_real(&mut g, k, v);
    }
    g
}

fn sbx(a: f64, b: f64, lo: f64, hi: f64, eta: f64, rng: &mut fastrand::Rng) -> (f64, f64) {
    if (a - b).abs() < 1e-12 {
        return (a, b);
    }
    let u = rng.f64();
    let beta = if u <= 0.5 {
        (2.0 * u).powf(1.0 / (eta + 1.0))
    } else {
        (1.0 / (2.0 * (1.0 - u))).powf(1.0 / (eta + 1.0))
    };
    let c1 = 0.5 * ((1.0 + beta) * a + (1.0 - beta) * b);
    let c2 = 0.5 * ((1.0 - beta) * a + (1.0 + beta) * b);
    (c1.clamp(lo, hi), c2.clamp(lo, hi))
}

fn poly_mutation(x: f64, lo: f64, hi: f64, eta: f64, rng: &mut fastrand::Rng) -> f64 {
    let u = rng.f64();
    let d = if u < 0.5 {
        (2.0 * u).powf(1.0 / (eta + 1.0)) - 1.0
    } else {
        1.0 - (2.0 * (1.0 - u)).powf(1.0 / (eta + 1.0))
    };
    (x + d * (hi - lo)).clamp(lo, hi)
}

fn offspring(
    p1: &Genome,
    p2: &Genome,
    max_per_branch: &[u8],
    cfg: &OptimiserConfig,
    rng: &mut fastrand::Rng,
) -> (Genome, Genome) {
    let (mut c1, mut c2) = (p1.clone(), p2.clone());
    if rng.f64() < cfg.crossover_prob {
        for (k, &(_, lo, hi)) in REAL_GENES.iter().enumerate() {
            if rng.bool() {
                let (a, b) = sbx(
                    get_real(p1, k),
                    get_real(p2, k),
                    lo,
                    hi,
                    cfg.eta_crossover,
                    rng,
                );
                set_real(&mut c1, k, a);
                set_real(&mut c2, k, b);
            }
        }
        macro_rules! swap_if {
            ($f:ident) => {
                if rng.bool() {
                    std::mem::swap(&mut c1.$f, &mut c2.$f);
                }
            };
        }
        swap_if!(share_branches);
        swap_if!(synapse_mode);
        swap_if!(nmda_gate);
        swap_if!(active_dendrite);
        swap_if!(adaptive_threshold);
        swap_if!(traces);
        swap_if!(soma);
        swap_if!(event_path_fpga);
        swap_if!(driving_force);
        swap_if!(autonull);
        for i in 0..c1.comps_per_branch.len() {
            if rng.bool() {
                std::mem::swap(&mut c1.comps_per_branch[i], &mut c2.comps_per_branch[i]);
            }
        }
    }
    let n_genes = (REAL_GENES.len() + 10 + max_per_branch.len()) as f64;
    let pm = 1.0 / n_genes;
    for c in [&mut c1, &mut c2] {
        for (k, &(_, lo, hi)) in REAL_GENES.iter().enumerate() {
            if rng.f64() < pm {
                let v = poly_mutation(get_real(c, k), lo, hi, cfg.eta_mutation, rng);
                set_real(c, k, v);
            }
        }
        let r = random_genome(c, max_per_branch, rng);
        macro_rules! maybe {
            ($f:ident) => {
                if rng.f64() < pm {
                    c.$f = r.$f;
                }
            };
        }
        maybe!(share_branches);
        maybe!(synapse_mode);
        maybe!(nmda_gate);
        maybe!(active_dendrite);
        maybe!(adaptive_threshold);
        maybe!(traces);
        maybe!(soma);
        maybe!(event_path_fpga);
        maybe!(driving_force);
        maybe!(autonull);
        for i in 0..c.comps_per_branch.len() {
            if rng.f64() < pm {
                c.comps_per_branch[i] = r.comps_per_branch[i];
            }
        }
    }
    (c1, c2)
}

fn violation_of(e: &Evaluation, mode: ConstraintMode) -> f64 {
    let fid = match mode {
        ConstraintMode::HardwareOnly => 0.0,
        ConstraintMode::Biological => (e.bio_mismatch - 1.0).max(0.0),
        ConstraintMode::Functional => (e.functional_mismatch - 1.0).max(0.0),
    };
    let v = e.hardware_violation + fid;
    if v.is_finite() { v } else { 1e12 }
}

fn checkpoint_path(dir: &std::path::Path) -> PathBuf {
    dir.join("checkpoint.json")
}

fn trim_archive(archive: &mut Vec<Individual>, max: usize) {
    let fronts = non_dominated_sort(archive);
    let keep: Vec<usize> = fronts.first().cloned().unwrap_or_default();
    let mut a: Vec<Individual> = keep.iter().map(|&i| archive[i].clone()).collect();
    a.sort_by(|x, y| x.key.cmp(&y.key));
    a.dedup_by(|x, y| x.key == y.key);
    if a.len() > max {
        let all: Vec<usize> = (0..a.len()).collect();
        crowding(&mut a, &all);
        a.sort_by(|x, y| {
            ordered(y.crowding)
                .cmp(&ordered(x.crowding))
                .then(x.key.cmp(&y.key))
        });
        a.truncate(max);
        a.sort_by(|x, y| x.key.cmp(&y.key));
    }
    *archive = a;
}

/// Run (or resume) a search. `seeds` are genomes placed in the initial
/// population (e.g. variants b and c); `max_per_branch` bounds lumping.
#[allow(clippy::too_many_arguments)]
pub fn run(
    cfg: &OptimiserConfig,
    context: &str,
    seeds: &[Genome],
    max_per_branch: &[u8],
    evaluator: &dyn Evaluator,
    surrogate: &mut dyn Surrogate,
    cancel: &CancelToken,
    mut on_generation: impl FnMut(&GenerationStats),
) -> Result<OptimiserResult> {
    cfg.validate()?;
    let identity = cfg.identity(context)?;
    let sched = LocalScheduler::new(cfg.threads);
    let mut resumed_from = None;
    let (mut pop, mut archive, mut gen0, mut evaluations, mut history) = match cfg
        .checkpoint_dir
        .as_deref()
        .map(checkpoint_path)
    {
        Some(p) if p.exists() => {
            let ck: Checkpoint = util::read_json_exact(&p, 512 * 1024 * 1024)?;
            if ck.schema != CHECKPOINT_SCHEMA || ck.identity != identity {
                return Err(AmesError::invalid(format!(
                    "checkpoint {} belongs to a different search (identity mismatch); use a new directory",
                    p.display()
                )));
            }
            resumed_from = Some(ck.generation);
            (
                ck.population,
                ck.archive,
                ck.generation + 1,
                ck.evaluations,
                ck.history,
            )
        }
        _ => {
            let mut rng = fastrand::Rng::with_seed(util::mix(cfg.seed, 0x1417));
            let mut p = Vec::with_capacity(cfg.population);
            for s in seeds.iter().take(cfg.population) {
                p.push(Individual::new(s.clone())?);
            }
            let base = seeds.first().ok_or_else(|| {
                AmesError::invalid("the optimiser needs at least one seed genome")
            })?;
            while p.len() < cfg.population {
                p.push(Individual::new(random_genome(
                    base,
                    max_per_branch,
                    &mut rng,
                ))?);
            }
            (p, Vec::new(), 0, 0, Vec::new())
        }
    };
    let mut cache: HashMap<String, Evaluation> = HashMap::new();
    for ind in pop.iter().chain(archive.iter()) {
        if let Some(e) = &ind.eval {
            cache.insert(ind.key.clone(), e.clone());
        }
    }
    let evaluate_all = |inds: &mut Vec<Individual>,
                        cache: &mut HashMap<String, Evaluation>,
                        surrogate: &mut dyn Surrogate,
                        evaluations: &mut u64|
     -> Result<()> {
        let todo: Vec<usize> = (0..inds.len())
            .filter(|&i| inds[i].eval.is_none() && !cache.contains_key(&inds[i].key))
            .collect();
        let genomes: Vec<Genome> = todo.iter().map(|&i| inds[i].genome.clone()).collect();
        let results = sched.map(genomes.len(), cancel, |j| evaluator.evaluate(&genomes[j]));
        if cancel.is_cancelled() {
            return Err(AmesError::Cancelled);
        }
        for (j, r) in results.into_iter().enumerate() {
            let e = match r {
                Some(Ok(e)) => e,
                Some(Err(err)) => Evaluation {
                    objectives: [f64::MAX; 5],
                    hardware_violation: 1e9,
                    bio_mismatch: f64::MAX,
                    functional_mismatch: f64::MAX,
                    chips: 0,
                    notes: vec![format!("evaluation failed: {err}")],
                },
                None => return Err(AmesError::Cancelled),
            };
            surrogate.observe(&genomes[j], &e);
            cache.insert(inds[todo[j]].key.clone(), e);
            *evaluations += 1;
        }
        for ind in inds.iter_mut() {
            if ind.eval.is_none() {
                ind.eval = cache.get(&ind.key).cloned();
            }
            if let Some(e) = &ind.eval {
                ind.violation = violation_of(e, cfg.constraint);
            }
        }
        Ok(())
    };

    if gen0 == 0 {
        evaluate_all(&mut pop, &mut cache, surrogate, &mut evaluations)?;
        let fronts = non_dominated_sort(&mut pop);
        for f in &fronts {
            crowding(&mut pop, f);
        }
        archive.extend(pop.iter().cloned());
        trim_archive(&mut archive, cfg.archive_max);
    }
    let mut last = gen0.saturating_sub(1);
    for g in gen0.max(1)..=cfg.generations {
        let mut rng = fastrand::Rng::with_seed(util::mix(cfg.seed, u64::from(g)));
        let mut kids: Vec<Individual> = Vec::with_capacity(cfg.population);
        while kids.len() < cfg.population {
            let a = tournament(&pop, &mut rng).genome.clone();
            let b = tournament(&pop, &mut rng).genome.clone();
            let (c1, c2) = offspring(&a, &b, max_per_branch, cfg, &mut rng);
            for c in [c1, c2] {
                if kids.len() < cfg.population {
                    kids.push(Individual::new(c)?);
                }
            }
        }
        // Surrogate hook: a prediction may pre-fill objectives (phase 1:
        // NoSurrogate never predicts, so every child is evaluated).
        for k in kids.iter_mut() {
            if let Some(obj) = surrogate.predict(&k.genome) {
                k.eval = Some(Evaluation {
                    objectives: obj,
                    hardware_violation: 0.0,
                    bio_mismatch: obj[0],
                    functional_mismatch: f64::NAN,
                    chips: 0,
                    notes: vec![format!("surrogate {}", surrogate.name())],
                });
            }
        }
        evaluate_all(&mut kids, &mut cache, surrogate, &mut evaluations)?;
        let mut merged: Vec<Individual> = pop.into_iter().chain(kids).collect();
        let fronts = non_dominated_sort(&mut merged);
        let mut next: Vec<Individual> = Vec::with_capacity(cfg.population);
        for f in fronts {
            crowding(&mut merged, &f);
            if next.len() + f.len() <= cfg.population {
                next.extend(f.iter().map(|&i| merged[i].clone()));
            } else {
                let mut rest: Vec<usize> = f.clone();
                rest.sort_by(|&a, &b| {
                    ordered(merged[b].crowding)
                        .cmp(&ordered(merged[a].crowding))
                        .then(merged[a].key.cmp(&merged[b].key))
                });
                for i in rest {
                    if next.len() < cfg.population {
                        next.push(merged[i].clone());
                    }
                }
                break;
            }
        }
        pop = next;
        let fronts = non_dominated_sort(&mut pop);
        for f in &fronts {
            crowding(&mut pop, f);
        }
        archive.extend(pop.iter().filter(|i| i.rank == 0).cloned());
        trim_archive(&mut archive, cfg.archive_max);
        let feasible: Vec<&Individual> = pop.iter().filter(|i| i.feasible()).collect();
        let stats = GenerationStats {
            generation: g,
            feasible: feasible.len(),
            front_size: archive.len(),
            best_bio_mismatch: pop
                .iter()
                .filter_map(|i| i.eval.as_ref().map(|e| e.bio_mismatch))
                .fold(f64::MAX, f64::min),
            best_functional_mismatch: pop
                .iter()
                .filter_map(|i| i.eval.as_ref().map(|e| e.functional_mismatch))
                .fold(f64::MAX, f64::min),
            min_chips_feasible: feasible
                .iter()
                .filter_map(|i| i.eval.as_ref().map(|e| e.chips))
                .min(),
            evaluations,
        };
        on_generation(&stats);
        history.push(stats);
        if cache.len() > 20_000 {
            cache.clear();
        }
        if let Some(dir) = &cfg.checkpoint_dir {
            util::write_json_exact(
                &checkpoint_path(dir),
                &Checkpoint {
                    schema: CHECKPOINT_SCHEMA,
                    identity: identity.clone(),
                    generation: g,
                    population: pop.clone(),
                    archive: archive.clone(),
                    evaluations,
                    history: history.clone(),
                },
            )?;
        }
        last = g;
        gen0 = g + 1;
    }
    let _ = gen0;
    Ok(OptimiserResult {
        archive,
        history,
        evaluations,
        generations_run: last,
        resumed_from,
        surrogate: surrogate.name().into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};
    use crate::circuit_generator::branch_sizes;

    /// A cheap deterministic evaluator with a known trade-off.
    struct Toy;
    impl Evaluator for Toy {
        fn evaluate(&self, g: &Genome) -> Result<Evaluation> {
            let comps: f64 = g.comps_per_branch.iter().map(|&x| f64::from(x)).sum();
            let bio = 4.0 / comps + (g.tau_corr - 1.0).abs();
            Ok(Evaluation {
                objectives: [bio, comps, comps * 0.5, 1.0, comps],
                hardware_violation: 0.0,
                bio_mismatch: bio,
                functional_mismatch: bio * 0.5,
                chips: comps as u32,
                notes: vec![],
            })
        }
    }

    fn setup() -> (Genome, Vec<u8>) {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        (Genome::all_analogue(&r.spec), branch_sizes(&r.spec))
    }

    #[test]
    fn deterministic_and_resumable() {
        let (seed, maxb) = setup();
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = OptimiserConfig::new(8, 6, 42);
        cfg.threads = 3;
        cfg.constraint = ConstraintMode::HardwareOnly;
        let full = run(
            &cfg,
            "toy",
            std::slice::from_ref(&seed),
            &maxb,
            &Toy,
            &mut NoSurrogate,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        // Same seed, different thread count: identical archive.
        let mut cfg1 = cfg.clone();
        cfg1.threads = 1;
        let again = run(
            &cfg1,
            "toy",
            std::slice::from_ref(&seed),
            &maxb,
            &Toy,
            &mut NoSurrogate,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        assert_eq!(full.archive, again.archive);
        // Interrupted after 3 generations, then resumed: identical result.
        let mut part = cfg.clone();
        part.generations = 3;
        part.checkpoint_dir = Some(dir.path().to_path_buf());
        run(
            &part,
            "toy",
            std::slice::from_ref(&seed),
            &maxb,
            &Toy,
            &mut NoSurrogate,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        let mut resume = cfg.clone();
        resume.checkpoint_dir = Some(dir.path().to_path_buf());
        let resumed = run(
            &resume,
            "toy",
            std::slice::from_ref(&seed),
            &maxb,
            &Toy,
            &mut NoSurrogate,
            &CancelToken::new(),
            |_| {},
        )
        .unwrap();
        assert_eq!(resumed.resumed_from, Some(3));
        assert_eq!(resumed.archive, full.archive);
        // Pareto front holds the trade-off, not one weighted optimum.
        assert!(full.archive.len() >= 2);
        // A checkpoint from another search is refused.
        let mut other = resume.clone();
        other.seed = 7;
        assert!(
            run(
                &other,
                "toy",
                &[seed],
                &maxb,
                &Toy,
                &mut NoSurrogate,
                &CancelToken::new(),
                |_| {}
            )
            .is_err()
        );
    }

    #[test]
    fn cancellation_is_reported() {
        let (seed, maxb) = setup();
        let c = CancelToken::new();
        c.cancel();
        let cfg = OptimiserConfig::new(8, 2, 1);
        let e = run(
            &cfg,
            "toy",
            &[seed],
            &maxb,
            &Toy,
            &mut NoSurrogate,
            &c,
            |_| {},
        )
        .unwrap_err();
        assert!(matches!(e, AmesError::Cancelled));
    }

    #[test]
    fn constrained_domination() {
        let (seed, _) = setup();
        let mut a = Individual::new(seed.clone()).unwrap();
        let mut b = Individual::new(seed).unwrap();
        a.violation = 0.0;
        b.violation = 0.5;
        a.eval = Some(Toy.evaluate(&a.genome).unwrap());
        b.eval = a.eval.clone();
        assert!(dominates(&a, &b));
        assert!(!dominates(&b, &a));
    }
}
