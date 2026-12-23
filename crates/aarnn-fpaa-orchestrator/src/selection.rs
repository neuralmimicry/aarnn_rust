// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Kernel selection: what a layer needs (demand), which kernels may serve
//! it (hard constraints), which are not dominated (Pareto over benefit,
//! fidelity, economy and hardware share; never one score early), and which
//! of those to try (Thompson sampling on the fitness each kernel has
//! produced in this context, with hysteresis). Also the FPAA slot
//! allocator.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board::FpaaSlot;
use crate::catalogue::{Catalogue, KernelId, KernelKind, Substrate};
use crate::rng::Rng;
use crate::telemetry::{Health, LayerStats};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DemandKind {
    /// Silent layer: a drive may wake it.
    Drive,
    /// Coherent rhythm of its own: a pacemaker near it may entrain it.
    Entrain,
    /// Active but incoherent: a rhythm may organise it.
    Organise,
    /// Saturated: withhold drive.
    Calm,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Demand {
    pub kind: DemandKind,
    /// The rhythm the demand is about (the layer's own for Entrain, the
    /// configured default otherwise).
    pub base_hz: f64,
}

/// Thresholds for [`assess`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DemandConfig {
    pub coherent_threshold: f64,
    pub default_target_hz: f64,
}

/// What an undriven layer needs, from its statistics.
pub fn assess(stats: &LayerStats, cfg: &DemandConfig) -> Demand {
    match stats.health {
        Health::Silent => Demand {
            kind: DemandKind::Drive,
            base_hz: cfg.default_target_hz,
        },
        Health::Saturated => Demand {
            kind: DemandKind::Calm,
            base_hz: cfg.default_target_hz,
        },
        Health::Healthy
            if stats.concentration >= cfg.coherent_threshold && stats.dominant_hz > 0.0 =>
        {
            Demand {
                kind: DemandKind::Entrain,
                base_hz: stats.dominant_hz,
            }
        }
        Health::Healthy => Demand {
            kind: DemandKind::Organise,
            base_hz: cfg.default_target_hz,
        },
    }
}

/// The bucket statistics and elite parameters are kept per: demand kind,
/// half-octave of the demanded rhythm, octave of the layer's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Context {
    pub kind: DemandKind,
    pub band: i32,
    pub size: u32,
}

impl Context {
    pub fn of(demand: &Demand, cells: u32) -> Self {
        let band = if demand.base_hz > 0.0 {
            (2.0 * demand.base_hz.log2()).round() as i32
        } else {
            i32::MIN
        };
        Self {
            kind: demand.kind,
            band,
            size: 32 - cells.max(1).leading_zeros(),
        }
    }
}

/// Running mean and variance (Welford).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct RunningStat {
    pub n: u64,
    pub mean: f64,
    m2: f64,
}

impl RunningStat {
    pub fn push(&mut self, x: f64) {
        if !x.is_finite() {
            return;
        }
        self.n += 1;
        let d = x - self.mean;
        self.mean += d / self.n as f64;
        self.m2 += d * (x - self.mean);
    }

    /// Sample standard deviation (None below two samples).
    pub fn sd(&self) -> Option<f64> {
        (self.n >= 2).then(|| (self.m2 / (self.n - 1) as f64).max(0.0).sqrt())
    }
}

/// Gaussian posterior of the fitness each kernel produced per context.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Bandit {
    arms: BTreeMap<(Context, KernelId), RunningStat>,
}

/// Posterior summary used for one decision.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Posterior {
    pub mean: f64,
    /// Standard deviation of the mean.
    pub sd: f64,
    pub n: u64,
    /// True when borrowed from the same demand and band at another size.
    pub transferred: bool,
}

impl Bandit {
    pub fn observe(&mut self, ctx: Context, kernel: KernelId, reward: f64) {
        self.arms.entry((ctx, kernel)).or_default().push(reward);
    }

    pub fn arm(&self, ctx: Context, kernel: KernelId) -> Option<&RunningStat> {
        self.arms.get(&(ctx, kernel))
    }

    pub fn posterior(
        &self,
        ctx: Context,
        kernel: KernelId,
        prior_sd: f64,
        noise_floor: f64,
    ) -> Posterior {
        let sd_of = |s: &RunningStat| {
            s.sd().unwrap_or(prior_sd).max(noise_floor) / (s.n.max(1) as f64).sqrt()
        };
        if let Some(s) = self.arms.get(&(ctx, kernel)).filter(|s| s.n > 0) {
            return Posterior {
                mean: s.mean,
                sd: sd_of(s),
                n: s.n,
                transferred: false,
            };
        }
        // Borrow from the same demand kind and band at the nearest size,
        // with the uncertainty doubled: grown or shrunk layers start from
        // what similar layers taught, but stay open to correction.
        let nearest = self
            .arms
            .iter()
            .filter(|((c, k), s)| {
                *k == kernel && c.kind == ctx.kind && c.band == ctx.band && s.n > 0
            })
            .min_by_key(|((c, _), _)| (c.size.abs_diff(ctx.size), c.size));
        match nearest {
            Some((_, s)) => Posterior {
                mean: s.mean,
                sd: (2.0 * sd_of(s)).max(0.5 * prior_sd),
                n: 0,
                transferred: true,
            },
            None => {
                // Neutral prior: an untried kernel is expected to do as well
                // as the kernels already tried in this context, with wide
                // uncertainty, so a positive baseline does not crowd it out.
                let tried: Vec<f64> = self
                    .arms
                    .iter()
                    .filter(|((c, _), s)| *c == ctx && s.n > 0)
                    .map(|(_, s)| s.mean)
                    .collect();
                let mean = if tried.is_empty() {
                    0.0
                } else {
                    tried.iter().sum::<f64>() / tried.len() as f64
                };
                Posterior {
                    mean,
                    sd: prior_sd,
                    n: 0,
                    transferred: false,
                }
            }
        }
    }
}

/// Objectives of one admissible candidate, all to be maximised.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Objectives {
    /// Optimistic expected fitness (posterior mean + one sd), so an
    /// untried kernel is not pruned before it has been measured.
    pub benefit: f64,
    /// Negative worst measured error, %.
    pub fidelity: f64,
    /// Negative update latency, us.
    pub economy: f64,
    pub hardware: f64,
}

impl Objectives {
    fn as_array(&self) -> [f64; 4] {
        [self.benefit, self.fidelity, self.economy, self.hardware]
    }

    pub fn dominates(&self, other: &Self) -> bool {
        let (a, b) = (self.as_array(), other.as_array());
        a.iter().zip(b.iter()).all(|(x, y)| x >= y) && a.iter().zip(b.iter()).any(|(x, y)| x > y)
    }
}

/// Indices of the non-dominated objectives.
pub fn pareto_front(objs: &[Objectives]) -> Vec<usize> {
    (0..objs.len())
        .filter(|&i| {
            !objs
                .iter()
                .enumerate()
                .any(|(j, o)| j != i && o.dominates(&objs[i]))
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "verdict")]
pub enum Verdict {
    Rejected {
        reason: String,
    },
    Dominated {
        objectives: Objectives,
    },
    Front {
        objectives: Objectives,
        posterior: Posterior,
        sample: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    pub kernel: KernelId,
    #[serde(flatten)]
    pub verdict: Verdict,
}

/// FPAA oscillators and who uses them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotTable {
    slots: Vec<FpaaSlot>,
    /// Preference rank per slot (lower first; missing is 0). A pool ranks
    /// the boards on this host first, then by round trip.
    #[serde(default)]
    rank: BTreeMap<FpaaSlot, u32>,
    owner: BTreeMap<FpaaSlot, u32>,
    backoff_until: BTreeMap<usize, u64>,
    failures: BTreeMap<usize, u32>,
    /// The IO5 pin each offered slot is measured on (missing: IO5P, the
    /// chip's only measured output before two-slot primaries).
    #[serde(default)]
    pins: BTreeMap<FpaaSlot, crate::lease::Io5Pin>,
    /// One rhythm per measured output: a measurement reads one output, so
    /// two oscillators on one output could not be told apart. A chip has
    /// one output (IO5P), or two (IO5P and IO5N) with a two-slot primary.
    one_per_chip: bool,
}

impl SlotTable {
    pub fn new(slots: Vec<FpaaSlot>, one_per_chip: bool) -> Self {
        let mut slots = slots;
        slots.sort();
        slots.dedup();
        Self {
            slots,
            rank: BTreeMap::new(),
            owner: BTreeMap::new(),
            backoff_until: BTreeMap::new(),
            failures: BTreeMap::new(),
            pins: BTreeMap::new(),
            one_per_chip,
        }
    }

    /// The measured output `slot` is read on: (chip, pin).
    pub fn output_of(&self, slot: FpaaSlot) -> (usize, crate::lease::Io5Pin) {
        (slot.chip, self.pins.get(&slot).copied().unwrap_or_default())
    }

    pub fn slots(&self) -> &[FpaaSlot] {
        &self.slots
    }

    pub fn chip_available(&self, chip: usize, now: u64) -> bool {
        self.backoff_until
            .get(&chip)
            .is_none_or(|&until| now >= until)
    }

    /// Another slot on `slot`'s measured output is in use.
    fn output_busy(&self, slot: FpaaSlot) -> bool {
        let out = self.output_of(slot);
        self.owner
            .keys()
            .any(|s| *s != slot && self.output_of(*s) == out)
    }

    /// The best-ranked free slot on an available chip (ties: the lowest
    /// slot).
    pub fn free_slot(&self, now: u64) -> Option<FpaaSlot> {
        self.slots
            .iter()
            .copied()
            .filter(|s| {
                !self.owner.contains_key(s)
                    && self.chip_available(s.chip, now)
                    && !(self.one_per_chip && self.output_busy(*s))
            })
            .min_by_key(|s| (self.rank_of(*s), *s))
    }

    pub fn rank_of(&self, slot: FpaaSlot) -> u32 {
        self.rank.get(&slot).copied().unwrap_or(0)
    }

    /// Replace the offered slots and their ranks (a pool's boards joined,
    /// left or were re-ranked). Returns the layers whose slot is no longer
    /// offered; they have been released and must leave the FPAA.
    pub fn update(&mut self, offers: &[crate::board::SlotOffer]) -> Vec<u32> {
        let mut slots: Vec<FpaaSlot> = offers.iter().map(|o| o.slot).collect();
        slots.sort();
        slots.dedup();
        self.rank = offers.iter().map(|o| (o.slot, o.rank)).collect();
        self.pins = offers
            .iter()
            .filter_map(|o| Some((o.slot, o.pin?)))
            .collect();
        let displaced: Vec<u32> = self
            .owner
            .iter()
            .filter(|(s, _)| slots.binary_search(s).is_err())
            .map(|(_, l)| *l)
            .collect();
        self.owner.retain(|s, _| slots.binary_search(s).is_ok());
        self.slots = slots;
        displaced
    }

    /// Layers holding a slot on `chip`.
    pub fn owners_on_chip(&self, chip: usize) -> Vec<(FpaaSlot, u32)> {
        self.owner
            .iter()
            .filter(|(s, _)| s.chip == chip)
            .map(|(s, l)| (*s, *l))
            .collect()
    }

    pub fn slot_of(&self, layer: u32) -> Option<FpaaSlot> {
        self.owner
            .iter()
            .find(|(_, l)| **l == layer)
            .map(|(s, _)| *s)
    }

    /// Give `slot` to `layer`; false when it is unknown, taken, its
    /// measured output is busy, or its chip is backing off.
    pub fn assign(&mut self, slot: FpaaSlot, layer: u32, now: u64) -> bool {
        if !self.slots.contains(&slot)
            || !self.chip_available(slot.chip, now)
            || self.owner.get(&slot).is_some_and(|l| *l != layer)
        {
            return false;
        }
        let out = self.output_of(slot);
        if self.one_per_chip
            && self
                .owner
                .iter()
                .any(|(s, l)| *s != slot && *l != layer && self.output_of(*s) == out)
        {
            return false;
        }
        self.release(layer);
        self.owner.insert(slot, layer);
        true
    }

    pub fn release(&mut self, layer: u32) {
        self.owner.retain(|_, l| *l != layer);
    }

    /// A failed write or measurement: back the chip off, doubling each
    /// consecutive time (capped at 32x), and free its slots.
    pub fn fail_chip(&mut self, chip: usize, now: u64, base_ticks: u64) {
        let n = self.failures.entry(chip).or_insert(0);
        *n = (*n + 1).min(6);
        let wait = base_ticks.saturating_mul(1 << (*n - 1));
        self.backoff_until.insert(chip, now.saturating_add(wait));
        self.owner.retain(|s, _| s.chip != chip);
    }

    pub fn chip_ok(&mut self, chip: usize) {
        self.failures.remove(&chip);
    }

    pub fn in_use(&self) -> usize {
        self.owner.len()
    }
}

/// Inputs for one selection.
pub struct SelectionInput<'a> {
    pub catalogue: &'a Catalogue,
    pub demand: Demand,
    pub context: Context,
    pub bandit: &'a Bandit,
    pub slots: &'a SlotTable,
    pub layer: u32,
    pub now: u64,
    pub current: Option<KernelId>,
    pub fpaa_reach_hz: (f64, f64),
    pub fidelity_tolerance_pct: f64,
    pub prior_sd: f64,
    pub noise_floor: f64,
    pub switch_margin: f64,
    /// The board is (or includes) a physical FPAA: an FPAA kernel must
    /// then be hardware-validated (status measured) to be chosen.
    pub hardware_board: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub chosen: KernelId,
    /// The FPAA slot the chosen kernel will use.
    pub slot: Option<FpaaSlot>,
    pub candidates: Vec<Candidate>,
    pub reason: String,
}

/// Choose a kernel for one layer.
pub fn select(input: &SelectionInput, rng: &mut Rng) -> Selection {
    let own_slot = input.slots.slot_of(input.layer);
    let mut candidates = Vec::new();
    let mut admissible: Vec<(KernelId, Objectives, Posterior, Option<FpaaSlot>)> = Vec::new();
    for spec in &input.catalogue.kernels {
        let reject = |reason: String| Candidate {
            kernel: spec.id,
            verdict: Verdict::Rejected { reason },
        };
        if let crate::catalogue::KernelStatus::Unavailable { reason } = &spec.status {
            candidates.push(reject(reason.clone()));
            continue;
        }
        if input.demand.kind == DemandKind::Calm && spec.kind != KernelKind::NoDrive {
            candidates.push(reject("layer saturated: drive withheld".into()));
            continue;
        }
        if spec.kind == KernelKind::Analogue {
            candidates.push(reject("no per-layer use for an analogue kernel yet".into()));
            continue;
        }
        // Defence in depth: only hardware-validated kernels go onto
        // physical FPAAs, whatever else says they are available.
        if input.hardware_board
            && spec.substrate == Substrate::Fpaa
            && !matches!(spec.status, crate::catalogue::KernelStatus::Measured { .. })
        {
            candidates.push(reject(
                "not hardware-validated: physical FPAAs take only kernels measured on a chip"
                    .into(),
            ));
            continue;
        }
        let max_err = spec.fidelity.as_ref().map(|f| f.max_err_pct);
        match max_err {
            Some(e) if e <= input.fidelity_tolerance_pct => {}
            Some(e) => {
                candidates.push(reject(format!(
                    "worst measured error {e:.2} % exceeds tolerance {:.2} %",
                    input.fidelity_tolerance_pct
                )));
                continue;
            }
            None => {
                candidates.push(reject("fidelity never measured".into()));
                continue;
            }
        }
        let mut slot = None;
        if spec.substrate == Substrate::Fpaa {
            let (lo, hi) = input.fpaa_reach_hz;
            if !(input.demand.base_hz >= lo && input.demand.base_hz <= hi) {
                candidates.push(reject(format!(
                    "demanded {:.2} Hz outside the FPAA reach {lo}-{hi} Hz",
                    input.demand.base_hz
                )));
                continue;
            }
            slot = own_slot.or_else(|| input.slots.free_slot(input.now));
            if slot.is_none() {
                candidates.push(reject(
                    "no free FPAA oscillator (all in use, or chips backing off)".into(),
                ));
                continue;
            }
        }
        let posterior =
            input
                .bandit
                .posterior(input.context, spec.id, input.prior_sd, input.noise_floor);
        let objectives = Objectives {
            benefit: posterior.mean + posterior.sd,
            fidelity: -max_err.unwrap_or(0.0),
            economy: -spec.cost.update_latency_us.unwrap_or(f64::INFINITY),
            hardware: spec.hardware_share,
        };
        admissible.push((spec.id, objectives, posterior, slot));
    }

    if admissible.is_empty() {
        return Selection {
            chosen: KernelId::NoDrive,
            slot: None,
            candidates,
            reason: "no admissible kernel".into(),
        };
    }
    let objs: Vec<Objectives> = admissible.iter().map(|a| a.1).collect();
    let front = pareto_front(&objs);
    let mut best: Option<(usize, f64)> = None;
    let mut current_sample = None;
    for (i, (kernel, objectives, posterior, _)) in admissible.iter().enumerate() {
        if front.contains(&i) {
            let sample = posterior.mean + posterior.sd * rng.normal();
            if Some(*kernel) == input.current {
                current_sample = Some(sample);
            }
            if best.is_none_or(|(_, s)| sample > s) {
                best = Some((i, sample));
            }
            candidates.push(Candidate {
                kernel: *kernel,
                verdict: Verdict::Front {
                    objectives: *objectives,
                    posterior: *posterior,
                    sample,
                },
            });
        } else {
            candidates.push(Candidate {
                kernel: *kernel,
                verdict: Verdict::Dominated {
                    objectives: *objectives,
                },
            });
        }
    }
    let (mut idx, best_sample) = best.expect("the front of a non-empty set is non-empty");
    let mut reason = format!("thompson sample {best_sample:.4}");
    if let (Some(cur), Some(cur_sample)) = (input.current, current_sample)
        && admissible[idx].0 != cur
        && best_sample < cur_sample + input.switch_margin
    {
        idx = admissible
            .iter()
            .position(|a| a.0 == cur)
            .expect("current is admissible");
        reason = format!(
            "kept {}: challenger {best_sample:.4} within margin of {cur_sample:.4}",
            cur.id()
        );
    }
    Selection {
        chosen: admissible[idx].0,
        slot: admissible[idx].3,
        candidates,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats(health: Health, conc: f64, f: f64) -> LayerStats {
        LayerStats {
            layer: 0,
            span_ms: 2000.0,
            cells: 100,
            growth: 0,
            rate_hz: 10.0,
            dominant_hz: f,
            concentration: conc,
            health,
            task_slope: None,
        }
    }

    fn input<'a>(
        cat: &'a Catalogue,
        bandit: &'a Bandit,
        slots: &'a SlotTable,
        demand: Demand,
        current: Option<KernelId>,
    ) -> SelectionInput<'a> {
        SelectionInput {
            catalogue: cat,
            demand,
            context: Context::of(&demand, 100),
            bandit,
            slots,
            layer: 7,
            now: 0,
            current,
            fpaa_reach_hz: (2.0, 100.0),
            fidelity_tolerance_pct: 2.0,
            prior_sd: 0.5,
            noise_floor: 0.02,
            switch_margin: 0.02,
            hardware_board: true,
        }
    }

    fn default_slots() -> SlotTable {
        SlotTable::new((0..4).map(|chip| FpaaSlot { chip, cab: 1 }).collect(), true)
    }

    #[test]
    fn demand_from_stats() {
        let cfg = DemandConfig {
            coherent_threshold: 0.2,
            default_target_hz: 8.0,
        };
        assert_eq!(
            assess(&stats(Health::Silent, 0.0, 0.0), &cfg).kind,
            DemandKind::Drive
        );
        assert_eq!(
            assess(&stats(Health::Saturated, 0.9, 5.0), &cfg).kind,
            DemandKind::Calm
        );
        let e = assess(&stats(Health::Healthy, 0.5, 13.0), &cfg);
        assert_eq!((e.kind, e.base_hz), (DemandKind::Entrain, 13.0));
        assert_eq!(
            assess(&stats(Health::Healthy, 0.1, 13.0), &cfg).kind,
            DemandKind::Organise
        );
        let c1 = Context::of(&e, 100);
        let c2 = Context::of(&e, 120);
        let c3 = Context::of(&e, 300);
        assert_eq!(c1, c2);
        assert_ne!(c1, c3);
    }

    #[test]
    fn pareto_filter() {
        let o = |b, f, e, h| Objectives {
            benefit: b,
            fidelity: f,
            economy: e,
            hardware: h,
        };
        let objs = [
            o(0.5, 0.0, 0.0, 0.0),
            o(0.5, -0.99, -70.0, 1.0),
            o(0.4, 0.0, 0.0, 0.0),
            o(0.6, -0.99, -70.0, 0.0),
        ];
        assert_eq!(pareto_front(&objs), vec![0, 1, 3]);
        assert!(objs[0].dominates(&objs[2]));
        assert!(!objs[0].dominates(&objs[0]));
    }

    #[test]
    fn thompson_is_deterministic_and_explores() {
        let cat = Catalogue::builtin(1.0, (2.0, 100.0));
        let bandit = Bandit::default();
        let slots = default_slots();
        let demand = Demand {
            kind: DemandKind::Entrain,
            base_hz: 10.0,
        };
        let pick = |seed| {
            let mut rng = Rng::new(seed);
            (0..50)
                .map(|_| select(&input(&cat, &bandit, &slots, demand, None), &mut rng).chosen)
                .collect::<Vec<_>>()
        };
        let a = pick(9);
        assert_eq!(a, pick(9));
        for k in [
            KernelId::NoDrive,
            KernelId::SoftwareRhythm,
            KernelId::FpaaRhythm,
        ] {
            assert!(a.contains(&k), "{k:?} never tried");
        }
        let s = select(
            &input(&cat, &bandit, &slots, demand, None),
            &mut Rng::new(1),
        );
        let rejected = s
            .candidates
            .iter()
            .filter(|c| matches!(c.verdict, Verdict::Rejected { .. }))
            .count();
        assert_eq!(rejected, 7, "the seven undecoded analogue kernels");
    }

    #[test]
    fn physical_fpaas_take_only_hardware_validated_kernels() {
        let mut cat = Catalogue::builtin(1.0, (2.0, 100.0));
        // A stale or hand-edited catalogue marks the FPAA rhythm only
        // simulated: never on a physical board, still on a simulated one.
        for k in cat.kernels.iter_mut() {
            if k.id == KernelId::FpaaRhythm {
                k.status = crate::catalogue::KernelStatus::Simulated;
            }
        }
        let bandit = Bandit::default();
        let slots = default_slots();
        let demand = Demand {
            kind: DemandKind::Entrain,
            base_hz: 10.0,
        };
        let fpaa_verdict = |hardware_board: bool| {
            let mut i = input(&cat, &bandit, &slots, demand, None);
            i.hardware_board = hardware_board;
            let s = select(&i, &mut Rng::new(3));
            s.candidates
                .into_iter()
                .find(|c| c.kernel == KernelId::FpaaRhythm)
                .unwrap()
                .verdict
        };
        match fpaa_verdict(true) {
            Verdict::Rejected { reason } => assert!(reason.contains("hardware-validated")),
            v => panic!("admitted on hardware: {v:?}"),
        }
        assert!(!matches!(fpaa_verdict(false), Verdict::Rejected { .. }));
        for seed in 0..40 {
            let s = select(
                &input(&cat, &bandit, &slots, demand, None),
                &mut Rng::new(seed),
            );
            assert_ne!(s.chosen, KernelId::FpaaRhythm);
        }
    }

    #[test]
    fn learned_rewards_steer_and_hysteresis_holds() {
        let cat = Catalogue::builtin(1.0, (2.0, 100.0));
        let slots = default_slots();
        let demand = Demand {
            kind: DemandKind::Organise,
            base_hz: 8.0,
        };
        let ctx = Context::of(&demand, 100);
        let mut bandit = Bandit::default();
        for i in 0..30 {
            let jitter = 0.01 * f64::from(i % 3);
            bandit.observe(ctx, KernelId::NoDrive, 0.1 + jitter);
            bandit.observe(ctx, KernelId::SoftwareRhythm, 0.6 + jitter);
            bandit.observe(ctx, KernelId::FpaaRhythm, 0.6 + jitter);
        }
        let mut rng = Rng::new(4);
        for _ in 0..20 {
            let s = select(&input(&cat, &bandit, &slots, demand, None), &mut rng);
            assert!(s.chosen.is_rhythm(), "{:?}", s.chosen);
        }
        // With equal posteriors the current kernel is kept.
        for _ in 0..20 {
            let s = select(
                &input(&cat, &bandit, &slots, demand, Some(KernelId::FpaaRhythm)),
                &mut rng,
            );
            assert_eq!(s.chosen, KernelId::FpaaRhythm, "{}", s.reason);
        }
    }

    #[test]
    fn calm_and_constraints() {
        let cat = Catalogue::builtin(1.0, (2.0, 100.0));
        let bandit = Bandit::default();
        let slots = default_slots();
        let calm = Demand {
            kind: DemandKind::Calm,
            base_hz: 8.0,
        };
        let s = select(&input(&cat, &bandit, &slots, calm, None), &mut Rng::new(1));
        assert_eq!(s.chosen, KernelId::NoDrive);
        let low = Demand {
            kind: DemandKind::Entrain,
            base_hz: 1.0,
        };
        let s = select(&input(&cat, &bandit, &slots, low, None), &mut Rng::new(1));
        let fpaa = s
            .candidates
            .iter()
            .find(|c| c.kernel == KernelId::FpaaRhythm)
            .unwrap();
        assert!(matches!(&fpaa.verdict, Verdict::Rejected { reason } if reason.contains("reach")));
        let mut tight = input(
            &cat,
            &bandit,
            &slots,
            Demand {
                kind: DemandKind::Entrain,
                base_hz: 10.0,
            },
            None,
        );
        tight.fidelity_tolerance_pct = 0.5;
        let s = select(&tight, &mut Rng::new(1));
        let fpaa = s
            .candidates
            .iter()
            .find(|c| c.kernel == KernelId::FpaaRhythm)
            .unwrap();
        assert!(
            matches!(&fpaa.verdict, Verdict::Rejected { reason } if reason.contains("tolerance"))
        );
    }

    #[test]
    fn allocator_never_double_books() {
        let mut t = SlotTable::new(
            vec![
                FpaaSlot { chip: 0, cab: 1 },
                FpaaSlot { chip: 0, cab: 2 },
                FpaaSlot { chip: 1, cab: 1 },
            ],
            true,
        );
        let a = t.free_slot(0).unwrap();
        assert!(t.assign(a, 1, 0));
        assert!(!t.assign(a, 2, 0), "taken");
        assert!(!t.assign(FpaaSlot { chip: 0, cab: 2 }, 2, 0), "chip busy");
        let b = t.free_slot(0).unwrap();
        assert_eq!(b.chip, 1);
        assert!(t.assign(b, 2, 0));
        assert!(t.free_slot(0).is_none());
        // Reassigning a layer moves it rather than holding two slots.
        t.release(2);
        assert!(t.assign(FpaaSlot { chip: 1, cab: 1 }, 2, 0));
        assert_eq!(t.in_use(), 2);
        let owners: Vec<u32> = t.owner.values().copied().collect();
        let mut dedup = owners.clone();
        dedup.dedup();
        assert_eq!(owners.len(), dedup.len());
    }

    #[test]
    fn ranked_slots_prefer_the_lowest_rank_and_updates_displace_layers() {
        use crate::board::SlotOffer;
        let slot = |chip| FpaaSlot { chip, cab: 1 };
        let mut t = SlotTable::new(vec![slot(0), slot(1)], true);
        assert_eq!(t.free_slot(0), Some(slot(0)), "unranked: lowest slot");
        let displaced = t.update(&[
            SlotOffer {
                slot: slot(0),
                rank: 1_005,
                pin: None,
            },
            SlotOffer {
                slot: slot(1),
                rank: 1_002,
                pin: None,
            },
            SlotOffer {
                slot: slot(4),
                rank: 0,
                pin: None,
            },
        ]);
        assert!(displaced.is_empty());
        // Same host first, then the lowest round trip.
        assert_eq!(t.free_slot(0), Some(slot(4)));
        assert!(t.assign(slot(4), 7, 0));
        assert_eq!(t.free_slot(0), Some(slot(1)));
        assert!(t.assign(slot(1), 8, 0));
        // Chip 4's board leaves: its layer is displaced and released.
        let displaced = t.update(&[
            SlotOffer {
                slot: slot(0),
                rank: 1_005,
                pin: None,
            },
            SlotOffer {
                slot: slot(1),
                rank: 1_002,
                pin: None,
            },
        ]);
        assert_eq!(displaced, vec![7]);
        assert_eq!(t.slot_of(7), None);
        assert_eq!(t.slot_of(8), Some(slot(1)));
        assert_eq!(t.owners_on_chip(1), vec![(slot(1), 8)]);
    }

    #[test]
    fn two_measured_outputs_carry_two_rhythms_on_one_chip() {
        use crate::board::SlotOffer;
        use crate::lease::Io5Pin;
        let at = |chip, cab| FpaaSlot { chip, cab };
        let mut t = SlotTable::new(Vec::new(), true);
        let offer = |slot, pin| SlotOffer {
            slot,
            rank: 0,
            pin: Some(pin),
        };
        t.update(&[
            offer(at(0, 2), Io5Pin::P),
            offer(at(0, 3), Io5Pin::N),
            offer(at(1, 2), Io5Pin::P),
            offer(at(1, 3), Io5Pin::N),
        ]);
        // Four layers, four rhythms on two chips: one per pin.
        for layer in 0..4 {
            let s = t.free_slot(0).unwrap();
            assert!(t.assign(s, layer, 0));
        }
        assert_eq!(t.in_use(), 4);
        assert!(t.free_slot(0).is_none());
        assert_eq!(t.owners_on_chip(0).len(), 2);
        assert_eq!(t.output_of(at(0, 3)), (0, Io5Pin::N));
        // Without pins the same slots share chip 0's one output: one rhythm
        // per chip, as before.
        let mut legacy = SlotTable::new(vec![at(0, 2), at(0, 3)], true);
        assert!(legacy.assign(at(0, 2), 1, 0));
        assert!(!legacy.assign(at(0, 3), 2, 0));
        assert!(legacy.free_slot(0).is_none());
    }

    #[test]
    fn failing_chip_backs_off_exponentially() {
        let mut t = SlotTable::new(vec![FpaaSlot { chip: 0, cab: 1 }], true);
        assert!(t.assign(FpaaSlot { chip: 0, cab: 1 }, 3, 0));
        t.fail_chip(0, 100, 10);
        assert_eq!(t.in_use(), 0, "slot freed");
        assert!(t.free_slot(105).is_none());
        assert!(t.free_slot(110).is_some());
        t.fail_chip(0, 110, 10);
        assert!(t.free_slot(125).is_none());
        assert!(t.free_slot(130).is_some());
        t.chip_ok(0);
        t.fail_chip(0, 200, 10);
        assert!(t.free_slot(210).is_some());
    }

    #[test]
    fn bandit_transfers_to_grown_layers() {
        let mut b = Bandit::default();
        let d = Demand {
            kind: DemandKind::Entrain,
            base_hz: 10.0,
        };
        let small = Context::of(&d, 100);
        let big = Context::of(&d, 1000);
        for _ in 0..10 {
            b.observe(small, KernelId::SoftwareRhythm, 0.7);
        }
        let p = b.posterior(big, KernelId::SoftwareRhythm, 0.5, 0.02);
        assert!(p.transferred);
        assert!((p.mean - 0.7).abs() < 1e-12);
        assert!(p.sd >= 0.25);
        let q = b.posterior(big, KernelId::FpaaRhythm, 0.5, 0.02);
        assert!(!q.transferred && q.mean == 0.0);
        // In a context with data, an untried kernel starts at its mean.
        let r = b.posterior(small, KernelId::FpaaRhythm, 0.5, 0.02);
        assert!((r.mean - 0.7).abs() < 1e-12 && r.sd == 0.5);
    }
}
