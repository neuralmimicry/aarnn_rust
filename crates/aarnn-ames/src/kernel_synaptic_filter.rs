// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Synaptic-filter kernel synthesis (`ames kernel synaptic-filter`).
//!
//! The Runner's synaptic filter (`aarnn::dynamics::apply_synaptic_filter`)
//! is three first-order discrete filters (AMPA, NMDA, GABA). They are fed
//! by the rectified raw synaptic input, with the NMDA deposit gated by a
//! sigmoid of the membrane potential, then summed and scaled. That is the
//! engine's legacy NMDA form (`aarnn_nmda_gate_model =
//! legacy_input_sigmoid`), which this harness pins so its results stay
//! reproducible. The engine's default is now the Mg2+ block: the NMDA
//! section holds the ungated conductance (`nmda_sensitivity = 0` here) and
//! the block scales its readout on the host. On the
//! AN231E04 each branch maps onto a FilterBilinear low-pass section. That
//! is the one analogue stage of this kernel measured on a Pi.Ka (crowpi2,
//! 7 Dec 2026: tau 5 ms-1.02 s on prescaled CAB clocks of 51.3 kHz-250 Hz,
//! mean error 0.32 %).
//!
//! This module asks which realisation of the whole kernel reproduces the
//! engine, and at what cost:
//!
//! - **Branch clocks.** Either step-locked, where each branch runs a few
//!   CAB clocks per engine step so its per-clock pole sits where 8-bit
//!   capacitor codes resolve it, or one shared clock, or the naive fast
//!   clock that treats the section as a continuous filter.
//! - **NMDA gate.** Computed by the host, which already holds the membrane
//!   potential, or omitted (the reduced, ungated kernel).
//! - **Summation.** By the host from three readouts, or by an analogue
//!   summing stage with capacitor-ratio weights.
//! - **Converters and headroom.** Input DAC and readout ADC resolution, and
//!   how far past the training maxima the ranges reach.
//!
//! The kernel is linear in its input. Except for the NMDA gate, which the
//! host applies, a FilterBilinear section clocked at the engine's step
//! rate is the engine's own recurrence. The only differences are the
//! bilinear numerator's half-clock averaging, code quantisation and the
//! device. Each design is simulated clock by clock with:
//!
//! - capacitor-ratio mismatch;
//! - op-amp offsets, removed by a startup baseline read;
//! - noise;
//! - asynchronous host writes and reads with latency and jitter;
//! - converter quantisation;
//! - clipping at the rails.
//!
//! Every figure is SIMULATED. As everywhere in AMES there are two verdicts:
//!
//! - *Functional*: the per-step output matches the engine on held-out
//!   inputs.
//! - *Biological*: the event kernels (charge and shape), the NMDA voltage
//!   dependence, linear summation and each branch's time constant match the
//!   model the kernel encodes.

use ndarray::Array1;
use serde::{Deserialize, Serialize};

use aarnn_an231::routing::BilinearFilter;
use aarnn_rust::aarnn::dynamics::{
    NmdaGate, SynapticDriveParams, apply_synaptic_filter, precalculate_decays,
};
use aarnn_rust::config::AarnnBioParams;

use crate::electrophysiology_model::nmda_gate;
use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::stimulus::Split;
use crate::util;

pub const SF_SCHEMA: u32 = 1;
pub const BRANCHES: [&str; 3] = ["ampa", "nmda", "gaba"];
/// Sign of each branch in the kernel's sum.
const BRANCH_SIGN: [f64; 3] = [1.0, 1.0, -1.0];
/// Host-to-effect latency of one parameter write through `pika serve`
/// (MEASURED on crowpi2, 5 Dec 2026: about 25 us at 32 MHz SPI).
pub const HOST_WRITE_LATENCY_US: f64 = 25.0;
/// Clock dividers as decoded on the Pi.Ka (`aarnn_an231::cam`): the
/// system prescaler divides ACLK by 1 (code 0) or 2 x its code (1-255), and
/// Clock0 by 2 x its code, so both take even divisors up to 510. The
/// datasheet model's odd dividers are not used.
fn sys_divisors() -> impl Iterator<Item = u32> {
    std::iter::once(1).chain((1..=255).map(|c| 2 * c))
}
pub(crate) const MAX_STEPS: usize = 200_000;

// ---------------------------------------------------------------- reference

/// The kernel as the Runner configures it for one site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfReference {
    pub dt_ms: f64,
    pub tau_ms: [f64; 3],
    /// Per-step decay factors from `precalculate_decays`.
    pub decay: [f64; 3],
    pub nmda_ratio: f64,
    pub synaptic_gain: f64,
    pub neuromod_gain: f64,
    pub nmda_sensitivity: f64,
}

impl SfReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64, nmda_sensitivity: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !nmda_sensitivity.is_finite() {
            return Err(AmesError::invalid("nmda_sensitivity is not finite"));
        }
        let p = SynapticDriveParams::from_bio(bio, precalculate_decays(dt_ms, bio));
        Ok(Self {
            dt_ms,
            tau_ms: [bio.ampa_tau_ms, bio.nmda_tau_ms, bio.gaba_tau_ms],
            decay: [p.decay_ampa, p.decay_nmda, p.decay_gaba],
            nmda_ratio: p.nmda_ratio,
            synaptic_gain: p.synaptic_gain,
            neuromod_gain: p.neuromod_excitability_gain,
            nmda_sensitivity,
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

    /// What the engine deposits into each branch at a step, computed by
    /// the host from the raw input and the membrane potential.
    pub fn branch_inputs(&self, raw: f64, vm: f64, gated: bool) -> [f64; 3] {
        let exc = raw.max(0.0);
        let inh = (-raw).max(0.0);
        let g = if gated {
            nmda_gate(self.nmda_sensitivity, vm)
        } else {
            1.0
        };
        [
            exc * (1.0 - self.nmda_ratio),
            exc * self.nmda_ratio * g,
            inh,
        ]
    }

    pub fn output_gain(&self) -> f64 {
        self.synaptic_gain * self.neuromod_gain
    }
}

/// Per-step output and branch states (after the step's deposit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SfTrace {
    pub out: Vec<f64>,
    pub branch: [Vec<f64>; 3],
}

/// The Runner's kernel step by step: the engine function itself, with the
/// legacy input-sigmoid NMDA gate.
pub fn engine(r: &SfReference, s: &SfStimulus) -> SfTrace {
    let p = r.params();
    let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
    let mut raw = Array1::zeros(1);
    let mut vm = Array1::zeros(1);
    let mut tr = SfTrace::default();
    for k in 0..s.raw.len() {
        raw[0] = s.raw[k];
        vm[0] = s.vm[k];
        let out = apply_synaptic_filter(
            &raw,
            &mut a,
            &mut n,
            &mut g,
            Some(&vm),
            NmdaGate::legacy(r.nmda_sensitivity),
            |_| p,
        );
        tr.out.push(out[0]);
        tr.branch[0].push(a[0]);
        tr.branch[1].push(n[0]);
        tr.branch[2].push(g[0]);
    }
    tr
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum SfKind {
    /// Poisson excitation and inhibition, membrane potential an OU process.
    Background,
    /// Sinusoidally rate-modulated excitation.
    RateModulated { mod_hz: f64 },
    /// Synchronous bursts on a sparse background.
    Burst,
    /// Isolated events spaced so every branch decays (kernel metrics).
    Isolated { sign: i8, vm: f64 },
    /// Alternating single and paired excitatory events.
    PairedPulse { interval_ms: f64, vm: f64 },
    /// Membrane potential stepped across the NMDA gate, `probes` events
    /// per level (averaged, as trials are).
    GateSweep { levels_mv: Vec<f64>, probes: usize },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfStimulus {
    pub name: String,
    pub split: Split,
    pub kind: SfKind,
    /// Event onset steps (kernel stimuli).
    pub events: Vec<usize>,
    /// Steps after each onset that belong to its kernel.
    pub window: usize,
    pub raw: Vec<f64>,
    pub vm: Vec<f64>,
}

/// Amplitude of a kernel probe event (a few coincident unit synapses).
const PROBE: f64 = 4.0;

pub(crate) fn steps_for(ms: f64, dt: f64) -> usize {
    (ms / dt).round().max(1.0) as usize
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
    /// Summed weight of the afferents that fire this step at `rate_hz`.
    fn step(&self, rng: &mut fastrand::Rng, rate_hz: f64, dt: f64) -> f64 {
        let p = (rate_hz.max(0.0) * dt / 1000.0).min(1.0);
        self.w.iter().filter(|_| rng.f64() < p).sum()
    }
}

pub(crate) fn ou(
    rng: &mut fastrand::Rng,
    steps: usize,
    dt: f64,
    mean: f64,
    sigma: f64,
) -> Vec<f64> {
    let tau = 20.0;
    let a = (-dt / tau).exp();
    let b = sigma * (1.0 - a * a).sqrt();
    let mut v = mean;
    (0..steps)
        .map(|_| {
            v = mean + a * (v - mean) + b * util::normal(rng);
            v
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn background(
    name: &str,
    split: Split,
    seed: u64,
    dt: f64,
    ms: f64,
    exc_hz: f64,
    inh_hz: f64,
    vm_mean: f64,
) -> SfStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps_for(ms, dt);
    let e = Afferents::new(&mut rng, 40, 0.5, 1.5);
    let i = Afferents::new(&mut rng, 12, 1.0, 2.0);
    let raw = (0..n)
        .map(|_| e.step(&mut rng, exc_hz, dt) - i.step(&mut rng, inh_hz, dt))
        .collect();
    SfStimulus {
        name: name.into(),
        split,
        kind: SfKind::Background,
        events: vec![],
        window: 0,
        raw,
        vm: ou(&mut rng, n, dt, vm_mean, 4.0),
    }
}

fn modulated(name: &str, seed: u64, dt: f64, mod_hz: f64, vm_mean: f64) -> SfStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps_for(1500.0, dt);
    let e = Afferents::new(&mut rng, 40, 0.3, 1.8);
    let i = Afferents::new(&mut rng, 12, 0.8, 2.4);
    let raw = (0..n)
        .map(|k| {
            let t = k as f64 * dt / 1000.0;
            let rate = 10.0 * (1.0 + 0.8 * (std::f64::consts::TAU * mod_hz * t).sin());
            e.step(&mut rng, rate, dt) - i.step(&mut rng, 10.0, dt)
        })
        .collect();
    SfStimulus {
        name: name.into(),
        split: Split::HeldOut,
        kind: SfKind::RateModulated { mod_hz },
        events: vec![],
        window: 0,
        raw,
        vm: ou(&mut rng, n, dt, vm_mean, 6.0),
    }
}

fn bursts(
    name: &str,
    split: Split,
    seed: u64,
    dt: f64,
    lo: usize,
    hi: usize,
    vm_mean: f64,
) -> SfStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps_for(1500.0, dt);
    let e = Afferents::new(&mut rng, 40, 0.5, 1.5);
    let mut raw: Vec<f64> = (0..n).map(|_| e.step(&mut rng, 3.0, dt)).collect();
    let spread = steps_for(3.0, dt);
    let mut t = steps_for(60.0, dt);
    while t + spread < n {
        let size = rng.usize(lo..=hi);
        for _ in 0..size {
            raw[t + rng.usize(0..spread)] += e.w[rng.usize(0..e.w.len())];
        }
        t += steps_for(100.0 + 100.0 * rng.f64(), dt);
    }
    SfStimulus {
        name: name.into(),
        split,
        kind: SfKind::Burst,
        events: vec![],
        window: 0,
        raw,
        vm: ou(&mut rng, n, dt, vm_mean, 8.0),
    }
}

/// Quiet lead before the first kernel event (holds its baseline window).
const KERNEL_LEAD_MS: f64 = 100.0;

fn kernel_window(r: &SfReference) -> usize {
    let tau = r.tau_ms.iter().cloned().fold(0.0, f64::max);
    steps_for(6.0 * tau, r.dt_ms)
}

fn isolated(r: &SfReference, name: &str, split: Split, sign: i8, vm: f64) -> SfStimulus {
    let w = kernel_window(r);
    let lead = steps_for(KERNEL_LEAD_MS, r.dt_ms);
    let count = 8;
    let n = lead + count * w;
    let mut raw = vec![0.0; n];
    let events: Vec<usize> = (0..count).map(|e| lead + e * w).collect();
    for &k in &events {
        raw[k] = f64::from(sign.signum()) * PROBE;
    }
    SfStimulus {
        name: name.into(),
        split,
        kind: SfKind::Isolated { sign, vm },
        events,
        window: w,
        raw,
        vm: vec![vm; n],
    }
}

fn paired(r: &SfReference, name: &str, interval_ms: f64, vm: f64) -> SfStimulus {
    let w = kernel_window(r);
    let lead = steps_for(KERNEL_LEAD_MS, r.dt_ms);
    let gap = steps_for(interval_ms, r.dt_ms);
    let count = 8;
    let n = lead + count * w + gap;
    let mut raw = vec![0.0; n];
    let events: Vec<usize> = (0..count).map(|e| lead + e * w).collect();
    for (j, &k) in events.iter().enumerate() {
        raw[k] = PROBE;
        if j % 2 == 1 {
            raw[k + gap] = PROBE;
        }
    }
    SfStimulus {
        name: name.into(),
        split: Split::HeldOut,
        kind: SfKind::PairedPulse { interval_ms, vm },
        events,
        window: w,
        raw,
        vm: vec![vm; n],
    }
}

/// Probe events per membrane-potential level of the gate sweep.
const GATE_PROBES: usize = 3;

fn gate_sweep(r: &SfReference, name: &str, levels: &[f64]) -> SfStimulus {
    let w = kernel_window(r);
    let lead = steps_for(KERNEL_LEAD_MS, r.dt_ms);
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
    SfStimulus {
        name: name.into(),
        split: Split::HeldOut,
        kind: SfKind::GateSweep {
            levels_mv: levels.to_vec(),
            probes,
        },
        events,
        window: w,
        raw,
        vm,
    }
}

/// Training and held-out suites. They use disjoint seed namespaces and
/// different stimulus kinds: the held-out suite adds rate modulation,
/// larger bursts, unseen membrane potentials, paired pulses and the gate
/// sweep.
pub fn suite(r: &SfReference, split: Split, seed: u64) -> Vec<SfStimulus> {
    let dt = r.dt_ms;
    let s = |name: &str| util::mix(seed, util::tag(name));
    match split {
        Split::Train => vec![
            background(
                "bg-6hz",
                split,
                s("sf-train-bg0"),
                dt,
                1500.0,
                6.0,
                8.0,
                -62.0,
            ),
            background(
                "bg-10hz",
                split,
                s("sf-train-bg1"),
                dt,
                1500.0,
                10.0,
                12.0,
                -58.0,
            ),
            background(
                "bg-14hz",
                split,
                s("sf-train-bg2"),
                dt,
                1500.0,
                14.0,
                8.0,
                -55.0,
            ),
            background(
                "bg-18hz",
                split,
                s("sf-train-bg3"),
                dt,
                1500.0,
                18.0,
                12.0,
                -60.0,
            ),
            bursts("burst-small", split, s("sf-train-burst"), dt, 4, 8, -58.0),
            isolated(r, "iso-exc-60", split, 1, -60.0),
            isolated(r, "iso-inh-60", split, -1, -60.0),
        ],
        Split::HeldOut => vec![
            modulated("mod-3hz", s("sf-heldout-mod0"), dt, 3.0, -52.0),
            modulated("mod-7hz", s("sf-heldout-mod1"), dt, 7.0, -66.0),
            bursts(
                "burst-large",
                split,
                s("sf-heldout-burst0"),
                dt,
                8,
                15,
                -50.0,
            ),
            bursts("burst-mid", split, s("sf-heldout-burst1"), dt, 6, 12, -45.0),
            isolated(r, "iso-exc-75", split, 1, -75.0),
            isolated(r, "iso-exc-45", split, 1, -45.0),
            isolated(r, "iso-exc-25", split, 1, -25.0),
            isolated(r, "iso-inh-50", split, -1, -50.0),
            paired(r, "pair-3ms", 3.0, -50.0),
            paired(r, "pair-7ms", 7.0, -50.0),
            paired(r, "pair-15ms", 15.0, -50.0),
            gate_sweep(
                r,
                "gate-sweep",
                &[-80.0, -70.0, -60.0, -50.0, -40.0, -30.0, -20.0, -10.0],
            ),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateSite {
    /// The host computes the gate from the membrane potential it holds.
    Host,
    /// Reduced kernel: the NMDA deposit ignores the membrane potential.
    Ungated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SumSite {
    /// Three readouts, summed and corrected by the host.
    Host,
    /// A SumInv stage with capacitor-ratio weights; one readout. ASSUMED
    /// layout (SumInv is in no decoded public design).
    Analogue,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "plan")]
pub enum ClockPlan {
    /// Branch b runs `m[b]` CAB clocks per engine step.
    StepLocked { m: [f64; 3] },
    /// One clock for all three branches.
    Shared { f_hz: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfGenome {
    pub clocks: ClockPlan,
    pub gate: GateSite,
    pub sum: SumSite,
    /// Converter and signal ranges as a multiple of the training maxima.
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    /// Host writes phase-locked to the CAB clocks (ASSUMED: the host's
    /// step timer driven from the board's clock), so each held input spans
    /// exactly the same number of ticks. Otherwise the host and chip
    /// clocks are independent and a tick can fall either side of a write.
    #[serde(default)]
    pub host_sync: bool,
}

impl SfGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        match &self.clocks {
            ClockPlan::StepLocked { m } => {
                if m.iter()
                    .any(|x| !(x.is_finite() && *x > 0.0 && *x <= 4096.0))
                {
                    return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
                }
                if m.iter()
                    .any(|x| *x < 1.0 && ((1.0 / x) - (1.0 / x).round()).abs() > 1e-6)
                {
                    return Err(AmesError::invalid(
                        "fewer than one clock per step must be 1/K for a whole K",
                    ));
                }
            }
            ClockPlan::Shared { f_hz } => {
                if !(f_hz.is_finite() && *f_hz > 0.0) {
                    return Err(AmesError::invalid("shared clock must be positive"));
                }
            }
        }
        Ok(())
    }
}

/// Signal ranges measured on the training suite (engine units).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfScales {
    pub input_max: [f64; 3],
    pub state_max: [f64; 3],
    /// max |ampa + nmda - gaba| (before the output gain).
    pub sum_max: f64,
}

/// Signal ranges from the training suite's input statistics, with the
/// NMDA gate taken fully open: the gate depends on the membrane potential,
/// which training cannot bound, but it never exceeds 1. So the ranges
/// bound the gated kernel at any membrane potential for the same input.
pub fn scales(r: &SfReference, train: &[SfStimulus]) -> SfScales {
    let open = SfReference {
        nmda_sensitivity: 0.0,
        ..r.clone()
    };
    let mut sc = SfScales {
        input_max: [0.0; 3],
        state_max: [0.0; 3],
        sum_max: 0.0,
    };
    for s in train {
        let tr = engine(&open, s);
        for k in 0..s.raw.len() {
            let x = open.branch_inputs(s.raw[k], s.vm[k], false);
            for (b, xb) in x.iter().enumerate() {
                sc.input_max[b] = sc.input_max[b].max(*xb);
                sc.state_max[b] = sc.state_max[b].max(tr.branch[b][k]);
            }
            let sum: f64 = (0..3).map(|b| BRANCH_SIGN[b] * tr.branch[b][k]).sum();
            sc.sum_max = sc.sum_max.max(sum.abs());
        }
    }
    for b in 0..3 {
        sc.input_max[b] = sc.input_max[b].max(1e-9);
        sc.state_max[b] = sc.state_max[b].max(1e-9);
    }
    sc.sum_max = sc.sum_max.max(1e-9);
    sc
}

/// One branch as AN231E04 FilterBilinear codes on a planned clock.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchDesign {
    pub branch: String,
    pub f_clk_hz: f64,
    /// Engine steps per CAB clock: 1, or K > 1 for a decimated branch whose
    /// clock runs K times slower than the step. The host then writes the sum
    /// of the K deposits once per block, phase-locked to the tick.
    pub steps_per_update: u32,
    pub sys_div: u32,
    pub cab_div: u32,
    pub codes: BilinearFilter,
    /// Per-clock pole wanted, and realised by the codes.
    pub pole_target: f64,
    pub pole: f64,
    pub tau_ms: f64,
    /// Time constant the codes realise at this clock (bilinear mapping).
    pub tau_realised_ms: f64,
    /// Engine per-step decay vs. the codes' per-step decay.
    pub step_decay_target: f64,
    pub step_decay: f64,
    /// The pole needed a capacitor ratio outside 1/255..255.
    pub clamped: bool,
    /// Engine units at full-scale input and output.
    pub input_fs: f64,
    pub state_fs: f64,
    /// Exact host correction for the codes' nominal gain.
    pub host_gain_correction: f64,
    /// Continuous equivalent for a PCB/SPICE model (inverting active low
    /// pass), for a 1 pF capacitor unit (ASSUMED unit; R scales with it).
    pub spice_r_in_ohm: f64,
    pub spice_r_f_ohm: f64,
    pub spice_c_f_farad: f64,
}

/// Capacitor-ratio weights of the analogue summing stage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SumDesign {
    pub weights: [f64; 3],
    pub realised: [f64; 3],
    pub clamped: bool,
    pub sum_fs: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfResources {
    pub opamps: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    pub clock_domains: u32,
    /// Instances per chip and the resource that limits it. Instances with
    /// the same time constants share clock domains.
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// The value for step k is read at the end of step k: one step of
    /// pipeline latency for the Runner.
    pub latency_steps: u32,
    /// Layouts this design needs that no decoded public design contains.
    pub unseen_layouts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfDesign {
    pub genome: SfGenome,
    pub branches: Vec<BranchDesign>,
    pub sum: Option<SumDesign>,
    pub resources: SfResources,
    pub violations: Vec<String>,
}

/// The realisable CAB clock nearest `f` (relative error), as (f, sys, div).
pub fn realise_clock(f: f64, dev: &DeviceModel) -> (f64, u32, u32) {
    let mut best = (f64::INFINITY, (dev.aclk_hz / 2.0, 1, 2));
    for s in sys_divisors() {
        let d = 2.0 * (dev.aclk_hz / (2.0 * f64::from(s) * f)).round();
        for dd in [d - 2.0, d, d + 2.0] {
            if dd < 2.0 || dd > f64::from(dev.div_max) {
                continue;
            }
            let fr = dev.aclk_hz / (f64::from(s) * dd);
            let e = (fr / f).ln().abs();
            if e < best.0 {
                best = (e, (fr, s, dd as u32));
            }
        }
    }
    best.1
}

/// Codes whose discrete pole Cint/(Cint+Cout+leak) is nearest `p` (log
/// error); ties keep the larger sum (finer input-gain resolution). `leak` is
/// the integrator leak in Cout units (G / f_clk, see
/// [`DeviceModel::integrator_leak_cout_hz`]).
pub(crate) fn pole_codes(p: f64, leak: f64) -> (u8, u8, bool) {
    let leak = leak.max(0.0);
    let clamped = !(p > 1.0 / (256.0 + leak) && p < 255.0 / (256.0 + leak));
    let mut best = (f64::INFINITY, 0u32, 1u8, 1u8);
    for cint in 1u32..=255 {
        let want = f64::from(cint) * (1.0 - p) / p.max(1e-12) - leak;
        let c0 = want.round();
        for c in [c0 - 1.0, c0, c0 + 1.0] {
            if !(1.0..=255.0).contains(&c) {
                continue;
            }
            let cout = c as u32;
            let pr = f64::from(cint) / (f64::from(cint + cout) + leak);
            let e = (pr.ln() - p.ln()).abs();
            let sum = cint + cout;
            if e < best.0 - 1e-15 || ((e - best.0).abs() <= 1e-15 && sum > best.1) {
                best = (e, sum, cint as u8, cout as u8);
            }
        }
    }
    (best.2, best.3, clamped)
}

/// One first-order FilterBilinear section to synthesise.
pub(crate) struct SectionSpec<'a> {
    pub name: &'a str,
    pub tau_ms: f64,
    /// The engine's per-step decay.
    pub decay: f64,
    /// Largest per-step deposit (engine units) and state.
    pub input_max: f64,
    pub state_max: f64,
    pub headroom: f64,
    pub f_want: f64,
    pub host_sync: bool,
    /// The input comes from another stage on the chip, not from host
    /// writes. A decimated section then samples it once per tick instead of
    /// receiving a block sum, and the host-write sampling rules do not
    /// apply. Its full scale is then `input_fs / onchip_block_gain`.
    pub on_chip: bool,
    /// Put the state rail at the steady state of a held full-scale input
    /// (Cin = Cout, so g / (1 - p) = 1): the state can then clip only when
    /// the input does. `state_max` is unused.
    pub rail_at_input_ss: bool,
}

/// Engine-equivalent deposit of one tick of a decimated section that
/// samples an on-chip input once every `k` steps: (1 - d^k) / (1 - d).
pub(crate) fn onchip_block_gain(decay: f64, k: u32) -> f64 {
    if k <= 1 || (1.0 - decay).abs() < 1e-15 {
        f64::from(k.max(1))
    } else {
        (1.0 - decay.powi(k as i32)) / (1.0 - decay)
    }
}

/// Codes, clock and ranges for one section. Pushes any violation
/// (unrealisable clock or pole, unsafe host sampling) prefixed by its name.
pub(crate) fn synth_section(
    s: &SectionSpec,
    dt_ms: f64,
    hold_ms: f64,
    dev: &DeviceModel,
    violations: &mut Vec<String>,
) -> BranchDesign {
    let dt_s = dt_ms / 1000.0;
    let (f, sys_div, cab_div) = realise_clock(s.f_want, dev);
    if f < dev.cab_clock_min_hz || f > dev.cab_clock_max_hz {
        violations.push(format!(
            "{}: CAB clock {f:.1} Hz outside {:.0}-{:.0} Hz",
            s.name, dev.cab_clock_min_hz, dev.cab_clock_max_hz
        ));
    }
    let clocks_per_step = f * dt_s;
    let decimated = clocks_per_step < 1.0 - 1e-9;
    let k = if decimated {
        (1.0 / clocks_per_step).round().max(2.0)
    } else {
        1.0
    };
    if s.on_chip {
        // Sampled from the chip's own signal: no host-write timing.
    } else if decimated && !s.host_sync {
        violations.push(format!(
            "{}: a clock {k:.0}x slower than the step needs host writes phase-locked to it (the host sums the deposits between ticks)",
            s.name
        ));
    } else if !decimated && !s.host_sync && 1000.0 / f >= hold_ms {
        violations.push(format!(
            "{}: CAB clock period {:.3} ms is not shorter than the {hold_ms:.3} ms a host input is surely held: an input can fall between ticks",
            s.name,
            1000.0 / f
        ));
    }
    let p_t = s.decay.powf(1.0 / clocks_per_step);
    // The nominal integrator leak acts as more Cout: size the pole for it.
    let leak = dev.integrator_leak_cout_hz.max(0.0) / f;
    let (cint, cout, clamped) = pole_codes(p_t, leak);
    if clamped {
        violations.push(format!(
            "{}: per-clock pole {p_t:.6} needs a ratio outside 1/255..255",
            s.name
        ));
    }
    // The leak adds to Cout in the pole and the input gain alike.
    let (ci, co) = (f64::from(cint), f64::from(cout) + leak);
    let p = ci / (ci + co);
    let step_decay = p.powf(clocks_per_step);
    // Per-step gain from a held normalised input to the output:
    // g (1 - P) / (1 - p), g = Cin / (Cint + Cout). The engine deposits
    // the input once per step, so it must equal X / S.
    // A decimated branch takes each block's summed input in one tick.
    let per_cin = if decimated {
        1.0 / (ci + co)
    } else {
        (1.0 - step_decay) / ((1.0 - p) * (ci + co))
    };
    let kfac = if decimated && s.on_chip {
        onchip_block_gain(s.decay, k as u32)
    } else {
        k
    };
    let mut input_fs = s.input_max * s.headroom * kfac;
    let mut state_fs = s.state_max * s.headroom;
    let cin = if s.rail_at_input_ss {
        // A held full-scale input settles at g / (1 - p) = Cin / Cout of
        // the rail, per clock or per decimated tick alike (Cout with the
        // leak, Cin the nearest code).
        state_fs = input_fs / (per_cin * co);
        f64::from(cout)
    } else {
        let want_cin = input_fs / state_fs / per_cin;
        let cin = util::finite_or(want_cin, 1.0).round().clamp(1.0, 255.0);
        if want_cin < 0.5 {
            // Even Cin = 1 deposits too much: widen the input range.
            input_fs = state_fs * per_cin * cin;
        } else if want_cin > 255.5 {
            state_fs = input_fs / (per_cin * cin);
        }
        cin
    };
    let nominal = per_cin * cin;
    let host_gain_correction = (input_fs / state_fs) / nominal;
    let codes = BilinearFilter {
        cin: cin as u8,
        cint,
        cout,
    };
    let (rin, rf, cf) = codes.rc_equivalent(f, 1.0e-12);
    BranchDesign {
        branch: s.name.into(),
        f_clk_hz: f,
        steps_per_update: k as u32,
        sys_div,
        cab_div,
        codes,
        pole_target: p_t,
        pole: p,
        tau_ms: s.tau_ms,
        tau_realised_ms: codes.tau_s_leaky(f, leak) * 1000.0,
        step_decay_target: s.decay,
        step_decay,
        clamped,
        input_fs,
        state_fs,
        host_gain_correction,
        spice_r_in_ohm: rin,
        spice_r_f_ohm: rf,
        spice_c_f_farad: cf,
    }
}

/// `host_jitter_us` is the 1-sigma timing jitter of the host's writes.
/// The CAB clock is asynchronous to the host, so a clock period longer
/// than the step minus the writes' timing spread (6 sigma) can let a held
/// input fall between two ticks and never be sampled.
pub fn synthesize(
    r: &SfReference,
    g: &SfGenome,
    sc: &SfScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<SfDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let dt_s = r.dt_ms / 1000.0;
    let mut violations = Vec::new();
    let mut branches = Vec::with_capacity(3);
    for b in 0..3 {
        let f_want = match &g.clocks {
            ClockPlan::StepLocked { m } => m[b] / dt_s,
            ClockPlan::Shared { f_hz } => *f_hz,
        };
        branches.push(synth_section(
            &SectionSpec {
                name: BRANCHES[b],
                tau_ms: r.tau_ms[b],
                decay: r.decay[b],
                input_max: sc.input_max[b],
                state_max: sc.state_max[b],
                headroom: g.headroom,
                f_want,
                host_sync: g.host_sync,
                on_chip: false,
                rail_at_input_ss: false,
            },
            r.dt_ms,
            hold_ms,
            dev,
            &mut violations,
        ));
    }
    let sum = match g.sum {
        SumSite::Host => None,
        SumSite::Analogue => {
            let sum_fs = sc.sum_max * g.headroom;
            let mut weights = [0.0; 3];
            let mut realised = [0.0; 3];
            let mut clamped = false;
            for b in 0..3 {
                let w = branches[b].state_fs * branches[b].host_gain_correction / sum_fs;
                let (q, c) = best_ratio(w, dev.cap_units_max);
                weights[b] = BRANCH_SIGN[b] * w;
                realised[b] = BRANCH_SIGN[b] * q;
                clamped |= c;
            }
            if clamped {
                violations.push("summing weight outside 1/255..255".into());
            }
            Some(SumDesign {
                weights,
                realised,
                clamped,
                sum_fs,
            })
        }
    };
    let mut f_distinct: Vec<f64> = branches.iter().map(|b| b.f_clk_hz).collect();
    f_distinct.sort_by(f64::total_cmp);
    f_distinct.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let opamps = 3 + u32::from(g.sum == SumSite::Analogue);
    let outputs = if g.sum == SumSite::Analogue { 1 } else { 3 };
    let inputs = 3;
    let clock_domains = f_distinct.len() as u32;
    let by_opamps = dev.opamps / opamps;
    let by_io = dev.io_cells / (inputs + outputs);
    let by_clocks = if clock_domains <= dev.clock_domains {
        u32::MAX
    } else {
        0
    };
    let per_chip = by_opamps.min(by_io).min(by_clocks);
    let limited_by = if per_chip == by_io {
        "analogue I/O cells"
    } else if per_chip == by_opamps {
        "op-amps"
    } else {
        "clock domains"
    }
    .to_string();
    let mut unseen = Vec::new();
    if g.sum == SumSite::Analogue {
        unseen.push("SumInv (analogue summing stage)".into());
    }
    unseen.push("analogue input per branch from the host (only the LUT path is measured)".into());
    unseen.push("analogue readout to the host (the Pi.Ka has no ADC path)".into());
    Ok(SfDesign {
        genome: g.clone(),
        branches,
        sum,
        resources: SfResources {
            opamps,
            analogue_inputs: inputs,
            analogue_outputs: outputs,
            clock_domains,
            per_chip,
            limited_by,
            host_writes_per_step: inputs,
            host_reads_per_step: outputs,
            latency_steps: 1,
            unseen_layouts: unseen,
        },
        violations,
    })
}

// ---------------------------------------------------------------- simulator

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SfSimConfig {
    pub mismatch_seed: u64,
    pub mismatch: bool,
    pub offsets: bool,
    pub autonull: bool,
    pub noise: bool,
    pub converters: bool,
    pub host_timing: bool,
    /// Host write latency (MEASURED, see [`HOST_WRITE_LATENCY_US`]).
    pub host_latency_us: f64,
    /// 1-sigma jitter of each host write and read (ASSUMED).
    pub host_jitter_us: f64,
}

impl SfSimConfig {
    pub fn device(mismatch_seed: u64) -> Self {
        Self {
            mismatch_seed,
            mismatch: true,
            offsets: true,
            autonull: true,
            noise: true,
            converters: true,
            host_timing: true,
            host_latency_us: HOST_WRITE_LATENCY_US,
            host_jitter_us: 20.0,
        }
    }
}

pub(crate) fn quantise(x: f64, bits: u8, on: bool) -> f64 {
    let x = x.clamp(-1.0, 1.0);
    if !on {
        return x;
    }
    let q = f64::from(1u32 << (bits - 1));
    (x * q).round() / q
}

/// Multiplicative capacitor-ratio error of one ratio.
pub(crate) fn cap_mismatch(cfg: &SfSimConfig, dev: &DeviceModel, rng: &mut fastrand::Rng) -> f64 {
    if cfg.mismatch {
        1.0 + util::normal(rng) * dev.cap_ratio_sigma
    } else {
        1.0
    }
}

/// One op-amp's input offset, normalised to the half-rail full scale.
pub(crate) fn opamp_offset(cfg: &SfSimConfig, dev: &DeviceModel, rng: &mut fastrand::Rng) -> f64 {
    let os_sigma = if cfg.autonull {
        250.0e-6
    } else {
        dev.opamp_offset_sigma_v
    };
    if cfg.offsets {
        util::normal(rng) * os_sigma / (dev.rail_v / 2.0)
    } else {
        0.0
    }
}

pub(crate) fn host_latency_ms(cfg: &SfSimConfig) -> f64 {
    if cfg.host_timing {
        cfg.host_latency_us / 1000.0
    } else {
        0.0
    }
}

/// One host timing draw (ms), truncated at 3 sigma.
pub(crate) fn host_jitter_ms(cfg: &SfSimConfig, rng: &mut fastrand::Rng) -> f64 {
    if cfg.host_timing {
        util::truncated_normal(rng, cfg.host_jitter_us, 3.0 * cfg.host_jitter_us) / 1000.0
    } else {
        0.0
    }
}

/// Host write and read times (ms) for `n` steps. Step k's write lands
/// after its latency, its read at the step's end; a write never precedes
/// the previous read.
pub(crate) fn host_times(
    n: usize,
    dt: f64,
    cfg: &SfSimConfig,
    trng: &mut fastrand::Rng,
) -> (Vec<f64>, Vec<f64>) {
    let lat = host_latency_ms(cfg);
    let mut write_t = Vec::with_capacity(n);
    let mut read_t = Vec::with_capacity(n);
    for k in 0..n {
        let rd = (k + 1) as f64 * dt + host_jitter_ms(cfg, trng);
        read_t.push(rd);
        let wr = k as f64 * dt + lat + host_jitter_ms(cfg, trng);
        write_t.push(wr);
    }
    for k in 1..n {
        if write_t[k] <= read_t[k - 1] {
            write_t[k] = read_t[k - 1] + 1.0e-3;
        }
    }
    (write_t, read_t)
}

/// Samples taken and samples at a rail (DAC inputs and section outputs).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RailCount {
    pub samples: usize,
    pub railed: usize,
}

/// One device instance of a section: realised pole and input gain per
/// tick, offset and per-tick noise (normalised units).
#[derive(Debug, Clone, Copy)]
pub(crate) struct SectionInstance {
    pub p: f64,
    pub g: f64,
    pub os: f64,
    pub noise_sigma: f64,
    pub period_ms: f64,
}

impl SectionInstance {
    /// The zero-input operating point (offset only).
    pub fn y0(&self) -> f64 {
        if self.p < 1.0 {
            self.g * self.os / (1.0 - self.p)
        } else {
            0.0
        }
    }
}

/// One section's integrator leak (Cout units x Hz): the nominal value, and
/// with mismatch a per-instance draw of 1 sigma clipped to nominal +- sigma
/// (2 +- 2 on the Pi.Ka: the measured bound). Drawn from its own stream so
/// that a device without a leak keeps every other draw.
pub(crate) fn section_leak(bd: &BranchDesign, dev: &DeviceModel, cfg: &SfSimConfig) -> f64 {
    let g = dev.integrator_leak_cout_hz.max(0.0);
    let sigma = dev.integrator_leak_sigma_cout_hz.max(0.0);
    if !cfg.mismatch || sigma == 0.0 {
        return g;
    }
    let mut rng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("sf-leak:{}", bd.branch)),
    ));
    (g + util::truncated_normal(&mut rng, sigma, sigma)).max(0.0)
}

/// Draw a section's mismatch and offset (in that order, from `rng`).
pub(crate) fn section_instance(
    bd: &BranchDesign,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    rng: &mut fastrand::Rng,
) -> SectionInstance {
    let (ci, co, cn) = (
        f64::from(bd.codes.cint),
        f64::from(bd.codes.cout),
        f64::from(bd.codes.cin),
    );
    let out_ratio =
        (co + section_leak(bd, dev, cfg) / bd.f_clk_hz) / ci * cap_mismatch(cfg, dev, rng);
    let in_ratio = cn / ci * cap_mismatch(cfg, dev, rng);
    let os = opamp_offset(cfg, dev, rng);
    let noise_sigma = if cfg.noise {
        dev.noise_v_per_rthz * (bd.f_clk_hz / 2.0).sqrt() / (dev.rail_v / 2.0)
    } else {
        0.0
    };
    SectionInstance {
        p: 1.0 / (1.0 + out_ratio),
        g: in_ratio / (1.0 + out_ratio),
        os,
        noise_sigma,
        period_ms: 1000.0 / bd.f_clk_hz,
    }
}

/// First tick (ms). Random (independent clocks) or half a period after
/// the nominal write (phase-locked host), so jitter smaller than half a
/// period never moves a write across a tick. A decimated section ticks half
/// a step after the write that ends each block.
pub(crate) fn first_tick(
    bd: &BranchDesign,
    host_sync: bool,
    lat: f64,
    dt: f64,
    trng: &mut fastrand::Rng,
) -> f64 {
    let period_ms = 1000.0 / bd.f_clk_hz;
    let k_up = bd.steps_per_update.max(1) as usize;
    if !host_sync {
        trng.f64() * period_ms
    } else if k_up > 1 {
        lat + (k_up as f64 - 0.5) * dt
    } else {
        lat + 0.5 * period_ms
    }
}

/// What each host write sets a section's input to (normalised,
/// DAC-quantised). A decimated section is written once per block, at its
/// last step, with the block's sum.
pub(crate) fn host_writes(
    deposits: impl Iterator<Item = f64>,
    k_up: usize,
    input_fs: f64,
    dac_bits: u8,
    converters: bool,
    cnt: &mut RailCount,
) -> Vec<Option<f64>> {
    let mut acc = 0.0;
    deposits
        .enumerate()
        .map(|(k, x)| {
            acc += x;
            if (k + 1) % k_up != 0 {
                return None;
            }
            let v = std::mem::take(&mut acc) / input_fs;
            cnt.samples += 1;
            if v.abs() > 1.0 {
                cnt.railed += 1;
            }
            Some(quantise(v, dac_bits, converters))
        })
        .collect()
}

/// The input a host-written section holds at time t (queries must not go
/// back in time).
pub(crate) fn held_input<'a>(
    write_t: &'a [f64],
    v_in: &'a [Option<f64>],
) -> impl FnMut(f64) -> f64 + 'a {
    let mut next = 0usize;
    let mut held = 0.0;
    move |t| {
        while next < write_t.len() && write_t[next] <= t {
            if let Some(v) = v_in[next] {
                held = v;
            }
            next += 1;
        }
        held
    }
}

/// Run one section tick by tick from `t0`, its input given by `input(t)`
/// at each tick. Returns its output at each read; `ticks`, when given,
/// receives every (tick time, output).
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_section(
    si: &SectionInstance,
    t0: f64,
    input: &mut dyn FnMut(f64) -> f64,
    read_t: &[f64],
    trng: &mut fastrand::Rng,
    cnt: &mut RailCount,
    mut ticks: Option<&mut Vec<(f64, f64)>>,
    diverged: &str,
) -> Result<Vec<f64>> {
    let mut t = t0;
    let mut y = si.y0();
    let mut u_prev = si.os;
    let mut out = Vec::with_capacity(read_t.len());
    for &read in read_t {
        while t <= read {
            let u = input(t) + si.os;
            y = si.p * y + si.g * 0.5 * (u + u_prev);
            if si.noise_sigma > 0.0 {
                y += util::normal(trng) * si.noise_sigma;
            }
            if !y.is_finite() {
                return Err(AmesError::invalid(diverged.to_string()));
            }
            cnt.samples += 1;
            if y.abs() >= 1.0 {
                cnt.railed += 1;
                y = y.clamp(-1.0, 1.0);
            }
            if let Some(tk) = ticks.as_deref_mut() {
                tk.push((t, y));
            }
            u_prev = u;
            t += si.period_ms;
        }
        out.push(y);
    }
    Ok(out)
}

/// Simulate a design clock by clock. Returns the host's per-step estimate
/// of the kernel output and branch states, and the fraction of samples at
/// a rail.
pub fn simulate(
    d: &SfDesign,
    r: &SfReference,
    s: &SfStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(SfTrace, f64)> {
    let n = s.raw.len();
    if n == 0 || n > MAX_STEPS || s.vm.len() != n {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps (vm {}); allowed 1..={MAX_STEPS}",
            s.name,
            s.vm.len()
        )));
    }
    let dt = r.dt_ms;
    let gated = d.genome.gate == GateSite::Host;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("sf-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("sf-timing:{}", s.name)),
    ));
    let (write_t, read_t) = host_times(n, dt, cfg, &mut trng);
    let lat = host_latency_ms(cfg);
    // Inputs as the host writes them (normalised, DAC-quantised).
    let inputs: Vec<[f64; 3]> = (0..n)
        .map(|k| r.branch_inputs(s.raw[k], s.vm[k], gated))
        .collect();
    let mut est = SfTrace::default();
    let mut ys: [Vec<f64>; 3] = Default::default();
    let mut baselines = [0.0; 3];
    let mut operating = [0.0; 3];
    let mut cnt = RailCount::default();
    for (b, bd) in d.branches.iter().enumerate() {
        let si = section_instance(bd, dev, cfg, &mut rng);
        let k_up = bd.steps_per_update.max(1) as usize;
        let t0 = first_tick(bd, d.genome.host_sync, lat, dt, &mut trng);
        operating[b] = si.y0();
        baselines[b] = quantise(si.y0(), d.genome.adc_bits, cfg.converters);
        let v_in = host_writes(
            inputs.iter().map(|x| x[b]),
            k_up,
            bd.input_fs,
            d.genome.dac_bits,
            cfg.converters,
            &mut cnt,
        );
        let mut input = held_input(&write_t, &v_in);
        ys[b] = run_section(
            &si,
            t0,
            &mut input,
            &read_t,
            &mut trng,
            &mut cnt,
            None,
            &format!("branch {} diverged on {}", BRANCHES[b], s.name),
        )?;
    }
    let (mut samples, mut railed) = (cnt.samples, cnt.railed);
    let gain = r.output_gain();
    match &d.sum {
        None => {
            for b in 0..3 {
                let bd = &d.branches[b];
                est.branch[b] = ys[b]
                    .iter()
                    .map(|&y| {
                        (quantise(y, d.genome.adc_bits, cfg.converters) - baselines[b])
                            * bd.state_fs
                            * bd.host_gain_correction
                    })
                    .collect();
            }
            est.out = (0..n)
                .map(|k| {
                    (0..3)
                        .map(|b| BRANCH_SIGN[b] * est.branch[b][k])
                        .sum::<f64>()
                        * gain
                })
                .collect();
        }
        Some(sd) => {
            let w: Vec<f64> = (0..3)
                .map(|b| sd.realised[b] * cap_mismatch(cfg, dev, &mut rng))
                .collect();
            let os = opamp_offset(cfg, dev, &mut rng);
            // Baseline read with zero input: the branches sit at their
            // offset operating points.
            let zero: f64 = (0..3).map(|b| w[b] * operating[b]).sum::<f64>() + os;
            let base = quantise(zero, d.genome.adc_bits, cfg.converters);
            est.out = (0..n)
                .map(|k| {
                    let mut v: f64 = (0..3).map(|b| w[b] * ys[b][k]).sum::<f64>() + os;
                    samples += 1;
                    if v.abs() >= 1.0 {
                        railed += 1;
                        v = v.clamp(-1.0, 1.0);
                    }
                    (quantise(v, d.genome.adc_bits, cfg.converters) - base) * sd.sum_fs * gain
                })
                .collect();
        }
    }
    Ok((est, railed as f64 / samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfThresholds {
    /// Functional: per-step RMS error over the engine output's range.
    pub max_nrmse: f64,
    /// Biological: event charge, kernel shape (RMS over peak), the NMDA
    /// voltage dependence (charge error over the open-gate NMDA charge),
    /// linear summation, and each branch's time constant.
    pub max_charge_err: f64,
    pub max_shape_err: f64,
    pub max_gate_err: f64,
    pub max_summation_err: f64,
    pub max_tau_err: f64,
}

impl Default for SfThresholds {
    fn default() -> Self {
        Self {
            max_nrmse: 0.05,
            max_charge_err: 0.05,
            max_shape_err: 0.05,
            max_gate_err: 0.05,
            max_summation_err: 0.05,
            max_tau_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SfMetrics {
    pub nrmse_mean: f64,
    pub nrmse_max: f64,
    pub charge_err: f64,
    pub shape_err: f64,
    pub gate_err: f64,
    pub summation_err: f64,
    /// Per-branch time-constant error; `None` when the design exposes no
    /// branch readout (analogue sum).
    pub tau_err: Option<[f64; 3]>,
    /// Fraction of samples at a rail (a DAC input or a section output).
    pub saturation: f64,
    /// Largest pre-event resting level of the circuit's output relative
    /// to the engine's probe-event peak (a tonic current the engine does
    /// not have). Reported, not part of either verdict.
    pub rest_offset: f64,
    pub per_stimulus: Vec<(String, f64)>,
}

impl SfMetrics {
    pub fn functional(&self, th: &SfThresholds) -> bool {
        self.nrmse_max <= th.max_nrmse
    }

    /// The worst metric as a fraction of its threshold, over both verdicts
    /// (E_bio in the AMES README): at most 1 when both pass.
    pub fn worst_ratio(&self, th: &SfThresholds) -> f64 {
        let tau = self
            .tau_err
            .map_or(0.0, |t| t.iter().cloned().fold(0.0, f64::max));
        [
            self.nrmse_max / th.max_nrmse,
            self.charge_err / th.max_charge_err,
            self.shape_err / th.max_shape_err,
            self.gate_err / th.max_gate_err,
            self.summation_err / th.max_summation_err,
            tau / th.max_tau_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }
    pub fn biological(&self, th: &SfThresholds) -> bool {
        self.charge_err <= th.max_charge_err
            && self.shape_err <= th.max_shape_err
            && self.gate_err <= th.max_gate_err
            && self.summation_err <= th.max_summation_err
            && self
                .tau_err
                .is_none_or(|t| t.iter().all(|&e| e <= th.max_tau_err))
    }
}

/// Steps before an event whose mean is its baseline: tens of
/// milliseconds, as a patch-clamp baseline is taken, so a readout that
/// toggles between converter codes at rest does not bias the charge.
pub(crate) const PRE_STEPS: usize = 50;

/// The resting level of a kernel stimulus: the mean over every pre-event
/// window, so one well-estimated baseline serves all its events (a
/// per-event baseline's error is multiplied by the window length).
pub(crate) fn rest_level(x: &[f64], events: &[usize]) -> f64 {
    let (mut sum, mut n) = (0.0, 0usize);
    for &e in events {
        let lo = e.saturating_sub(PRE_STEPS);
        sum += x[lo..e].iter().sum::<f64>();
        n += e - lo;
    }
    if n == 0 { 0.0 } else { sum / n as f64 }
}

/// Event-averaged kernel relative to the stimulus's resting level, as a
/// postsynaptic current is measured.
pub(crate) fn mean_kernel(
    x: &[f64],
    events: &[usize],
    w: usize,
    pick: impl Fn(usize) -> bool,
) -> Vec<f64> {
    let mut k = vec![0.0; w];
    let mut c = 0usize;
    let base = rest_level(x, events);
    for (j, &e) in events.iter().enumerate() {
        if !pick(j) || e + w > x.len() {
            continue;
        }
        for i in 0..w {
            k[i] += x[e + i] - base;
        }
        c += 1;
    }
    if c > 0 {
        for v in &mut k {
            *v /= c as f64;
        }
    }
    k
}

pub(crate) fn rms(a: &[f64], b: &[f64]) -> f64 {
    let n = a.len().min(b.len()).max(1);
    (a.iter().zip(b).map(|(x, y)| (x - y).powi(2)).sum::<f64>() / n as f64).sqrt()
}

pub(crate) fn peak(a: &[f64]) -> f64 {
    a.iter().fold(0.0f64, |m, x| m.max(x.abs())).max(1e-12)
}

/// Time constant from a single-exponential decay: log-linear fit over the
/// samples between 80 % and 10 % of the peak, after the peak.
pub(crate) fn fit_tau(k: &[f64], dt: f64) -> Option<f64> {
    let pk = peak(k);
    let ip = (0..k.len())
        .max_by(|&a, &b| k[a].abs().total_cmp(&k[b].abs()))
        .unwrap_or(0);
    let pts: Vec<(f64, f64)> = k
        .iter()
        .enumerate()
        .skip(ip + 1)
        .filter(|(_, x)| x.abs() <= 0.8 * pk && x.abs() >= 0.1 * pk)
        .map(|(i, x)| (i as f64 * dt, x.abs().ln()))
        .collect();
    if pts.len() < 3 {
        return None;
    }
    let n = pts.len() as f64;
    let (sx, sy) = pts.iter().fold((0.0, 0.0), |a, p| (a.0 + p.0, a.1 + p.1));
    let (mx, my) = (sx / n, sy / n);
    let (num, den) = pts.iter().fold((0.0, 0.0), |a, p| {
        (a.0 + (p.0 - mx) * (p.1 - my), a.1 + (p.0 - mx).powi(2))
    });
    let slope = num / den;
    (slope < 0.0).then(|| -1.0 / slope)
}

/// Score a design on a suite.
pub fn evaluate(
    d: &SfDesign,
    r: &SfReference,
    stims: &[SfStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<SfMetrics> {
    metrics_with(r, stims, d.sum.is_none(), &mut |s| {
        simulate(d, r, s, dev, cfg)
    })
}

/// Score a source of traces (a design of any device family) on a suite.
/// `branch_taus`: the source exposes its branch states, so each branch's
/// time constant is scored.
pub fn metrics_with(
    r: &SfReference,
    stims: &[SfStimulus],
    branch_taus: bool,
    run: &mut dyn FnMut(&SfStimulus) -> Result<(SfTrace, f64)>,
) -> Result<SfMetrics> {
    let mut m = SfMetrics::default();
    let mut nrmse = Vec::new();
    let mut sat: f64 = 0.0;
    let mut tau = [0.0f64; 3];
    let mut tau_seen = [false; 3];
    for s in stims {
        let e = engine(r, s);
        let (c, sfrac) = run(s)?;
        sat = sat.max(sfrac);
        let lo = e.out.iter().cloned().fold(f64::INFINITY, f64::min);
        let hi = e.out.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let x = rms(&c.out, &e.out) / (hi - lo).max(1e-12);
        nrmse.push(x);
        m.per_stimulus.push((s.name.clone(), x));
        let w = s.window;
        match &s.kind {
            SfKind::Isolated { sign, .. } => {
                let kc = mean_kernel(&c.out, &s.events, w, |_| true);
                let ke = mean_kernel(&e.out, &s.events, w, |_| true);
                let qc: f64 = kc.iter().sum();
                let qe: f64 = ke.iter().sum();
                m.charge_err = m.charge_err.max((qc / qe - 1.0).abs());
                let off = (rest_level(&c.out, &s.events) - rest_level(&e.out, &s.events)).abs();
                m.rest_offset = m.rest_offset.max(off / peak(&ke));
                m.shape_err = m.shape_err.max(rms(&kc, &ke) / peak(&ke));
                if branch_taus {
                    let branches: &[usize] = if *sign < 0 { &[2] } else { &[0, 1] };
                    for &b in branches {
                        let kb = mean_kernel(&c.branch[b], &s.events, w, |_| true);
                        if let Some(t) = fit_tau(&kb, r.dt_ms) {
                            // The engine's discrete decay is exact at the
                            // steps: compare with its own fitted constant.
                            let kref = mean_kernel(&e.branch[b], &s.events, w, |_| true);
                            let tref = fit_tau(&kref, r.dt_ms).unwrap_or(r.tau_ms[b]);
                            tau[b] = tau[b].max((t / tref - 1.0).abs());
                            tau_seen[b] = true;
                        }
                    }
                }
            }
            SfKind::PairedPulse { interval_ms, .. } => {
                let gap = steps_for(*interval_ms, r.dt_ms);
                let single = mean_kernel(&c.out, &s.events, w, |j| j % 2 == 0);
                let pair = mean_kernel(&c.out, &s.events, w, |j| j % 2 == 1);
                let pair_e = mean_kernel(&e.out, &s.events, w, |j| j % 2 == 1);
                let linear: Vec<f64> = (0..w)
                    .map(|i| single[i] + if i >= gap { single[i - gap] } else { 0.0 })
                    .collect();
                m.summation_err = m.summation_err.max(rms(&pair, &linear) / peak(&pair_e));
            }
            SfKind::GateSweep { probes, .. } => {
                let open = PROBE * r.nmda_ratio * (1.0 - r.decay[1].powi(w as i32))
                    / (1.0 - r.decay[1])
                    * r.output_gain();
                let (bc, be) = (rest_level(&c.out, &s.events), rest_level(&e.out, &s.events));
                let q = |x: &[f64], b: f64, ev: usize| -> f64 {
                    x[ev..(ev + w).min(x.len())].iter().map(|v| v - b).sum()
                };
                // One point of the gate curve per level: the mean charge of
                // its probes.
                for level in s.events.chunks((*probes).max(1)) {
                    let k = level.len() as f64;
                    let qc: f64 = level.iter().map(|&ev| q(&c.out, bc, ev)).sum::<f64>() / k;
                    let qe: f64 = level.iter().map(|&ev| q(&e.out, be, ev)).sum::<f64>() / k;
                    m.gate_err = m.gate_err.max((qc - qe).abs() / open.max(1e-12));
                }
            }
            _ => {}
        }
    }
    m.nrmse_mean = nrmse.iter().sum::<f64>() / nrmse.len().max(1) as f64;
    m.nrmse_max = nrmse.iter().cloned().fold(0.0, f64::max);
    m.saturation = sat;
    if branch_taus {
        m.tau_err = Some([0, 1, 2].map(|b| if tau_seen[b] { tau[b] } else { f64::INFINITY }));
    }
    Ok(m)
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfCandidate {
    pub name: String,
    pub description: String,
    pub design: SfDesign,
    pub train: SfMetrics,
    pub heldout: Vec<SfMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfReport {
    pub schema: u32,
    pub status: String,
    pub reference: SfReference,
    pub device: String,
    pub thresholds: SfThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: SfScales,
    pub candidates: Vec<SfCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SfExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
}

impl Default for SfExperimentConfig {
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

pub(crate) fn par_map<T: Sync, U: Send>(
    items: &[T],
    threads: usize,
    f: impl Fn(&T) -> Result<U> + Sync,
) -> Result<Vec<U>> {
    let threads = if threads == 0 {
        std::thread::available_parallelism().map_or(4, |n| n.get())
    } else {
        threads
    }
    .clamp(1, 64);
    let chunk = items.len().div_ceil(threads).max(1);
    let parts: Vec<Result<Vec<U>>> = std::thread::scope(|sc| {
        let hs: Vec<_> = items
            .chunks(chunk)
            .map(|c| sc.spawn(|| c.iter().map(&f).collect::<Result<Vec<U>>>()))
            .collect();
        hs.into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(AmesError::invalid("evaluation thread panicked")))
            })
            .collect()
    });
    let mut out = Vec::with_capacity(items.len());
    for p in parts {
        out.extend(p?);
    }
    Ok(out)
}

/// Clocks per step tried for each branch. Below one, the branch is
/// decimated: one tick every 15, 12, 8, 6, 4, 3 or 2 steps (62.7 Hz is the
/// measured floor; at dt = 1 ms, 16 steps would need 62.5 Hz, which the
/// dividers cannot make above it).
pub(crate) const M_OPTIONS: [f64; 14] = [
    1.0 / 15.0,
    1.0 / 12.0,
    0.125,
    1.0 / 6.0,
    0.25,
    1.0 / 3.0,
    0.5,
    1.0,
    2.0,
    4.0,
    8.0,
    16.0,
    32.0,
    64.0,
];
const HEADROOMS: [f64; 3] = [1.5, 3.0, 6.0];

/// The candidate classes compared, each tuned on the training suite only.
fn classes() -> Vec<(&'static str, &'static str, SfGenome)> {
    let base = |clocks, gate, sum, dac, adc| SfGenome {
        clocks,
        gate,
        sum,
        headroom: 3.0,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: false,
    };
    let lock = ClockPlan::StepLocked { m: [1.0; 3] };
    vec![
        (
            "step-locked/host-sum/12-bit",
            "per-branch clocks locked to the engine step; host gate and sum; 12-bit converters (ASSUMED external)",
            base(lock.clone(), GateSite::Host, SumSite::Host, 12, 12),
        ),
        (
            "step-locked/host-sum/12-bit/synced",
            "as step-locked/host-sum/12-bit with host writes phase-locked to the CAB clocks (ASSUMED)",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Host, 12, 12)
            },
        ),
        (
            "step-locked/analogue-sum/12-bit/synced",
            "as step-locked/analogue-sum/12-bit with host writes phase-locked to the CAB clocks (ASSUMED)",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Analogue, 12, 12)
            },
        ),
        (
            "step-locked/host-sum/16-bit",
            "per-branch clocks; host gate and sum; 16-bit converters (ASSUMED external, e.g. a 16-bit SAR ADC at >= 3 kS/s per channel)",
            base(lock.clone(), GateSite::Host, SumSite::Host, 16, 16),
        ),
        (
            "step-locked/host-sum/16-bit/synced",
            "as step-locked/host-sum/16-bit with host writes phase-locked to the CAB clocks (ASSUMED)",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Host, 16, 16)
            },
        ),
        (
            "step-locked/analogue-sum/16-bit/synced",
            "analogue sum, one 16-bit readout, 16-bit input DACs, phase-locked host writes (ASSUMED)",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Analogue, 16, 16)
            },
        ),
        (
            "step-locked/analogue-sum/12-16-bit/synced",
            "analogue sum, 12-bit input DACs and one 16-bit readout, phase-locked host writes (ASSUMED): separates the DAC and ADC contributions",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Analogue, 12, 16)
            },
        ),
        (
            "step-locked/analogue-sum/14-bit/synced",
            "analogue sum, 14-bit converters, phase-locked host writes (ASSUMED): the resolution floor",
            SfGenome {
                host_sync: true,
                ..base(lock.clone(), GateSite::Host, SumSite::Analogue, 14, 14)
            },
        ),
        (
            "step-locked/host-sum/8-10-bit",
            "as above with the chip's 8-bit LUT as input DAC and a 10-bit ADC (MCP3008 class, ASSUMED)",
            base(lock.clone(), GateSite::Host, SumSite::Host, 8, 10),
        ),
        (
            "step-locked/analogue-sum/12-bit",
            "per-branch clocks; host gate; SumInv summing stage, one readout",
            base(lock.clone(), GateSite::Host, SumSite::Analogue, 12, 12),
        ),
        (
            "shared-clock/host-sum/12-bit",
            "one clock domain for all branches; host gate and sum",
            base(
                ClockPlan::Shared { f_hz: 1000.0 },
                GateSite::Host,
                SumSite::Host,
                12,
                12,
            ),
        ),
        (
            "fast-clock/host-sum/12-bit",
            "the continuous approximation: all branches at 1 MHz",
            base(
                ClockPlan::Shared { f_hz: 1.0e6 },
                GateSite::Host,
                SumSite::Host,
                12,
                12,
            ),
        ),
        (
            "step-locked/ungated/12-bit",
            "reduced kernel: NMDA deposit independent of the membrane potential",
            base(lock, GateSite::Ungated, SumSite::Host, 12, 12),
        ),
    ]
}

/// Tune a class on the training suite: clocks per branch (step-locked:
/// chosen per branch, the branches being independent given the host
/// inputs) or the shared clock, then the headroom.
fn tune(
    r: &SfReference,
    g0: &SfGenome,
    train: &[SfStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<SfGenome> {
    let sc = scales(r, train);
    let score = |g: &SfGenome| -> Result<(f64, [f64; 3])> {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        let mut err = 0.0f64;
        // Branch errors pool the whole suite and are normalised by the
        // branch's largest value in it: a branch is silent on some stimuli
        // (GABA on excitatory probes), where a per-stimulus range is zero.
        let mut sse = [0.0f64; 3];
        let mut count = 0usize;
        for s in train {
            let e = engine(r, s);
            let (c, _) = simulate(&d, r, s, dev, cfg)?;
            let range = |x: &[f64]| {
                x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
                    - x.iter().cloned().fold(f64::INFINITY, f64::min)
            };
            err = err.max(rms(&c.out, &e.out) / range(&e.out).max(1e-12));
            if d.sum.is_none() {
                for (b, acc) in sse.iter_mut().enumerate() {
                    *acc += c.branch[b]
                        .iter()
                        .zip(&e.branch[b])
                        .map(|(x, y)| (x - y).powi(2))
                        .sum::<f64>();
                }
            }
            count += s.raw.len();
        }
        let berr = [0, 1, 2].map(|b| (sse[b] / count.max(1) as f64).sqrt() / sc.state_max[b]);
        Ok((err + if d.violations.is_empty() { 0.0 } else { 1.0 }, berr))
    };
    let mut g = g0.clone();
    match &g0.clocks {
        ClockPlan::StepLocked { .. } => {
            // Branch errors need branch readouts: score the clocks with the
            // host-summed equivalent (the branch sections are the same).
            let gs: Vec<SfGenome> = M_OPTIONS
                .iter()
                .map(|&m| SfGenome {
                    clocks: ClockPlan::StepLocked { m: [m; 3] },
                    sum: SumSite::Host,
                    ..g0.clone()
                })
                .collect();
            let scored = par_map(&gs, threads, |g| {
                let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
                let (_, berr) = score(g)?;
                // A branch whose own clock or pole is unrealisable at this
                // m is not a candidate for that branch.
                let bad: Vec<bool> = d.violations.iter().fold(vec![false; 3], |mut v, msg| {
                    for b in 0..3 {
                        if msg.starts_with(BRANCHES[b]) {
                            v[b] = true;
                        }
                    }
                    v
                });
                Ok((berr, bad))
            })?;
            let mut m = [1.0; 3];
            for b in 0..3 {
                let mut best = f64::INFINITY;
                for (i, (berr, bad)) in scored.iter().enumerate() {
                    let e = berr[b] + if bad[b] { 1.0 } else { 0.0 };
                    if e < best - 1e-12 {
                        best = e;
                        m[b] = M_OPTIONS[i];
                    }
                }
            }
            g.clocks = ClockPlan::StepLocked { m };
        }
        ClockPlan::Shared { f_hz } if *f_hz < 1.0e5 => {
            let opts = [250.0, 500.0, 1000.0, 2000.0, 2500.0];
            let gs: Vec<SfGenome> = opts
                .iter()
                .map(|&f| SfGenome {
                    clocks: ClockPlan::Shared { f_hz: f },
                    ..g0.clone()
                })
                .collect();
            let scored = par_map(&gs, threads, |g| score(g).map(|x| x.0))?;
            let i = (0..scored.len())
                .min_by(|&a, &b| scored[a].total_cmp(&scored[b]))
                .unwrap_or(0);
            g = gs[i].clone();
        }
        ClockPlan::Shared { .. } => {}
    }
    let gs: Vec<SfGenome> = HEADROOMS
        .iter()
        .map(|&h| SfGenome {
            headroom: h,
            ..g.clone()
        })
        .collect();
    let scored = par_map(&gs, threads, |g| score(g).map(|x| x.0))?;
    let i = (0..scored.len())
        .min_by(|&a, &b| scored[a].total_cmp(&scored[b]))
        .unwrap_or(0);
    let g = gs[i].clone();
    if matches!(g.clocks, ClockPlan::StepLocked { .. }) {
        return refine(r, g, train, dev, cfg, threads);
    }
    Ok(g)
}

/// Tuning device instances for the refinement: drawn from the training
/// namespace, never from the held-out seeds.
const REFINE_INSTANCES: u64 = 8;
const REFINE_PASSES: usize = 2;
/// Added to the refinement score of a design that fails the functional
/// verdict on a tuning instance (scores of passing designs stay below it
/// unless a ratio exceeds it).
pub(crate) const FUNCTIONAL_FAIL_RANK: f64 = 1.0e3;

/// Coordinate descent on the training suite: each branch's clock, then the
/// headroom, chosen to minimise the worst metric-to-threshold ratio over a
/// few tuning instances. The branch-error choice above is a functional
/// proxy; at 12 bits it can prefer a clock whose readout floor fails the
/// biological metrics.
fn refine(
    r: &SfReference,
    g0: SfGenome,
    train: &[SfStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<SfGenome> {
    let sc = scales(r, train);
    let th = SfThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..REFINE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("sf-refine") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &SfGenome| -> Result<f64> {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(f64::INFINITY);
        }
        // A design that fails the functional verdict on any tuning instance
        // ranks below every design that passes it: otherwise, when the
        // biological verdict is out of reach (12-bit readouts on slow
        // kernels), the descent can trade the functional verdict for a lower
        // worst ratio.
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
    let pick = |gs: Vec<SfGenome>, best: (f64, SfGenome)| -> Result<(f64, SfGenome)> {
        let scored = par_map(&gs, threads, worst)?;
        let mut best = best;
        for (g, w) in gs.into_iter().zip(scored) {
            if w < best.0 - 1e-9 {
                best = (w, g);
            }
        }
        Ok(best)
    };
    let mut best = (worst(&g0)?, g0);
    for _ in 0..REFINE_PASSES {
        let before = best.0;
        for b in 0..3 {
            let ClockPlan::StepLocked { m } = &best.1.clocks else {
                break;
            };
            let gs = M_OPTIONS
                .iter()
                .filter(|&&x| x != m[b])
                .map(|&x| {
                    let mut mm = *m;
                    mm[b] = x;
                    SfGenome {
                        clocks: ClockPlan::StepLocked { m: mm },
                        ..best.1.clone()
                    }
                })
                .collect();
            best = pick(gs, best)?;
        }
        let gs = HEADROOMS
            .iter()
            .filter(|&&h| h != best.1.headroom)
            .map(|&h| SfGenome {
                headroom: h,
                ..best.1.clone()
            })
            .collect();
        best = pick(gs, best)?;
        if best.0 >= before - 1e-9 {
            break;
        }
    }
    Ok(best.1)
}

pub fn run(
    bio: &AarnnBioParams,
    dt_ms: f64,
    nmda_sensitivity: f64,
    dev: &DeviceModel,
    cfg: &SfExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<SfReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = SfReference::from_bio(bio, dt_ms, nmda_sensitivity)?;
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    let th = SfThresholds::default();
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("sf-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("sf-heldout-device") ^ i))
        .collect();
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let g = tune(&r, &g0, &train, dev, &tune_cfg, cfg.threads)?;
        let sc = scales(&r, &train);
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let train_m = evaluate(&design, &r, &train, dev, &tune_cfg)?;
        let held: Vec<SfMetrics> = par_map(&seeds, cfg.threads, |&s| {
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
        let functional_pass = held.iter().filter(|m| m.functional(&th)).count();
        let biological_pass = held.iter().filter(|m| m.biological(&th)).count();
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}",
            n = seeds.len()
        ));
        candidates.push(SfCandidate {
            name: name.into(),
            description: description.into(),
            design,
            train: train_m,
            heldout: held,
            functional_pass,
            biological_pass,
        });
    }
    let sc = scales(&r, &train);
    Ok(SfReport {
        schema: SF_SCHEMA,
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
            "12-, 14- and 16-bit converters are ASSUMED external parts; the 8-bit input uses the chip's LUT path (measured gain within 0.9 %), the 10-bit ADC is ASSUMED (MCP3008 class)".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise".into(),
            "branch outputs read by the host at the end of each engine step (one step of pipeline latency)".into(),
            "SumInv is not in any decoded public design (analogue-sum designs are ASSUMED layouts)".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        candidates,
    })
}

/// Markdown summary of a report.
pub fn summary(rep: &SfReport) -> String {
    let th = &rep.thresholds;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# Synaptic-filter kernel on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: the Runner's `apply_synaptic_filter` at dt = {} ms, tau AMPA/NMDA/GABA = {}/{}/{} ms, NMDA ratio {}, gate sensitivity {}. Device: {}. Held-out verdicts over {n} device instances.\n\n",
        rep.reference.dt_ms,
        rep.reference.tau_ms[0],
        rep.reference.tau_ms[1],
        rep.reference.tau_ms[2],
        rep.reference.nmda_ratio,
        rep.reference.nmda_sensitivity,
        rep.device
    ));
    s.push_str("| Design | Clocks (Hz) | Functional | Biological | NRMSE max | Charge | Shape | Gate | Sum | tau max | Rest offset | Per chip |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let worst = |f: &dyn Fn(&SfMetrics) -> f64| c.heldout.iter().map(f).fold(0.0, f64::max);
        let tau = c
            .heldout
            .iter()
            .filter_map(|m| m.tau_err.map(|t| t.iter().cloned().fold(0.0, f64::max)))
            .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |y| y.max(x))));
        let clocks: Vec<String> = c
            .design
            .branches
            .iter()
            .map(|b| format!("{:.0}", b.f_clk_hz))
            .collect();
        s.push_str(&format!(
            "| {} | {} | {}/{n} | {}/{n} | {:.2} % | {:.2} % | {:.2} % | {:.3} | {:.2} % | {} | {:.2} % | {} ({}) |\n",
            c.name,
            clocks.join(" / "),
            c.functional_pass,
            c.biological_pass,
            100.0 * worst(&|m| m.nrmse_max),
            100.0 * worst(&|m| m.charge_err),
            100.0 * worst(&|m| m.shape_err),
            worst(&|m| m.gate_err),
            100.0 * worst(&|m| m.summation_err),
            tau.map_or("n/a".into(), |t| format!("{:.2} %", 100.0 * t)),
            100.0 * worst(&|m| m.rest_offset),
            c.design.resources.per_chip,
            c.design.resources.limited_by
        ));
    }
    s.push_str(&format!(
        "\nThresholds: functional NRMSE <= {:.0} %; biological charge, shape, summation and tau <= {:.0} %, gate error <= {:.2} of the open-gate NMDA charge.\n\n",
        100.0 * th.max_nrmse,
        100.0 * th.max_charge_err,
        th.max_gate_err
    ));
    s.push_str("## Codes\n\n| Design | Branch | f_clk (Hz) | SYS/CAB div | Cin | Cint | Cout | step decay (engine / codes) | violations |\n|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        for b in &c.design.branches {
            s.push_str(&format!(
                "| {} | {} | {:.1} | {}/{} | {} | {} | {} | {:.6} / {:.6} | {} |\n",
                c.name,
                b.branch,
                b.f_clk_hz,
                b.sys_div,
                b.cab_div,
                b.codes.cin,
                b.codes.cint,
                b.codes.cout,
                b.step_decay_target,
                b.step_decay,
                c.design
                    .violations
                    .iter()
                    .filter(|v| v.starts_with(&b.branch))
                    .count()
            ));
        }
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

    fn reference() -> SfReference {
        SfReference::from_bio(&AarnnBioParams::default(), 1.0, 0.04).unwrap()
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

    #[test]
    fn pole_codes_hit_the_engine_decay() {
        let r = reference();
        for b in 0..3 {
            let (ci, co, clamped) = pole_codes(r.decay[b], 0.0);
            assert!(!clamped || b == 1, "branch {b}");
            let p = f64::from(ci) / f64::from(u32::from(ci) + u32::from(co));
            if !clamped {
                assert!((p.ln() / r.decay[b].ln() - 1.0).abs() < 0.02, "{b}: {p}");
            }
        }
    }

    #[test]
    fn clocks_are_realisable_multiples_of_the_step() {
        let dev = An231e04::pika_measured().model;
        // Down to one tick every 15 steps (66.7 Hz): exact on the decoded
        // even dividers, at or above the measured floor.
        for f in [
            1000.0 / 15.0,
            1000.0 / 12.0,
            125.0,
            1000.0,
            2000.0,
            8000.0,
            32000.0,
        ] {
            let (fr, s, d) = realise_clock(f, &dev);
            assert!((fr / f - 1.0).abs() < 1e-9, "{f}: {fr}");
            assert!(fr >= dev.cab_clock_min_hz, "{f}");
            assert!(sys_divisors().any(|x| x == s) && d % 2 == 0 && d >= 2 && d <= dev.div_max);
        }
        // One tick every 16 steps would need 62.5 Hz: the nearest divider
        // pair is neither exact (it would drift off the step) nor above the
        // measured floor.
        let (fr, _, _) = realise_clock(62.5, &dev);
        assert!(
            (fr / 62.5 - 1.0).abs() > 1e-6 && fr < dev.cab_clock_min_hz,
            "{fr}"
        );
    }

    #[test]
    fn an_ideal_step_locked_design_tracks_the_engine() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let g = SfGenome {
            clocks: ClockPlan::StepLocked {
                m: [32.0, 2.0, 16.0],
            },
            gate: GateSite::Host,
            sum: SumSite::Host,
            headroom: 3.0,
            dac_bits: 12,
            adc_bits: 12,
            host_sync: false,
        };
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let m = evaluate(&d, &r, &train, &dev, &ideal()).unwrap();
        // Ideal device: only the bilinear half-clock averaging and code
        // quantisation remain.
        assert!(m.nrmse_max < 0.05, "{m:?}");
        assert!(m.charge_err < 0.02, "{m:?}");
    }

    #[test]
    fn the_naive_fast_clock_cannot_realise_the_slow_branches() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let g = SfGenome {
            clocks: ClockPlan::Shared { f_hz: 1.0e6 },
            gate: GateSite::Host,
            sum: SumSite::Host,
            headroom: 3.0,
            dac_bits: 12,
            adc_bits: 12,
            host_sync: false,
        };
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        assert!(d.branches.iter().all(|b| b.clamped), "{:?}", d.violations);
    }

    #[test]
    fn phase_locked_host_writes_remove_the_nmda_hold_error() {
        // At two CAB clocks per step a host write that is not locked to the
        // CAB clock can be sampled once, twice or three times, so an
        // event's NMDA deposit can be off by half. Locked writes are
        // sampled exactly twice.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let s = isolated(&r, "t", Split::HeldOut, 1, -25.0);
        let e = engine(&r, &s);
        let worst = |sync: bool, seed: u64| {
            let g = SfGenome {
                clocks: ClockPlan::StepLocked {
                    m: [32.0, 2.0, 16.0],
                },
                gate: GateSite::Host,
                sum: SumSite::Host,
                headroom: 3.0,
                dac_bits: 16,
                adc_bits: 16,
                host_sync: sync,
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            let cfg = SfSimConfig {
                mismatch_seed: seed,
                host_timing: true,
                host_latency_us: HOST_WRITE_LATENCY_US,
                host_jitter_us: 20.0,
                ..ideal()
            };
            let (c, _) = simulate(&d, &r, &s, &dev, &cfg).unwrap();
            (0..s.events.len())
                .map(|i| {
                    let kc = mean_kernel(&c.branch[1], &s.events, s.window, |j| j == i);
                    let ke = mean_kernel(&e.branch[1], &s.events, s.window, |j| j == i);
                    (kc.iter().sum::<f64>() / ke.iter().sum::<f64>() - 1.0).abs()
                })
                .fold(0.0, f64::max)
        };
        // The tick phase is drawn per device seed; about one seed in seven
        // puts a tick within the host jitter of a write.
        let free = (1..=64).map(|seed| worst(false, seed)).fold(0.0, f64::max);
        let locked = (1..=64).map(|seed| worst(true, seed)).fold(0.0, f64::max);
        assert!(free > 0.4, "unlocked worst event error {free}");
        assert!(locked < 0.01, "locked worst event error {locked}");
    }

    #[test]
    fn a_decimated_branch_realises_a_slow_nmda_kernel() {
        // The GA's NMDA range reaches 300 ms. Per step 1 - d = 1/300 is below
        // the codes' 1/256, so no clock of one or more ticks per step can
        // hold it. One tick every two steps, with the host writing each
        // block's sum, can.
        let bio = AarnnBioParams {
            nmda_tau_ms: 300.0,
            ..AarnnBioParams::default()
        };
        let r = SfReference::from_bio(&bio, 1.0, 0.04).unwrap();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let design = |m: f64, sync: bool| {
            let g = SfGenome {
                clocks: ClockPlan::StepLocked { m: [32.0, m, 8.0] },
                gate: GateSite::Host,
                sum: SumSite::Host,
                headroom: 3.0,
                dac_bits: 16,
                adc_bits: 16,
                host_sync: sync,
            };
            synthesize(&r, &g, &sc, &dev, 20.0).unwrap()
        };
        assert!(design(1.0, true).branches[1].clamped);
        assert!(!design(0.5, false).violations.is_empty());
        let d = design(0.5, true);
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        assert_eq!(d.branches[1].steps_per_update, 2);
        let m = evaluate(&d, &r, &train, &dev, &ideal()).unwrap();
        assert!(m.charge_err < 0.02, "{m:?}");
        assert!(m.tau_err.unwrap()[1] < 0.02, "{m:?}");
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        let b = suite(&r, Split::Train, 5);
        assert_eq!(a, b);
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(h.iter().all(|y| y.name != x.name || y.raw != x.raw));
        }
        assert!(h.iter().any(|s| matches!(s.kind, SfKind::GateSweep { .. })));
    }

    #[test]
    fn the_engine_reference_is_the_engine_kernel() {
        // A unit excitatory event at a fully open gate deposits
        // (1 - r) into AMPA and r into NMDA, then decays by the engine's
        // factors.
        let r = SfReference::from_bio(&AarnnBioParams::default(), 1.0, 0.0).unwrap();
        let s = isolated(&r, "t", Split::Train, 1, -60.0);
        let e = engine(&r, &s);
        let k = s.events[0];
        assert!((e.branch[0][k] - PROBE * (1.0 - r.nmda_ratio)).abs() < 1e-12);
        assert!((e.branch[1][k] - PROBE * r.nmda_ratio).abs() < 1e-12);
        assert!((e.branch[0][k + 1] - e.branch[0][k] * r.decay[0]).abs() < 1e-12);
    }
}
