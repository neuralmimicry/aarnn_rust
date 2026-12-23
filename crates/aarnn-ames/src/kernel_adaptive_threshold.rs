// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Adaptive-threshold and rate-homeostasis kernel synthesis
//! (`ames kernel adaptive-threshold`).
//!
//! The Runner keeps two states per AARNN neuron: a threshold offset (an
//! adaptation current subtracted from the input) and a firing-rate EMA. Each
//! step, in the Runner's order:
//!
//! ```text
//! decay      thr  <- thr d_thr,  rate <- rate d_h          (decay_threshold_homeostasis_phase)
//! transition used = clamp(thr, min, max)                    (izh_transition)
//!            thr  = clamp(thr + inc, min, max) if it fired, else used
//! record     rate += 1 - d_h if it fired                    (record_*_spike_phase)
//!            thr  += gain (rate - target)
//! ```
//!
//! Both states are leaky integrators of the spike train, so FilterBilinear
//! sections hold them as they hold a synaptic branch (see
//! `kernel_synaptic_filter`). The rate EMA's 2 s time constant needs a
//! section ticking once every 8 or more steps (the 62.7 Hz floor). Five
//! realisations are compared:
//!
//! - **cascade**: a rate section fed with the spikes and a threshold
//!   section fed with `inc spike + gain (rate - target)`, the rate being the
//!   host's last read of the rate section. The threshold state itself is not
//!   clamped.
//! - **cascade/clamp**: as cascade, with the host depositing the engine's
//!   clamp as a correction (one step late, from its read).
//! - **parallel/host-sum**: two sections fed with the same spikes; the host
//!   combines them by partial fractions (exact while unclamped).
//! - **parallel/analogue-sum**: as parallel with a SumInv stage (ASSUMED,
//!   not decoded) and one readout.
//! - **split**: only the threshold section on the chip; the rate EMA is one
//!   multiply-add per step on the host.
//!
//! Every figure is SIMULATED. As everywhere in AMES there are two verdicts:
//!
//! - *Functional*: the threshold offset the neuron sees matches the engine
//!   per step on held-out spike trains.
//! - *Biological*: the spike-increment kernel, the homeostatic set-point and
//!   time constant, the clamp occupancy, and, with an Izhikevich neuron in
//!   the loop, its firing rate, adaptation and late (homeostatic) rate match
//!   the engine. These metrics are PROPOSED.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::precalculate_decays;
use aarnn_rust::config::{AarnnBioParams, IzhikevichParams};

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, HOST_WRITE_LATENCY_US, MAX_STEPS, RailCount, SectionInstance,
    SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const AT_SCHEMA: u32 = 1;
/// Largest Izhikevich integration sub-step (`neuron_kernels::IZH_MAX_SUBSTEP_MS`).
pub(crate) const IZH_MAX_SUBSTEP_MS: f64 = 0.5;

// ---------------------------------------------------------------- reference

/// The kernel as the Runner configures it for one AARNN neuron.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtReference {
    pub dt_ms: f64,
    pub thr_tau_ms: f64,
    pub homeo_tau_ms: f64,
    /// Per-step decays and the per-step target, as the engine computes
    /// them (`aarnn::dynamics::precalculate_decays`).
    pub thr_decay: f64,
    pub homeo_decay: f64,
    pub target: f64,
    pub target_hz: f64,
    pub increment: f64,
    pub thr_min: f64,
    pub thr_max: f64,
    pub gain: f64,
    /// The neuron for the closed-loop checks (the bio's Izhikevich preset).
    pub izh: IzhikevichParams,
    /// Extra refractory steps (`None` when the Runner keeps no refractory
    /// state: `izh_refractory_ms` = 0).
    pub refractory_steps: Option<i32>,
}

impl AtReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !bio.adaptive_threshold_enabled {
            return Err(AmesError::invalid(
                "the adaptive threshold is disabled (the threshold offset is then unused)",
            ));
        }
        for (name, tau) in [
            ("adaptive_threshold_tau_ms", bio.adaptive_threshold_tau_ms),
            ("homeostasis_tau_ms", bio.homeostasis_tau_ms),
        ] {
            if !(tau.is_finite() && tau > 0.0) {
                return Err(AmesError::invalid(format!("{name} must be positive")));
            }
        }
        if !(bio.adaptive_threshold_min.is_finite()
            && bio.adaptive_threshold_max.is_finite()
            && bio.adaptive_threshold_min <= bio.adaptive_threshold_max)
        {
            return Err(AmesError::invalid("adaptive threshold min > max"));
        }
        if !(bio.homeostasis_gain.is_finite() && bio.homeostasis_gain >= 0.0) {
            return Err(AmesError::invalid("homeostasis gain must be >= 0"));
        }
        if !(bio.homeostasis_target_rate_hz.is_finite() && bio.homeostasis_target_rate_hz >= 0.0) {
            return Err(AmesError::invalid("homeostasis target must be >= 0"));
        }
        if !bio.adaptive_threshold_increment.is_finite() {
            return Err(AmesError::invalid("threshold increment must be finite"));
        }
        let d = precalculate_decays(dt_ms, bio);
        Ok(Self {
            dt_ms,
            thr_tau_ms: bio.adaptive_threshold_tau_ms,
            homeo_tau_ms: bio.homeostasis_tau_ms,
            thr_decay: d.thr_decay,
            homeo_decay: d.homeo_decay,
            target: d.base_homeo_target,
            target_hz: bio.homeostasis_target_rate_hz,
            increment: bio.adaptive_threshold_increment,
            thr_min: bio.adaptive_threshold_min,
            thr_max: bio.adaptive_threshold_max,
            gain: bio.homeostasis_gain,
            izh: d.izh_params,
            refractory_steps: (bio.izh_refractory_ms > 0.0).then_some(d.izh_refractory_steps),
        })
    }

    pub fn clamp(&self, x: f64) -> f64 {
        x.clamp(self.thr_min, self.thr_max)
    }

    /// `izh_transition`'s threshold lines: the offset the neuron uses, and
    /// the stored offset after the transition. The increment is added to the
    /// unclamped input offset, then clamped.
    pub fn transition(&self, thr_in: f64, fired: bool) -> (f64, f64) {
        let used = self.clamp(thr_in);
        let post = if fired {
            self.clamp(thr_in + self.increment)
        } else {
            used
        };
        (used, post)
    }

    /// Whether the transition clamps: the decayed offset, or the offset plus
    /// the increment when it fires, lies outside [min, max].
    pub fn clamps(&self, thr_in: f64, fired: bool) -> bool {
        let out = |x: f64| x < self.thr_min || x > self.thr_max;
        out(thr_in) || (fired && out(thr_in + self.increment))
    }

    /// The Runner's record phase runs only with a positive gain.
    pub fn homeostasis(&self) -> bool {
        self.gain > 0.0
    }

    /// Partial fractions of the unclamped kernel,
    /// `thr = alpha A s + beta B s + gamma(k)`, with `A s` and `B s` the spike
    /// train through `1 / (1 - d z^-1)` at the threshold and homeostasis
    /// decays. `None` when the two decays coincide (a double pole).
    pub fn parallel_coeffs(&self) -> Option<[f64; 2]> {
        let (dt, dh) = (self.thr_decay, self.homeo_decay);
        if (dt - dh).abs() < 1e-9 {
            return None;
        }
        let k = self.gain * (1.0 - dh) / (dt - dh);
        Some([self.increment + k * dt, -k * dh])
    }

    /// The target's part of the unclamped kernel after step `k` from rest:
    /// -gain target (1 - d_thr^(k+1)) / (1 - d_thr).
    pub fn gamma(&self, k: usize) -> f64 {
        if !self.homeostasis() {
            return 0.0;
        }
        let d = self.thr_decay;
        let n = i32::try_from(k.saturating_add(1)).unwrap_or(i32::MAX);
        -self.gain * self.target * (1.0 - d.powi(n)) / (1.0 - d).max(1e-15)
    }

    /// The offset a long silence settles to.
    pub fn used_at_rest(&self) -> f64 {
        self.clamp(self.thr_decay * self.gamma(usize::MAX - 1))
    }
}

/// The two engine states of one neuron.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ThrState {
    pub thr: f64,
    pub rate: f64,
}

impl ThrState {
    /// Decay phase; returns the offset the transition will use.
    pub fn decay(&mut self, r: &AtReference) -> f64 {
        self.thr *= r.thr_decay;
        self.rate *= r.homeo_decay;
        r.clamp(self.thr)
    }

    /// Transition (threshold lines) and record phases.
    pub fn commit(&mut self, r: &AtReference, fired: bool) {
        let (_, post) = r.transition(self.thr, fired);
        self.thr = post;
        if r.homeostasis() {
            if fired {
                self.rate += 1.0 - r.homeo_decay;
            }
            self.thr += r.gain * (self.rate - r.target);
        }
    }
}

/// An Izhikevich neuron as `neuron_kernels::izh_transition` integrates it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Neuron {
    pub v: f64,
    pub u: f64,
    pub refractory: Option<i32>,
}

/// `neuron_kernels::izh_resting_state`.
pub(crate) fn izh_resting_state(p: IzhikevichParams) -> (f64, f64) {
    let b = p.recovery_sensitivity_b;
    let c = if p.membrane_reset_potential_c.is_finite() {
        p.membrane_reset_potential_c
    } else {
        -65.0
    };
    let k = 5.0 - b;
    let disc = k * k - 4.0 * 0.04 * 140.0;
    if !(b.is_finite() && disc.is_finite()) || disc < 0.0 {
        return (c, b * c);
    }
    let v = (-k - disc.sqrt()) / (2.0 * 0.04);
    (v, b * v)
}

/// `neuron_kernels::sanitize_state`.
pub(crate) fn sanitize_state(v: f64, u: f64, p: IzhikevichParams) -> (f64, f64, bool) {
    let rest_v = if p.membrane_reset_potential_c.is_finite() {
        p.membrane_reset_potential_c
    } else {
        -65.0
    };
    let rest_u = p.recovery_sensitivity_b * rest_v;
    if !v.is_finite() || !u.is_finite() {
        return (rest_v, rest_u, true);
    }
    let v_min = (rest_v - 120.0).min(-150.0);
    let v_max = (p.v_th + 80.0).max(40.0);
    let u_min = (rest_u - 400.0).min(-600.0);
    let u_max = (rest_u + 400.0).max(600.0);
    (v.clamp(v_min, v_max), u.clamp(u_min, u_max), false)
}

/// `neuron_kernels::integrate` (forward Euler in sub-steps of at most
/// 0.5 ms, stopping at the peak).
pub(crate) fn integrate(
    v0: f64,
    u0: f64,
    current: f64,
    p: IzhikevichParams,
) -> (f64, f64, bool, bool) {
    let (mut v, mut u, reset0) = sanitize_state(v0, u0, p);
    let current = if current.is_finite() { current } else { 0.0 };
    let n = if p.dt.is_finite() && p.dt > 0.0 {
        ((p.dt / IZH_MAX_SUBSTEP_MS).ceil() as u32).clamp(1, 64)
    } else {
        1
    };
    let h = p.dt / f64::from(n);
    let mut unstable = reset0;
    let mut crossed = false;
    for _ in 0..n {
        let next_v = v + h * (0.04 * v * v + 5.0 * v + 140.0 - u + current);
        let next_u = u + h * (p.recovery_time_constant_a * (p.recovery_sensitivity_b * next_v - u));
        let (sv, su, reset) = sanitize_state(next_v, next_u, p);
        v = sv;
        u = su;
        unstable |= reset;
        if unstable {
            break;
        }
        if v >= p.v_th {
            crossed = true;
            break;
        }
    }
    (v, u, unstable, crossed)
}

impl Neuron {
    pub fn rest(r: &AtReference) -> Self {
        let (v, u) = izh_resting_state(r.izh);
        Self {
            v,
            u,
            refractory: r.refractory_steps.map(|_| 0),
        }
    }

    /// One `izh_transition` with the threshold offset already clamped
    /// (`used`); returns whether it fired.
    pub fn step(&mut self, r: &AtReference, current: f64, used: f64) -> bool {
        let p = r.izh;
        let (v, u, unstable, crossed) = integrate(self.v, self.u, current - used, p);
        let blocked = self.refractory.is_some_and(|x| x > 0);
        let fired = !unstable && !blocked && crossed;
        (self.v, self.u) = if fired {
            (p.membrane_reset_potential_c, u + p.recovery_increment_d)
        } else if crossed {
            (p.membrane_reset_potential_c, u)
        } else {
            (v, u)
        };
        self.refractory = match self.refractory {
            Some(_) if fired => Some(r.refractory_steps.unwrap_or(0)),
            Some(x) => Some((x - 1).max(0)),
            None => None,
        };
        fired
    }
}

/// Per-step offset used by the transition, spikes, and the host's view of
/// the stored offset and rate (engine: the states themselves).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AtTrace {
    pub used: Vec<f64>,
    pub spikes: Vec<bool>,
    /// Steps on which the transition clamped the offset.
    pub clamped: Vec<bool>,
    pub thr: Vec<f64>,
    pub rate: Vec<f64>,
}

/// The Runner's kernel step by step, open loop (the stimulus's spikes) or
/// closed loop (an Izhikevich neuron driven by the stimulus's current).
pub fn engine(r: &AtReference, s: &AtStimulus) -> AtTrace {
    let mut st = ThrState::default();
    let mut nrn = Neuron::rest(r);
    let n = s.len();
    let mut tr = AtTrace::default();
    for k in 0..n {
        let used = st.decay(r);
        let fired = if s.closed_loop() {
            nrn.step(r, s.current[k], used)
        } else {
            s.spikes[k]
        };
        tr.clamped.push(r.clamps(st.thr, fired));
        st.commit(r, fired);
        tr.used.push(used);
        tr.spikes.push(fired);
        tr.thr.push(st.thr);
        tr.rate.push(st.rate);
    }
    tr
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum AtKind {
    /// Single spikes far apart: the increment kernel.
    Isolated,
    /// Poisson spikes held at each rate until the homeostasis settles: the
    /// set-points.
    Constant { rates_hz: Vec<f64> },
    /// Poisson at `hi_hz`, then silence: the homeostatic time constant.
    RateStep { hi_hz: f64 },
    /// High-rate bursts on a low background: the clamp.
    Burst,
    /// Sinusoidally modulated Poisson rate.
    Modulated { mod_hz: f64 },
    /// Closed loop: current steps plus OU noise into an Izhikevich neuron.
    Drive { levels: Vec<f64> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtStimulus {
    pub name: String,
    pub split: Split,
    pub kind: AtKind,
    /// Open loop: the spike train (empty for closed loop).
    pub spikes: Vec<bool>,
    /// Closed loop: the input current (empty for open loop).
    pub current: Vec<f64>,
    /// (start, end, rate in Hz or current level).
    pub segments: Vec<(usize, usize, f64)>,
    /// Isolated spikes, or the step down of a rate step.
    pub events: Vec<usize>,
    pub window: usize,
}

impl AtStimulus {
    pub fn len(&self) -> usize {
        self.spikes.len().max(self.current.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn closed_loop(&self) -> bool {
        !self.current.is_empty()
    }

    fn open(name: &str, split: Split, kind: AtKind, spikes: Vec<bool>) -> Self {
        Self {
            name: name.into(),
            split,
            kind,
            spikes,
            current: vec![],
            segments: vec![],
            events: vec![],
            window: 0,
        }
    }
}

fn steps(ms: f64, dt: f64) -> usize {
    sf::steps_for(ms, dt)
}

/// Rate unit of the stimuli: the target, or 1 Hz without one.
fn base_hz(r: &AtReference) -> f64 {
    r.target_hz.max(1.0)
}

/// Longest segment, so that a suite stays within `MAX_STEPS` at the GA's
/// largest time constants.
const SEGMENT_CAP_MS: f64 = 40_000.0;

fn segment_ms(ms: f64) -> f64 {
    ms.clamp(2000.0, SEGMENT_CAP_MS)
}

fn poisson(rng: &mut fastrand::Rng, rate_hz: f64, dt: f64) -> bool {
    rng.f64() < (rate_hz * dt / 1000.0).clamp(0.0, 1.0)
}

fn isolated(r: &AtReference, name: &str, split: Split, seed: u64, count: usize) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let spacing = steps((6.0 * r.thr_tau_ms).max(500.0), r.dt_ms);
    let window = steps(5.0 * r.thr_tau_ms, r.dt_ms);
    let mut t = steps(200.0, r.dt_ms);
    let mut events = Vec::with_capacity(count);
    for _ in 0..count {
        events.push(t);
        t += spacing + rng.usize(0..=spacing / 4);
    }
    let n = t + window + 1;
    let mut spikes = vec![false; n];
    for &e in &events {
        spikes[e] = true;
    }
    AtStimulus {
        events,
        window,
        ..AtStimulus::open(name, split, AtKind::Isolated, spikes)
    }
}

fn constant(r: &AtReference, name: &str, split: Split, seed: u64, mults: &[f64]) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let seg = steps(segment_ms(5.0 * r.homeo_tau_ms), r.dt_ms);
    let mut spikes = Vec::with_capacity(seg * mults.len());
    let mut segments = Vec::new();
    for (j, &m) in mults.iter().enumerate() {
        let hz = m * base_hz(r);
        spikes.extend((0..seg).map(|_| poisson(&mut rng, hz, r.dt_ms)));
        segments.push((j * seg, (j + 1) * seg, hz));
    }
    AtStimulus {
        segments,
        ..AtStimulus::open(
            name,
            split,
            AtKind::Constant {
                rates_hz: mults.iter().map(|m| m * base_hz(r)).collect(),
            },
            spikes,
        )
    }
}

fn rate_step(r: &AtReference, name: &str, split: Split, seed: u64, mult: f64) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let hz = mult * base_hz(r);
    let on = steps(segment_ms(4.0 * r.homeo_tau_ms), r.dt_ms);
    let off = steps(
        segment_ms(6.0 * r.homeo_tau_ms) + 5.0 * r.thr_tau_ms,
        r.dt_ms,
    );
    let mut spikes: Vec<bool> = (0..on).map(|_| poisson(&mut rng, hz, r.dt_ms)).collect();
    spikes.extend(std::iter::repeat_n(false, off));
    AtStimulus {
        events: vec![on],
        window: off,
        segments: vec![(0, on, hz), (on, on + off, 0.0)],
        ..AtStimulus::open(name, split, AtKind::RateStep { hi_hz: hz }, spikes)
    }
}

fn burst(
    r: &AtReference,
    name: &str,
    split: Split,
    seed: u64,
    hz: (f64, f64),
    len_ms: (f64, f64),
) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(12_000.0, r.dt_ms);
    let mut rate = vec![2.0; n];
    let mut t = steps(300.0, r.dt_ms);
    while t < n {
        let len = steps(len_ms.0 + (len_ms.1 - len_ms.0) * rng.f64(), r.dt_ms);
        let f = hz.0 + (hz.1 - hz.0) * rng.f64();
        for x in rate.iter_mut().skip(t).take(len) {
            *x = f;
        }
        t += len + steps(800.0 + 1200.0 * rng.f64(), r.dt_ms);
    }
    let spikes = rate
        .iter()
        .map(|&f| poisson(&mut rng, f, r.dt_ms))
        .collect();
    AtStimulus::open(name, split, AtKind::Burst, spikes)
}

fn modulated(r: &AtReference, name: &str, split: Split, seed: u64, mod_hz: f64) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(15_000.0, r.dt_ms);
    let b = base_hz(r);
    let spikes = (0..n)
        .map(|k| {
            let t = k as f64 * r.dt_ms / 1000.0;
            let x = 0.5 * (1.0 + (std::f64::consts::TAU * mod_hz * t).sin());
            poisson(&mut rng, b * (0.2 + 5.0 * x), r.dt_ms)
        })
        .collect();
    AtStimulus::open(name, split, AtKind::Modulated { mod_hz }, spikes)
}

fn drive(
    r: &AtReference,
    name: &str,
    split: Split,
    seed: u64,
    levels: &[f64],
    sigma: f64,
) -> AtStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let seg = steps(segment_ms(4.0 * r.homeo_tau_ms), r.dt_ms);
    let n = seg * levels.len();
    let noise = sf::ou(&mut rng, n, r.dt_ms, 0.0, sigma);
    let mut current = vec![0.0; n];
    let mut segments = Vec::new();
    for (j, &level) in levels.iter().enumerate() {
        for k in j * seg..(j + 1) * seg {
            current[k] = level + noise[k];
        }
        segments.push((j * seg, (j + 1) * seg, level));
    }
    AtStimulus {
        name: name.into(),
        split,
        kind: AtKind::Drive {
            levels: levels.to_vec(),
        },
        spikes: vec![],
        current,
        segments,
        events: vec![],
        window: 0,
    }
}

/// Training and held-out suites, in disjoint seed namespaces. The held-out
/// suite adds more and other rates, a smaller rate step, larger bursts, two
/// modulations and another closed-loop drive.
pub fn suite(r: &AtReference, split: Split, seed: u64) -> Vec<AtStimulus> {
    let s = |name: &str| util::mix(seed, util::tag(name));
    match split {
        Split::Train => vec![
            isolated(r, "isolated-8", split, s("at-train-iso"), 8),
            constant(
                r,
                "rates-0-1-2-5",
                split,
                s("at-train-const"),
                &[0.0, 1.0, 2.0, 5.0],
            ),
            rate_step(r, "step-5x", split, s("at-train-step"), 5.0),
            burst(
                r,
                "burst-60-150hz",
                split,
                s("at-train-burst"),
                (60.0, 150.0),
                (50.0, 250.0),
            ),
            modulated(r, "mod-0.5hz", split, s("at-train-mod"), 0.5),
            drive(
                r,
                "drive-6-10-16",
                split,
                s("at-train-drive"),
                &[6.0, 10.0, 16.0],
                2.0,
            ),
        ],
        Split::HeldOut => vec![
            isolated(r, "isolated-10", split, s("at-heldout-iso"), 10),
            constant(
                r,
                "rates-0.5-1.5-3-8",
                split,
                s("at-heldout-const"),
                &[0.5, 1.5, 3.0, 8.0],
            ),
            rate_step(r, "step-3x", split, s("at-heldout-step"), 3.0),
            burst(
                r,
                "burst-80-200hz",
                split,
                s("at-heldout-burst"),
                (80.0, 200.0),
                (100.0, 400.0),
            ),
            modulated(r, "mod-0.2hz", split, s("at-heldout-mod0"), 0.2),
            modulated(r, "mod-2hz", split, s("at-heldout-mod1"), 2.0),
            drive(
                r,
                "drive-5-8-12-20",
                split,
                s("at-heldout-drive"),
                &[5.0, 8.0, 12.0, 20.0],
                2.5,
            ),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Arch {
    /// Rate section -> host -> threshold section.
    Cascade,
    /// Two sections on the spikes, combined by the host.
    Parallel,
    /// Two sections on the spikes, combined by a SumInv stage (ASSUMED).
    ParallelAnalogue,
    /// Threshold section on the chip, rate EMA on the host.
    Split,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtGenome {
    pub arch: Arch,
    /// The host applies the engine's clamp to the stored offset: as a
    /// deposit into the threshold section (cascade, split) or as a digital
    /// correction state (parallel).
    pub clamp_correct: bool,
    /// Between ticks of a decimated section the host adds the deposits it
    /// has written since (digital, one multiply-add per step).
    pub predict: bool,
    /// Clocks per step of the threshold (cascade, split) or fast (parallel)
    /// section; 1/K for a decimated section.
    pub thr_m: f64,
    /// Clocks per step of the rate (cascade) or slow (parallel) section.
    pub rate_m: f64,
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    /// Host writes phase-locked to the CAB clocks (ASSUMED).
    pub host_sync: bool,
}

impl AtGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        for m in [self.thr_m, self.rate_m] {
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

/// Signal ranges measured on the training suite (engine units).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtScales {
    pub rate_max: f64,
    /// Threshold-section deposit without and with the clamp correction.
    pub dep_lin_max: f64,
    pub dep_clamped_max: f64,
    /// The unclamped (linear) offset and the engine's stored offset.
    pub x_lin_max: f64,
    pub x_max: f64,
    /// Spikes through the threshold and homeostasis decays (parallel).
    pub fast_max: f64,
    pub slow_max: f64,
    /// |alpha fast + beta slow| (analogue sum).
    pub sum_max: f64,
}

pub fn scales(r: &AtReference, train: &[AtStimulus]) -> AtScales {
    let mut sc = AtScales {
        rate_max: 1e-9,
        dep_lin_max: 1e-9,
        dep_clamped_max: 1e-9,
        x_lin_max: 1e-9,
        x_max: 1e-9,
        fast_max: 1e-9,
        slow_max: 1e-9,
        sum_max: 1e-9,
    };
    let [alpha, beta] = r.parallel_coeffs().unwrap_or([r.increment, 0.0]);
    let (dt, dh) = (r.thr_decay, r.homeo_decay);
    for s in train {
        let e = engine(r, s);
        let (mut rate, mut xl, mut fast, mut slow, mut x_prev) = (0.0f64, 0.0f64, 0.0, 0.0, 0.0);
        for k in 0..e.spikes.len() {
            let sp = if e.spikes[k] { 1.0 } else { 0.0 };
            let rate_prev = rate;
            rate = dh * rate + (1.0 - dh) * sp;
            let hom = |rt: f64| {
                if r.homeostasis() {
                    r.gain * (rt - r.target)
                } else {
                    0.0
                }
            };
            let dep = (r.increment * sp + hom(rate))
                .abs()
                .max((r.increment * sp + hom(rate_prev)).abs());
            xl = dt * xl + r.increment * sp + hom(rate);
            fast = dt * fast + sp;
            slow = dh * slow + sp;
            sc.rate_max = sc.rate_max.max(rate);
            sc.dep_lin_max = sc.dep_lin_max.max(dep);
            sc.dep_clamped_max = sc.dep_clamped_max.max((e.thr[k] - dt * x_prev).abs());
            sc.x_lin_max = sc.x_lin_max.max(xl.abs());
            sc.x_max = sc.x_max.max(e.thr[k].abs());
            sc.fast_max = sc.fast_max.max(fast);
            sc.slow_max = sc.slow_max.max(slow);
            sc.sum_max = sc.sum_max.max((alpha * fast + beta * slow).abs());
            x_prev = e.thr[k];
        }
    }
    sc
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtSum {
    /// Weights of the two section outputs into the summing stage, and the
    /// capacitor ratios that realise them (signed).
    pub weights: [f64; 2],
    pub realised: [f64; 2],
    pub clamped: bool,
    pub sum_fs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtResources {
    pub opamps: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    pub clock_domains: u32,
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// Digital work left on the host per neuron and step.
    pub host_digital: Vec<String>,
    pub decoded: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtDesign {
    pub genome: AtGenome,
    /// Threshold (cascade, split) or fast (parallel) section.
    pub first: BranchDesign,
    /// Rate (cascade) or slow (parallel) section.
    pub second: Option<BranchDesign>,
    /// Partial-fraction coefficients (parallel).
    pub coeffs: Option<[f64; 2]>,
    pub sum: Option<AtSum>,
    pub resources: AtResources,
    pub violations: Vec<String>,
}

pub fn synthesize(
    r: &AtReference,
    g: &AtGenome,
    sc: &AtScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<AtDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let dt_s = r.dt_ms / 1000.0;
    let mut violations = Vec::new();
    let mut section = |name: &str, tau_ms, decay, input_max, state_max, m: f64| {
        sf::synth_section(
            &SectionSpec {
                name,
                tau_ms,
                decay,
                input_max,
                state_max,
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
    let parallel = matches!(g.arch, Arch::Parallel | Arch::ParallelAnalogue);
    let (first, second) = if parallel {
        (
            section("fast", r.thr_tau_ms, r.thr_decay, 1.0, sc.fast_max, g.thr_m),
            Some(section(
                "slow",
                r.homeo_tau_ms,
                r.homeo_decay,
                1.0,
                sc.slow_max,
                g.rate_m,
            )),
        )
    } else {
        let (dep, state) = if g.clamp_correct {
            (sc.dep_clamped_max, sc.x_max)
        } else {
            (sc.dep_lin_max, sc.x_lin_max)
        };
        let first = section("threshold", r.thr_tau_ms, r.thr_decay, dep, state, g.thr_m);
        let second = (g.arch == Arch::Cascade).then(|| {
            section(
                "rate",
                r.homeo_tau_ms,
                r.homeo_decay,
                1.0 - r.homeo_decay,
                sc.rate_max,
                g.rate_m,
            )
        });
        (first, second)
    };
    let coeffs = if parallel {
        match r.parallel_coeffs() {
            Some(c) => Some(c),
            None => {
                violations.push(
                    "parallel: equal threshold and homeostasis decays make a double pole".into(),
                );
                Some([r.increment, 0.0])
            }
        }
    } else {
        None
    };
    let sum = match (g.arch, &second, coeffs) {
        (Arch::ParallelAnalogue, Some(sec), Some(c)) => {
            let sum_fs = sc.sum_max * g.headroom;
            let mut weights = [0.0; 2];
            let mut realised = [0.0; 2];
            let mut clamped = false;
            for (i, b) in [&first, sec].into_iter().enumerate() {
                let w = b.state_fs * b.host_gain_correction * c[i] / sum_fs;
                let (q, cl) = best_ratio(w.abs(), dev.cap_units_max);
                weights[i] = w;
                realised[i] = q * w.signum();
                clamped |= cl && w != 0.0;
            }
            if clamped {
                violations.push("summing weight outside 1/255..255".into());
            }
            Some(AtSum {
                weights,
                realised,
                clamped,
                sum_fs,
            })
        }
        _ => None,
    };
    // Resources.
    let sections = 1 + u32::from(second.is_some());
    let analogue = g.arch == Arch::ParallelAnalogue;
    let opamps = sections + u32::from(analogue);
    let inputs = sections;
    let outputs = if analogue { 1 } else { sections };
    let mut f_distinct: Vec<f64> = std::iter::once(&first)
        .chain(second.as_ref())
        .map(|b| b.f_clk_hz)
        .collect();
    f_distinct.sort_by(f64::total_cmp);
    f_distinct.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let clock_domains = f_distinct.len() as u32;
    let mut limits = vec![
        (dev.opamps / opamps, "op-amps"),
        (dev.io_cells / (inputs + outputs), "analogue I/O cells"),
    ];
    if clock_domains > dev.clock_domains {
        limits.push((0, "clock domains"));
    }
    let (per_chip, by) = limits
        .into_iter()
        .min_by_key(|x| x.0)
        .unwrap_or((0, "op-amps"));
    let decimated = std::iter::once(&first)
        .chain(second.as_ref())
        .any(|b| b.steps_per_update > 1);
    let mut host_digital = vec![
        "the transition's clamp of d_thr x (and the increment when the clamp is corrected)".into(),
    ];
    match g.arch {
        Arch::Split => host_digital.push("rate EMA (one multiply-add per step)".into()),
        Arch::Cascade => {
            host_digital.push("threshold-section deposit inc s + gain (rate - target)".into())
        }
        Arch::Parallel => host_digital
            .push("alpha fast + beta slow + gamma(k) (two multiply-adds per step)".into()),
        Arch::ParallelAnalogue => host_digital.push("+ gamma(k) after the readout".into()),
    }
    if parallel && g.clamp_correct {
        host_digital.push("clamp-correction state (one leaky multiply-add per step)".into());
    }
    if g.predict && decimated && !analogue {
        host_digital.push(
            "between-tick prediction of a decimated section from the deposits written since its last tick (one multiply-add per step)"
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
    if analogue {
        assumed.push("SumInv (analogue summing stage): not decoded".into());
    }
    if g.host_sync {
        assumed.push("host writes phase-locked to the CAB clocks".into());
    } else {
        decoded.push("free-running host writes (25 us measured latency)".into());
    }
    Ok(AtDesign {
        genome: g.clone(),
        first,
        second,
        coeffs,
        sum,
        resources: AtResources {
            opamps,
            analogue_inputs: inputs,
            analogue_outputs: outputs,
            clock_domains,
            per_chip,
            limited_by: by.into(),
            host_writes_per_step: inputs,
            host_reads_per_step: outputs,
            host_digital,
            decoded,
            assumed,
        },
        violations,
    })
}

// ---------------------------------------------------------------- simulator

/// One section running alongside the host loop, tick by tick.
struct Live<'a> {
    bd: &'a BranchDesign,
    si: SectionInstance,
    k_up: usize,
    t: f64,
    y: f64,
    u_prev: f64,
    held: f64,
    pending: VecDeque<(f64, f64)>,
    acc: f64,
    base: f64,
    /// Deposits written since the last tick that took a block, decayed to
    /// now (engine units), and the steps since that block's end.
    pend: f64,
    since: i32,
}

impl<'a> Live<'a> {
    fn new(bd: &'a BranchDesign, si: SectionInstance, t0: f64, adc_bits: u8, conv: bool) -> Self {
        Self {
            bd,
            k_up: bd.steps_per_update.max(1) as usize,
            t: t0,
            y: si.y0(),
            u_prev: si.os,
            held: 0.0,
            pending: VecDeque::new(),
            acc: 0.0,
            base: sf::quantise(si.y0(), adc_bits, conv),
            pend: 0.0,
            since: 0,
            si,
        }
    }

    /// Step `k`'s deposit (engine units). A decimated section is written
    /// once per block, at its last step, with the block's sum.
    fn deposit(
        &mut self,
        k: usize,
        x: f64,
        write_at: f64,
        dac_bits: u8,
        conv: bool,
        cnt: &mut RailCount,
    ) {
        self.acc += x;
        if !(k + 1).is_multiple_of(self.k_up) {
            self.pend = self.pend * self.bd.step_decay_target + x;
            self.since += 1;
            return;
        }
        let v = std::mem::take(&mut self.acc) / self.bd.input_fs;
        cnt.samples += 1;
        if v.abs() > 1.0 {
            cnt.railed += 1;
        }
        self.pending
            .push_back((write_at, sf::quantise(v, dac_bits, conv)));
        self.pend = 0.0;
        self.since = 0;
    }

    /// Run the ticks up to `until`.
    fn advance(
        &mut self,
        until: f64,
        trng: &mut fastrand::Rng,
        cnt: &mut RailCount,
        what: &str,
    ) -> Result<()> {
        while self.t <= until {
            while let Some(&(tw, v)) = self.pending.front() {
                if tw <= self.t {
                    self.held = v;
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
        }
        Ok(())
    }

    /// The host's estimate of the engine state (engine units).
    fn estimate(&self, adc_bits: u8, conv: bool, predict: bool) -> f64 {
        let x = (sf::quantise(self.y, adc_bits, conv) - self.base)
            * self.bd.state_fs
            * self.bd.host_gain_correction;
        if predict && self.k_up > 1 {
            self.bd.step_decay_target.powi(self.since) * x + self.pend
        } else {
            x
        }
    }
}

/// Simulate a design in the host loop, clock by clock. Returns the host's
/// per-step trace (the offset it hands the neuron, the spikes, its offset
/// and rate estimates) and the fraction of samples at a rail.
pub fn simulate(
    d: &AtDesign,
    r: &AtReference,
    s: &AtStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(AtTrace, f64)> {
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
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("at-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("at-timing:{}", s.name)),
    ));
    let (write_t, read_t) = sf::host_times(n, dt, cfg, &mut trng);
    let lat = sf::host_latency_ms(cfg);
    let mut cnt = RailCount::default();
    let mut secs: Vec<Live> = Vec::with_capacity(2);
    for bd in std::iter::once(&d.first).chain(d.second.as_ref()) {
        let si = sf::section_instance(bd, dev, cfg, &mut rng);
        let t0 = sf::first_tick(bd, g.host_sync, lat, dt, &mut trng);
        secs.push(Live::new(bd, si, t0, g.adc_bits, conv));
    }
    let sum = match &d.sum {
        Some(sd) if secs.len() == 2 => {
            let w = [
                sd.realised[0] * sf::cap_mismatch(cfg, dev, &mut rng),
                sd.realised[1] * sf::cap_mismatch(cfg, dev, &mut rng),
            ];
            let os = sf::opamp_offset(cfg, dev, &mut rng);
            let zero = w[0] * secs[0].si.y0() + w[1] * secs[1].si.y0() + os;
            Some((w, os, sf::quantise(zero, g.adc_bits, conv), sd.sum_fs))
        }
        _ => None,
    };
    let coeffs = d.coeffs.unwrap_or([1.0, 0.0]);
    let (d_thr, d_h) = (r.thr_decay, r.homeo_decay);
    let hom = |rate: f64| {
        if r.homeostasis() {
            r.gain * (rate - r.target)
        } else {
            0.0
        }
    };
    let (mut x_est, mut rhat, mut r_dig, mut corr) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    let mut nrn = Neuron::rest(r);
    let mut out = AtTrace::default();
    let names: Vec<String> = secs
        .iter()
        .map(|l| format!("{} on {}", l.bd.branch, s.name))
        .collect();
    for k in 0..n {
        let pre = d_thr * x_est;
        let used = r.clamp(pre);
        let fired = if s.closed_loop() {
            nrn.step(r, s.current[k], used)
        } else {
            s.spikes[k]
        };
        let (_, post) = r.transition(pre, fired);
        let sp = if fired { 1.0 } else { 0.0 };
        let thr_step = if g.clamp_correct {
            post - pre
        } else {
            r.increment * sp
        };
        let w = write_t[k];
        match g.arch {
            Arch::Cascade => {
                secs[0].deposit(k, thr_step + hom(rhat), w, g.dac_bits, conv, &mut cnt);
                secs[1].deposit(k, (1.0 - d_h) * sp, w, g.dac_bits, conv, &mut cnt);
            }
            Arch::Split => {
                r_dig = d_h * r_dig + (1.0 - d_h) * sp;
                secs[0].deposit(k, thr_step + hom(r_dig), w, g.dac_bits, conv, &mut cnt);
            }
            Arch::Parallel | Arch::ParallelAnalogue => {
                secs[0].deposit(k, sp, w, g.dac_bits, conv, &mut cnt);
                secs[1].deposit(k, sp, w, g.dac_bits, conv, &mut cnt);
                if g.clamp_correct {
                    corr = d_thr * corr + (post - pre - r.increment * sp);
                }
            }
        }
        for (sec, name) in secs.iter_mut().zip(&names) {
            sec.advance(read_t[k], &mut trng, &mut cnt, name)?;
        }
        x_est = match g.arch {
            Arch::Cascade => {
                rhat = secs[1].estimate(g.adc_bits, conv, g.predict);
                secs[0].estimate(g.adc_bits, conv, g.predict)
            }
            Arch::Split => secs[0].estimate(g.adc_bits, conv, g.predict),
            Arch::Parallel => {
                coeffs[0] * secs[0].estimate(g.adc_bits, conv, g.predict)
                    + coeffs[1] * secs[1].estimate(g.adc_bits, conv, g.predict)
                    + r.gamma(k)
                    + corr
            }
            Arch::ParallelAnalogue => {
                let (wt, os, base, sum_fs) = sum.ok_or_else(|| {
                    AmesError::invalid("analogue-sum design has no summing stage")
                })?;
                let mut v = wt[0] * secs[0].y + wt[1] * secs[1].y + os;
                cnt.samples += 1;
                if v.abs() >= 1.0 {
                    cnt.railed += 1;
                    v = v.clamp(-1.0, 1.0);
                }
                (sf::quantise(v, g.adc_bits, conv) - base) * sum_fs + r.gamma(k) + corr
            }
        };
        out.used.push(used);
        out.spikes.push(fired);
        out.clamped.push(r.clamps(pre, fired));
        out.thr.push(x_est);
        out.rate
            .push(if g.arch == Arch::Split { r_dig } else { rhat });
    }
    Ok((out, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

/// All PROPOSED (5 % unless noted).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtThresholds {
    /// Functional: per-step RMS error of the offset the neuron sees, over
    /// the engine's range on that stimulus (floored at a tenth of the
    /// increment), worst open-loop stimulus.
    pub max_nrmse: f64,
    /// Increment kernel after an isolated spike: peak and decay time
    /// constant (relative).
    pub max_peak_err: f64,
    pub max_tau_err: f64,
    /// Set-point (late mean offset) at each constant rate, over the span of
    /// the engine's set-points.
    pub max_setpoint_err: f64,
    /// Fraction of steps on which the transition clamps the offset
    /// (absolute difference).
    pub max_clamp_occ: f64,
    /// Closed loop: RMS of the 500 ms window rates over the engine's mean
    /// rate (floored at 1 Hz); adaptation ratio (late / early rate in each
    /// current step, relative); late rate (relative, floored at 1 Hz).
    pub max_cl_rate_err: f64,
    pub max_cl_adapt_err: f64,
    pub max_cl_setpoint_err: f64,
}

impl Default for AtThresholds {
    fn default() -> Self {
        Self {
            max_nrmse: 0.05,
            max_peak_err: 0.05,
            max_tau_err: 0.05,
            max_setpoint_err: 0.05,
            max_clamp_occ: 0.05,
            max_cl_rate_err: 0.05,
            max_cl_adapt_err: 0.05,
            max_cl_setpoint_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AtMetrics {
    pub nrmse_mean: f64,
    pub nrmse_max: f64,
    pub peak_err: f64,
    pub inc_tau_err: f64,
    pub setpoint_err: f64,
    /// `None` without homeostasis (gain 0).
    pub homeo_tau_err: Option<f64>,
    pub clamp_occ_err: f64,
    /// Largest engine clamp occupancy on the suite (reported).
    pub clamp_occ_engine: f64,
    pub cl_rate_err: f64,
    pub cl_adapt_err: f64,
    pub cl_setpoint_err: f64,
    /// Mean engine closed-loop rate (Hz, reported).
    pub cl_rate_engine_hz: f64,
    pub saturation: f64,
    pub per_stimulus: Vec<(String, f64)>,
}

impl AtMetrics {
    pub fn functional(&self, th: &AtThresholds) -> bool {
        self.nrmse_max <= th.max_nrmse
    }

    pub fn worst_ratio(&self, th: &AtThresholds) -> f64 {
        [
            self.nrmse_max / th.max_nrmse,
            self.peak_err / th.max_peak_err,
            self.inc_tau_err / th.max_tau_err,
            self.setpoint_err / th.max_setpoint_err,
            self.homeo_tau_err.unwrap_or(0.0) / th.max_tau_err,
            self.clamp_occ_err / th.max_clamp_occ,
            self.cl_rate_err / th.max_cl_rate_err,
            self.cl_adapt_err / th.max_cl_adapt_err,
            self.cl_setpoint_err / th.max_cl_setpoint_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn biological(&self, th: &AtThresholds) -> bool {
        self.peak_err <= th.max_peak_err
            && self.inc_tau_err <= th.max_tau_err
            && self.setpoint_err <= th.max_setpoint_err
            && self.homeo_tau_err.is_none_or(|e| e <= th.max_tau_err)
            && self.clamp_occ_err <= th.max_clamp_occ
            && self.cl_rate_err <= th.max_cl_rate_err
            && self.cl_adapt_err <= th.max_cl_adapt_err
            && self.cl_setpoint_err <= th.max_cl_setpoint_err
    }
}

fn range(x: &[f64]) -> f64 {
    x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - x.iter().cloned().fold(f64::INFINITY, f64::min)
}

fn mean(x: &[f64]) -> f64 {
    x.iter().sum::<f64>() / x.len().max(1) as f64
}

fn tau_err(c: &[f64], e: &[f64], dt: f64) -> f64 {
    match (sf::fit_tau(c, dt), sf::fit_tau(e, dt)) {
        (Some(tc), Some(te)) => (tc / te - 1.0).abs(),
        _ => f64::INFINITY,
    }
}

fn occupancy(tr: &AtTrace) -> f64 {
    tr.clamped.iter().filter(|&&c| c).count() as f64 / tr.clamped.len().max(1) as f64
}

/// Instantaneous rate (Hz) from the inter-spike interval each step falls
/// in; 0 before the first and after the last spike. Continuous in the
/// spike times, unlike spike counts in a window.
pub fn isi_rate(spikes: &[bool], dt_ms: f64) -> Vec<f64> {
    let idx: Vec<usize> = (0..spikes.len()).filter(|&k| spikes[k]).collect();
    let mut rate = vec![0.0; spikes.len()];
    for w in idx.windows(2) {
        let hz = 1000.0 / ((w[1] - w[0]) as f64 * dt_ms);
        for x in &mut rate[w[0]..w[1]] {
            *x = hz;
        }
    }
    rate
}

/// The increment kernel: the mean offset after each event minus the offset
/// at the event, both taken against `base`, the same system's trace on the
/// stimulus with its spikes removed. Without the baseline the homeostatic
/// drift between spikes (the rate sits below target, so the offset relaxes
/// towards -gain x target x tau_thr) enters the kernel; at slow time
/// constants it carries the tail through zero and the log-linear tau fit
/// then swings by hundreds of percent on 0.02 differences, even for the
/// engine against itself on another seed. Below the clamp the threshold and
/// rate are linear in the spikes, so the difference is the spike's own
/// response.
fn kernel(used: &[f64], base: &[f64], events: &[usize], w: usize) -> Vec<f64> {
    let mut k = vec![0.0; w];
    let mut c = 0usize;
    for &e in events {
        if e + 1 + w > used.len() || e + 1 + w > base.len() {
            continue;
        }
        let at = used[e] - base[e];
        for i in 0..w {
            k[i] += used[e + 1 + i] - base[e + 1 + i] - at;
        }
        c += 1;
    }
    for v in &mut k {
        *v /= c.max(1) as f64;
    }
    k
}

/// Closed-loop errors of a spike train against the engine's on a drive
/// stimulus: window rate, adaptation ratio and late rate (as in
/// [`AtThresholds`]), and the engine's mean rate (Hz).
fn closed_loop_errors(r: &AtReference, s: &AtStimulus, c: &[bool], e: &[bool]) -> [f64; 4] {
    let rc = isi_rate(c, r.dt_ms);
    let re = isi_rate(e, r.dt_ms);
    let win = steps(500.0, r.dt_ms);
    let wc: Vec<f64> = rc.chunks(win).map(mean).collect();
    let we: Vec<f64> = re.chunks(win).map(mean).collect();
    let me = mean(&we);
    let rate = sf::rms(&wc, &we) / me.max(1.0);
    let (mut adapt, mut setpoint) = (0.0f64, 0.0f64);
    for &(a, b, _) in &s.segments {
        let early = (a + steps(300.0, r.dt_ms)).min(b);
        let late = b - (b - a) * 3 / 10;
        let (ec, ee) = (mean(&rc[a..early]), mean(&re[a..early]));
        let (lc, le) = (mean(&rc[late..b]), mean(&re[late..b]));
        setpoint = setpoint.max((lc - le).abs() / le.max(1.0));
        if ee >= 1.0 && le >= 1.0 {
            let err = if ec > 0.0 {
                ((lc / ec) / (le / ee) - 1.0).abs()
            } else {
                1.0
            };
            adapt = adapt.max(err);
        }
    }
    [rate, adapt, setpoint, me]
}

/// The engine's own closed loop with `eps` added to the offset the neuron
/// uses each step.
pub fn engine_perturbed(r: &AtReference, s: &AtStimulus, eps: f64) -> AtTrace {
    let mut st = ThrState::default();
    let mut nrn = Neuron::rest(r);
    let mut tr = AtTrace::default();
    for k in 0..s.len() {
        let used = st.decay(r);
        let fired = if s.closed_loop() {
            nrn.step(r, s.current[k], used + eps)
        } else {
            s.spikes[k]
        };
        tr.clamped.push(r.clamps(st.thr, fired));
        st.commit(r, fired);
        tr.used.push(used);
        tr.spikes.push(fired);
        tr.thr.push(st.thr);
        tr.rate.push(st.rate);
    }
    tr
}

/// How far the closed-loop metrics move when the engine's offset is
/// perturbed by `eps` alone: the floor below which a design's closed-loop
/// errors cannot be told from spike-timing sensitivity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClosedLoopFloor {
    pub eps: f64,
    pub rate_err: f64,
    pub adapt_err: f64,
    pub setpoint_err: f64,
}

pub fn closed_loop_floor(r: &AtReference, stims: &[AtStimulus], eps: f64) -> ClosedLoopFloor {
    let mut f = ClosedLoopFloor {
        eps,
        rate_err: 0.0,
        adapt_err: 0.0,
        setpoint_err: 0.0,
    };
    for s in stims.iter().filter(|s| s.closed_loop()) {
        let e = engine(r, s);
        let p = engine_perturbed(r, s, eps);
        let [a, b, c, _] = closed_loop_errors(r, s, &p.spikes, &e.spikes);
        f.rate_err = f.rate_err.max(a);
        f.adapt_err = f.adapt_err.max(b);
        f.setpoint_err = f.setpoint_err.max(c);
    }
    f
}

/// Score a design on a suite.
pub fn evaluate(
    d: &AtDesign,
    r: &AtReference,
    stims: &[AtStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<AtMetrics> {
    metrics_with(r, stims, &mut |s| simulate(d, r, s, dev, cfg))
}

/// Score a source of traces (a design of any device family) on a suite;
/// `run` is also called on the isolated stimulus with its spikes removed.
pub fn metrics_with(
    r: &AtReference,
    stims: &[AtStimulus],
    run: &mut dyn FnMut(&AtStimulus) -> Result<(AtTrace, f64)>,
) -> Result<AtMetrics> {
    let mut m = AtMetrics::default();
    let mut nrmse = Vec::new();
    let mut homeo: Option<f64> = None;
    let mut cl_rates = Vec::new();
    for s in stims {
        let e = engine(r, s);
        let (c, sat) = run(s)?;
        m.saturation = m.saturation.max(sat);
        let oe = occupancy(&e);
        m.clamp_occ_engine = m.clamp_occ_engine.max(oe);
        m.clamp_occ_err = m.clamp_occ_err.max((occupancy(&c) - oe).abs());
        if s.closed_loop() {
            let [rate, adapt, setpoint, me] = closed_loop_errors(r, s, &c.spikes, &e.spikes);
            cl_rates.push(me);
            m.cl_rate_err = m.cl_rate_err.max(rate);
            m.cl_adapt_err = m.cl_adapt_err.max(adapt);
            m.cl_setpoint_err = m.cl_setpoint_err.max(setpoint);
            continue;
        }
        let norm = range(&e.used).max(0.1 * r.increment.abs().max(0.05));
        let x = sf::rms(&c.used, &e.used) / norm;
        nrmse.push(x);
        m.per_stimulus.push((s.name.clone(), x));
        match &s.kind {
            AtKind::Isolated if r.increment.abs() > 1e-9 => {
                let quiet = AtStimulus {
                    spikes: vec![false; s.spikes.len()],
                    ..s.clone()
                };
                let (c0, _) = run(&quiet)?;
                let e0 = engine(r, &quiet);
                let kc = kernel(&c.used, &c0.used, &s.events, s.window);
                let ke = kernel(&e.used, &e0.used, &s.events, s.window);
                m.peak_err = m.peak_err.max((sf::peak(&kc) / sf::peak(&ke) - 1.0).abs());
                m.inc_tau_err = m.inc_tau_err.max(tau_err(&kc, &ke, r.dt_ms));
            }
            AtKind::Constant { .. } => {
                let tail = |x: &[f64], a: usize, b: usize| mean(&x[b - (b - a) * 3 / 10..b]);
                let me: Vec<f64> = s
                    .segments
                    .iter()
                    .map(|&(a, b, _)| tail(&e.used, a, b))
                    .collect();
                let mc: Vec<f64> = s
                    .segments
                    .iter()
                    .map(|&(a, b, _)| tail(&c.used, a, b))
                    .collect();
                let span = range(&me).max(0.1 * r.increment.abs().max(0.05));
                for (x, y) in mc.iter().zip(&me) {
                    m.setpoint_err = m.setpoint_err.max((x - y).abs() / span);
                }
            }
            AtKind::RateStep { .. } if r.homeostasis() => {
                let start = s.events[0] + steps(5.0 * r.thr_tau_ms, r.dt_ms);
                let rest = r.used_at_rest();
                let z = |x: &[f64]| -> Vec<f64> {
                    x[start.min(x.len())..].iter().map(|v| v - rest).collect()
                };
                let t = tau_err(&z(&c.used), &z(&e.used), r.dt_ms);
                homeo = Some(homeo.map_or(t, |h: f64| h.max(t)));
            }
            _ => {}
        }
    }
    m.nrmse_mean = mean(&nrmse);
    m.nrmse_max = nrmse.iter().cloned().fold(0.0, f64::max);
    m.homeo_tau_err = homeo;
    m.cl_rate_engine_hz = mean(&cl_rates);
    Ok(m)
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtCandidate {
    pub name: String,
    pub description: String,
    pub design: AtDesign,
    pub train: AtMetrics,
    pub heldout: Vec<AtMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtReport {
    pub schema: u32,
    pub status: String,
    pub reference: AtReference,
    pub device: String,
    pub thresholds: AtThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: AtScales,
    /// Closed-loop errors of the engine against itself with the offset
    /// perturbed (reported, held-out suite).
    pub closed_loop_floor: Vec<ClosedLoopFloor>,
    pub candidates: Vec<AtCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
}

impl Default for AtExperimentConfig {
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
/// A tuning candidate that fails the functional verdict on any tuning
/// instance ranks after every one that passes, so the descent never trades
/// the functional verdict for a lower worst ratio.
use crate::kernel_synaptic_filter::FUNCTIONAL_FAIL_RANK;
const TUNE_INSTANCES: u64 = 8;
const TUNE_PASSES: usize = 3;

/// The candidate classes compared, each tuned on the training suite only.
fn classes() -> Vec<(&'static str, &'static str, AtGenome)> {
    let base = |arch, cc, dac, adc, sync| AtGenome {
        arch,
        clamp_correct: cc,
        predict: true,
        thr_m: 1.0,
        rate_m: if sync { 0.125 } else { 1.0 },
        headroom: 1.5,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: sync,
    };
    use Arch::*;
    vec![
        (
            "cascade/12-bit",
            "rate and threshold sections, the host carries the rate into the threshold deposit; 12-bit converters (ASSUMED external), free-running host writes",
            base(Cascade, false, 12, 12, false),
        ),
        (
            "cascade/12-bit/synced",
            "as cascade/12-bit with host writes phase-locked to the CAB clocks (ASSUMED)",
            base(Cascade, false, 12, 12, true),
        ),
        (
            "cascade/16-bit/synced",
            "as above with 16-bit converters (ASSUMED)",
            base(Cascade, false, 16, 16, true),
        ),
        (
            "cascade/clamp/12-bit/synced",
            "cascade with the engine's clamp deposited into the threshold section by the host, one step late",
            base(Cascade, true, 12, 12, true),
        ),
        (
            "cascade/clamp/16-bit/synced",
            "as above with 16-bit converters (ASSUMED)",
            base(Cascade, true, 16, 16, true),
        ),
        (
            "cascade/clamp/16-bit/synced/no-predict",
            "as above without the host's between-tick prediction of decimated sections",
            AtGenome {
                predict: false,
                ..base(Cascade, true, 16, 16, true)
            },
        ),
        (
            "parallel/host-sum/12-bit/synced",
            "fast and slow sections on the spikes, combined by partial fractions on the host (exact while unclamped); 12-bit converters",
            base(Parallel, false, 12, 12, true),
        ),
        (
            "parallel/host-sum/16-bit/synced",
            "as above with 16-bit converters (ASSUMED)",
            base(Parallel, false, 16, 16, true),
        ),
        (
            "parallel/clamp/12-bit/synced",
            "parallel/host-sum with the clamp as a digital leaky correction on the host; 12-bit converters",
            base(Parallel, true, 12, 12, true),
        ),
        (
            "parallel/clamp/8-16-bit/synced",
            "as above with 8-bit input DACs (the inputs carry only spike counts) and 16-bit ADCs",
            base(Parallel, true, 8, 16, true),
        ),
        (
            "parallel/clamp/16-bit/synced",
            "parallel/host-sum with the clamp as a digital leaky correction on the host",
            base(Parallel, true, 16, 16, true),
        ),
        (
            "parallel/analogue-sum/16-bit/synced",
            "fast and slow sections summed by a SumInv stage (ASSUMED, not decoded), one 16-bit readout",
            base(ParallelAnalogue, false, 16, 16, true),
        ),
        (
            "parallel/analogue-sum/clamp/16-bit/synced",
            "as above with the clamp as a digital correction on the host",
            base(ParallelAnalogue, true, 16, 16, true),
        ),
        (
            "parallel/analogue-sum/clamp/8-16-bit/synced",
            "as above with 8-bit input DACs (spike counts only) and one 16-bit ADC",
            base(ParallelAnalogue, true, 8, 16, true),
        ),
        (
            "split/12-bit",
            "threshold section only, rate EMA on the host; 12-bit converters, free-running host writes",
            base(Split, false, 12, 12, false),
        ),
        (
            "split/clamp/12-bit",
            "as split/12-bit with the clamp deposited by the host",
            base(Split, true, 12, 12, false),
        ),
        (
            "split/clamp/12-bit/synced",
            "as split/clamp/12-bit with phase-locked host writes (ASSUMED)",
            base(Split, true, 12, 12, true),
        ),
        (
            "split/clamp/16-bit/synced",
            "as above with 16-bit converters (ASSUMED)",
            base(Split, true, 16, 16, true),
        ),
        (
            "split/clamp/16-12-bit/synced",
            "16-bit input DAC (the deposit mixes 0.5 increments with ~1e-3 homeostatic terms) and a 12-bit ADC",
            base(Split, true, 16, 12, true),
        ),
        (
            "split/clamp/12-16-bit/synced",
            "12-bit input DAC and a 16-bit ADC: which converter the homeostasis needs",
            base(Split, true, 12, 16, true),
        ),
    ]
}

/// Coordinate descent on the training suite: each section's clock and the
/// headroom, chosen to minimise the worst metric-to-threshold ratio over
/// tuning instances drawn from the training namespace. A functional failure
/// on any instance ranks after every functional pass; a design with
/// violations scores 1e6 plus their number.
fn tune(
    r: &AtReference,
    g0: &AtGenome,
    train: &[AtStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<AtGenome> {
    let sc = scales(r, train);
    let th = AtThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("at-tune") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &AtGenome| -> Result<f64> {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(1.0e6 + d.violations.len() as f64);
        }
        let mut w = 0.0f64;
        let mut functional = true;
        for c in &cfgs {
            let m = evaluate(&d, r, train, dev, c)?;
            functional &= m.functional(&th);
            w = w.max(m.worst_ratio(&th));
        }
        Ok(if functional {
            w
        } else {
            FUNCTIONAL_FAIL_RANK + w
        })
    };
    let pick = |gs: Vec<AtGenome>, best: (f64, AtGenome)| -> Result<(f64, AtGenome)> {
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
        let b = best.1.clone();
        best = pick(
            sf::M_OPTIONS
                .iter()
                .filter(|&&m| m != b.thr_m)
                .map(|&m| AtGenome {
                    thr_m: m,
                    ..b.clone()
                })
                .collect(),
            best,
        )?;
        if best.1.arch != Arch::Split {
            let b = best.1.clone();
            best = pick(
                sf::M_OPTIONS
                    .iter()
                    .filter(|&&m| m != b.rate_m)
                    .map(|&m| AtGenome {
                        rate_m: m,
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
                .map(|&h| AtGenome {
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
    cfg: &AtExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<AtReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = AtReference::from_bio(bio, dt_ms)?;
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
    let th = AtThresholds::default();
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("at-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("at-heldout-device") ^ i))
        .collect();
    let sc = scales(&r, &train);
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let g = tune(&r, &g0, &train, dev, &tune_cfg, cfg.threads)?;
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let train_m = evaluate(&design, &r, &train, dev, &tune_cfg)?;
        let held: Vec<AtMetrics> = sf::par_map(&seeds, cfg.threads, |&s| {
            evaluate(
                &design,
                &r,
                &heldout,
                dev,
                &SfSimConfig {
                    host_jitter_us: cfg.host_jitter_us,
                    host_latency_us: cfg.host_latency_us,
                    ..SfSimConfig::device(s)
                },
            )
        })?;
        let ok = design.violations.is_empty();
        let functional_pass = held.iter().filter(|m| ok && m.functional(&th)).count();
        let biological_pass = held.iter().filter(|m| ok && m.biological(&th)).count();
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}, violations {v}",
            n = seeds.len(),
            v = design.violations.len()
        ));
        candidates.push(AtCandidate {
            name: name.into(),
            description: description.into(),
            design,
            train: train_m,
            heldout: held,
            functional_pass,
            biological_pass,
        });
    }
    let floor: Vec<ClosedLoopFloor> = [1e-6, 1e-4, 1e-2]
        .iter()
        .map(|&eps| closed_loop_floor(&r, &heldout, eps))
        .collect();
    Ok(AtReport {
        schema: AT_SCHEMA,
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
            "the host reads each section at the end of the step and hands the neuron clamp(d_thr x) at the next (the engine's own order: no extra latency); the cascade's threshold deposit uses the rate read one step earlier".into(),
            "SumInv (analogue-sum) is in no decoded design (ASSUMED layout)".into(),
            "the reference transcribes the Runner's decay, izh_transition and record phases; the closed-loop neuron transcribes neuron_kernels::integrate".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        closed_loop_floor: floor,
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

/// Markdown summary of a report.
pub fn summary(rep: &AtReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# Adaptive threshold and rate homeostasis on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: the Runner's decay, `izh_transition` and record phases at dt = {} ms, threshold tau {} ms, increment {}, clamp [{}, {}], homeostasis tau {} ms, gain {}, target {} Hz; closed loop with the Izhikevich neuron (a {}, b {}, c {}, d {}). Device: {}. Held-out verdicts over {n} device instances. All metrics are PROPOSED.\n\n",
        r.dt_ms,
        r.thr_tau_ms,
        r.increment,
        r.thr_min,
        r.thr_max,
        r.homeo_tau_ms,
        r.gain,
        r.target_hz,
        r.izh.recovery_time_constant_a,
        r.izh.recovery_sensitivity_b,
        r.izh.membrane_reset_potential_c,
        r.izh.recovery_increment_d,
        rep.device
    ));
    s.push_str("| Design | Clocks (Hz) | Functional | Biological | Worst ratio | Offset NRMSE max | Kernel peak | Kernel tau | Set-point | Homeo tau | Clamp occ. | CL rate | CL adapt | CL late rate | Per chip | Violations |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let worst = |f: &dyn Fn(&AtMetrics) -> f64| c.heldout.iter().map(f).fold(0.0, f64::max);
        let homeo = c
            .heldout
            .iter()
            .filter_map(|m| m.homeo_tau_err)
            .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |y| y.max(x))));
        let d = &c.design;
        let clocks: Vec<String> = std::iter::once(&d.first)
            .chain(d.second.as_ref())
            .map(|b| format!("{:.1}", b.f_clk_hz))
            .collect();
        let ratio = if d.violations.is_empty() {
            format!("{:.2}", worst(&|m| m.worst_ratio(th)))
        } else {
            "n/a".into()
        };
        s.push_str(&format!(
            "| {} | {} | {}/{n} | {}/{n} | {} | {} | {} | {} | {} | {} | {:.3} | {} | {} | {} | {} ({}) | {} |\n",
            c.name,
            clocks.join(" / "),
            c.functional_pass,
            c.biological_pass,
            ratio,
            pct(worst(&|m| m.nrmse_max)),
            pct(worst(&|m| m.peak_err)),
            pct(worst(&|m| m.inc_tau_err)),
            pct(worst(&|m| m.setpoint_err)),
            homeo.map_or("n/a".into(), pct),
            worst(&|m| m.clamp_occ_err),
            pct(worst(&|m| m.cl_rate_err)),
            pct(worst(&|m| m.cl_adapt_err)),
            pct(worst(&|m| m.cl_setpoint_err)),
            d.resources.per_chip,
            d.resources.limited_by,
            d.violations.len()
        ));
    }
    let eng_occ = rep
        .candidates
        .first()
        .map(|c| {
            c.heldout
                .iter()
                .map(|m| m.clamp_occ_engine)
                .fold(0.0, f64::max)
        })
        .unwrap_or(0.0);
    let eng_rate = rep
        .candidates
        .first()
        .and_then(|c| c.heldout.first())
        .map(|m| m.cl_rate_engine_hz)
        .unwrap_or(0.0);
    s.push_str(&format!(
        "\nThresholds (PROPOSED): functional offset NRMSE <= {:.0} %; biological kernel peak and tau <= {:.0} %, set-point <= {:.0} % of the set-point span, homeostatic tau <= {:.0} %, clamp occupancy <= {:.2}, closed-loop window rate, adaptation and late rate <= {:.0} %. A design with a violation passes nothing. The engine sits at a clamp bound on up to {:.1} % of the steps of a held-out stimulus; its closed-loop neuron fires at {:.1} Hz on average.\n\n",
        100.0 * th.max_nrmse,
        100.0 * th.max_peak_err,
        100.0 * th.max_setpoint_err,
        100.0 * th.max_tau_err,
        th.max_clamp_occ,
        100.0 * th.max_cl_rate_err,
        100.0 * eng_occ,
        eng_rate
    ));
    s.push_str("Closed-loop floor (the engine against itself with eps added to the offset its neuron uses, held-out drive):\n\n| eps | Window rate | Adaptation | Late rate |\n|---|---|---|---|\n");
    for f in &rep.closed_loop_floor {
        s.push_str(&format!(
            "| {:e} | {} | {} | {} |\n",
            f.eps,
            pct(f.rate_err),
            pct(f.adapt_err),
            pct(f.setpoint_err)
        ));
    }
    s.push('\n');
    s.push_str("## Codes\n\n| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | other |\n|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let d = &c.design;
        for (i, b) in std::iter::once(&d.first)
            .chain(d.second.as_ref())
            .enumerate()
        {
            let mut other = Vec::new();
            if let Some(cf) = d.coeffs {
                other.push(format!("coefficient {:.5}", cf[i]));
            }
            if let Some(sd) = &d.sum {
                other.push(format!("sum weight {:.4}", sd.realised[i]));
            }
            s.push_str(&format!(
                "| {} | {} | {:.2} | {}/{} | {} | {} | {} | {} | {:.6} / {:.6} | {:.1} | {} | {} |\n",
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
                other.join("; ")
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

    fn reference() -> AtReference {
        AtReference::from_bio(&AarnnBioParams::default(), 1.0).unwrap()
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

    fn genome(arch: Arch, cc: bool) -> AtGenome {
        AtGenome {
            arch,
            clamp_correct: cc,
            predict: true,
            thr_m: 1.0,
            rate_m: 0.125,
            headroom: 1.5,
            dac_bits: 16,
            adc_bits: 16,
            host_sync: true,
        }
    }

    fn spikes(name: &str, train: Vec<bool>) -> AtStimulus {
        AtStimulus::open(name, Split::HeldOut, AtKind::Burst, train)
    }

    #[test]
    fn the_reference_matches_hand_cases() {
        let r = reference();
        let (dt, dh) = ((-1.0f64 / 200.0).exp(), (-1.0f64 / 2000.0).exp());
        assert!((r.thr_decay - dt).abs() < 1e-15 && (r.homeo_decay - dh).abs() < 1e-15);
        assert!((r.target - 0.003).abs() < 1e-15);
        // One spike at rest, then silence.
        let e = engine(&r, &spikes("one", vec![true, false, false]));
        let x0 = 0.5 + 0.25 * ((1.0 - dh) - 0.003);
        assert_eq!(e.used[0], 0.0);
        assert!((e.thr[0] - x0).abs() < 1e-15, "{}", e.thr[0]);
        let r1 = dh * (1.0 - dh);
        let x1 = dt * x0 + 0.25 * (r1 - 0.003);
        assert!((e.used[1] - dt * x0).abs() < 1e-15);
        assert!((e.thr[1] - x1).abs() < 1e-15 && (e.rate[1] - r1).abs() < 1e-15);
        // The increment is added to the unclamped decayed offset, then
        // clamped: without homeostasis a run of spikes pins it at the top.
        let r0 = AtReference::from_bio(
            &AarnnBioParams {
                homeostasis_gain: 0.0,
                ..AarnnBioParams::default()
            },
            1.0,
        )
        .unwrap();
        let e = engine(&r0, &spikes("run", vec![true; 40]));
        assert_eq!(*e.thr.last().unwrap(), 5.0);
        assert!((e.used.last().unwrap() - 5.0 * dt).abs() < 1e-12);
        assert_eq!(e.rate.last(), Some(&0.0), "no record phase without gain");
        // A large gain in silence drives the offset to the lower clamp; the
        // record phase can leave the stored state just below it.
        let rg = AtReference::from_bio(
            &AarnnBioParams {
                homeostasis_gain: 5.0,
                ..AarnnBioParams::default()
            },
            1.0,
        )
        .unwrap();
        let e = engine(&rg, &spikes("quiet", vec![false; 3000]));
        assert_eq!(*e.used.last().unwrap(), -2.0);
        assert!((e.thr.last().unwrap() - (-2.0 - 5.0 * 0.003)).abs() < 1e-12);
        // Partial fractions reproduce the unclamped kernel.
        let [a, b] = r.parallel_coeffs().unwrap();
        let (mut fa, mut sb, mut xl) = (0.0, 0.0, 0.0);
        let (mut rate, mut ok) = (0.0, true);
        for k in 0..500 {
            let sp = if k % 37 == 0 { 1.0 } else { 0.0 };
            rate = dh * rate + (1.0 - dh) * sp;
            xl = dt * xl + 0.5 * sp + 0.25 * (rate - 0.003);
            fa = dt * fa + sp;
            sb = dh * sb + sp;
            ok &= (a * fa + b * sb + r.gamma(k) - xl).abs() < 1e-12;
        }
        assert!(ok);
    }

    #[test]
    fn the_closed_loop_neuron_fires_adapts_and_is_deterministic() {
        let r = reference();
        let s = suite(&r, Split::Train, 3)
            .into_iter()
            .find(|s| s.closed_loop())
            .unwrap();
        let e = engine(&r, &s);
        assert_eq!(e, engine(&r, &s));
        let rate = isi_rate(&e.spikes, r.dt_ms);
        let (a, b, _) = s.segments[1];
        let early = mean(&rate[a..a + 300]);
        let late = mean(&rate[b - 1000..b]);
        assert!(early > late && late > 1.0, "early {early} late {late}");
        let dev = An231e04::pika_measured().model;
        let sc = scales(&r, &suite(&r, Split::Train, 3));
        let d = synthesize(&r, &genome(Arch::Cascade, true), &sc, &dev, 20.0).unwrap();
        let cfg = SfSimConfig::device(7);
        let x = simulate(&d, &r, &s, &dev, &cfg).unwrap();
        assert_eq!(x, simulate(&d, &r, &s, &dev, &cfg).unwrap());
        assert!(x.0.spikes.iter().any(|&f| f));
    }

    #[test]
    fn an_ideal_design_tracks_the_engine() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let held: Vec<AtStimulus> = suite(&r, Split::HeldOut, 3)
            .into_iter()
            .filter(|s| !s.closed_loop())
            .collect();
        // One tick per step (a 200 ms pole is out of the codes' reach at 2
        // or more): the bilinear section shows half of a step's deposit at
        // the step's end and the rest on the next tick, a one-step lag of
        // half the increment (about 1 % NRMSE on isolated spikes).
        for g in [
            genome(Arch::Cascade, true),
            genome(Arch::Split, true),
            genome(Arch::Parallel, true),
        ] {
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(d.violations.is_empty(), "{:?}: {:?}", g.arch, d.violations);
            let m = evaluate(&d, &r, &held, &dev, &ideal()).unwrap();
            let bio = [
                m.peak_err,
                m.inc_tau_err,
                m.setpoint_err,
                m.homeo_tau_err.unwrap_or(1.0),
                m.clamp_occ_err,
            ];
            assert!(
                m.nrmse_max < 0.02 && bio.iter().all(|&x| x < 0.01),
                "{:?}: {m:?}",
                g.arch
            );
        }
        // Without the clamp the state runs past the bound on bursts: the
        // unclamped parallel design tracks everything else.
        let d = synthesize(&r, &genome(Arch::Parallel, false), &sc, &dev, 20.0).unwrap();
        let m = evaluate(&d, &r, &held, &dev, &ideal()).unwrap();
        for (name, x) in &m.per_stimulus {
            assert_eq!(name.starts_with("burst"), *x > 0.05, "{name}: {x}");
        }
        assert!(m.clamp_occ_err > 0.05, "{m:?}");
    }

    #[test]
    fn a_two_second_homeostasis_section_needs_eight_steps_a_tick() {
        // tau 2 s: one tick every 6 steps leaves 1 - d^6 below the codes'
        // reach (Cout 1, Cint 255 with the leak); every 8 steps (125 Hz) or
        // slower holds it. Without phase-locked writes no decimated clock
        // is allowed, so the free-running cascade cannot hold it at all.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let sc = scales(&r, &suite(&r, Split::Train, 3));
        for m in sf::M_OPTIONS {
            let g = AtGenome {
                rate_m: m,
                ..genome(Arch::Cascade, false)
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            let fails = d.violations.iter().any(|v| v.starts_with("rate"));
            assert_eq!(fails, m > 0.125 + 1e-9, "m {m}: {:?}", d.violations);
            let free = synthesize(
                &r,
                &AtGenome {
                    host_sync: false,
                    ..g
                },
                &sc,
                &dev,
                20.0,
            )
            .unwrap();
            assert!(
                free.violations.iter().any(|v| v.starts_with("rate")),
                "m {m}"
            );
        }
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        assert_eq!(a, suite(&r, Split::Train, 5));
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(
                h.iter()
                    .all(|y| y.name != x.name && (y.spikes != x.spikes || y.current != x.current))
            );
            assert!(x.len() <= MAX_STEPS);
        }
        assert!(h.iter().any(|s| s.closed_loop()));
        // The held-out bursts reach the clamp.
        let b = h.iter().find(|s| s.kind == AtKind::Burst).unwrap();
        assert!(occupancy(&engine(&r, b)) > 0.01);
    }
}
