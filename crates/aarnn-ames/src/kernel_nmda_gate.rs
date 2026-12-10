// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! NMDA voltage-gate kernel synthesis (`ames kernel nmda-gate`).
//!
//! The Runner's synaptic filter (`aarnn::dynamics::apply_synaptic_filter`)
//! scales each NMDA deposit by a sigmoid of the membrane potential,
//! `1 / (1 + exp(-s (V + 40)))`, evaluated at the step the deposit is made.
//! A deposit made at rest stays small however the membrane moves afterwards.
//! This module takes the NMDA branch on its own and asks two questions.
//!
//! - **Engine form.** Which realisation of the gated branch reproduces the
//!   engine on the AN231E04: the gate computed by the host, the chip's
//!   lookup table with a multiplier, a clipped-linear (PWL) stage, a
//!   comparator, or no gate (the reduced kernel)?
//! - **Biological form.** In neurons the Mg2+ block multiplies the NMDA
//!   conductance continuously, and the current carries the driving force:
//!   `I = g(t) B(V) (E - V)`, with Jahr and Stevens' (1990)
//!   `B(V) = 1 / (1 + [Mg] / 3.57 exp(-0.062 V))`. How far is the engine's
//!   form from that, and can the chip carry the biological form (the
//!   conductance in a section, `B(V) (E - V)` in the lookup table, a
//!   multiplier on the section's output)?
//!
//! The conductance in both forms decays with the engine's NMDA time constant
//! and takes the engine's deposits, so the comparison isolates the gate.
//! Every figure is SIMULATED and every metric is PROPOSED. The engine kernel
//! is not changed here: the biological form is reported for the user to
//! decide.

use ndarray::Array1;
use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::{
    NmdaGate, SynapticDriveParams, apply_synaptic_filter, precalculate_decays,
};
use aarnn_rust::config::AarnnBioParams;

use crate::electrophysiology_model::nmda_gate;
use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, FUNCTIONAL_FAIL_RANK, M_OPTIONS, RailCount, SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const NG_SCHEMA: u32 = 1;
/// Midpoint of the engine's gate (mV), fixed in `apply_synaptic_filter`.
pub const ENGINE_GATE_MID_MV: f64 = -40.0;
/// Amplitude of a kernel probe event (a few coincident unit synapses).
const PROBE: f64 = 4.0;
/// The on-chip membrane-potential path spans the training range plus 10 %.
const VM_MARGIN: f64 = 1.1;
/// Isolated-probe kernels smaller than this fraction of the open-gate
/// kernel are not scored relative to themselves (PROPOSED): at s = 0.15 the
/// engine's gate leaves 0.5 % of the kernel at -75 mV, below what a readout
/// can resolve relative to itself and below what matters to the network.
/// The gate sweep scores such levels in open-gate units.
const MIN_KERNEL_FRACTION: f64 = 0.1;

// ---------------------------------------------------------------- reference

/// The Mg2+ block of the NMDA receptor (Jahr and Stevens 1990), with the
/// driving force toward the receptor's reversal potential.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MgBlock {
    pub mg_mm: f64,
    pub kd_mm: f64,
    pub k_per_mv: f64,
    pub e_rev_mv: f64,
    /// Membrane potential of the largest inward current per unit
    /// conductance, and that current (mV x conductance).
    pub peak_mv: f64,
    pub peak_drive_mv: f64,
}

impl MgBlock {
    /// [Mg2+] 1 mM, 3.57 mM, 0.062 / mV, reversal 0 mV.
    pub fn jahr_stevens() -> Self {
        let mut m = Self {
            mg_mm: 1.0,
            kd_mm: 3.57,
            k_per_mv: 0.062,
            e_rev_mv: 0.0,
            peak_mv: 0.0,
            peak_drive_mv: 1.0,
        };
        let (mut best_v, mut best) = (-100.0, f64::NEG_INFINITY);
        for i in 0..=100_000 {
            let v = -100.0 + f64::from(i) * 0.001;
            let d = m.drive(v);
            if d > best {
                best = d;
                best_v = v;
            }
        }
        m.peak_mv = best_v;
        m.peak_drive_mv = best;
        m
    }

    /// Unblocked fraction at `v` (mV).
    pub fn block(&self, v: f64) -> f64 {
        1.0 / (1.0 + self.mg_mm / self.kd_mm * (-self.k_per_mv * v).exp())
    }

    /// Inward current per unit conductance: `B(V) (E - V)`.
    pub fn drive(&self, v: f64) -> f64 {
        self.block(v) * (self.e_rev_mv - v)
    }

    /// The drive relative to its peak: 1 at the peak, 0 at the reversal
    /// potential, negative (outward) beyond it.
    pub fn gate(&self, v: f64) -> f64 {
        self.drive(v) / self.peak_drive_mv
    }

    /// Membrane potential at which half the receptors are unblocked.
    pub fn half_block_mv(&self) -> f64 {
        (self.mg_mm / self.kd_mm).ln() / self.k_per_mv
    }
}

/// The NMDA branch as the Runner configures it for one site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgReference {
    pub dt_ms: f64,
    /// AMPA, NMDA and GABA time constants and per-step decays (the engine
    /// function updates all three; only NMDA is compared).
    pub tau_ms: [f64; 3],
    pub decay: [f64; 3],
    pub nmda_ratio: f64,
    pub synaptic_gain: f64,
    pub neuromod_gain: f64,
    /// Gate slope per mV.
    pub sensitivity: f64,
    pub mg: MgBlock,
}

impl NgReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64, sensitivity: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !(sensitivity.is_finite() && sensitivity > 0.0 && sensitivity <= 1.0) {
            return Err(AmesError::invalid(format!(
                "gate sensitivity {sensitivity} outside (0, 1] per mV (0 disables the gate)"
            )));
        }
        let p = SynapticDriveParams::from_bio(bio, precalculate_decays(dt_ms, bio));
        Ok(Self {
            dt_ms,
            tau_ms: [bio.ampa_tau_ms, bio.nmda_tau_ms, bio.gaba_tau_ms],
            decay: [p.decay_ampa, p.decay_nmda, p.decay_gaba],
            nmda_ratio: p.nmda_ratio,
            synaptic_gain: p.synaptic_gain,
            neuromod_gain: p.neuromod_excitability_gain,
            sensitivity,
            mg: MgBlock::jahr_stevens(),
        })
    }

    fn params(&self) -> SynapticDriveParams {
        SynapticDriveParams {
            nmda_ratio: self.nmda_ratio,
            synaptic_gain: self.synaptic_gain,
            decay_ampa: self.decay[0],
            decay_nmda: self.decay[1],
            decay_gaba: self.decay[2],
            neuromod_excitability_gain: self.neuromod_gain,
        }
    }

    pub fn tau_nmda_ms(&self) -> f64 {
        self.tau_ms[1]
    }

    pub fn d(&self) -> f64 {
        self.decay[1]
    }

    pub fn output_gain(&self) -> f64 {
        self.synaptic_gain * self.neuromod_gain
    }

    /// The engine's gate at `vm`.
    pub fn gate(&self, vm: f64) -> f64 {
        nmda_gate(self.sensitivity, vm)
    }

    /// NMDA deposit with the gate open.
    pub fn open_deposit(&self, raw: f64) -> f64 {
        raw.max(0.0) * self.nmda_ratio
    }

    /// The engine's NMDA deposit.
    pub fn deposit(&self, raw: f64, vm: f64) -> f64 {
        self.open_deposit(raw) * self.gate(vm)
    }

    /// Output charge of one probe event over `w` steps with the gate open.
    pub fn open_charge(&self, w: usize) -> f64 {
        let d = self.d();
        PROBE * self.nmda_ratio * (1.0 - d.powi(w as i32)) / (1.0 - d) * self.output_gain()
    }
}

/// Per-step NMDA current and state (after the step's deposit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NgTrace {
    pub out: Vec<f64>,
    pub state: Vec<f64>,
}

/// The Runner's NMDA branch step by step: the engine function itself, its
/// NMDA state times the output gain.
pub fn engine(r: &NgReference, s: &NgStimulus) -> NgTrace {
    let p = r.params();
    let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
    let mut raw = Array1::zeros(1);
    let mut vm = Array1::zeros(1);
    let mut tr = NgTrace::default();
    for k in 0..s.raw.len() {
        raw[0] = s.raw[k];
        vm[0] = s.vm[k];
        let _ = apply_synaptic_filter(
            &raw,
            &mut a,
            &mut n,
            &mut g,
            Some(&vm),
            // The engine reference is pinned to the legacy input gate; the
            // Mg2+ block is this harness's biological comparison.
            NmdaGate::legacy(r.sensitivity),
            |_| p,
        );
        tr.state.push(n[0]);
        tr.out.push(n[0] * r.output_gain());
    }
    tr
}

/// The biological form (PROPOSED reference): the same deposits, ungated, in
/// a conductance with the engine's decay; the current is the conductance
/// times `B(V) (E - V)` relative to its peak, at every step.
pub fn biology(r: &NgReference, s: &NgStimulus) -> NgTrace {
    let d = r.d();
    let mut g = 0.0;
    let mut tr = NgTrace::default();
    for k in 0..s.raw.len() {
        g = g * d + r.open_deposit(s.raw[k]);
        tr.state.push(g);
        tr.out.push(g * r.mg.gate(s.vm[k]) * r.output_gain());
    }
    tr
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    /// The engine's NMDA branch.
    Engine,
    /// The Mg2+-block biology.
    Biology,
}

impl Target {
    pub fn trace(self, r: &NgReference, s: &NgStimulus) -> NgTrace {
        match self {
            Target::Engine => engine(r, s),
            Target::Biology => biology(r, s),
        }
    }
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum NgKind {
    /// Poisson afferents on a moving membrane potential.
    Drive,
    /// Isolated probes at a held membrane potential (kernel metrics).
    Isolated { vm: f64 },
    /// Probes at a series of held membrane potentials, `probes` per level.
    GateSweep { levels_mv: Vec<f64>, probes: usize },
    /// A probe at t0 and a depolarisation starting at t0 + delta, `repeats`
    /// trials per delta.
    Coincidence {
        deltas_ms: Vec<f64>,
        repeats: usize,
        rest_mv: f64,
        depol_mv: f64,
        depol_ms: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgStimulus {
    pub name: String,
    pub split: Split,
    pub kind: NgKind,
    /// Probe onset steps (kernel stimuli).
    pub events: Vec<usize>,
    /// Steps after each onset that belong to its kernel.
    pub window: usize,
    pub raw: Vec<f64>,
    pub vm: Vec<f64>,
}

const KERNEL_LEAD_MS: f64 = 100.0;

fn window(r: &NgReference) -> usize {
    sf::steps_for(6.0 * r.tau_nmda_ms(), r.dt_ms)
}

struct Afferents {
    w: Vec<f64>,
}

impl Afferents {
    fn new(rng: &mut fastrand::Rng, n: usize, lo: f64, hi: f64) -> Self {
        Self {
            w: (0..n).map(|_| lo + (hi - lo) * rng.f64()).collect(),
        }
    }
    fn step(&self, rng: &mut fastrand::Rng, rate_hz: f64, dt: f64) -> f64 {
        let p = (rate_hz.max(0.0) * dt / 1000.0).min(1.0);
        self.w.iter().filter(|_| rng.f64() < p).sum()
    }
}

/// The membrane potential's slow course for a drive stimulus.
#[derive(Debug, Clone, PartialEq)]
enum VmShape {
    /// Levels held `hold_ms` each, in turn.
    Steps { levels: Vec<f64>, hold_ms: f64 },
    /// An Ornstein-Uhlenbeck process.
    Ou { mean: f64, sigma: f64 },
    /// A triangle between `lo` and `hi`.
    Ramp { lo: f64, hi: f64, period_ms: f64 },
    /// Dendritic-plateau-shaped depolarisations from rest.
    Plateaus {
        rest: f64,
        lo: f64,
        hi: f64,
        min_ms: f64,
        max_ms: f64,
    },
}

/// Follow a target level with rise and fall time constants, plus noise.
fn follow(
    levels: &[f64],
    dt: f64,
    tau_rise: f64,
    tau_fall: f64,
    sigma: f64,
    rng: &mut fastrand::Rng,
) -> Vec<f64> {
    let noise = sf::ou(rng, levels.len(), dt, 0.0, sigma);
    let mut v = levels.first().copied().unwrap_or(-70.0);
    levels
        .iter()
        .zip(noise)
        .map(|(&l, z)| {
            let tau = if l > v { tau_rise } else { tau_fall };
            v += (l - v) * (1.0 - (-dt / tau).exp());
            v + z
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn drive(
    name: &str,
    split: Split,
    seed: u64,
    dt: f64,
    ms: f64,
    exc_hz: f64,
    inh_hz: f64,
    shape: VmShape,
) -> NgStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = sf::steps_for(ms, dt);
    let e = Afferents::new(&mut rng, 40, 0.5, 1.5);
    let i = Afferents::new(&mut rng, 12, 1.0, 2.0);
    let raw: Vec<f64> = (0..n)
        .map(|_| e.step(&mut rng, exc_hz, dt) - i.step(&mut rng, inh_hz, dt))
        .collect();
    let vm = match shape {
        VmShape::Steps { levels, hold_ms } => {
            let h = sf::steps_for(hold_ms, dt);
            let lv: Vec<f64> = (0..n).map(|k| levels[(k / h) % levels.len()]).collect();
            follow(&lv, dt, 5.0, 5.0, 2.0, &mut rng)
        }
        VmShape::Ou { mean, sigma } => sf::ou(&mut rng, n, dt, mean, sigma),
        VmShape::Ramp { lo, hi, period_ms } => {
            let p = sf::steps_for(period_ms, dt);
            let lv: Vec<f64> = (0..n)
                .map(|k| {
                    let ph = (k % p) as f64 / p as f64;
                    lo + (hi - lo) * (1.0 - (2.0 * ph - 1.0).abs())
                })
                .collect();
            follow(&lv, dt, 5.0, 5.0, 1.5, &mut rng)
        }
        VmShape::Plateaus {
            rest,
            lo,
            hi,
            min_ms,
            max_ms,
        } => {
            let mut lv = vec![rest; n];
            let mut t = sf::steps_for(100.0, dt);
            while t < n {
                let len = sf::steps_for(min_ms + (max_ms - min_ms) * rng.f64(), dt);
                let amp = lo + (hi - lo) * rng.f64();
                for x in lv.iter_mut().skip(t).take(len) {
                    *x = amp;
                }
                t += len + sf::steps_for(200.0 + 400.0 * rng.f64(), dt);
            }
            follow(&lv, dt, 3.0, 20.0, 2.0, &mut rng)
        }
    };
    NgStimulus {
        name: name.into(),
        split,
        kind: NgKind::Drive,
        events: vec![],
        window: 0,
        raw,
        vm,
    }
}

fn isolated(r: &NgReference, name: &str, split: Split, vm: f64) -> NgStimulus {
    let w = window(r);
    let lead = sf::steps_for(KERNEL_LEAD_MS, r.dt_ms);
    let count = 8;
    let n = lead + count * w;
    let mut raw = vec![0.0; n];
    let events: Vec<usize> = (0..count).map(|e| lead + e * w).collect();
    for &k in &events {
        raw[k] = PROBE;
    }
    NgStimulus {
        name: name.into(),
        split,
        kind: NgKind::Isolated { vm },
        events,
        window: w,
        raw,
        vm: vec![vm; n],
    }
}

/// Probe events per membrane-potential level of the gate sweep.
const GATE_PROBES: usize = 3;

fn gate_sweep(r: &NgReference, name: &str, levels: &[f64]) -> NgStimulus {
    let w = window(r);
    let lead = sf::steps_for(KERNEL_LEAD_MS, r.dt_ms);
    let probes = GATE_PROBES;
    let n = lead + levels.len() * probes * w;
    let mut raw = vec![0.0; n];
    let mut vm = vec![levels.first().copied().unwrap_or(-60.0); n];
    let mut events = Vec::new();
    for (j, &level) in levels.iter().enumerate() {
        let start = lead + j * probes * w;
        for v in vm
            .iter_mut()
            .skip(start.saturating_sub(lead))
            .take(probes * w)
        {
            *v = level;
        }
        for p in 0..probes {
            raw[start + p * w] = PROBE;
            events.push(start + p * w);
        }
    }
    NgStimulus {
        name: name.into(),
        split: Split::HeldOut,
        kind: NgKind::GateSweep {
            levels_mv: levels.to_vec(),
            probes,
        },
        events,
        window: w,
        raw,
        vm,
    }
}

/// Spike-to-depolarisation delays of the coincidence protocol (ms; negative:
/// the depolarisation starts first).
pub const COINCIDENCE_DELTAS_MS: [f64; 12] = [
    -100.0, -75.0, -50.0, -40.0, -25.0, -10.0, 0.0, 10.0, 25.0, 50.0, 75.0, 100.0,
];
const COINCIDENCE_REPEATS: usize = 2;
const COINCIDENCE_REST_MV: f64 = -70.0;
/// A 50 ms depolarisation to -20 mV: a short dendritic plateau or a burst of
/// back-propagating action potentials.
const COINCIDENCE_DEPOL_MV: f64 = -20.0;
const COINCIDENCE_DEPOL_MS: f64 = 50.0;
const COINCIDENCE_PRE_MS: f64 = 150.0;

/// Envelope (0..1) of the depolarisation, `t` ms after its onset: 2 ms rise,
/// held, 5 ms fall.
fn depol_envelope(t: f64) -> f64 {
    const RISE: f64 = 2.0;
    const FALL: f64 = 5.0;
    if t < 0.0 {
        0.0
    } else if t < RISE {
        t / RISE
    } else if t < COINCIDENCE_DEPOL_MS {
        1.0
    } else if t < COINCIDENCE_DEPOL_MS + FALL {
        1.0 - (t - COINCIDENCE_DEPOL_MS) / FALL
    } else {
        0.0
    }
}

fn coincidence(r: &NgReference, name: &str) -> NgStimulus {
    let dt = r.dt_ms;
    let w = window(r);
    let pre = sf::steps_for(COINCIDENCE_PRE_MS, dt);
    let trial = pre + w;
    let n = COINCIDENCE_DELTAS_MS.len() * COINCIDENCE_REPEATS * trial;
    let mut raw = vec![0.0; n];
    let mut vm = vec![COINCIDENCE_REST_MV; n];
    let mut events = Vec::new();
    for (j, &delta) in COINCIDENCE_DELTAS_MS.iter().enumerate() {
        for rep in 0..COINCIDENCE_REPEATS {
            let start = (j * COINCIDENCE_REPEATS + rep) * trial;
            let t0 = start + pre;
            raw[t0] = PROBE;
            events.push(t0);
            let onset = t0 as f64 * dt + delta;
            for (k, v) in vm.iter_mut().enumerate().skip(start).take(trial) {
                let h = depol_envelope(k as f64 * dt - onset);
                *v = COINCIDENCE_REST_MV + (COINCIDENCE_DEPOL_MV - COINCIDENCE_REST_MV) * h;
            }
        }
    }
    NgStimulus {
        name: name.into(),
        split: Split::HeldOut,
        kind: NgKind::Coincidence {
            deltas_ms: COINCIDENCE_DELTAS_MS.to_vec(),
            repeats: COINCIDENCE_REPEATS,
            rest_mv: COINCIDENCE_REST_MV,
            depol_mv: COINCIDENCE_DEPOL_MV,
            depol_ms: COINCIDENCE_DEPOL_MS,
        },
        events,
        window: w,
        raw,
        vm,
    }
}

/// One coincidence trial from rest, on its own: the NMDA charge over the
/// kernel window after the probe, for the engine and the biology.
fn coincidence_trial_charges(r: &NgReference, delta_ms: f64) -> (f64, f64) {
    let dt = r.dt_ms;
    let w = window(r);
    let pre = sf::steps_for(COINCIDENCE_PRE_MS, dt);
    let n = pre + w;
    let mut raw = vec![0.0; n];
    raw[pre] = PROBE;
    let onset = pre as f64 * dt + delta_ms;
    let vm = (0..n)
        .map(|k| {
            let h = depol_envelope(k as f64 * dt - onset);
            COINCIDENCE_REST_MV + (COINCIDENCE_DEPOL_MV - COINCIDENCE_REST_MV) * h
        })
        .collect();
    let s = NgStimulus {
        name: format!("coincidence-trial-{delta_ms}"),
        split: Split::HeldOut,
        kind: NgKind::Drive,
        events: vec![pre],
        window: w,
        raw,
        vm,
    };
    let q = |t: NgTrace| t.out[pre..].iter().sum::<f64>();
    (q(engine(r, &s)), q(biology(r, &s)))
}

/// Training and held-out suites. They use disjoint seed namespaces and
/// different membrane-potential courses: the held-out suite adds ramps,
/// unseen levels and plateaus, the gate sweep and the coincidence protocol.
pub fn suite(r: &NgReference, split: Split, seed: u64) -> Vec<NgStimulus> {
    let dt = r.dt_ms;
    let s = |name: &str| util::mix(seed, util::tag(name));
    match split {
        Split::Train => vec![
            drive(
                "steps-train",
                split,
                s("ng-train-steps"),
                dt,
                3000.0,
                10.0,
                8.0,
                VmShape::Steps {
                    levels: vec![-80.0, -60.0, -40.0, -20.0, 0.0],
                    hold_ms: 300.0,
                },
            ),
            drive(
                "ou-60",
                split,
                s("ng-train-ou"),
                dt,
                1500.0,
                14.0,
                8.0,
                VmShape::Ou {
                    mean: -60.0,
                    sigma: 6.0,
                },
            ),
            drive(
                "plateau-train",
                split,
                s("ng-train-plateau"),
                dt,
                3000.0,
                8.0,
                6.0,
                VmShape::Plateaus {
                    rest: -70.0,
                    lo: -35.0,
                    hi: -15.0,
                    min_ms: 100.0,
                    max_ms: 300.0,
                },
            ),
            isolated(r, "iso-60", split, -60.0),
            isolated(r, "iso-30", split, -30.0),
        ],
        Split::HeldOut => vec![
            drive(
                "steps-heldout",
                split,
                s("ng-heldout-steps"),
                dt,
                2000.0,
                12.0,
                8.0,
                VmShape::Steps {
                    levels: vec![-70.0, -50.0, -30.0, -10.0],
                    hold_ms: 250.0,
                },
            ),
            drive(
                "ramp",
                split,
                s("ng-heldout-ramp"),
                dt,
                4000.0,
                10.0,
                8.0,
                VmShape::Ramp {
                    lo: -85.0,
                    hi: 0.0,
                    period_ms: 2000.0,
                },
            ),
            drive(
                "plateau-heldout",
                split,
                s("ng-heldout-plateau"),
                dt,
                4000.0,
                12.0,
                8.0,
                VmShape::Plateaus {
                    rest: -68.0,
                    lo: -30.0,
                    hi: -10.0,
                    min_ms: 100.0,
                    max_ms: 300.0,
                },
            ),
            drive(
                "ou-45",
                split,
                s("ng-heldout-ou"),
                dt,
                1500.0,
                18.0,
                10.0,
                VmShape::Ou {
                    mean: -45.0,
                    sigma: 8.0,
                },
            ),
            isolated(r, "iso-75", split, -75.0),
            isolated(r, "iso-45", split, -45.0),
            isolated(r, "iso-25", split, -25.0),
            gate_sweep(
                r,
                "gate-sweep",
                &[-80.0, -70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -10.0, 0.0],
            ),
            coincidence(r, "coincidence"),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateImpl {
    /// Engine form: the host computes the gate and scales each deposit.
    Host,
    /// Engine form on the chip: the membrane potential into a
    /// TransferFunction (8-bit SAR and the LUT), a Multiplier on the deposit.
    Lut,
    /// Engine form on the chip: a clipped-linear gate and a Multiplier.
    Pwl,
    /// Engine form on the chip: a comparator at the gate's midpoint switches
    /// the deposit on or off.
    Comparator,
    /// Reduced kernel: no voltage dependence.
    Ungated,
    /// Biological form: the section holds the ungated conductance; the host
    /// multiplies its read by `B(V) (E - V)`.
    BioHost,
    /// Biological form on the chip: `B(V) (E - V)` in the LUT on the
    /// membrane potential, a Multiplier on the section's output.
    BioLut,
}

impl GateImpl {
    pub fn target(self) -> Target {
        match self {
            GateImpl::BioHost | GateImpl::BioLut => Target::Biology,
            _ => Target::Engine,
        }
    }

    /// The membrane potential enters the chip.
    pub fn vm_on_chip(self) -> bool {
        matches!(
            self,
            GateImpl::Lut | GateImpl::Pwl | GateImpl::Comparator | GateImpl::BioLut
        )
    }

    /// The chip gates the section's input (not its output).
    fn input_side(self) -> bool {
        matches!(self, GateImpl::Lut | GateImpl::Pwl | GateImpl::Comparator)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgGenome {
    pub gate: GateImpl,
    /// Section clocks per engine step (1/K: one tick every K steps).
    pub m: f64,
    /// Converter and signal ranges as a multiple of the training maxima.
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    /// Host writes phase-locked to the CAB clock (ASSUMED).
    pub host_sync: bool,
    /// Output-side chip gate (bio/lut): the host removes the section's
    /// offset seen through the table with a two-point startup calibration
    /// (zero input, the table's largest and smallest entries) and the
    /// table's nominal value at each membrane potential it writes. Without
    /// it, one baseline read leaves a voltage-dependent tonic current.
    pub two_point_baseline: bool,
}

impl NgGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        if !(self.m.is_finite() && self.m > 0.0 && self.m <= 4096.0) {
            return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
        }
        if self.m < 1.0 && ((1.0 / self.m) - (1.0 / self.m).round()).abs() > 1e-6 {
            return Err(AmesError::invalid(
                "fewer than one clock per step must be 1/K for a whole K",
            ));
        }
        Ok(())
    }
}

/// Signal ranges measured on the training suite (engine units), with the
/// gate open: the gated deposit never exceeds the open one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgScales {
    pub input_max: f64,
    pub state_max: f64,
    pub vm_lo_mv: f64,
    pub vm_hi_mv: f64,
}

pub fn scales(r: &NgReference, train: &[NgStimulus]) -> NgScales {
    let mut sc = NgScales {
        input_max: 1e-9,
        state_max: 1e-9,
        vm_lo_mv: f64::INFINITY,
        vm_hi_mv: f64::NEG_INFINITY,
    };
    for s in train {
        let mut g = 0.0;
        for k in 0..s.raw.len() {
            let x = r.open_deposit(s.raw[k]);
            g = g * r.d() + x;
            sc.input_max = sc.input_max.max(x);
            sc.state_max = sc.state_max.max(g);
            sc.vm_lo_mv = sc.vm_lo_mv.min(s.vm[k]);
            sc.vm_hi_mv = sc.vm_hi_mv.max(s.vm[k]);
        }
    }
    if sc.vm_lo_mv.partial_cmp(&sc.vm_hi_mv) != Some(std::cmp::Ordering::Less) {
        sc.vm_lo_mv = -90.0;
        sc.vm_hi_mv = 10.0;
    }
    sc
}

/// Normalised value of each 8-bit SAR code over the signed full scale.
pub(crate) fn sar_level(i: usize) -> f64 {
    i as f64 / 255.0 * 2.0 - 1.0
}

pub(crate) fn sar_code(x: f64) -> usize {
    (((x.clamp(-1.0, 1.0) + 1.0) / 2.0 * 255.0).round() as usize).min(255)
}

/// A value as the 8-bit LUT (and the multiplier's 8-bit SAR) hold it:
/// 127 steps per sign.
pub(crate) fn q_lut(x: f64) -> f64 {
    (x.clamp(-1.0, 1.0) * 127.0).round() / 127.0
}

/// The on-chip gate stage (designs whose membrane potential enters the
/// chip).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateStage {
    /// The membrane-potential path: vm = mid + half x, x in [-1, 1].
    pub vm_mid_mv: f64,
    pub vm_half_mv: f64,
    /// LUT designs: the gate for each 8-bit SAR code of x.
    pub lut: Vec<f64>,
    /// PWL design: gate = clamp(a + c x, 0, 1), c a realised capacitor ratio.
    pub pwl: Option<(f64, f64)>,
    /// Comparator design: threshold in x.
    pub threshold: Option<f64>,
    /// Largest |nominal transfer - target gate| over the training range.
    pub transfer_err: f64,
}

impl GateStage {
    fn x_of(&self, vm: f64) -> f64 {
        (vm - self.vm_mid_mv) / self.vm_half_mv
    }

    /// The gate the stage applies at normalised membrane potential `x`,
    /// without device errors.
    pub fn nominal(&self, x: f64) -> f64 {
        if !self.lut.is_empty() {
            self.lut[sar_code(x)]
        } else if let Some((a, c)) = self.pwl {
            q_lut((a + c * x).clamp(0.0, 1.0))
        } else if let Some(th) = self.threshold {
            if x > th { 1.0 } else { 0.0 }
        } else {
            1.0
        }
    }
}

/// Clipped line `clamp(a + c x, 0, 1)` through 0.5 at `x0` with the slope
/// that minimises the largest error to `target` on [-span, span].
fn fit_pwl(target: &dyn Fn(f64) -> f64, x0: f64, span: f64, c_tangent: f64) -> (f64, f64) {
    let xs: Vec<f64> = (0..=800)
        .map(|i| -span + 2.0 * span * f64::from(i) / 800.0)
        .collect();
    let ts: Vec<f64> = xs.iter().map(|&x| target(x)).collect();
    let mut best = (f64::INFINITY, 0.5, c_tangent);
    for i in 0..=400 {
        let c = c_tangent * 10f64.powf(-1.0 + 2.0 * f64::from(i) / 400.0);
        let a = 0.5 - c * x0;
        let e = xs
            .iter()
            .zip(&ts)
            .map(|(&x, &t)| ((a + c * x).clamp(0.0, 1.0) - t).abs())
            .fold(0.0, f64::max);
        if e < best.0 {
            best = (e, a, c);
        }
    }
    (best.1, best.2)
}

fn gate_stage(
    r: &NgReference,
    gate: GateImpl,
    sc: &NgScales,
    dev: &DeviceModel,
    violations: &mut Vec<String>,
) -> Option<GateStage> {
    if !gate.vm_on_chip() {
        return None;
    }
    let mid = 0.5 * (sc.vm_lo_mv + sc.vm_hi_mv);
    let half = 0.5 * (sc.vm_hi_mv - sc.vm_lo_mv) * VM_MARGIN;
    let target = |v: f64| match gate.target() {
        Target::Engine => r.gate(v),
        Target::Biology => r.mg.gate(v),
    };
    let vm_of = |x: f64| mid + half * x;
    let mut st = GateStage {
        vm_mid_mv: mid,
        vm_half_mv: half,
        lut: vec![],
        pwl: None,
        threshold: None,
        transfer_err: 0.0,
    };
    let x0 = (ENGINE_GATE_MID_MV - mid) / half;
    match gate {
        GateImpl::Lut | GateImpl::BioLut => {
            st.lut = (0..256)
                .map(|i| q_lut(target(vm_of(sar_level(i)))))
                .collect();
        }
        GateImpl::Pwl => {
            let span = 1.0 / VM_MARGIN;
            let (a, c) = fit_pwl(&|x| target(vm_of(x)), x0, span, r.sensitivity * half / 4.0);
            let (c_q, clamped) = best_ratio(c, dev.cap_units_max);
            if clamped {
                violations.push(format!(
                    "gate: PWL slope {c:.4} needs a ratio outside 1/255..255"
                ));
            }
            let (a_q, a_clamped) = if a.abs() < 1e-12 {
                (0.0, false)
            } else {
                let (q, cl) = best_ratio(a.abs(), dev.cap_units_max);
                (q.copysign(a), cl)
            };
            if a_clamped {
                violations.push(format!(
                    "gate: PWL level {a:.4} needs a ratio outside 1/255..255"
                ));
            }
            st.pwl = Some((a_q, c_q));
        }
        GateImpl::Comparator => st.threshold = Some(x0),
        _ => {}
    }
    let span = 1.0 / VM_MARGIN;
    st.transfer_err = (0..=2000)
        .map(|i| {
            let x = -span + 2.0 * span * f64::from(i) / 2000.0;
            (st.nominal(x) - target(vm_of(x))).abs()
        })
        .fold(0.0, f64::max);
    Some(st)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgResources {
    pub opamps: u32,
    pub comparators: u32,
    pub sars: u32,
    pub luts: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    /// Instances per chip and the resource that limits it.
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// Layouts this design needs that no decoded public design contains.
    pub unseen_layouts: Vec<String>,
    pub assumed: Vec<String>,
}

fn resources(g: &NgGenome, dev: &DeviceModel) -> NgResources {
    use GateImpl::*;
    let (opamps, comparators, sars, luts) = match g.gate {
        Host | Ungated | BioHost => (1, 0, 0, 0),
        Lut | BioLut => (3, 1, 2, 1),
        Pwl => (3, 1, 1, 0),
        Comparator => (2, 1, 0, 0),
    };
    let inputs = 1 + u32::from(g.gate.vm_on_chip());
    let outputs = 1;
    let mut limits = vec![
        (dev.opamps / opamps, "op-amps"),
        (dev.io_cells / (inputs + outputs), "analogue I/O cells"),
    ];
    if comparators > 0 {
        limits.push((dev.comparators / comparators, "comparators"));
    }
    if sars > 0 {
        limits.push((dev.sars / sars, "SARs"));
    }
    if luts > 0 {
        limits.push((dev.luts / luts, "the chip's one LUT"));
    }
    let (per_chip, by) = limits
        .into_iter()
        .min_by_key(|x| x.0)
        .unwrap_or((0, "op-amps"));
    let mut unseen = vec![
        "analogue input from the host (only the LUT path is measured)".to_string(),
        "analogue readout to the host (the Pi.Ka has no ADC path)".to_string(),
    ];
    match g.gate {
        Lut | BioLut => unseen.extend([
            "TransferFunction CAM (8-bit SAR + LUT) on the membrane potential".to_string(),
            "Multiplier CAM (one operand through the CAB's 8-bit SAR)".to_string(),
        ]),
        Pwl => unseen.extend([
            "clipped-linear (gain-limiter) stage on the membrane potential".to_string(),
            "Multiplier CAM (one operand through the CAB's 8-bit SAR)".to_string(),
        ]),
        Comparator => {
            unseen.push("comparator-controlled gain switch on the deposit".to_string());
        }
        _ => {}
    }
    let mut assumed = vec![format!(
        "{}-bit external input DAC and {}-bit external ADC",
        g.dac_bits, g.adc_bits
    )];
    if g.gate.vm_on_chip() {
        assumed.push(
            "membrane potential written by the host through a second DAC (an on-chip gate pays only when the membrane is on the same chip)"
                .to_string(),
        );
    }
    if g.host_sync {
        assumed.push("host writes phase-locked to the CAB clock".to_string());
    }
    NgResources {
        opamps,
        comparators,
        sars,
        luts,
        analogue_inputs: inputs,
        analogue_outputs: outputs,
        per_chip,
        limited_by: by.into(),
        host_writes_per_step: inputs,
        host_reads_per_step: outputs,
        unseen_layouts: unseen,
        assumed,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgDesign {
    pub genome: NgGenome,
    pub section: BranchDesign,
    pub stage: Option<GateStage>,
    pub resources: NgResources,
    pub violations: Vec<String>,
}

/// `host_jitter_us` is the 1-sigma timing jitter of the host's writes.
pub fn synthesize(
    r: &NgReference,
    g: &NgGenome,
    sc: &NgScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<NgDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let dt_s = r.dt_ms / 1000.0;
    let mut violations = Vec::new();
    let section = sf::synth_section(
        &SectionSpec {
            name: "nmda",
            tau_ms: r.tau_nmda_ms(),
            decay: r.d(),
            input_max: sc.input_max,
            state_max: sc.state_max,
            headroom: g.headroom,
            f_want: g.m / dt_s,
            host_sync: g.host_sync,
            on_chip: false,
            rail_at_input_ss: false,
        },
        r.dt_ms,
        hold_ms,
        dev,
        &mut violations,
    );
    let stage = gate_stage(r, g.gate, sc, dev, &mut violations);
    Ok(NgDesign {
        genome: g.clone(),
        section,
        stage,
        resources: resources(g, dev),
        violations,
    })
}

// ---------------------------------------------------------------- simulator

/// One device instance of the gate stage (normalised units).
#[derive(Debug, Clone, Copy)]
pub(crate) struct StageInstance {
    /// SAR (or comparator) input offset, in x.
    pub(crate) sar_off: f64,
    /// Offset at the stage's output, before the multiplier's SAR.
    pub(crate) stage_os: f64,
    pub(crate) mult_gain: f64,
    /// Offset at the multiplier's (or gain switch's) output.
    pub(crate) mult_os: f64,
    pub(crate) pwl_slope: f64,
    pub(crate) pwl_level: f64,
}

impl Default for StageInstance {
    fn default() -> Self {
        Self {
            sar_off: 0.0,
            stage_os: 0.0,
            mult_gain: 1.0,
            mult_os: 0.0,
            pwl_slope: 1.0,
            pwl_level: 1.0,
        }
    }
}

pub(crate) fn stage_instance(
    gate: GateImpl,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    rng: &mut fastrand::Rng,
) -> StageInstance {
    let cmp_off = |rng: &mut fastrand::Rng| {
        if cfg.offsets {
            util::normal(rng) * dev.comparator_offset_sigma_v / (dev.rail_v / 2.0)
        } else {
            0.0
        }
    };
    let mut s = StageInstance::default();
    match gate {
        GateImpl::Lut | GateImpl::BioLut => {
            s.sar_off = cmp_off(rng);
            s.stage_os = sf::opamp_offset(cfg, dev, rng);
            s.mult_gain = sf::cap_mismatch(cfg, dev, rng);
            s.mult_os = sf::opamp_offset(cfg, dev, rng);
        }
        GateImpl::Pwl => {
            s.pwl_slope = sf::cap_mismatch(cfg, dev, rng);
            s.pwl_level = sf::cap_mismatch(cfg, dev, rng);
            s.stage_os = sf::opamp_offset(cfg, dev, rng);
            s.mult_gain = sf::cap_mismatch(cfg, dev, rng);
            s.mult_os = sf::opamp_offset(cfg, dev, rng);
        }
        GateImpl::Comparator => {
            s.sar_off = cmp_off(rng);
            s.mult_os = sf::opamp_offset(cfg, dev, rng);
        }
        _ => {}
    }
    s
}

impl StageInstance {
    /// The gate this instance applies at normalised membrane potential `x`.
    pub(crate) fn gate(&self, st: &GateStage, x: f64) -> f64 {
        if !st.lut.is_empty() {
            q_lut(st.lut[sar_code(x + self.sar_off)] + self.stage_os)
        } else if let Some((a, c)) = st.pwl {
            q_lut((a * self.pwl_level + c * self.pwl_slope * x + self.stage_os).clamp(0.0, 1.0))
        } else if let Some(th) = st.threshold {
            if x + self.sar_off > th { 1.0 } else { 0.0 }
        } else {
            1.0
        }
    }
}

/// Simulate a design clock by clock. Returns the host's per-step estimate
/// of the NMDA current and the fraction of samples at a rail.
pub fn simulate(
    d: &NgDesign,
    r: &NgReference,
    s: &NgStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(NgTrace, f64)> {
    let n = s.raw.len();
    if n == 0 || n > sf::MAX_STEPS || s.vm.len() != n {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps (vm {}); allowed 1..={}",
            s.name,
            s.vm.len(),
            sf::MAX_STEPS
        )));
    }
    let g = &d.genome;
    let dt = r.dt_ms;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("ng-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("ng-timing:{}", s.name)),
    ));
    let (write_t, read_t) = sf::host_times(n, dt, cfg, &mut trng);
    let lat = sf::host_latency_ms(cfg);
    let bd = &d.section;
    let mut si = sf::section_instance(bd, dev, cfg, &mut rng);
    let k_up = bd.steps_per_update.max(1) as usize;
    let t0 = sf::first_tick(bd, g.host_sync, lat, dt, &mut trng);
    let mut cnt = RailCount::default();
    let host_gated = g.gate == GateImpl::Host;
    let v_in = sf::host_writes(
        (0..n).map(|k| {
            if host_gated {
                r.deposit(s.raw[k], s.vm[k])
            } else {
                r.open_deposit(s.raw[k])
            }
        }),
        k_up,
        bd.input_fs,
        g.dac_bits,
        cfg.converters,
        &mut cnt,
    );
    // The membrane potential as the chip holds it (written every step).
    let vm_w: Vec<Option<f64>> = match &d.stage {
        Some(st) => {
            s.vm.iter()
                .map(|&v| {
                    let x = st.x_of(v);
                    cnt.samples += 1;
                    if x.abs() > 1.0 {
                        cnt.railed += 1;
                    }
                    Some(sf::quantise(x, g.dac_bits, cfg.converters))
                })
                .collect()
        }
        None => vec![None; n],
    };
    let sti = if d.stage.is_some() {
        stage_instance(g.gate, dev, cfg, &mut rng)
    } else {
        StageInstance::default()
    };
    let input_side = g.gate.input_side();
    if input_side {
        // The multiplier's (or switch's) offset adds to the section input.
        si.os += sti.mult_os;
    }
    let ys = {
        let mut dep_at = sf::held_input(&write_t, &v_in);
        let mut vm_at = sf::held_input(&write_t, &vm_w);
        let st = d.stage.as_ref();
        let mut input = |t: f64| {
            let x = dep_at(t);
            match st {
                Some(st) if input_side => x * sti.gate(st, vm_at(t)) * sti.mult_gain,
                _ => x,
            }
        };
        sf::run_section(
            &si,
            t0,
            &mut input,
            &read_t,
            &mut trng,
            &mut cnt,
            None,
            &format!("NMDA section diverged on {}", s.name),
        )?
    };
    let gain = r.output_gain();
    let adc = |y: f64| sf::quantise(y, g.adc_bits, cfg.converters);
    let scale = bd.state_fs * bd.host_gain_correction;
    let mut est = NgTrace::default();
    match (&d.stage, g.gate) {
        (Some(st), GateImpl::BioLut) => {
            // The product at each read, with the membrane potential the chip
            // holds then. Startup reads with no input see the section's
            // offset through the table plus the multiplier's offset.
            let mut vm_read = sf::held_input(&write_t, &vm_w);
            let zero_read = |x: f64| adc(si.y0() * sti.gate(st, x) * sti.mult_gain + sti.mult_os);
            let baseline: Box<dyn Fn(f64) -> f64 + '_> = if g.two_point_baseline {
                // Two points where the table is largest and smallest; the
                // host then predicts the baseline from the table's nominal
                // value at the membrane potential it wrote.
                let (mut ia, mut ib) = (0usize, 0usize);
                for (i, &v) in st.lut.iter().enumerate() {
                    if v > st.lut[ia] {
                        ia = i;
                    }
                    if v < st.lut[ib] {
                        ib = i;
                    }
                }
                let (xa, xb) = (sar_level(ia), sar_level(ib));
                let (ga, gb) = (st.lut[ia], st.lut[ib]);
                let (pa, pb) = (zero_read(xa), zero_read(xb));
                let slope = if (ga - gb).abs() > 1e-12 {
                    (pa - pb) / (ga - gb)
                } else {
                    0.0
                };
                let off = pb - slope * gb;
                Box::new(move |x: f64| off + slope * st.nominal(x))
            } else {
                let b = zero_read(vm_w.first().copied().flatten().unwrap_or(0.0));
                Box::new(move |_| b)
            };
            for (k, &y) in ys.iter().enumerate() {
                let v = vm_read(read_t[k]);
                let mut p = y * sti.gate(st, v) * sti.mult_gain + sti.mult_os;
                cnt.samples += 1;
                if p.abs() >= 1.0 {
                    cnt.railed += 1;
                    p = p.clamp(-1.0, 1.0);
                }
                let c = (adc(p) - baseline(vm_w[k].unwrap_or(0.0))) * scale;
                est.state.push(c);
                est.out.push(c * gain);
            }
        }
        _ => {
            let base = adc(si.y0());
            for (k, &y) in ys.iter().enumerate() {
                let c = (adc(y) - base) * scale;
                est.state.push(c);
                let gk = if g.gate == GateImpl::BioHost {
                    r.mg.gate(s.vm[k])
                } else {
                    1.0
                };
                est.out.push(c * gk * gain);
            }
        }
    }
    Ok((est, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

/// All PROPOSED.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgThresholds {
    /// Functional: per-step RMS error over the target current's range (at
    /// least a tenth of the open-gate probe peak).
    pub max_nrmse: f64,
    /// Biological: isolated-event charge, kernel shape (RMS over peak) and
    /// time constant, for kernels at least a tenth of the open-gate kernel;
    /// the gate curve and the coincidence curve (charge error over the
    /// open-gate charge).
    pub max_charge_err: f64,
    pub max_shape_err: f64,
    pub max_tau_err: f64,
    pub max_gate_err: f64,
    pub max_coincidence_err: f64,
}

impl Default for NgThresholds {
    fn default() -> Self {
        Self {
            max_nrmse: 0.05,
            max_charge_err: 0.05,
            max_shape_err: 0.05,
            max_tau_err: 0.05,
            max_gate_err: 0.05,
            max_coincidence_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NgMetrics {
    pub nrmse_mean: f64,
    pub nrmse_max: f64,
    pub charge_err: f64,
    pub shape_err: f64,
    pub tau_err: f64,
    pub gate_err: f64,
    pub coincidence_err: f64,
    /// Fraction of samples at a rail (DAC inputs, section and product).
    pub saturation: f64,
    /// Largest pre-event resting level relative to the target's probe peak
    /// (reported, not part of either verdict).
    pub rest_offset: f64,
    pub per_stimulus: Vec<(String, f64)>,
}

impl NgMetrics {
    pub fn functional(&self, th: &NgThresholds) -> bool {
        self.nrmse_max <= th.max_nrmse
    }

    pub fn biological(&self, th: &NgThresholds) -> bool {
        self.charge_err <= th.max_charge_err
            && self.shape_err <= th.max_shape_err
            && self.tau_err <= th.max_tau_err
            && self.gate_err <= th.max_gate_err
            && self.coincidence_err <= th.max_coincidence_err
    }

    /// The worst metric as a fraction of its threshold over both verdicts.
    pub fn worst_ratio(&self, th: &NgThresholds) -> f64 {
        [
            self.nrmse_max / th.max_nrmse,
            self.charge_err / th.max_charge_err,
            self.shape_err / th.max_shape_err,
            self.tau_err / th.max_tau_err,
            self.gate_err / th.max_gate_err,
            self.coincidence_err / th.max_coincidence_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }
}

fn range(x: &[f64]) -> f64 {
    x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - x.iter().cloned().fold(f64::INFINITY, f64::min)
}

/// Mean output charge per group of `per` consecutive events, over the
/// window after each, relative to the stimulus's resting level.
fn group_charges(x: &[f64], events: &[usize], w: usize, per: usize) -> Vec<f64> {
    let base = sf::rest_level(x, events);
    events
        .chunks(per.max(1))
        .map(|grp| {
            grp.iter()
                .map(|&ev| {
                    x[ev..(ev + w).min(x.len())]
                        .iter()
                        .map(|v| v - base)
                        .sum::<f64>()
                })
                .sum::<f64>()
                / grp.len() as f64
        })
        .collect()
}

/// Add one stimulus's comparison of circuit `c` with target `e`.
fn score(
    m: &mut NgMetrics,
    nrmse: &mut Vec<f64>,
    r: &NgReference,
    s: &NgStimulus,
    c: &NgTrace,
    e: &NgTrace,
) {
    // Errors are judged against at least a tenth of the open-gate probe
    // response: a kernel the gate has all but blocked is scored in open-gate
    // units (by the gate sweep), not relative to its own tiny size.
    let open_peak = PROBE * r.nmda_ratio * r.output_gain().abs();
    let floor = MIN_KERNEL_FRACTION * open_peak;
    let x = sf::rms(&c.out, &e.out) / range(&e.out).max(floor).max(1e-12);
    nrmse.push(x);
    m.per_stimulus.push((s.name.clone(), x));
    let w = s.window;
    let open = r.open_charge(w).max(1e-12);
    match &s.kind {
        NgKind::Isolated { .. } => {
            let kc = sf::mean_kernel(&c.out, &s.events, w, |_| true);
            let ke = sf::mean_kernel(&e.out, &s.events, w, |_| true);
            if sf::peak(&ke) < floor {
                return;
            }
            let qc: f64 = kc.iter().sum();
            let qe: f64 = ke.iter().sum();
            m.charge_err = m.charge_err.max((qc / qe - 1.0).abs());
            m.shape_err = m.shape_err.max(sf::rms(&kc, &ke) / sf::peak(&ke));
            let off = (sf::rest_level(&c.out, &s.events) - sf::rest_level(&e.out, &s.events)).abs();
            m.rest_offset = m.rest_offset.max(off / sf::peak(&ke));
            let t = match (sf::fit_tau(&kc, r.dt_ms), sf::fit_tau(&ke, r.dt_ms)) {
                (Some(a), Some(b)) => (a / b - 1.0).abs(),
                (None, Some(_)) => f64::INFINITY,
                _ => 0.0,
            };
            m.tau_err = m.tau_err.max(t);
        }
        NgKind::GateSweep { probes, .. } => {
            let qc = group_charges(&c.out, &s.events, w, *probes);
            let qe = group_charges(&e.out, &s.events, w, *probes);
            for (a, b) in qc.iter().zip(&qe) {
                m.gate_err = m.gate_err.max((a - b).abs() / open);
            }
        }
        NgKind::Coincidence { repeats, .. } => {
            let qc = group_charges(&c.out, &s.events, w, *repeats);
            let qe = group_charges(&e.out, &s.events, w, *repeats);
            for (a, b) in qc.iter().zip(&qe) {
                m.coincidence_err = m.coincidence_err.max((a - b).abs() / open);
            }
        }
        NgKind::Drive => {}
    }
}

/// Simulate a design on a suite once and score it against each set of
/// target traces (one trace per stimulus in each set).
pub fn evaluate(
    d: &NgDesign,
    r: &NgReference,
    stims: &[NgStimulus],
    targets: &[&[NgTrace]],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<Vec<NgMetrics>> {
    metrics_with(r, stims, targets, &mut |s| simulate(d, r, s, dev, cfg))
}

/// Score a source of traces (a design of any device family) on a suite
/// against each set of target traces.
pub fn metrics_with(
    r: &NgReference,
    stims: &[NgStimulus],
    targets: &[&[NgTrace]],
    run: &mut dyn FnMut(&NgStimulus) -> Result<(NgTrace, f64)>,
) -> Result<Vec<NgMetrics>> {
    if targets.iter().any(|t| t.len() != stims.len()) {
        return Err(AmesError::invalid("one target trace per stimulus"));
    }
    let mut ms = vec![NgMetrics::default(); targets.len()];
    let mut nr: Vec<Vec<f64>> = vec![Vec::new(); targets.len()];
    let mut sat: f64 = 0.0;
    for (i, s) in stims.iter().enumerate() {
        let (c, f) = run(s)?;
        sat = sat.max(f);
        for (j, t) in targets.iter().enumerate() {
            score(&mut ms[j], &mut nr[j], r, s, &c, &t[i]);
        }
    }
    for (m, x) in ms.iter_mut().zip(&nr) {
        m.nrmse_mean = x.iter().sum::<f64>() / x.len().max(1) as f64;
        m.nrmse_max = x.iter().cloned().fold(0.0, f64::max);
        m.saturation = sat;
    }
    Ok(ms)
}

// ---------------------------------------------------------------- engine vs biology

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GatePoint {
    pub vm_mv: f64,
    /// The engine's gate.
    pub engine: f64,
    /// Jahr-Stevens unblocked fraction B(V).
    pub block: f64,
    /// B(V) (E - V) relative to its peak.
    pub biology: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoincidencePoint {
    pub delta_ms: f64,
    /// NMDA charge over the open-gate charge.
    pub engine: f64,
    pub biology: f64,
}

/// Where the engine's NMDA gate departs from the Mg2+-block biology, from
/// the two references alone (no device). PROPOSED.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgDivergence {
    pub engine_mid_mv: f64,
    pub half_block_mv: f64,
    pub biology_peak_mv: f64,
    pub reversal_mv: f64,
    pub gate_curve: Vec<GatePoint>,
    /// Largest |engine gate - biology| over -80..0 mV, and where.
    pub max_gate_diff: f64,
    pub max_gate_diff_at_mv: f64,
    pub coincidence: Vec<CoincidencePoint>,
    /// Charge of a probe at rest (-70 mV) over the open-gate charge.
    pub rest_charge: (f64, f64),
    /// Charge with the depolarisation 25 ms after / before the spike, over
    /// the charge at rest: (engine, biology).
    pub boost_after_25: (f64, f64),
    pub boost_before_25: (f64, f64),
    /// (sum of extra charge for delta > 0 - for delta < 0) / their sum.
    pub asymmetry: (f64, f64),
    /// Largest |engine - biology| over the coincidence curve (open-gate
    /// charge units).
    pub max_coincidence_diff: f64,
    /// Engine current against the biological current on the held-out drive
    /// stimuli (RMS over the biological current's range).
    pub drive_nrmse: Vec<(String, f64)>,
}

pub fn divergence(r: &NgReference, heldout: &[NgStimulus]) -> NgDivergence {
    let mg = &r.mg;
    let gate_curve = (0..=8)
        .map(|i| {
            let v = -80.0 + 10.0 * f64::from(i);
            GatePoint {
                vm_mv: v,
                engine: r.gate(v),
                block: mg.block(v),
                biology: mg.gate(v),
            }
        })
        .collect();
    let (mut max_gate_diff, mut at) = (0.0f64, -80.0);
    for i in 0..=800 {
        let v = -80.0 + 0.1 * f64::from(i);
        let dlt = (r.gate(v) - mg.gate(v)).abs();
        if dlt > max_gate_diff {
            max_gate_diff = dlt;
            at = v;
        }
    }
    // Each delta as a single trial from rest, so no earlier trial's tail
    // enters its charge.
    let open = r.open_charge(window(r));
    let coincidence: Vec<CoincidencePoint> = COINCIDENCE_DELTAS_MS
        .iter()
        .map(|&dl| {
            let (qe, qb) = coincidence_trial_charges(r, dl);
            CoincidencePoint {
                delta_ms: dl,
                engine: qe / open,
                biology: qb / open,
            }
        })
        .collect();
    let rest = (r.gate(COINCIDENCE_REST_MV), mg.gate(COINCIDENCE_REST_MV));
    let mut drive_nrmse = Vec::new();
    for s in heldout {
        if s.kind == NgKind::Drive {
            let b = biology(r, s);
            let e = engine(r, s);
            drive_nrmse.push((
                s.name.clone(),
                sf::rms(&e.out, &b.out) / range(&b.out).max(1e-12),
            ));
        }
    }
    let at_delta = |dl: f64| coincidence.iter().find(|p| (p.delta_ms - dl).abs() < 1e-9);
    let boost = |dl: f64| {
        at_delta(dl).map_or((f64::NAN, f64::NAN), |p| {
            (p.engine / rest.0, p.biology / rest.1)
        })
    };
    let asym = |pick: &dyn Fn(&CoincidencePoint) -> f64, rest: f64| {
        let (mut pos, mut neg) = (0.0, 0.0);
        for p in &coincidence {
            let extra = pick(p) - rest;
            if p.delta_ms > 0.0 {
                pos += extra;
            } else if p.delta_ms < 0.0 {
                neg += extra;
            }
        }
        if (pos + neg).abs() < 1e-12 {
            0.0
        } else {
            (pos - neg) / (pos + neg)
        }
    };
    let max_coincidence_diff = coincidence
        .iter()
        .map(|p| (p.engine - p.biology).abs())
        .fold(0.0, f64::max);
    NgDivergence {
        engine_mid_mv: ENGINE_GATE_MID_MV,
        half_block_mv: mg.half_block_mv(),
        biology_peak_mv: mg.peak_mv,
        reversal_mv: mg.e_rev_mv,
        gate_curve,
        max_gate_diff,
        max_gate_diff_at_mv: at,
        rest_charge: rest,
        boost_after_25: boost(25.0),
        boost_before_25: boost(-25.0),
        asymmetry: (asym(&|p| p.engine, rest.0), asym(&|p| p.biology, rest.1)),
        max_coincidence_diff,
        coincidence,
        drive_nrmse,
    }
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgCandidate {
    pub name: String,
    pub description: String,
    pub target: Target,
    pub design: NgDesign,
    /// Against its own target, on the training suite (tuning instance).
    pub train: NgMetrics,
    /// Held-out, against its own target.
    pub heldout: Vec<NgMetrics>,
    /// Held-out, against the Mg2+-block biology (the same simulations).
    pub heldout_biology: Vec<NgMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub biology_functional_pass: usize,
    pub biology_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgReport {
    pub schema: u32,
    pub status: String,
    pub reference: NgReference,
    pub device: String,
    pub thresholds: NgThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: NgScales,
    pub divergence: NgDivergence,
    pub candidates: Vec<NgCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NgExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
}

impl Default for NgExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            host_jitter_us: 20.0,
            host_latency_us: sf::HOST_WRITE_LATENCY_US,
        }
    }
}

const HEADROOMS: [f64; 3] = [1.5, 3.0, 6.0];
const TUNE_INSTANCES: u64 = 8;

/// The candidate classes compared, each tuned on the training suite only.
fn classes() -> Vec<(&'static str, &'static str, NgGenome)> {
    use GateImpl::*;
    let base = |gate, dac, adc| NgGenome {
        gate,
        m: 1.0,
        headroom: 3.0,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: true,
        two_point_baseline: gate == BioLut,
    };
    vec![
        (
            "host-gate/16-bit/synced",
            "engine form: the host computes the gate and scales each deposit; 16-bit converters and phase-locked host writes (ASSUMED)",
            base(Host, 16, 16),
        ),
        (
            "host-gate/12-bit/synced",
            "as host-gate/16-bit/synced with 12-bit converters",
            base(Host, 12, 12),
        ),
        (
            "host-gate/12-bit/free",
            "as host-gate/12-bit/synced with free-running host writes",
            NgGenome {
                host_sync: false,
                ..base(Host, 12, 12)
            },
        ),
        (
            "lut-gate/16-bit/synced",
            "engine form on the chip: the membrane potential through a second DAC into a TransferFunction (8-bit SAR + LUT), a Multiplier on the deposit",
            base(Lut, 16, 16),
        ),
        (
            "lut-gate/12-bit/synced",
            "as lut-gate/16-bit/synced with 12-bit converters",
            base(Lut, 12, 12),
        ),
        (
            "pwl-gate/16-bit/synced",
            "engine form on the chip: a clipped-linear gate (minimax slope) and a Multiplier",
            base(Pwl, 16, 16),
        ),
        (
            "comparator-gate/16-bit/synced",
            "engine form on the chip: a comparator at -40 mV switches the deposit on or off",
            base(Comparator, 16, 16),
        ),
        (
            "ungated/16-bit/synced",
            "reduced kernel: the NMDA deposit ignores the membrane potential",
            base(Ungated, 16, 16),
        ),
        (
            "bio/host/16-bit/synced",
            "biological form: the section holds the ungated NMDA conductance; the host multiplies its read by B(V)(E - V)",
            base(BioHost, 16, 16),
        ),
        (
            "bio/host/12-bit/synced",
            "as bio/host/16-bit/synced with 12-bit converters",
            base(BioHost, 12, 12),
        ),
        (
            "bio/lut/16-bit/synced",
            "biological form on the chip: B(V)(E - V) in the LUT on the membrane potential, a Multiplier on the section output; two-point startup baseline",
            base(BioLut, 16, 16),
        ),
        (
            "bio/lut/12-bit/synced",
            "as bio/lut/16-bit/synced with 12-bit converters",
            base(BioLut, 12, 12),
        ),
        (
            "bio/lut/16-bit/synced/one-point",
            "as bio/lut/16-bit/synced with a single startup baseline read (ablation of the two-point calibration)",
            NgGenome {
                two_point_baseline: false,
                ..base(BioLut, 16, 16)
            },
        ),
    ]
}

/// Tune a class on the training suite against its own target: every clock
/// option and headroom, ranked by the worst metric-to-threshold ratio over
/// tuning instances, designs failing the functional verdict on any of them
/// ranked below every design that passes it.
fn tune(
    r: &NgReference,
    g0: &NgGenome,
    train: &[NgStimulus],
    refs: &[NgTrace],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<NgGenome> {
    let sc = scales(r, train);
    let th = NgThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("ng-tune") ^ i),
            ..*cfg
        })
        .collect();
    let gs: Vec<NgGenome> = M_OPTIONS
        .iter()
        .flat_map(|&m| {
            HEADROOMS.iter().map(move |&h| NgGenome {
                m,
                headroom: h,
                ..g0.clone()
            })
        })
        .collect();
    let scored = sf::par_map(&gs, threads, |g| {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(f64::INFINITY);
        }
        let mut w = 0.0f64;
        let mut functional = true;
        for c in &cfgs {
            let m = evaluate(&d, r, train, &[refs], dev, c)?.remove(0);
            functional &= m.functional(&th);
            w = w.max(m.worst_ratio(&th));
        }
        Ok(if functional {
            w
        } else {
            FUNCTIONAL_FAIL_RANK + w
        })
    })?;
    let mut best = (f64::INFINITY, g0.clone());
    for (g, w) in gs.into_iter().zip(scored) {
        if w < best.0 - 1e-12 {
            best = (w, g);
        }
    }
    Ok(best.1)
}

pub fn run(
    bio: &AarnnBioParams,
    dt_ms: f64,
    sensitivity: f64,
    dev: &DeviceModel,
    cfg: &NgExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<NgReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = NgReference::from_bio(bio, dt_ms, sensitivity)?;
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    let th = NgThresholds::default();
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("ng-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("ng-heldout-device") ^ i))
        .collect();
    let sc = scales(&r, &train);
    let refs = |t: Target, stims: &[NgStimulus]| -> Vec<NgTrace> {
        stims.iter().map(|s| t.trace(&r, s)).collect()
    };
    let train_engine = refs(Target::Engine, &train);
    let train_bio = refs(Target::Biology, &train);
    let held_engine = refs(Target::Engine, &heldout);
    let held_bio = refs(Target::Biology, &heldout);
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let target = g0.gate.target();
        let (own_train, own_held) = match target {
            Target::Engine => (&train_engine, &held_engine),
            Target::Biology => (&train_bio, &held_bio),
        };
        let g = tune(&r, &g0, &train, own_train, dev, &tune_cfg, cfg.threads)?;
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let train_m = evaluate(&design, &r, &train, &[own_train], dev, &tune_cfg)?.remove(0);
        let held: Vec<Vec<NgMetrics>> = sf::par_map(&seeds, cfg.threads, |&s| {
            evaluate(
                &design,
                &r,
                &heldout,
                &[own_held, &held_bio],
                dev,
                &SfSimConfig {
                    host_jitter_us: cfg.host_jitter_us,
                    host_latency_us: cfg.host_latency_us,
                    ..SfSimConfig::device(s)
                },
            )
        })?;
        let (mut own, mut bio_m) = (Vec::new(), Vec::new());
        for mut pair in held {
            bio_m.push(pair.remove(1));
            own.push(pair.remove(0));
        }
        let count =
            |ms: &[NgMetrics], f: &dyn Fn(&NgMetrics) -> bool| ms.iter().filter(|m| f(m)).count();
        let functional_pass = count(&own, &|m| m.functional(&th));
        let biological_pass = count(&own, &|m| m.biological(&th));
        let biology_functional_pass = count(&bio_m, &|m| m.functional(&th));
        let biology_pass = count(&bio_m, &|m| m.biological(&th));
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}; against the Mg2+ block {biology_functional_pass}/{n} and {biology_pass}/{n}",
            n = seeds.len()
        ));
        candidates.push(NgCandidate {
            name: name.into(),
            description: description.into(),
            target,
            design,
            train: train_m,
            heldout: own,
            heldout_biology: bio_m,
            functional_pass,
            biological_pass,
            biology_functional_pass,
            biology_pass,
        });
    }
    let div = divergence(&r, &heldout);
    Ok(NgReport {
        schema: NG_SCHEMA,
        status: "SIMULATED".into(),
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED)",
                cfg.host_latency_us,
                cfg.host_jitter_us
            ),
            "12- and 16-bit converters are ASSUMED external parts".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise, the measured integrator leak per section".into(),
            "TransferFunction and Multiplier CAMs: 8-bit SAR on one operand, gain set by a capacitor ratio; neither is decoded on the Pi.Ka, and their accuracy beyond that is not modelled (ASSUMED)".into(),
            "the gate stage runs on a fast CAB clock: its conversion delay (tens of us) is ignored (ASSUMED)".into(),
            "the section is read by the host at the end of each engine step (one step of pipeline latency)".into(),
            "biology: Jahr and Stevens (1990) Mg2+ block, [Mg2+] 1 mM, reversal 0 mV, conductance with the engine's NMDA decay and deposits (no rise time); PROPOSED reference".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        divergence: div,
        reference: r,
        candidates,
    })
}

/// Markdown summary of a report.
pub fn summary(rep: &NgReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# NMDA voltage gate on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: the NMDA branch of `apply_synaptic_filter` at dt = {} ms, tau {} ms, NMDA ratio {}, gate 1 / (1 + exp(-{} (V + 40))) on each deposit. Biology (PROPOSED): Jahr-Stevens Mg2+ block, [Mg2+] {} mM, reversal {} mV, `I = g B(V) (E - V)` relative to its peak at {:.1} mV. Device: {}. Held-out verdicts over {n} device instances. All metrics are PROPOSED.\n\n",
        r.dt_ms,
        r.tau_nmda_ms(),
        r.nmda_ratio,
        r.sensitivity,
        r.mg.mg_mm,
        r.mg.e_rev_mv,
        r.mg.peak_mv,
        rep.device
    ));
    s.push_str("| Design | Target | Clock (Hz) | Functional | Biological | Worst ratio | NRMSE max | Charge | Shape | tau | Gate | Coincidence | vs Mg2+ block: func / bio | Per chip |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let worst = |f: &dyn Fn(&NgMetrics) -> f64| c.heldout.iter().map(f).fold(0.0, f64::max);
        let ratio = worst(&|m| m.worst_ratio(th));
        s.push_str(&format!(
            "| {} | {} | {:.1} | {}/{n} | {}/{n} | {} | {:.2} % | {:.2} % | {:.2} % | {:.2} % | {:.3} | {:.3} | {}/{n} / {}/{n} | {} ({}) |\n",
            c.name,
            match c.target {
                Target::Engine => "engine",
                Target::Biology => "biology",
            },
            c.design.section.f_clk_hz,
            c.functional_pass,
            c.biological_pass,
            if ratio.is_finite() {
                format!("{ratio:.2}")
            } else {
                "inf".into()
            },
            100.0 * worst(&|m| m.nrmse_max),
            100.0 * worst(&|m| m.charge_err),
            100.0 * worst(&|m| m.shape_err),
            100.0 * worst(&|m| m.tau_err),
            worst(&|m| m.gate_err),
            worst(&|m| m.coincidence_err),
            c.biology_functional_pass,
            c.biology_pass,
            c.design.resources.per_chip,
            c.design.resources.limited_by
        ));
    }
    s.push_str(&format!(
        "\nThresholds: functional NRMSE <= {:.0} % (over the target's range, at least a tenth of the open-gate probe peak); biological charge, shape and tau <= {:.0} % for probe kernels at least a tenth of the open-gate kernel; gate and coincidence errors <= {:.2} of the open-gate charge. The worst ratio is the largest metric over its threshold across both verdicts and all instances (below 1 passes both).\n\n",
        100.0 * th.max_nrmse,
        100.0 * th.max_charge_err,
        th.max_gate_err
    ));
    let dv = &rep.divergence;
    s.push_str("## Engine against the Mg2+ block (references only, no device)\n\n");
    s.push_str(&format!(
        "The engine's gate is centred at {:.1} mV; half the receptors are unblocked at {:.1} mV; the biological current per unit conductance peaks at {:.1} mV and reverses at {:.1} mV. Largest gate difference over -80..0 mV: {:.3} at {:.1} mV.\n\n",
        dv.engine_mid_mv,
        dv.half_block_mv,
        dv.biology_peak_mv,
        dv.reversal_mv,
        dv.max_gate_diff,
        dv.max_gate_diff_at_mv
    ));
    s.push_str("| V (mV) | Engine gate | B(V) | B(V)(E - V), relative |\n|---|---|---|---|\n");
    for p in &dv.gate_curve {
        s.push_str(&format!(
            "| {:.0} | {:.3} | {:.3} | {:.3} |\n",
            p.vm_mv, p.engine, p.block, p.biology
        ));
    }
    s.push_str(&format!(
        "\nCoincidence: a probe at t0 and a {COINCIDENCE_DEPOL_MS:.0} ms depolarisation from {COINCIDENCE_REST_MV:.0} to {COINCIDENCE_DEPOL_MV:.0} mV starting at t0 + delta. Charge over the open-gate charge; at rest the engine gives {:.3} and the biology {:.3}.\n\n",
        dv.rest_charge.0, dv.rest_charge.1
    ));
    s.push_str("| delta (ms) | Engine | Biology |\n|---|---|---|\n");
    for p in &dv.coincidence {
        s.push_str(&format!(
            "| {:.0} | {:.3} | {:.3} |\n",
            p.delta_ms, p.engine, p.biology
        ));
    }
    s.push_str(&format!(
        "\n- Depolarisation 25 ms after the spike: charge x{:.2} of rest in the engine, x{:.2} in the biology.\n- Depolarisation 25 ms before the spike: x{:.2} in the engine, x{:.2} in the biology.\n- Asymmetry of the extra charge ((after - before) / total): engine {:.2}, biology {:.2}.\n- Largest coincidence difference: {:.3} of the open-gate charge.\n",
        dv.boost_after_25.0,
        dv.boost_after_25.1,
        dv.boost_before_25.0,
        dv.boost_before_25.1,
        dv.asymmetry.0,
        dv.asymmetry.1,
        dv.max_coincidence_diff
    ));
    for (name, x) in &dv.drive_nrmse {
        s.push_str(&format!(
            "- Engine against biology on `{name}`: NRMSE {:.1} %.\n",
            100.0 * x
        ));
    }
    s.push_str("\n## Codes\n\n| Design | f_clk (Hz) | SYS/CAB div | steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | gate stage | violations |\n|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let b = &c.design.section;
        let stage = match &c.design.stage {
            None => "host".to_string(),
            Some(st) => {
                let kind = if !st.lut.is_empty() {
                    "LUT".to_string()
                } else if let Some((a, k)) = st.pwl {
                    format!("PWL {a:.4} + {k:.4} x")
                } else if let Some(t) = st.threshold {
                    format!("comparator at x = {t:.4}")
                } else {
                    "none".into()
                };
                format!(
                    "{kind}; vm {:.1} +- {:.1} mV; transfer error {:.3}",
                    st.vm_mid_mv, st.vm_half_mv, st.transfer_err
                )
            }
        };
        s.push_str(&format!(
            "| {} | {:.1} | {}/{} | {} | {} | {} | {} | {:.6} / {:.6} | {} | {} | {} |\n",
            c.name,
            b.f_clk_hz,
            b.sys_div,
            b.cab_div,
            b.steps_per_update,
            b.codes.cin,
            b.codes.cint,
            b.codes.cout,
            b.step_decay_target,
            b.step_decay,
            c.design.genome.headroom,
            stage,
            c.design.violations.len()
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

    fn reference() -> NgReference {
        NgReference::from_bio(&AarnnBioParams::default(), 1.0, 0.04).unwrap()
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

    fn genome(gate: GateImpl) -> NgGenome {
        NgGenome {
            gate,
            m: 1.0,
            headroom: 3.0,
            dac_bits: 16,
            adc_bits: 16,
            host_sync: true,
            two_point_baseline: gate == GateImpl::BioLut,
        }
    }

    fn find<'a>(stims: &'a [NgStimulus], name: &str) -> &'a NgStimulus {
        stims.iter().find(|s| s.name == name).unwrap()
    }

    #[test]
    fn the_engine_reference_is_the_engine_kernel() {
        let r = reference();
        let held = suite(&r, Split::HeldOut, 3);
        let s = find(&held, "plateau-heldout");
        let e = engine(&r, s);
        let mut n = 0.0;
        for k in 0..s.raw.len() {
            n = n * r.d() + r.deposit(s.raw[k], s.vm[k]);
            assert!(
                (e.state[k] - n).abs() <= 1e-12 * n.abs().max(1.0),
                "step {k}"
            );
        }
    }

    #[test]
    fn the_mg_block_is_jahr_stevens() {
        let mg = MgBlock::jahr_stevens();
        assert!((mg.block(mg.half_block_mv()) - 0.5).abs() < 1e-12);
        assert!((mg.half_block_mv() + 20.5).abs() < 0.1);
        assert!((mg.gate(mg.peak_mv) - 1.0).abs() < 1e-12);
        assert!(mg.peak_mv > -30.0 && mg.peak_mv < -24.0, "{}", mg.peak_mv);
        assert_eq!(mg.gate(0.0), 0.0);
        assert!(mg.gate(10.0) < 0.0);
        // The negative-slope region: more inward current with depolarisation
        // below the peak.
        assert!(mg.gate(-60.0) > mg.gate(-70.0));
    }

    #[test]
    fn the_engine_ignores_a_depolarisation_after_the_spike() {
        let r = reference();
        let held = suite(&r, Split::HeldOut, 1);
        let dv = divergence(&r, &held);
        assert!(
            (dv.boost_after_25.0 - 1.0).abs() < 1e-9,
            "{:?}",
            dv.boost_after_25
        );
        assert!(dv.boost_after_25.1 > 1.3, "{:?}", dv.boost_after_25);
        assert!(dv.boost_before_25.0 > 1.5, "{:?}", dv.boost_before_25);
    }

    #[test]
    fn an_ideal_host_gate_design_tracks_the_engine() {
        let r = reference();
        let dev = An231e04::default().model;
        let train = suite(&r, Split::Train, 1);
        let held = suite(&r, Split::HeldOut, 1);
        let sc = scales(&r, &train);
        let d = synthesize(&r, &genome(GateImpl::Host), &sc, &dev, 0.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let s = find(&held, "steps-heldout");
        let (c, _) = simulate(&d, &r, s, &dev, &ideal()).unwrap();
        let e = engine(&r, s);
        let x = sf::rms(&c.out, &e.out) / range(&e.out);
        assert!(x < 0.01, "nrmse {x}");
    }

    #[test]
    fn an_ideal_bio_lut_design_tracks_the_biology() {
        let r = reference();
        let dev = An231e04::default().model;
        let train = suite(&r, Split::Train, 1);
        let held = suite(&r, Split::HeldOut, 1);
        let sc = scales(&r, &train);
        let d = synthesize(&r, &genome(GateImpl::BioLut), &sc, &dev, 0.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let st = d.stage.as_ref().unwrap();
        assert!(st.transfer_err < 0.03, "{}", st.transfer_err);
        let s = find(&held, "coincidence");
        let (c, _) = simulate(&d, &r, s, &dev, &ideal()).unwrap();
        let b = biology(&r, s);
        let x = sf::rms(&c.out, &b.out) / range(&b.out);
        assert!(x < 0.02, "nrmse {x}");
    }

    #[test]
    fn the_two_point_baseline_removes_the_voltage_dependent_offset() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 1);
        let held = suite(&r, Split::HeldOut, 1);
        let sc = scales(&r, &train);
        let s = find(&held, "gate-sweep");
        let target = [biology(&r, s)];
        let gate_err = |two_point: bool| {
            let g = NgGenome {
                two_point_baseline: two_point,
                ..genome(GateImpl::BioLut)
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            (0..4)
                .map(|i| {
                    let cfg = SfSimConfig::device(100 + i);
                    evaluate(&d, &r, std::slice::from_ref(s), &[&target], &dev, &cfg).unwrap()[0]
                        .gate_err
                })
                .fold(0.0, f64::max)
        };
        let (two, one) = (gate_err(true), gate_err(false));
        assert!(two < 0.05, "two-point {two}");
        assert!(one > 2.0 * two, "one-point {one}, two-point {two}");
    }

    #[test]
    fn a_chip_gate_costs_the_lut_and_packs_one_per_chip() {
        let r = reference();
        let dev = An231e04::default().model;
        let train = suite(&r, Split::Train, 1);
        let sc = scales(&r, &train);
        let lut = synthesize(&r, &genome(GateImpl::Lut), &sc, &dev, 0.0).unwrap();
        assert_eq!(lut.resources.per_chip, 1);
        assert_eq!(lut.resources.limited_by, "the chip's one LUT");
        let host = synthesize(&r, &genome(GateImpl::Host), &sc, &dev, 0.0).unwrap();
        assert_eq!(host.resources.per_chip, 3);
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 7);
        let b = suite(&r, Split::Train, 7);
        assert_eq!(a, b);
        let h = suite(&r, Split::HeldOut, 7);
        for s in &h {
            assert!(a.iter().all(|t| t.raw != s.raw || t.vm != s.vm));
        }
        assert!(a.iter().chain(&h).all(|s| s.raw.len() <= sf::MAX_STEPS));
    }
}
