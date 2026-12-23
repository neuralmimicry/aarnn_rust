// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Short-term plasticity kernel synthesis (`ames kernel stp`).
//!
//! The Runner keeps two states per presynaptic site, the Tsodyks–Markram
//! utilisation `u` and available resources `x`
//! (`aarnn::plasticity::stp_step`), starting at `u = U`, `x = 1`. Each step:
//!
//! ```text
//! decay   u <- u d_f + U (1 - d_f),   x <- x d_r + (1 - d_r)
//! spike   rel = clamp(u x, 0, 1)
//!         x  <- max(x - rel, 0),      u <- clamp(u + U (1 - u), 0, 1)
//! ```
//!
//! and transmits `rel / U` (the stored weight is the resting efficacy).
//! Between spikes both states are leaky integrators relaxing to rest, so
//! FilterBilinear sections can hold them; the product and the
//! state-dependent jumps are what the host computes. The 800 ms recovery
//! needs a section ticking once every 4 or more steps. Four realisations
//! are compared:
//!
//! - **host-jump**: u and x sections on the chip. At a spike the host
//!   decays its last reads of both one step, computes `rel = u x`, and
//!   writes the jumps (`rel` out of x, `U (1 - u)` into u). The sections
//!   hold either the deficits `1 - x` and `u - U` (rest at zero, deposits
//!   only at spikes) or `x` and `u` themselves with a host-written DC
//!   baseline deposit every step (`dc`).
//! - **split/x-on-chip**: the slow recovery section on the chip, u digital
//!   on the host (exact: u does not depend on x).
//! - **split/u-on-chip**: the reverse.
//! - **depression-only**: the reduced kernel, U constant and x only. It is
//!   tuned against the reduced kernel and judged against the engine; the
//!   digital reduced kernel's own departure is reported.
//!
//! A decimated section takes one host write per block of K steps, the
//! decay-weighted sum of the block's deposits. A bilinear section shows
//! half of a write at the tick that takes it and the rest at the next
//! tick; the host completes the half it has written but cannot see yet and
//! predicts the state between ticks from its own deposits.
//!
//! Every figure is SIMULATED. As everywhere in AMES there are two verdicts:
//!
//! - *Functional*: the per-spike release matches the engine on held-out
//!   spike trains.
//! - *Biological*: paired-pulse ratios, the steady-state release at each
//!   regular rate, the recovery time constant (fitted to recovery probes),
//!   the facilitation time constant and the first release after silence
//!   match the engine. These metrics are PROPOSED.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::precalculate_decays;
use aarnn_rust::aarnn::plasticity::{
    ShortTermPlasticityParams, ShortTermPlasticityState, stp_step,
};
use aarnn_rust::config::AarnnBioParams;

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::DeviceModel;
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, FUNCTIONAL_FAIL_RANK, HOST_WRITE_LATENCY_US, MAX_STEPS, RailCount,
    SectionInstance, SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const STP_SCHEMA: u32 = 1;

// ---------------------------------------------------------------- reference

/// The kernel as the Runner configures it for one presynaptic site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpReference {
    pub dt_ms: f64,
    /// Baseline utilisation U.
    pub u: f64,
    pub tau_facil_ms: f64,
    pub tau_rec_ms: f64,
    /// Per-step decays as the engine computes them
    /// (`aarnn::dynamics::precalculate_decays`).
    pub facil_decay: f64,
    pub rec_decay: f64,
}

impl StpReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !bio.stp_enabled {
            return Err(AmesError::invalid(
                "short-term plasticity is disabled (the release is then unused)",
            ));
        }
        for (name, tau) in [
            ("stp_tau_facil_ms", bio.stp_tau_facil_ms),
            ("stp_tau_rec_ms", bio.stp_tau_rec_ms),
        ] {
            if !(tau.is_finite() && tau > 0.0) {
                return Err(AmesError::invalid(format!("{name} must be positive")));
            }
        }
        if !(bio.stp_u.is_finite() && (1.0e-3..=1.0).contains(&bio.stp_u)) {
            return Err(AmesError::invalid(
                "stp_u outside [0.001, 1] (the Runner divides the release by it)",
            ));
        }
        let d = precalculate_decays(dt_ms, bio);
        Ok(Self {
            dt_ms,
            u: bio.stp_u,
            tau_facil_ms: bio.stp_tau_facil_ms,
            tau_rec_ms: bio.stp_tau_rec_ms,
            facil_decay: d.stp_facil_decay,
            rec_decay: d.stp_rec_decay,
        })
    }

    pub fn params(&self) -> ShortTermPlasticityParams {
        ShortTermPlasticityParams {
            baseline_utilization: self.u,
            recovery_decay: self.rec_decay,
            facilitation_decay: self.facil_decay,
        }
    }

    /// The Runner's normalisation of the release (`stp_baseline_*`).
    pub fn norm(&self) -> f64 {
        self.u.clamp(1.0e-3, 1.0)
    }

    pub fn tau_max_ms(&self) -> f64 {
        self.tau_facil_ms.max(self.tau_rec_ms)
    }
}

/// Per-step release over U (zero without a spike) and the states after
/// the step (for a design: the host's view of them).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StpTrace {
    pub release: Vec<f64>,
    pub u: Vec<f64>,
    pub x: Vec<f64>,
}

impl StpTrace {
    fn with_capacity(n: usize) -> Self {
        Self {
            release: Vec::with_capacity(n),
            u: Vec::with_capacity(n),
            x: Vec::with_capacity(n),
        }
    }

    fn push(&mut self, release: f64, u: f64, x: f64) {
        self.release.push(release);
        self.u.push(u);
        self.x.push(x);
    }
}

/// The Runner's kernel step by step (`stp_step` from the Runner's initial
/// state, release divided by U).
pub fn engine(r: &StpReference, s: &StpStimulus) -> StpTrace {
    let p = r.params();
    let mut st = ShortTermPlasticityState {
        utilization: r.u,
        available_resources: 1.0,
    };
    let mut tr = StpTrace::with_capacity(s.len());
    for &sp in &s.spikes {
        let rel = stp_step(&mut st, sp, p);
        tr.push(rel / r.norm(), st.utilization, st.available_resources);
    }
    tr
}

/// The reduced kernel: U constant, depression only.
pub fn reduced(r: &StpReference, s: &StpStimulus) -> StpTrace {
    let d = r.rec_decay;
    let mut x = 1.0f64;
    let mut tr = StpTrace::with_capacity(s.len());
    for &sp in &s.spikes {
        x = x * d + (1.0 - d);
        let rel = if sp { (r.u * x).clamp(0.0, 1.0) } else { 0.0 };
        x = (x - rel).max(0.0);
        tr.push(rel / r.norm(), r.u, x);
    }
    tr
}

/// Which kernel a design is scored against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    Engine,
    Reduced,
}

impl Target {
    pub fn trace(self, r: &StpReference, s: &StpStimulus) -> StpTrace {
        match self {
            Target::Engine => engine(r, s),
            Target::Reduced => reduced(r, s),
        }
    }
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum StpKind {
    /// Single spikes after long silences: the facilitation kernel and the
    /// first release after silence.
    Isolated,
    /// A regular train long enough to reach its steady state.
    Regular {
        hz: f64,
    },
    /// Spike pairs at each interval, each pair after a long silence.
    Paired {
        intervals_ms: Vec<f64>,
    },
    /// A conditioning train, then one probe spike after each delay (one
    /// episode per delay, each after a long silence).
    Recovery {
        cond_hz: f64,
        delays_ms: Vec<f64>,
    },
    Poisson {
        hz: f64,
    },
    /// High-rate bursts on a low background.
    Burst,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpStimulus {
    pub name: String,
    pub split: Split,
    pub kind: StpKind,
    pub spikes: Vec<bool>,
    /// Isolated: (spike, spike); paired: (first, second); recovery: (first
    /// conditioning spike, probe).
    pub events: Vec<(usize, usize)>,
    /// Regular: the train's (first spike, last spike + 1).
    pub segment: Option<(usize, usize)>,
    /// Isolated: the facilitation kernel window (steps).
    pub window: usize,
}

impl StpStimulus {
    pub fn len(&self) -> usize {
        self.spikes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spikes.is_empty()
    }

    fn new(name: &str, split: Split, kind: StpKind, spikes: Vec<bool>) -> Self {
        Self {
            name: name.into(),
            split,
            kind,
            spikes,
            events: vec![],
            segment: None,
            window: 0,
        }
    }

    /// The same stimulus without its spikes (same name, so the same host
    /// timing draws).
    fn quiet(&self) -> Self {
        Self {
            spikes: vec![false; self.spikes.len()],
            ..self.clone()
        }
    }
}

fn steps(ms: f64, dt: f64) -> usize {
    sf::steps_for(ms, dt)
}

/// Longest silence between episodes, so that a suite stays within
/// `MAX_STEPS` at the GA's largest time constants.
const REST_CAP_MS: f64 = 20_000.0;

/// Silence before each episode: five of the longer time constant.
fn rest_steps(r: &StpReference) -> usize {
    steps((5.0 * r.tau_max_ms()).clamp(1000.0, REST_CAP_MS), r.dt_ms)
}

fn poisson_spike(rng: &mut fastrand::Rng, rate_hz: f64, dt: f64) -> bool {
    rng.f64() < (rate_hz * dt / 1000.0).clamp(0.0, 1.0)
}

fn train_of(n: usize, at: &[usize]) -> Vec<bool> {
    let mut spikes = vec![false; n];
    for &k in at {
        spikes[k] = true;
    }
    spikes
}

fn isolated(r: &StpReference, name: &str, split: Split, seed: u64, count: usize) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let spacing = rest_steps(r);
    let window = steps(5.0 * r.tau_facil_ms, r.dt_ms).clamp(2, spacing);
    let mut t = steps(200.0, r.dt_ms);
    let mut at = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            t += spacing + rng.usize(0..=spacing / 8);
        }
        at.push(t);
    }
    let n = t + window.max(steps(500.0, r.dt_ms)) + 1;
    StpStimulus {
        events: at.iter().map(|&k| (k, k)).collect(),
        window,
        ..StpStimulus::new(name, split, StpKind::Isolated, train_of(n, &at))
    }
}

fn regular(r: &StpReference, name: &str, split: Split, seed: u64, hz: f64) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let isi = steps(1000.0 / hz, r.dt_ms);
    let count = ((5.0 * r.tau_max_ms() / (isi as f64 * r.dt_ms)).ceil() as usize).clamp(10, 300);
    let start = steps(200.0, r.dt_ms) + rng.usize(0..=steps(100.0, r.dt_ms));
    let at: Vec<usize> = (0..count).map(|i| start + i * isi).collect();
    let last = at[count - 1];
    StpStimulus {
        segment: Some((start, last + 1)),
        ..StpStimulus::new(
            name,
            split,
            StpKind::Regular { hz },
            train_of(last + steps(200.0, r.dt_ms) + 1, &at),
        )
    }
}

fn paired(
    r: &StpReference,
    name: &str,
    split: Split,
    seed: u64,
    intervals_ms: &[f64],
) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let rest = rest_steps(r);
    let mut t = steps(200.0, r.dt_ms);
    let mut events = Vec::with_capacity(intervals_ms.len());
    for (i, &iv) in intervals_ms.iter().enumerate() {
        if i > 0 {
            t += rest + rng.usize(0..=rest / 8);
        }
        let b = t + steps(iv, r.dt_ms);
        events.push((t, b));
        t = b;
    }
    let at: Vec<usize> = events.iter().flat_map(|&(a, b)| [a, b]).collect();
    StpStimulus {
        events,
        ..StpStimulus::new(
            name,
            split,
            StpKind::Paired {
                intervals_ms: intervals_ms.to_vec(),
            },
            train_of(t + steps(200.0, r.dt_ms) + 1, &at),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn recovery(
    r: &StpReference,
    name: &str,
    split: Split,
    seed: u64,
    cond_hz: f64,
    cond_count: usize,
    delay_mults: &[f64],
) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let rest = rest_steps(r);
    let isi = steps(1000.0 / cond_hz, r.dt_ms);
    let delays_ms: Vec<f64> = delay_mults.iter().map(|m| m * r.tau_rec_ms).collect();
    let mut t = steps(200.0, r.dt_ms);
    let mut events = Vec::with_capacity(delays_ms.len());
    let mut at = Vec::new();
    for (i, &dl) in delays_ms.iter().enumerate() {
        if i > 0 {
            t += rest + rng.usize(0..=rest / 8);
        }
        at.extend((0..cond_count).map(|j| t + j * isi));
        let probe = t + (cond_count - 1) * isi + steps(dl, r.dt_ms);
        at.push(probe);
        events.push((t, probe));
        t = probe;
    }
    StpStimulus {
        events,
        ..StpStimulus::new(
            name,
            split,
            StpKind::Recovery { cond_hz, delays_ms },
            train_of(t + steps(200.0, r.dt_ms) + 1, &at),
        )
    }
}

fn poisson(r: &StpReference, name: &str, split: Split, seed: u64, hz: f64) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(15_000.0, r.dt_ms);
    let spikes = (0..n)
        .map(|_| poisson_spike(&mut rng, hz, r.dt_ms))
        .collect();
    StpStimulus::new(name, split, StpKind::Poisson { hz }, spikes)
}

fn burst(
    r: &StpReference,
    name: &str,
    split: Split,
    seed: u64,
    hz: (f64, f64),
    len_ms: (f64, f64),
) -> StpStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(12_000.0, r.dt_ms);
    let mut rate = vec![1.0; n];
    let mut t = steps(300.0, r.dt_ms);
    while t < n {
        let len = steps(len_ms.0 + (len_ms.1 - len_ms.0) * rng.f64(), r.dt_ms);
        let f = hz.0 + (hz.1 - hz.0) * rng.f64();
        for x in rate.iter_mut().skip(t).take(len) {
            *x = f;
        }
        t += len + steps(300.0 + 1200.0 * rng.f64(), r.dt_ms);
    }
    let spikes = rate
        .iter()
        .map(|&f| poisson_spike(&mut rng, f, r.dt_ms))
        .collect();
    StpStimulus::new(name, split, StpKind::Burst, spikes)
}

/// Rates of the held-out regular trains (the steady-state metric).
pub const HELDOUT_RATES_HZ: [f64; 5] = [2.0, 5.0, 10.0, 20.0, 50.0];
/// Paired-pulse intervals of the held-out suite (ms).
pub const HELDOUT_INTERVALS_MS: [f64; 7] = [10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];

/// Training and held-out suites, in disjoint seed namespaces and with
/// other rates, intervals and delays: the held-out suite carries the
/// regular trains at 2, 5, 10, 20 and 50 Hz and the pairs at 10 ms to 1 s.
pub fn suite(r: &StpReference, split: Split, seed: u64) -> Vec<StpStimulus> {
    let s = |name: &str| util::mix(seed, util::tag(name));
    match split {
        Split::Train => {
            let mut v = vec![isolated(r, "isolated-6", split, s("stp-train-iso"), 6)];
            for hz in [3.0, 15.0, 40.0] {
                v.push(regular(
                    r,
                    &format!("regular-{hz}hz"),
                    split,
                    s(&format!("stp-train-reg-{hz}")),
                    hz,
                ));
            }
            v.extend([
                paired(
                    r,
                    "paired-15-700ms",
                    split,
                    s("stp-train-pair"),
                    &[15.0, 30.0, 70.0, 150.0, 300.0, 700.0],
                ),
                recovery(
                    r,
                    "recovery-30hz",
                    split,
                    s("stp-train-rec"),
                    30.0,
                    8,
                    &[0.09, 0.18, 0.35, 0.7, 1.4, 2.8],
                ),
                poisson(r, "poisson-8hz", split, s("stp-train-poisson"), 8.0),
                burst(
                    r,
                    "burst-80-150hz",
                    split,
                    s("stp-train-burst"),
                    (80.0, 150.0),
                    (15.0, 50.0),
                ),
            ]);
            v
        }
        Split::HeldOut => {
            let mut v = vec![isolated(r, "isolated-8", split, s("stp-heldout-iso"), 8)];
            for hz in HELDOUT_RATES_HZ {
                v.push(regular(
                    r,
                    &format!("regular-{hz}hz"),
                    split,
                    s(&format!("stp-heldout-reg-{hz}")),
                    hz,
                ));
            }
            v.extend([
                paired(
                    r,
                    "paired-10-1000ms",
                    split,
                    s("stp-heldout-pair"),
                    &HELDOUT_INTERVALS_MS,
                ),
                recovery(
                    r,
                    "recovery-20hz",
                    split,
                    s("stp-heldout-rec"),
                    20.0,
                    10,
                    &[0.0625, 0.125, 0.25, 0.5, 1.0, 2.0],
                ),
                poisson(r, "poisson-5hz", split, s("stp-heldout-poisson5"), 5.0),
                poisson(r, "poisson-20hz", split, s("stp-heldout-poisson20"), 20.0),
                burst(
                    r,
                    "burst-100-200hz",
                    split,
                    s("stp-heldout-burst"),
                    (100.0, 200.0),
                    (20.0, 80.0),
                ),
            ]);
            v
        }
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// u and x sections; release and jumps on the host.
    HostJump,
    /// x section on the chip, u digital on the host.
    SplitX,
    /// u section on the chip, x digital on the host.
    SplitU,
    /// The reduced kernel: U constant, x section only.
    DepressionOnly,
}

impl Arch {
    pub fn has_u(self) -> bool {
        matches!(self, Arch::HostJump | Arch::SplitU)
    }

    pub fn has_x(self) -> bool {
        !matches!(self, Arch::SplitU)
    }

    /// The kernel a class is tuned against.
    pub fn target(self) -> Target {
        if self == Arch::DepressionOnly {
            Target::Reduced
        } else {
            Target::Engine
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpGenome {
    pub arch: Arch,
    /// Sections hold the deficits `u - U` and `1 - x` (rest at zero,
    /// deposits only at spikes); otherwise `u` and `x` with a host-written
    /// DC baseline deposit every step.
    pub deficit: bool,
    /// The host completes the half of its last write a bilinear section
    /// has not shown yet, and predicts a decimated section between ticks
    /// from the deposits written since (digital, a few multiply-adds per
    /// step).
    pub predict: bool,
    /// Clocks per step of the u and x sections; 1/K for a decimated one.
    pub u_m: f64,
    pub x_m: f64,
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    /// Host writes phase-locked to the CAB clocks (ASSUMED).
    pub host_sync: bool,
}

impl StpGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        for m in [self.u_m, self.x_m] {
            if !(m.is_finite() && m > 0.0 && m <= 4096.0) {
                return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
            }
            if m < 1.0 && ((1.0 / m) - (1.0 / m).round()).abs() > 1e-6 {
                return Err(AmesError::invalid(
                    "fewer than one clock per step must be 1/K for a whole K",
                ));
            }
        }
        Ok(())
    }
}

/// Largest block length the scales cover (the 62.7 Hz floor allows 15 at
/// dt = 1 ms).
const K_MAX: usize = 16;

/// Signal ranges measured on the training suite (engine units), for the
/// full and the reduced kernel together. Coordinates, in order: x deficit
/// `1 - x`, u deficit `u - U`, x, u.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpScales {
    /// Largest |decay-weighted sum of the deposits| over a block of K steps,
    /// K = 1..=16 (index K - 1).
    pub block_max: Vec<[f64; 4]>,
    pub state_max: [f64; 4],
}

impl StpScales {
    /// Per-step input range for a section on `k` steps per tick, scaled so
    /// that `synth_section`'s full scale (K times it) is the block maximum.
    fn input_max(&self, coord: usize, k: usize) -> f64 {
        match self.block_max.get(k.max(1) - 1) {
            Some(b) => b[coord] / k.max(1) as f64,
            None => self.block_max[0][coord],
        }
    }
}

pub fn scales(r: &StpReference, train: &[StpStimulus]) -> StpScales {
    let mut sc = StpScales {
        block_max: vec![[1e-9; 4]; K_MAX],
        state_max: [1e-9; 4],
    };
    let (df, dr, uu) = (r.facil_decay, r.rec_decay, r.u);
    let decays = [dr, df, dr, df];
    for s in train {
        for full in [true, false] {
            let mut st = ShortTermPlasticityState {
                utilization: uu,
                available_resources: 1.0,
            };
            let mut x_red = 1.0f64;
            let mut acc = [[0.0f64; 4]; K_MAX];
            for (k, &sp) in s.spikes.iter().enumerate() {
                let (rel, jump, u, x) = if full {
                    let u_dec = st.utilization * df + uu * (1.0 - df);
                    let rel = stp_step(&mut st, sp, r.params());
                    let jump = if sp { st.utilization - u_dec } else { 0.0 };
                    (rel, jump, st.utilization, st.available_resources)
                } else {
                    x_red = x_red * dr + (1.0 - dr);
                    let rel = if sp {
                        (uu * x_red).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    x_red = (x_red - rel).max(0.0);
                    (rel, 0.0, uu, x_red)
                };
                let dep = [rel, jump, (1.0 - dr) - rel, (1.0 - df) * uu + jump];
                let state = [1.0 - x, u - uu, x, u];
                for (m, v) in sc.state_max.iter_mut().zip(state) {
                    *m = m.max(v.abs());
                }
                for (kk, a) in acc.iter_mut().enumerate() {
                    for ((v, d), x) in a.iter_mut().zip(decays).zip(dep) {
                        *v = d * *v + x;
                    }
                    if (k + 1).is_multiple_of(kk + 1) {
                        for (m, v) in sc.block_max[kk].iter_mut().zip(a.iter()) {
                            *m = m.max(v.abs());
                        }
                        *a = [0.0; 4];
                    }
                }
            }
        }
    }
    sc
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpResources {
    pub opamps: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    pub clock_domains: u32,
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// Digital work left on the host per synapse and step.
    pub host_digital: Vec<String>,
    pub decoded: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpDesign {
    pub genome: StpGenome,
    pub u_section: Option<BranchDesign>,
    pub x_section: Option<BranchDesign>,
    pub resources: StpResources,
    pub violations: Vec<String>,
}

impl StpDesign {
    fn sections(&self) -> impl Iterator<Item = &BranchDesign> {
        self.u_section.iter().chain(self.x_section.iter())
    }
}

/// Engine steps per tick for `m` clocks per step at the realised clock.
pub(crate) fn block_len(m: f64, dt_ms: f64, dev: &DeviceModel) -> usize {
    let (f, _, _) = sf::realise_clock(m / (dt_ms / 1000.0), dev);
    let cps = f * dt_ms / 1000.0;
    if cps < 1.0 - 1e-9 {
        (1.0 / cps).round().max(2.0) as usize
    } else {
        1
    }
}

pub fn synthesize(
    r: &StpReference,
    g: &StpGenome,
    sc: &StpScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<StpDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let dt_s = r.dt_ms / 1000.0;
    let mut violations = Vec::new();
    let (cx, cu) = if g.deficit { (0, 1) } else { (2, 3) };
    let mut section = |name: &str, tau_ms, decay, coord: usize, m: f64| {
        let k = block_len(m, r.dt_ms, dev);
        sf::synth_section(
            &SectionSpec {
                name,
                tau_ms,
                decay,
                input_max: sc.input_max(coord, k),
                state_max: sc.state_max[coord],
                headroom: g.headroom,
                f_want: m / dt_s,
                host_sync: g.host_sync,
                on_chip: false,
                rail_at_input_ss: false,
            },
            r.dt_ms,
            hold_ms,
            dev,
            &mut violations,
        )
    };
    let u_section = g
        .arch
        .has_u()
        .then(|| section("u", r.tau_facil_ms, r.facil_decay, cu, g.u_m));
    let x_section = g
        .arch
        .has_x()
        .then(|| section("x", r.tau_rec_ms, r.rec_decay, cx, g.x_m));
    let secs: Vec<&BranchDesign> = u_section.iter().chain(x_section.iter()).collect();
    let n = secs.len() as u32;
    let mut f_distinct: Vec<f64> = secs.iter().map(|b| b.f_clk_hz).collect();
    f_distinct.sort_by(f64::total_cmp);
    f_distinct.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let clock_domains = f_distinct.len() as u32;
    let mut limits = vec![
        (dev.opamps / n, "op-amps"),
        (dev.io_cells / (2 * n), "analogue I/O cells"),
    ];
    if clock_domains > dev.clock_domains {
        limits.push((0, "clock domains"));
    }
    let (per_chip, by) = limits
        .into_iter()
        .min_by_key(|x| x.0)
        .unwrap_or((0, "op-amps"));
    let decimated = secs.iter().any(|b| b.steps_per_update > 1);
    let mut host_digital = vec![match g.arch {
        Arch::DepressionOnly => "release rel = U x at a spike, from the last x read decayed one step (one multiply)".to_string(),
        _ => "release rel = clamp(u x) at a spike, from the last reads decayed one step (one multiply)".to_string(),
    }];
    match g.arch {
        Arch::HostJump => host_digital
            .push("jump deposits: rel out of x, U (1 - u) into u (one multiply-add)".into()),
        Arch::SplitX => host_digital
            .push("u: one multiply-add per step and the jump U (1 - u) at a spike (exact)".into()),
        Arch::SplitU => {
            host_digital.push("x: one multiply-add per step, minus rel at a spike".into());
            host_digital.push("jump deposit U (1 - u) into u".into());
        }
        Arch::DepressionOnly => host_digital.push("deposit rel into x".into()),
    }
    if !g.deficit {
        host_digital
            .push("DC baseline deposits (1 - d) U into u and (1 - d) into x every step".into());
    }
    if decimated {
        host_digital.push(
            "decay-weighted block sums for a decimated section (one multiply-add per step)".into(),
        );
    }
    if g.predict {
        host_digital.push(
            "bilinear completion of the last write and between-tick prediction from the deposits since (two multiply-adds per step and section)"
                .into(),
        );
    }
    let mut decoded = vec![
        "FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at a 62.7 Hz CAB clock; leak 2 +- 2 Cout units x Hz timed)".to_string(),
    ];
    let mut assumed = vec![
        format!("{}-bit external input DAC per section", g.dac_bits),
        format!(
            "{}-bit external ADC per readout (the Pi.Ka has no ADC path)",
            g.adc_bits
        ),
    ];
    if g.host_sync {
        assumed.push("host writes phase-locked to the CAB clocks".into());
    } else {
        decoded.push("free-running host writes (25 us measured latency)".into());
    }
    if !g.deficit {
        assumed.push("sections settled at rest before the run (host warm-up)".into());
    }
    Ok(StpDesign {
        genome: g.clone(),
        u_section,
        x_section,
        resources: StpResources {
            opamps: n,
            analogue_inputs: n,
            analogue_outputs: n,
            clock_domains,
            per_chip,
            limited_by: by.into(),
            host_writes_per_step: n,
            host_reads_per_step: n,
            host_digital,
            decoded,
            assumed,
        },
        violations,
    })
}

// ---------------------------------------------------------------- simulator

/// One section running alongside the host loop, tick by tick. All host
/// quantities are in the section's coordinates, engine units.
pub(crate) struct Live<'a> {
    bd: &'a BranchDesign,
    si: SectionInstance,
    k_up: usize,
    t: f64,
    y: f64,
    u_prev: f64,
    held: f64,
    /// The written value in engine units, as the host knows it.
    held_eng: f64,
    /// (write time, normalised value, engine units).
    pending: VecDeque<(f64, f64, f64)>,
    base: f64,
    /// The engine's per-step and per-block decays.
    d: f64,
    dk: f64,
    /// Decay-weighted deposits since the last block write and the steps
    /// since it.
    pend: f64,
    since: i32,
    /// One tick per write (decimated, or one clock per step, phase-locked):
    /// the host can complete the bilinear half-deposit.
    complete: bool,
    /// The host's completed estimate at the last tick.
    at_tick: f64,
    adc_bits: u8,
    conv: bool,
}

impl<'a> Live<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        bd: &'a BranchDesign,
        si: SectionInstance,
        t0: f64,
        decay: f64,
        dt_ms: f64,
        host_sync: bool,
        adc_bits: u8,
        conv: bool,
    ) -> Self {
        let k_up = bd.steps_per_update.max(1) as usize;
        Self {
            bd,
            k_up,
            t: t0,
            y: si.y0(),
            u_prev: si.os,
            held: 0.0,
            held_eng: 0.0,
            pending: VecDeque::new(),
            base: sf::quantise(si.y0(), adc_bits, conv),
            d: decay,
            dk: decay.powi(k_up as i32),
            pend: 0.0,
            since: 0,
            complete: host_sync && bd.f_clk_hz * dt_ms / 1000.0 <= 1.0 + 1e-9,
            at_tick: 0.0,
            adc_bits,
            conv,
            si,
        }
    }

    fn raw(&self) -> f64 {
        (sf::quantise(self.y, self.adc_bits, self.conv) - self.base)
            * self.bd.state_fs
            * self.bd.host_gain_correction
    }

    /// Settle at the steady state of the host's rest write (`rest`, engine
    /// units of state): the warm-up before the run.
    pub(crate) fn settle(&mut self, rest: f64, dac_bits: u8) {
        let x = rest * (1.0 - self.dk);
        let v = sf::quantise(x / self.bd.input_fs, dac_bits, self.conv);
        self.held = v;
        self.held_eng = v * self.bd.input_fs;
        self.u_prev = v + self.si.os;
        if self.si.p < 1.0 {
            self.y = (self.si.g * self.u_prev / (1.0 - self.si.p)).clamp(-1.0, 1.0);
        }
        self.at_tick = self.raw();
    }

    /// Step `k`'s deposit. A decimated section is written once per block,
    /// at its last step, with the block's decay-weighted sum.
    pub(crate) fn deposit(
        &mut self,
        k: usize,
        x: f64,
        write_at: f64,
        dac_bits: u8,
        cnt: &mut RailCount,
    ) {
        self.pend = self.d * self.pend + x;
        self.since += 1;
        if !(k + 1).is_multiple_of(self.k_up) {
            return;
        }
        let v = std::mem::take(&mut self.pend) / self.bd.input_fs;
        cnt.samples += 1;
        if v.abs() > 1.0 {
            cnt.railed += 1;
        }
        let q = sf::quantise(v, dac_bits, self.conv);
        self.pending.push_back((write_at, q, q * self.bd.input_fs));
        self.since = 0;
    }

    /// Run the ticks up to `until`.
    pub(crate) fn advance(
        &mut self,
        until: f64,
        trng: &mut fastrand::Rng,
        cnt: &mut RailCount,
        what: &str,
    ) -> Result<()> {
        while self.t <= until {
            while let Some(&(tw, v, e)) = self.pending.front() {
                if tw <= self.t {
                    self.held = v;
                    self.held_eng = e;
                    self.pending.pop_front();
                } else {
                    break;
                }
            }
            let u = self.held + self.si.os;
            self.y = self.si.p * self.y + self.si.g * 0.5 * (u + self.u_prev);
            if self.si.noise_sigma > 0.0 {
                self.y += util::normal(trng) * self.si.noise_sigma;
            }
            if !self.y.is_finite() {
                return Err(AmesError::invalid(format!("{what} diverged")));
            }
            cnt.samples += 1;
            if self.y.abs() >= 1.0 {
                cnt.railed += 1;
                self.y = self.y.clamp(-1.0, 1.0);
            }
            self.u_prev = u;
            self.t += self.si.period_ms;
            if self.complete {
                // The tick shows the mean of the state before and after
                // the block: add half the block's change.
                self.at_tick = self.raw() + 0.5 * (self.held_eng - (1.0 - self.dk) * self.at_tick);
            }
        }
        Ok(())
    }

    /// The host's estimate of the state after the current step.
    pub(crate) fn estimate(&self, predict: bool) -> f64 {
        if !predict {
            return self.raw();
        }
        let at = if self.complete {
            self.at_tick
        } else {
            self.raw()
        };
        self.d.powi(self.since) * at + self.pend
    }
}

/// Simulate a design in the host loop, clock by clock. Returns the host's
/// per-step trace (the release it transmits and its view of u and x) and
/// the fraction of samples at a rail.
pub fn simulate(
    d: &StpDesign,
    r: &StpReference,
    s: &StpStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(StpTrace, f64)> {
    let n = s.len();
    if n == 0 || n > MAX_STEPS {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps; allowed 1..={MAX_STEPS}",
            s.name
        )));
    }
    let g = &d.genome;
    let dt = r.dt_ms;
    let conv = cfg.converters;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("stp-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("stp-timing:{}", s.name)),
    ));
    let (write_t, read_t) = sf::host_times(n, dt, cfg, &mut trng);
    let lat = sf::host_latency_ms(cfg);
    let mut cnt = RailCount::default();
    let (df, dr, uu) = (r.facil_decay, r.rec_decay, r.u);
    let live =
        |bd: &BranchDesign, decay: f64, rng: &mut fastrand::Rng, trng: &mut fastrand::Rng| {
            let si = sf::section_instance(bd, dev, cfg, rng);
            let t0 = sf::first_tick(bd, g.host_sync, lat, dt, trng);
            (si, t0, decay)
        };
    let mut u_sec = match &d.u_section {
        Some(bd) => {
            let (si, t0, decay) = live(bd, df, &mut rng, &mut trng);
            Some(Live::new(
                bd,
                si,
                t0,
                decay,
                dt,
                g.host_sync,
                g.adc_bits,
                conv,
            ))
        }
        None => None,
    };
    let mut x_sec = match &d.x_section {
        Some(bd) => {
            let (si, t0, decay) = live(bd, dr, &mut rng, &mut trng);
            Some(Live::new(
                bd,
                si,
                t0,
                decay,
                dt,
                g.host_sync,
                g.adc_bits,
                conv,
            ))
        }
        None => None,
    };
    if !g.deficit {
        if let Some(l) = u_sec.as_mut() {
            l.settle(uu, g.dac_bits);
        }
        if let Some(l) = x_sec.as_mut() {
            l.settle(1.0, g.dac_bits);
        }
    }
    let u_name = format!("u on {}", s.name);
    let x_name = format!("x on {}", s.name);
    // The host's view of the state after the previous step, and the
    // digital states of the split designs (engine coordinates).
    let (mut u_est, mut x_est) = (uu, 1.0f64);
    let (mut u_dig, mut x_dig) = (uu, 1.0f64);
    let mut out = StpTrace::with_capacity(n);
    for k in 0..n {
        let sp = s.spikes[k];
        let u_now = match g.arch {
            Arch::HostJump | Arch::SplitU => uu + df * (u_est - uu),
            Arch::SplitX => uu + df * (u_dig - uu),
            Arch::DepressionOnly => uu,
        };
        let x_now = match g.arch {
            Arch::SplitU => 1.0 - dr * (1.0 - x_dig),
            _ => 1.0 - dr * (1.0 - x_est),
        };
        let uc = u_now.clamp(0.0, 1.0);
        let (rel, jump) = if sp {
            let jump = if g.arch == Arch::DepressionOnly {
                0.0
            } else {
                uu * (1.0 - uc)
            };
            ((uc * x_now.clamp(0.0, 1.0)).clamp(0.0, 1.0), jump)
        } else {
            (0.0, 0.0)
        };
        u_dig = (u_now + jump).clamp(0.0, 1.0);
        x_dig = (x_now - rel).max(0.0);
        let w = write_t[k];
        if let Some(l) = u_sec.as_mut() {
            let dep = if g.deficit {
                jump
            } else {
                (1.0 - df) * uu + jump
            };
            l.deposit(k, dep, w, g.dac_bits, &mut cnt);
            l.advance(read_t[k], &mut trng, &mut cnt, &u_name)?;
            let e = l.estimate(g.predict);
            u_est = if g.deficit { uu + e } else { e };
        }
        if let Some(l) = x_sec.as_mut() {
            let dep = if g.deficit { rel } else { (1.0 - dr) - rel };
            l.deposit(k, dep, w, g.dac_bits, &mut cnt);
            l.advance(read_t[k], &mut trng, &mut cnt, &x_name)?;
            let e = l.estimate(g.predict);
            x_est = if g.deficit { 1.0 - e } else { e };
        }
        let (u_view, x_view) = match g.arch {
            Arch::HostJump => (u_est, x_est),
            Arch::SplitX => (u_dig, x_est),
            Arch::SplitU => (u_est, x_dig),
            Arch::DepressionOnly => (uu, x_est),
        };
        out.push(rel / r.norm(), u_view, x_view);
    }
    Ok((out, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

/// All PROPOSED (5 % each).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpThresholds {
    /// Functional: per-spike RMS error of the release over U, over the
    /// engine's per-spike range on that stimulus (floored at 0.1), worst
    /// stimulus.
    pub max_nrmse: f64,
    /// Paired-pulse ratio at each interval (relative).
    pub max_ppr_err: f64,
    /// Mean release over the last 30 % of each regular train (relative).
    pub max_steady_err: f64,
    /// Time constant of a single exponential fitted to the probe releases
    /// after a conditioning train (relative).
    pub max_rec_tau_err: f64,
    /// Decay time constant of u after an isolated spike, against the same
    /// system without the spike (relative).
    pub max_facil_tau_err: f64,
    /// Release of each spike after a silence of four time constants or
    /// more (relative).
    pub max_first_err: f64,
}

impl Default for StpThresholds {
    fn default() -> Self {
        Self {
            max_nrmse: 0.05,
            max_ppr_err: 0.05,
            max_steady_err: 0.05,
            max_rec_tau_err: 0.05,
            max_facil_tau_err: 0.05,
            max_first_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StpMetrics {
    pub nrmse_mean: f64,
    pub nrmse_max: f64,
    pub ppr_err: f64,
    pub steady_err: f64,
    pub rec_tau_err: f64,
    pub facil_tau_err: f64,
    pub first_err: f64,
    pub saturation: f64,
    pub per_stimulus: Vec<(String, f64)>,
    /// (rate Hz, target, design) steady-state release over U (reported).
    pub steady: Vec<(f64, f64, f64)>,
    /// (interval ms, target, design) paired-pulse ratios (reported).
    pub ppr: Vec<(f64, f64, f64)>,
    /// Fitted recovery and facilitation time constants (target, design),
    /// ms; `None` where no fit exists (reported).
    pub rec_tau_ms: Vec<(Option<f64>, Option<f64>)>,
    pub facil_tau_ms: Vec<(Option<f64>, Option<f64>)>,
}

impl StpMetrics {
    pub fn functional(&self, th: &StpThresholds) -> bool {
        self.nrmse_max <= th.max_nrmse
    }

    pub fn worst_ratio(&self, th: &StpThresholds) -> f64 {
        [
            self.nrmse_max / th.max_nrmse,
            self.ppr_err / th.max_ppr_err,
            self.steady_err / th.max_steady_err,
            self.rec_tau_err / th.max_rec_tau_err,
            self.facil_tau_err / th.max_facil_tau_err,
            self.first_err / th.max_first_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn biological(&self, th: &StpThresholds) -> bool {
        self.ppr_err <= th.max_ppr_err
            && self.steady_err <= th.max_steady_err
            && self.rec_tau_err <= th.max_rec_tau_err
            && self.facil_tau_err <= th.max_facil_tau_err
            && self.first_err <= th.max_first_err
    }
}

fn range(x: &[f64]) -> f64 {
    x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - x.iter().cloned().fold(f64::INFINITY, f64::min)
}

fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len().max(1) as f64
}

fn rel_err(c: f64, e: f64) -> f64 {
    if e.abs() < 1e-12 {
        if c.abs() < 1e-12 { 0.0 } else { f64::INFINITY }
    } else {
        (c / e - 1.0).abs()
    }
}

/// Relative error of two fitted time constants: zero when neither system
/// has the component, infinite when only one has it.
fn fit_err(c: Option<f64>, e: Option<f64>) -> f64 {
    match (c, e) {
        (Some(tc), Some(te)) => (tc / te - 1.0).abs(),
        (None, None) => 0.0,
        _ => f64::INFINITY,
    }
}

/// The facilitation kernel: u after each isolated spike against `base`,
/// the same system's trace with the spikes removed.
fn kernel(u: &[f64], base: &[f64], events: &[(usize, usize)], w: usize) -> Vec<f64> {
    let mut k = vec![0.0; w];
    let mut c = 0usize;
    for &(e, _) in events {
        if e + w > u.len() || e + w > base.len() {
            continue;
        }
        for i in 0..w {
            k[i] += u[e + i] - base[e + i];
        }
        c += 1;
    }
    for v in &mut k {
        *v /= c.max(1) as f64;
    }
    k
}

/// A facilitation time constant from a kernel; `None` without facilitation
/// (a kernel below 1e-9 of U).
fn facil_tau(k: &[f64], u: f64, dt: f64) -> Option<f64> {
    if sf::peak(k) < 1e-9 * u {
        return None;
    }
    sf::fit_tau(k, dt)
}

/// Recovery time constant: `rest - rel(delay) = A exp(-delay / tau)` fitted
/// by least squares (A in closed form, tau by a log grid and golden-section
/// refinement). `None` at the edge of the search or for A <= 0.
pub fn fit_recovery(rest: f64, probes: &[(f64, f64)]) -> Option<f64> {
    if probes.len() < 3 {
        return None;
    }
    let y: Vec<(f64, f64)> = probes.iter().map(|&(t, r)| (t, rest - r)).collect();
    let sse = |tau: f64| -> (f64, f64) {
        let (mut see, mut sye) = (0.0, 0.0);
        for &(t, v) in &y {
            let e = (-t / tau).exp();
            see += e * e;
            sye += v * e;
        }
        let a = if see > 0.0 { sye / see } else { 0.0 };
        let s: f64 = y
            .iter()
            .map(|&(t, v)| (v - a * (-t / tau).exp()).powi(2))
            .sum();
        (s, a)
    };
    let t_min = y
        .iter()
        .map(|p| p.0)
        .fold(f64::INFINITY, f64::min)
        .max(1e-6);
    let t_max = y.iter().map(|p| p.0).fold(0.0, f64::max);
    let (lo, hi) = ((t_min / 4.0).ln(), (10.0 * t_max).ln());
    const N: usize = 400;
    let grid: Vec<f64> = (0..=N)
        .map(|i| lo + (hi - lo) * i as f64 / N as f64)
        .collect();
    let best = (0..=N)
        .min_by(|&a, &b| sse(grid[a].exp()).0.total_cmp(&sse(grid[b].exp()).0))
        .unwrap_or(0);
    if best == 0 || best == N {
        return None;
    }
    let (mut a, mut b) = (grid[best - 1], grid[best + 1]);
    let phi = 0.5 * (5.0f64.sqrt() - 1.0);
    for _ in 0..60 {
        let c = b - phi * (b - a);
        let dd = a + phi * (b - a);
        if sse(c.exp()).0 <= sse(dd.exp()).0 {
            b = dd;
        } else {
            a = c;
        }
    }
    let tau = (0.5 * (a + b)).exp();
    (sse(tau).1 > 0.0).then_some(tau)
}

/// Score one stimulus's design trace against the target's.
fn score(
    r: &StpReference,
    s: &StpStimulus,
    c: &StpTrace,
    e: &StpTrace,
    quiet: Option<(&StpTrace, &StpTrace)>,
    m: &mut StpMetrics,
    nrmse: &mut Vec<f64>,
) {
    let idx: Vec<usize> = (0..s.len()).filter(|&k| s.spikes[k]).collect();
    if idx.is_empty() {
        return;
    }
    let ce: Vec<f64> = idx.iter().map(|&k| c.release[k]).collect();
    let ee: Vec<f64> = idx.iter().map(|&k| e.release[k]).collect();
    let x = sf::rms(&ce, &ee) / range(&ee).max(0.1);
    nrmse.push(x);
    m.per_stimulus.push((s.name.clone(), x));
    // First release after silence: the first spike, and any spike after a
    // silence of four time constants or more.
    let gap = steps(4.0 * r.tau_max_ms(), r.dt_ms).min(rest_steps(r) * 4 / 5);
    for (i, &k) in idx.iter().enumerate() {
        if i == 0 || k - idx[i - 1] >= gap {
            m.first_err = m.first_err.max(rel_err(c.release[k], e.release[k]));
        }
    }
    match &s.kind {
        StpKind::Isolated => {
            if let Some((qc, qe)) = quiet {
                let kc = kernel(&c.u, &qc.u, &s.events, s.window);
                let ke = kernel(&e.u, &qe.u, &s.events, s.window);
                let (tc, te) = (facil_tau(&kc, r.u, r.dt_ms), facil_tau(&ke, r.u, r.dt_ms));
                m.facil_tau_err = m.facil_tau_err.max(fit_err(tc, te));
                m.facil_tau_ms.push((te, tc));
            }
        }
        StpKind::Regular { hz } => {
            if let Some((a, b)) = s.segment {
                let inside: Vec<usize> = idx.iter().copied().filter(|&k| k >= a && k < b).collect();
                let tail = &inside[inside.len() * 7 / 10..];
                let mc = mean(&tail.iter().map(|&k| c.release[k]).collect::<Vec<_>>());
                let me = mean(&tail.iter().map(|&k| e.release[k]).collect::<Vec<_>>());
                m.steady_err = m.steady_err.max(rel_err(mc, me));
                m.steady.push((*hz, me, mc));
            }
        }
        StpKind::Paired { intervals_ms } => {
            for (&(a, b), &iv) in s.events.iter().zip(intervals_ms) {
                let pc = c.release[b] / c.release[a].max(1e-12);
                let pe = e.release[b] / e.release[a].max(1e-12);
                m.ppr_err = m.ppr_err.max(rel_err(pc, pe));
                m.ppr.push((iv, pe, pc));
            }
        }
        StpKind::Recovery { delays_ms, .. } => {
            let rest = |t: &StpTrace| {
                mean(
                    &s.events
                        .iter()
                        .map(|&(a, _)| t.release[a])
                        .collect::<Vec<_>>(),
                )
            };
            let curve = |t: &StpTrace| -> Vec<(f64, f64)> {
                s.events
                    .iter()
                    .zip(delays_ms)
                    .map(|(&(_, p), &dl)| (dl, t.release[p]))
                    .collect()
            };
            let tc = fit_recovery(rest(c), &curve(c));
            let te = fit_recovery(rest(e), &curve(e));
            m.rec_tau_err = m.rec_tau_err.max(fit_err(tc, te));
            m.rec_tau_ms.push((te, tc));
        }
        StpKind::Poisson { .. } | StpKind::Burst => {}
    }
}

/// Score a source of traces (a design, or a digital kernel) on a suite.
pub fn metrics_with(
    r: &StpReference,
    stims: &[StpStimulus],
    target: Target,
    run: &mut dyn FnMut(&StpStimulus) -> Result<(StpTrace, f64)>,
) -> Result<StpMetrics> {
    let mut m = StpMetrics::default();
    let mut nrmse = Vec::new();
    for s in stims {
        let e = target.trace(r, s);
        let (c, sat) = run(s)?;
        m.saturation = m.saturation.max(sat);
        let quiet = if s.kind == StpKind::Isolated {
            let q = s.quiet();
            Some((run(&q)?.0, target.trace(r, &q)))
        } else {
            None
        };
        score(
            r,
            s,
            &c,
            &e,
            quiet.as_ref().map(|(a, b)| (a, b)),
            &mut m,
            &mut nrmse,
        );
    }
    m.nrmse_mean = mean(&nrmse);
    m.nrmse_max = nrmse.iter().cloned().fold(0.0, f64::max);
    Ok(m)
}

/// Score a design on a suite against `target`.
pub fn evaluate(
    d: &StpDesign,
    r: &StpReference,
    stims: &[StpStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    target: Target,
) -> Result<StpMetrics> {
    metrics_with(r, stims, target, &mut |s| simulate(d, r, s, dev, cfg))
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpCandidate {
    pub name: String,
    pub description: String,
    pub design: StpDesign,
    /// Against the kernel the class is tuned for (training suite).
    pub train: StpMetrics,
    /// Against the engine.
    pub heldout: Vec<StpMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
    /// Depression-only: against the reduced kernel it realises.
    pub heldout_reduced: Option<Vec<StpMetrics>>,
    pub reduced_functional_pass: Option<usize>,
    pub reduced_biological_pass: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpReport {
    pub schema: u32,
    pub status: String,
    pub reference: StpReference,
    pub device: String,
    pub thresholds: StpThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: StpScales,
    /// The digital reduced kernel (U constant) against the engine on the
    /// held-out suite: the reduction's own departure.
    pub reduction: StpMetrics,
    pub candidates: Vec<StpCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StpExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
}

impl Default for StpExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            host_jitter_us: 20.0,
            host_latency_us: HOST_WRITE_LATENCY_US,
        }
    }
}

const HEADROOMS: [f64; 4] = [1.2, 1.5, 3.0, 6.0];
const TUNE_INSTANCES: u64 = 8;
const TUNE_PASSES: usize = 3;

/// The candidate classes compared, each tuned on the training suite only.
fn classes() -> Vec<(&'static str, &'static str, StpGenome)> {
    let base = |arch, deficit, dac, adc, sync| StpGenome {
        arch,
        deficit,
        predict: true,
        u_m: if sync { 1.0 } else { 2.0 },
        x_m: if sync { 1.0 / 15.0 } else { 2.0 },
        headroom: 1.5,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: sync,
    };
    use Arch::*;
    vec![
        (
            "host-jump/16-bit/synced",
            "u and x sections holding the deficits u - U and 1 - x (rest at zero, deposits only at spikes); the host decays its last reads one step, computes rel = u x and writes the jumps; 16-bit converters (ASSUMED external), host writes phase-locked to the CAB clocks (ASSUMED)",
            base(HostJump, true, 16, 16, true),
        ),
        (
            "host-jump/12-bit/synced",
            "as above with 12-bit converters (ASSUMED)",
            base(HostJump, true, 12, 12, true),
        ),
        (
            "host-jump/16-12-bit/synced",
            "16-bit input DACs and 12-bit ADCs",
            base(HostJump, true, 16, 12, true),
        ),
        (
            "host-jump/12-16-bit/synced",
            "12-bit input DACs and 16-bit ADCs",
            base(HostJump, true, 12, 16, true),
        ),
        (
            "host-jump/dc/16-bit/synced",
            "the sections hold u and x themselves, each with a host-written DC baseline deposit every step; settled at rest before the run; 16-bit converters",
            base(HostJump, false, 16, 16, true),
        ),
        (
            "host-jump/dc/12-bit/synced",
            "as above with 12-bit converters",
            base(HostJump, false, 12, 12, true),
        ),
        (
            "host-jump/16-bit/synced/no-predict",
            "host-jump/16-bit/synced without the host's bilinear completion and between-tick prediction",
            StpGenome {
                predict: false,
                ..base(HostJump, true, 16, 16, true)
            },
        ),
        (
            "host-jump/16-bit/free",
            "host-jump with free-running host writes (no phase lock)",
            base(HostJump, true, 16, 16, false),
        ),
        (
            "split/x-on-chip/16-bit/synced",
            "the recovery (x) section on the chip; u digital on the host (exact); 16-bit converters",
            base(SplitX, true, 16, 16, true),
        ),
        (
            "split/x-on-chip/12-bit/synced",
            "as above with 12-bit converters",
            base(SplitX, true, 12, 12, true),
        ),
        (
            "split/u-on-chip/16-bit/synced",
            "the facilitation (u) section on the chip; x digital on the host; 16-bit converters",
            base(SplitU, true, 16, 16, true),
        ),
        (
            "split/u-on-chip/12-bit/synced",
            "as above with 12-bit converters",
            base(SplitU, true, 12, 12, true),
        ),
        (
            "depression-only/16-bit/synced",
            "the reduced kernel (U constant, x section only), tuned against the reduced kernel; 16-bit converters",
            base(DepressionOnly, true, 16, 16, true),
        ),
        (
            "depression-only/12-bit/synced",
            "as above with 12-bit converters",
            base(DepressionOnly, true, 12, 12, true),
        ),
    ]
}

/// Coordinate descent on the training suite: each section's clock and the
/// headroom, chosen to minimise the worst metric-to-threshold ratio over
/// tuning instances drawn from the training namespace, against the kernel
/// the class realises. A functional failure on any instance ranks after
/// every functional pass; a design with violations scores 1e6 plus their
/// number.
fn tune(
    r: &StpReference,
    g0: &StpGenome,
    train: &[StpStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<StpGenome> {
    let sc = scales(r, train);
    let th = StpThresholds::default();
    let target = g0.arch.target();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("stp-tune") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &StpGenome| -> Result<f64> {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(1.0e6 + d.violations.len() as f64);
        }
        let mut w = 0.0f64;
        let mut functional = true;
        for c in &cfgs {
            let m = evaluate(&d, r, train, dev, c, target)?;
            functional &= m.functional(&th);
            w = w.max(m.worst_ratio(&th));
        }
        Ok(if functional {
            w
        } else {
            FUNCTIONAL_FAIL_RANK + w
        })
    };
    let pick = |gs: Vec<StpGenome>, best: (f64, StpGenome)| -> Result<(f64, StpGenome)> {
        let scored = sf::par_map(&gs, threads, worst)?;
        let mut best = best;
        for (g, w) in gs.into_iter().zip(scored) {
            if w < best.0 - 1e-9 {
                best = (w, g);
            }
        }
        Ok(best)
    };
    let mut best = (worst(g0)?, g0.clone());
    for _ in 0..TUNE_PASSES {
        let before = best.0;
        if g0.arch.has_x() {
            let b = best.1.clone();
            best = pick(
                sf::M_OPTIONS
                    .iter()
                    .filter(|&&m| m != b.x_m)
                    .map(|&m| StpGenome {
                        x_m: m,
                        ..b.clone()
                    })
                    .collect(),
                best,
            )?;
        }
        if g0.arch.has_u() {
            let b = best.1.clone();
            best = pick(
                sf::M_OPTIONS
                    .iter()
                    .filter(|&&m| m != b.u_m)
                    .map(|&m| StpGenome {
                        u_m: m,
                        ..b.clone()
                    })
                    .collect(),
                best,
            )?;
        }
        let b = best.1.clone();
        best = pick(
            HEADROOMS
                .iter()
                .filter(|&&h| h != b.headroom)
                .map(|&h| StpGenome {
                    headroom: h,
                    ..b.clone()
                })
                .collect(),
            best,
        )?;
        if best.0 >= before - 1e-9 {
            break;
        }
    }
    Ok(best.1)
}

pub fn run(
    bio: &AarnnBioParams,
    dt_ms: f64,
    dev: &DeviceModel,
    cfg: &StpExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<StpReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = StpReference::from_bio(bio, dt_ms)?;
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    for s in train.iter().chain(&heldout) {
        if s.len() > MAX_STEPS {
            return Err(AmesError::invalid(format!(
                "stimulus {} has {} steps (> {MAX_STEPS}): time constants too long for dt {dt_ms} ms",
                s.name,
                s.len()
            )));
        }
    }
    let th = StpThresholds::default();
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("stp-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("stp-heldout-device") ^ i))
        .collect();
    let sc = scales(&r, &train);
    let reduction = metrics_with(&r, &heldout, Target::Engine, &mut |s| {
        Ok((reduced(&r, s), 0.0))
    })?;
    log(&format!(
        "reduced kernel against the engine: release NRMSE {:.2} %, worst ratio {:.2}",
        100.0 * reduction.nrmse_max,
        reduction.worst_ratio(&th)
    ));
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let g = tune(&r, &g0, &train, dev, &tune_cfg, cfg.threads)?;
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let target = g.arch.target();
        let train_m = evaluate(&design, &r, &train, dev, &tune_cfg, target)?;
        let held_cfg = |s: u64| SfSimConfig {
            host_jitter_us: cfg.host_jitter_us,
            host_latency_us: cfg.host_latency_us,
            ..SfSimConfig::device(s)
        };
        let held: Vec<StpMetrics> = sf::par_map(&seeds, cfg.threads, |&s| {
            evaluate(&design, &r, &heldout, dev, &held_cfg(s), Target::Engine)
        })?;
        let ok = design.violations.is_empty();
        let functional_pass = held.iter().filter(|m| ok && m.functional(&th)).count();
        let biological_pass = held.iter().filter(|m| ok && m.biological(&th)).count();
        let (heldout_reduced, rf, rb) = if target == Target::Reduced {
            let hr: Vec<StpMetrics> = sf::par_map(&seeds, cfg.threads, |&s| {
                evaluate(&design, &r, &heldout, dev, &held_cfg(s), Target::Reduced)
            })?;
            let f = hr.iter().filter(|m| ok && m.functional(&th)).count();
            let b = hr.iter().filter(|m| ok && m.biological(&th)).count();
            (Some(hr), Some(f), Some(b))
        } else {
            (None, None, None)
        };
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}, violations {v}{red}",
            n = seeds.len(),
            v = design.violations.len(),
            red = match (rf, rb) {
                (Some(f), Some(b)) => format!(
                    "; against the reduced kernel {f}/{n} and {b}/{n}",
                    n = seeds.len()
                ),
                _ => String::new(),
            }
        ));
        candidates.push(StpCandidate {
            name: name.into(),
            description: description.into(),
            design,
            train: train_m,
            heldout: held,
            functional_pass,
            biological_pass,
            heldout_reduced,
            reduced_functional_pass: rf,
            reduced_biological_pass: rb,
        });
    }
    Ok(StpReport {
        schema: STP_SCHEMA,
        status: "SIMULATED".into(),
        reference: r,
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED)",
                cfg.host_latency_us,
                cfg.host_jitter_us
            ),
            "12- and 16-bit converters are ASSUMED external parts".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound, clipped to 0-4)".into(),
            "the host reads each section at the end of the step; at the next step it decays the reads one step, computes the release and writes the jumps (the engine's order: the release uses the state after the previous step, decayed). A write reaches its section at the section's next tick, half a step (or half a step after the block) later".into(),
            "a dc section is settled at rest before the run (the host holds the baseline write for more than five time constants)".into(),
            "the reference is aarnn::plasticity::stp_step from the Runner's initial state (u = U, x = 1), its release divided by U as the Runner transmits it".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        reduction,
        candidates,
    })
}

fn pct(x: f64) -> String {
    if x.is_finite() {
        format!("{:.2} %", 100.0 * x)
    } else {
        "inf".into()
    }
}

fn opt_ms(x: Option<f64>) -> String {
    x.map_or("none".into(), |v| format!("{v:.0}"))
}

/// Markdown summary of a report.
pub fn summary(rep: &StpReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# Short-term plasticity on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: `aarnn::plasticity::stp_step` at dt = {} ms, U {}, facilitation tau {} ms, recovery tau {} ms; release over U as the Runner transmits it. Device: {}. Held-out verdicts over {n} device instances. All metrics are PROPOSED.\n\n",
        r.dt_ms, r.u, r.tau_facil_ms, r.tau_rec_ms, rep.device
    ));
    s.push_str("| Design | Clocks u / x (Hz) | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | Facilitation tau | First release | Saturation | Per chip | Violations |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let worst = |f: &dyn Fn(&StpMetrics) -> f64| c.heldout.iter().map(f).fold(0.0, f64::max);
        let d = &c.design;
        let clk = |b: &Option<BranchDesign>| {
            b.as_ref()
                .map_or("-".into(), |b| format!("{:.1}", b.f_clk_hz))
        };
        let ratio = if d.violations.is_empty() {
            format!("{:.2}", worst(&|m| m.worst_ratio(th)))
        } else {
            "n/a".into()
        };
        s.push_str(&format!(
            "| {} | {} / {} | {}/{n} | {}/{n} | {} | {} | {} | {} | {} | {} | {} | {:.4} | {} ({}) | {} |\n",
            c.name,
            clk(&d.u_section),
            clk(&d.x_section),
            c.functional_pass,
            c.biological_pass,
            ratio,
            pct(worst(&|m| m.nrmse_max)),
            pct(worst(&|m| m.ppr_err)),
            pct(worst(&|m| m.steady_err)),
            pct(worst(&|m| m.rec_tau_err)),
            pct(worst(&|m| m.facil_tau_err)),
            pct(worst(&|m| m.first_err)),
            worst(&|m| m.saturation),
            d.resources.per_chip,
            d.resources.limited_by,
            d.violations.len()
        ));
    }
    s.push_str(&format!(
        "\nThresholds (PROPOSED): functional per-spike release NRMSE <= {:.0} % of the engine's per-spike range (floored at 0.1); biological paired-pulse ratio, steady-state release at each regular rate, fitted recovery tau, facilitation tau and first release after silence <= {:.0} % each. A design with a violation passes nothing.\n\n",
        100.0 * th.max_nrmse,
        100.0 * th.max_ppr_err
    ));
    // Against the reduced kernel.
    let reduced: Vec<&StpCandidate> = rep
        .candidates
        .iter()
        .filter(|c| c.heldout_reduced.is_some())
        .collect();
    if !reduced.is_empty() {
        s.push_str("## The reduced kernel\n\n");
        let m = &rep.reduction;
        s.push_str(&format!(
            "The digital depression-only kernel (U constant) against the engine on the held-out suite: release NRMSE {}, PPR {}, steady state {}, recovery tau {}, facilitation tau {}, first release {} (worst ratio {:.2}). This is the reduction's own departure, before any hardware.\n\n",
            pct(m.nrmse_max),
            pct(m.ppr_err),
            pct(m.steady_err),
            pct(m.rec_tau_err),
            pct(m.facil_tau_err),
            pct(m.first_err),
            m.worst_ratio(th)
        ));
        s.push_str("Depression-only designs against the reduced kernel they realise:\n\n| Design | Functional | Biological | Worst ratio | Release NRMSE max | PPR | Steady state | Recovery tau | First release |\n|---|---|---|---|---|---|---|---|---|\n");
        for c in reduced {
            let hr = c.heldout_reduced.as_deref().unwrap_or(&[]);
            let worst = |f: &dyn Fn(&StpMetrics) -> f64| hr.iter().map(f).fold(0.0, f64::max);
            s.push_str(&format!(
                "| {} | {}/{n} | {}/{n} | {:.2} | {} | {} | {} | {} | {} |\n",
                c.name,
                c.reduced_functional_pass.unwrap_or(0),
                c.reduced_biological_pass.unwrap_or(0),
                worst(&|m| m.worst_ratio(th)),
                pct(worst(&|m| m.nrmse_max)),
                pct(worst(&|m| m.ppr_err)),
                pct(worst(&|m| m.steady_err)),
                pct(worst(&|m| m.rec_tau_err)),
                pct(worst(&|m| m.first_err)),
            ));
        }
        s.push('\n');
    }
    // The engine's curves, from the first candidate's first instance.
    if let Some(m0) = rep.candidates.first().and_then(|c| c.heldout.first()) {
        let red = &rep.reduction;
        s.push_str("## The engine's curves (held-out)\n\n| Rate (Hz) | Steady-state release / U, engine | reduced kernel |\n|---|---|---|\n");
        for (i, &(hz, e, _)) in m0.steady.iter().enumerate() {
            let rd = red
                .steady
                .get(i)
                .map_or("-".into(), |x| format!("{:.4}", x.2));
            s.push_str(&format!("| {hz} | {e:.4} | {rd} |\n"));
        }
        s.push_str(
            "\n| Interval (ms) | Paired-pulse ratio, engine | reduced kernel |\n|---|---|---|\n",
        );
        for (i, &(iv, e, _)) in m0.ppr.iter().enumerate() {
            let rd = red.ppr.get(i).map_or("-".into(), |x| format!("{:.4}", x.2));
            s.push_str(&format!("| {iv} | {e:.4} | {rd} |\n"));
        }
        let rec = m0.rec_tau_ms.first().copied().unwrap_or((None, None));
        let fac = m0.facil_tau_ms.first().copied().unwrap_or((None, None));
        let red_rec = red.rec_tau_ms.first().and_then(|x| x.1);
        s.push_str(&format!(
            "\nFitted recovery tau: engine {} ms, reduced kernel {} ms. Facilitation tau (u kernel): engine {} ms.\n\n",
            opt_ms(rec.0),
            opt_ms(red_rec),
            opt_ms(fac.0)
        ));
    }
    s.push_str("## Codes\n\n| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | input fs | state fs |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let d = &c.design;
        for b in d.sections() {
            s.push_str(&format!(
                "| {} | {} | {:.2} | {}/{} | {} | {} | {} | {} | {:.6} / {:.6} | {:.1} | {} | {:.4} | {:.4} |\n",
                c.name,
                b.branch,
                b.f_clk_hz,
                b.sys_div,
                b.cab_div,
                b.steps_per_update,
                b.codes.cin,
                b.codes.cint,
                b.codes.cout,
                b.step_decay_target,
                b.step_decay,
                b.tau_realised_ms,
                d.genome.headroom,
                b.input_fs,
                b.state_fs
            ));
        }
    }
    s.push_str("\n## Violations\n\n");
    let mut any = false;
    for c in &rep.candidates {
        for v in &c.design.violations {
            s.push_str(&format!("- {}: {v}\n", c.name));
            any = true;
        }
    }
    if !any {
        s.push_str("None.\n");
    }
    s.push_str("\n## Parts\n\n| Design | Decoded or measured | ASSUMED | Digital on the host |\n|---|---|---|---|\n");
    for c in &rep.candidates {
        let res = &c.design.resources;
        s.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            c.name,
            res.decoded.join("; "),
            res.assumed.join("; "),
            res.host_digital.join("; ")
        ));
    }
    s.push_str("\n## Assumptions\n\n");
    for a in &rep.assumptions {
        s.push_str(&format!("- {a}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fpaa_resource_model::An231e04;

    fn reference() -> StpReference {
        StpReference::from_bio(&AarnnBioParams::default(), 1.0).unwrap()
    }

    fn ideal() -> SfSimConfig {
        SfSimConfig {
            mismatch_seed: 1,
            mismatch: false,
            offsets: false,
            autonull: true,
            noise: false,
            converters: false,
            host_timing: false,
            host_latency_us: 0.0,
            host_jitter_us: 0.0,
        }
    }

    fn genome(arch: Arch, x_m: f64) -> StpGenome {
        StpGenome {
            arch,
            deficit: true,
            predict: true,
            u_m: 1.0,
            x_m,
            headroom: 1.5,
            dac_bits: 16,
            adc_bits: 16,
            host_sync: true,
        }
    }

    #[test]
    fn the_reference_is_stp_step() {
        let r = reference();
        assert!((r.facil_decay - (-1.0f64 / 200.0).exp()).abs() < 1e-15);
        assert!((r.rec_decay - (-1.0f64 / 800.0).exp()).abs() < 1e-15);
        let mut rng = fastrand::Rng::with_seed(9);
        let spikes: Vec<bool> = (0..3000).map(|_| rng.f64() < 0.03).collect();
        let s = StpStimulus::new("random", Split::HeldOut, StpKind::Burst, spikes.clone());
        let e = engine(&r, &s);
        let mut st = ShortTermPlasticityState {
            utilization: 0.2,
            available_resources: 1.0,
        };
        for (k, &sp) in spikes.iter().enumerate() {
            let rel = stp_step(&mut st, sp, r.params());
            assert_eq!(e.release[k], rel / 0.2);
            assert_eq!((e.u[k], e.x[k]), (st.utilization, st.available_resources));
        }
        // A spike at rest releases U: the Runner transmits the weight.
        let one = StpStimulus::new("one", Split::HeldOut, StpKind::Burst, vec![true, true]);
        let e = engine(&r, &one);
        assert!((e.release[0] - 1.0).abs() < 1e-12);
        // The second, one step later: u = U + U (1 - U) decayed, x = 1 - U
        // recovered one step.
        let u1 = 0.2 + 0.16 * r.facil_decay;
        let x1 = 1.0 - 0.2 * r.rec_decay;
        assert!((e.release[1] - u1 * x1 / 0.2).abs() < 1e-12);
        // The reduced kernel keeps u at U.
        let red = reduced(&r, &one);
        assert!((red.release[1] - x1).abs() < 1e-12);
    }

    #[test]
    fn the_recovery_fit_recovers_a_known_tau() {
        let probes: Vec<(f64, f64)> = [50.0, 100.0, 200.0, 400.0, 800.0, 1600.0]
            .iter()
            .map(|&t| (t, 1.0 - 0.7 * (-t / 640.0f64).exp()))
            .collect();
        let tau = fit_recovery(1.0, &probes).unwrap();
        assert!((tau / 640.0 - 1.0).abs() < 1e-4, "{tau}");
    }

    #[test]
    fn an_ideal_design_tracks_the_engine() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let held = suite(&r, Split::HeldOut, 3);
        for g in [
            genome(Arch::HostJump, 1.0 / 15.0),
            genome(Arch::HostJump, 0.125),
            genome(Arch::SplitX, 1.0 / 15.0),
            genome(Arch::SplitU, 1.0 / 15.0),
            StpGenome {
                deficit: false,
                ..genome(Arch::HostJump, 1.0 / 15.0)
            },
        ] {
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(d.violations.is_empty(), "{g:?}: {:?}", d.violations);
            let m = evaluate(&d, &r, &held, &dev, &ideal(), Target::Engine).unwrap();
            assert!(
                m.nrmse_max < 0.02 && m.worst_ratio(&StpThresholds::default()) < 0.5,
                "{g:?}: {m:?}"
            );
        }
        // The reduced design tracks the reduced kernel.
        let g = genome(Arch::DepressionOnly, 1.0 / 15.0);
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        let m = evaluate(&d, &r, &held, &dev, &ideal(), Target::Reduced).unwrap();
        assert!(m.nrmse_max < 0.02, "{m:?}");
        // Without the completion the decimated read lags half a block.
        let g = StpGenome {
            predict: false,
            ..genome(Arch::HostJump, 1.0 / 15.0)
        };
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        let m = evaluate(&d, &r, &held, &dev, &ideal(), Target::Engine).unwrap();
        assert!(m.nrmse_max > 0.05, "{m:?}");
    }

    #[test]
    fn the_800_ms_recovery_is_realisable_only_when_decimated() {
        // tau 800 ms: at one tick per step or faster Cint / Cout would be
        // about 800 (> 255); one tick every 2 or 3 steps still needs more
        // than 255 with the leak; every 4 steps or slower holds it.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let sc = scales(&r, &suite(&r, Split::Train, 3));
        for m in sf::M_OPTIONS {
            let d = synthesize(&r, &genome(Arch::SplitX, m), &sc, &dev, 20.0).unwrap();
            let fails = d.violations.iter().any(|v| v.starts_with("x:"));
            assert_eq!(fails, m > 0.25 + 1e-9, "m {m}: {:?}", d.violations);
        }
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        assert_eq!(a, suite(&r, Split::Train, 5));
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(h.iter().all(|y| y.name != x.name && y.spikes != x.spikes));
            assert!(x.len() <= MAX_STEPS);
        }
        let rates: Vec<f64> = h
            .iter()
            .filter_map(|s| match s.kind {
                StpKind::Regular { hz } => Some(hz),
                _ => None,
            })
            .collect();
        assert_eq!(rates, HELDOUT_RATES_HZ);
        // The slowest GA corner still fits.
        let slow = StpReference::from_bio(
            &AarnnBioParams {
                stp_tau_facil_ms: 2000.0,
                stp_tau_rec_ms: 5000.0,
                ..AarnnBioParams::default()
            },
            1.0,
        )
        .unwrap();
        for s in suite(&slow, Split::HeldOut, 1)
            .iter()
            .chain(&suite(&slow, Split::Train, 1))
        {
            assert!(s.len() <= MAX_STEPS, "{}: {}", s.name, s.len());
        }
    }

    #[test]
    fn the_reduced_kernel_departs_from_the_engine() {
        let r = reference();
        let held = suite(&r, Split::HeldOut, 3);
        let m = metrics_with(&r, &held, Target::Engine, &mut |s| {
            Ok((reduced(&r, s), 0.0))
        })
        .unwrap();
        assert!(m.ppr_err > 0.05 && m.facil_tau_err.is_infinite(), "{m:?}");
        let m = metrics_with(&r, &held, Target::Engine, &mut |s| Ok((engine(&r, s), 0.0))).unwrap();
        assert_eq!(m.worst_ratio(&StpThresholds::default()), 0.0, "{m:?}");
    }
}
