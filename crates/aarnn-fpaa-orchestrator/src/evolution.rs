// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Kernel evolution while the network runs: a (1+1) evolution strategy per
//! active assignment with the 1/5th success rule, judged on noisy fitness
//! windows (a mutant replaces its parent only by more than the measured
//! noise), and an elite archive per context so new or grown layers start
//! from the best parameters similar layers found.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::catalogue::{KernelId, ParamRange};
use crate::rng::Rng;
use crate::selection::{Context, RunningStat};
use crate::telemetry::Health;

/// Fitness of one evaluation window, compared lexicographically: health
/// first (never accept a mutant that makes the layer silent or
/// saturated), then `primary` (beyond the noise), then `cost`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Fitness {
    pub health: Health,
    pub primary: f64,
    pub cost: f64,
}

impl Fitness {
    /// One number for the bandit: primary, minus one for an unhealthy
    /// window.
    pub fn reward(&self) -> f64 {
        self.primary - if self.health.ok() { 0.0 } else { 1.0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EsConfig {
    /// Initial step size in normalised parameter units.
    pub sigma0: f64,
    pub sigma_min: f64,
    pub sigma_max: f64,
    /// Judgements between step-size adaptations.
    pub adapt_every: u32,
    /// How many noise standard deviations a mutant must gain.
    pub accept_sigmas: f64,
    /// Lower bound on the fitness noise estimate.
    pub noise_floor: f64,
}

impl Default for EsConfig {
    fn default() -> Self {
        Self {
            sigma0: 0.15,
            sigma_min: 0.01,
            sigma_max: 0.5,
            adapt_every: 5,
            accept_sigmas: 1.0,
            noise_floor: 0.02,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Judgement {
    Accepted,
    Rejected,
}

/// Evolution state of one assignment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EsState {
    pub parent: Vec<f64>,
    /// Repeated evaluations of the current parent.
    pub parent_fitness: RunningStat,
    pub parent_health: Option<Health>,
    /// Fitness noise across all re-evaluations of parents (pooled).
    noise: RunningStat,
    pub sigma: f64,
    pub mutant: Option<Vec<f64>>,
    pub generation: u32,
    pub accepted: u32,
    pub rejected: u32,
    window_successes: u32,
    window_judgements: u32,
}

impl EsState {
    pub fn new(parent: Vec<f64>, cfg: &EsConfig) -> Self {
        Self {
            parent,
            parent_fitness: RunningStat::default(),
            parent_health: None,
            noise: RunningStat::default(),
            sigma: cfg.sigma0,
            mutant: None,
            generation: 0,
            accepted: 0,
            rejected: 0,
            window_successes: 0,
            window_judgements: 0,
        }
    }

    /// Record an evaluation of the parent (first or re-evaluation).
    pub fn record_parent(&mut self, f: &Fitness) {
        if self.parent_fitness.n > 0 {
            self.noise.push(f.primary - self.parent_fitness.mean);
        }
        self.parent_fitness.push(f.primary);
        self.parent_health = Some(match self.parent_health {
            // A parent is as healthy as its worst window.
            Some(h) if !h.ok() => h,
            _ => f.health,
        });
    }

    /// Standard deviation of one fitness window, from the parent's
    /// re-evaluations (at least the configured floor).
    pub fn noise_sd(&self, cfg: &EsConfig) -> f64 {
        let pooled = self.noise.sd().unwrap_or(0.0);
        let own = self.parent_fitness.sd().unwrap_or(0.0);
        pooled.max(own).max(cfg.noise_floor)
    }

    /// A mutant of the parent: Gaussian steps on the evolvable parameters
    /// in normalised units; the others keep the parent's value.
    pub fn propose(&mut self, ranges: &[ParamRange], rng: &mut Rng) -> Vec<f64> {
        let mutant: Vec<f64> = ranges
            .iter()
            .zip(self.parent.iter())
            .map(|(r, &v)| {
                if r.evolve {
                    r.denormalise(r.normalise(v) + self.sigma * rng.normal())
                } else {
                    v
                }
            })
            .collect();
        self.mutant = Some(mutant.clone());
        mutant
    }

    /// Judge the mutant's window against the parent. Accept when the
    /// mutant's health is no worse and its primary fitness beats the
    /// parent's mean by more than `accept_sigmas` standard deviations of
    /// the difference. Adapts the step size by the 1/5th rule.
    pub fn judge(&mut self, f: &Fitness, cfg: &EsConfig) -> Judgement {
        let Some(mutant) = self.mutant.take() else {
            return Judgement::Rejected;
        };
        self.generation += 1;
        let parent_ok = self.parent_health.is_none_or(Health::ok);
        let sd = self.noise_sd(cfg);
        let n = self.parent_fitness.n.max(1) as f64;
        let margin = cfg.accept_sigmas * sd * (1.0 + 1.0 / n).sqrt();
        let better = if f.health.ok() && !parent_ok {
            true
        } else if !f.health.ok() && parent_ok {
            false
        } else {
            f.primary > self.parent_fitness.mean + margin
        };
        self.window_judgements += 1;
        let verdict = if better {
            self.parent = mutant;
            self.parent_fitness = RunningStat::default();
            self.parent_fitness.push(f.primary);
            self.parent_health = Some(f.health);
            self.accepted += 1;
            self.window_successes += 1;
            Judgement::Accepted
        } else {
            self.rejected += 1;
            Judgement::Rejected
        };
        if self.window_judgements >= cfg.adapt_every {
            let rate = f64::from(self.window_successes) / f64::from(self.window_judgements);
            if rate > 0.2 {
                self.sigma *= 1.22;
            } else if rate < 0.2 {
                self.sigma *= 0.82;
            }
            self.sigma = self.sigma.clamp(cfg.sigma_min, cfg.sigma_max);
            self.window_successes = 0;
            self.window_judgements = 0;
        }
        verdict
    }
}

/// Best parameters found per context and kernel.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EliteArchive {
    best: BTreeMap<(Context, KernelId), (Vec<f64>, f64)>,
}

impl EliteArchive {
    /// Offer a parent with its mean fitness; kept when it beats the
    /// context's elite.
    pub fn offer(&mut self, ctx: Context, kernel: KernelId, params: &[f64], fitness: f64) -> bool {
        match self.best.get(&(ctx, kernel)) {
            Some((_, f)) if *f >= fitness => false,
            _ => {
                self.best.insert((ctx, kernel), (params.to_vec(), fitness));
                true
            }
        }
    }

    /// Starting parameters for a layer: the context's elite, else the
    /// nearest context with the same demand kind (same band preferred,
    /// then nearest band, then nearest size).
    pub fn starting_point(&self, ctx: Context, kernel: KernelId) -> Option<(Vec<f64>, Context)> {
        if let Some((p, _)) = self.best.get(&(ctx, kernel)) {
            return Some((p.clone(), ctx));
        }
        self.best
            .iter()
            .filter(|((c, k), _)| *k == kernel && c.kind == ctx.kind)
            .min_by_key(|((c, _), _)| (c.band.abs_diff(ctx.band), c.size.abs_diff(ctx.size)))
            .map(|((c, _), (p, _))| (p.clone(), *c))
    }

    pub fn len(&self) -> usize {
        self.best.len()
    }

    pub fn is_empty(&self) -> bool {
        self.best.is_empty()
    }
}

/// One entry of the lineage log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LineageEntry {
    pub tick: u64,
    pub layer: u32,
    pub kernel: KernelId,
    pub generation: u32,
    pub parent: Vec<f64>,
    pub mutant: Vec<f64>,
    pub parent_mean: f64,
    pub mutant_fitness: Fitness,
    pub judgement: Judgement,
    pub sigma: f64,
}

/// Bounded history of judgements.
#[derive(Debug, Clone, Default)]
pub struct Lineage {
    entries: VecDeque<LineageEntry>,
    cap: usize,
    pub dropped: u64,
}

impl Lineage {
    pub fn new(cap: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            cap,
            dropped: 0,
        }
    }

    pub fn push(&mut self, e: LineageEntry) {
        if self.entries.len() >= self.cap {
            self.entries.pop_front();
            self.dropped += 1;
        }
        self.entries.push_back(e);
    }

    pub fn entries(&self) -> impl Iterator<Item = &LineageEntry> {
        self.entries.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::{Demand, DemandKind};

    fn ranges() -> Vec<ParamRange> {
        vec![
            ParamRange {
                name: "x".into(),
                min: -1.0,
                max: 1.0,
                default: 0.0,
                evolve: true,
                wraps: false,
            },
            ParamRange {
                name: "y".into(),
                min: 0.0,
                max: 1.0,
                default: 0.5,
                evolve: true,
                wraps: false,
            },
            ParamRange {
                name: "fixed".into(),
                min: 0.0,
                max: 6.0,
                default: 1.0,
                evolve: false,
                wraps: true,
            },
        ]
    }

    fn fit(primary: f64) -> Fitness {
        Fitness {
            health: Health::Healthy,
            primary,
            cost: 0.0,
        }
    }

    /// A noisy quadratic: optimum at x = 0.6, y = 0.2.
    fn objective(p: &[f64], rng: &mut Rng, noise: f64) -> f64 {
        1.0 - (p[0] - 0.6).powi(2) - (p[1] - 0.2).powi(2) + noise * rng.normal()
    }

    #[test]
    fn es_climbs_a_noisy_objective() {
        let cfg = EsConfig::default();
        let r = ranges();
        let mut rng = Rng::new(21);
        let mut es = EsState::new(vec![-0.5, 0.9, 1.0], &cfg);
        let start = objective(&es.parent, &mut Rng::new(0), 0.0);
        let p0 = objective(&es.parent.clone(), &mut rng, 0.01);
        es.record_parent(&fit(p0));
        for _ in 0..150 {
            let m = es.propose(&r, &mut rng);
            assert_eq!(m[2], 1.0, "non-evolvable parameter kept");
            let f = objective(&m, &mut rng, 0.01);
            if es.judge(&fit(f), &cfg) == Judgement::Rejected {
                let pf = objective(&es.parent.clone(), &mut rng, 0.01);
                es.record_parent(&fit(pf));
            }
        }
        let end = objective(&es.parent, &mut Rng::new(0), 0.0);
        assert!(end > start + 0.5, "{start} -> {end} ({:?})", es.parent);
        assert!(end > 0.9, "{end}");
        assert!(es.accepted > 3);
    }

    #[test]
    fn one_fifth_rule_adapts_sigma() {
        let cfg = EsConfig::default();
        let r = ranges();
        let mut rng = Rng::new(5);
        // Every mutant better: sigma grows.
        let mut es = EsState::new(vec![0.0, 0.5, 1.0], &cfg);
        es.record_parent(&fit(0.0));
        for i in 0..5 {
            es.propose(&r, &mut rng);
            assert_eq!(
                es.judge(&fit(1.0 + f64::from(i)), &cfg),
                Judgement::Accepted
            );
        }
        assert!((es.sigma - cfg.sigma0 * 1.22).abs() < 1e-12);
        // Every mutant worse: sigma shrinks.
        let mut es = EsState::new(vec![0.0, 0.5, 1.0], &cfg);
        es.record_parent(&fit(1.0));
        for _ in 0..5 {
            es.propose(&r, &mut rng);
            assert_eq!(es.judge(&fit(0.0), &cfg), Judgement::Rejected);
        }
        assert!((es.sigma - cfg.sigma0 * 0.82).abs() < 1e-12);
    }

    #[test]
    fn noise_guard_and_health_first() {
        let cfg = EsConfig::default();
        let r = ranges();
        let mut rng = Rng::new(2);
        let mut es = EsState::new(vec![0.0, 0.5, 1.0], &cfg);
        es.record_parent(&fit(0.50));
        es.record_parent(&fit(0.60));
        es.record_parent(&fit(0.40));
        // Window noise about 0.18 (pooled deviations): a gain of 0.05 is
        // noise, a gain of 0.3 is not.
        assert!(es.noise_sd(&cfg) > 0.1);
        es.propose(&r, &mut rng);
        assert_eq!(es.judge(&fit(0.55), &cfg), Judgement::Rejected);
        es.propose(&r, &mut rng);
        assert_eq!(es.judge(&fit(0.80), &cfg), Judgement::Accepted);
        // An unhealthy mutant never replaces a healthy parent.
        es.propose(&r, &mut rng);
        let sick = Fitness {
            health: Health::Saturated,
            primary: 10.0,
            cost: 0.0,
        };
        assert_eq!(es.judge(&sick, &cfg), Judgement::Rejected);
        // A healthy mutant always replaces an unhealthy parent.
        let mut es = EsState::new(vec![0.0, 0.5, 1.0], &cfg);
        es.record_parent(&Fitness {
            health: Health::Silent,
            primary: 0.9,
            cost: 0.0,
        });
        es.propose(&r, &mut rng);
        assert_eq!(es.judge(&fit(0.1), &cfg), Judgement::Accepted);
    }

    #[test]
    fn archive_keeps_elites_and_transfers() {
        let mut a = EliteArchive::default();
        let d = Demand {
            kind: DemandKind::Entrain,
            base_hz: 10.0,
        };
        let c100 = Context::of(&d, 100);
        let c1000 = Context::of(&d, 1000);
        assert!(a.starting_point(c100, KernelId::SoftwareRhythm).is_none());
        assert!(a.offer(c100, KernelId::SoftwareRhythm, &[0.1, 0.2, 0.0], 0.5));
        assert!(!a.offer(c100, KernelId::SoftwareRhythm, &[0.9, 0.9, 0.0], 0.4));
        assert!(a.offer(c100, KernelId::SoftwareRhythm, &[0.3, 0.3, 0.0], 0.6));
        let (p, from) = a.starting_point(c1000, KernelId::SoftwareRhythm).unwrap();
        assert_eq!(p, vec![0.3, 0.3, 0.0]);
        assert_eq!(from, c100);
        assert!(a.starting_point(c1000, KernelId::FpaaRhythm).is_none());
    }
}
