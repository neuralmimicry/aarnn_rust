// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Active-dendrite kernel synthesis (`ames kernel active-dendrite`).
//!
//! The Runner's active dendritic compartment
//! (`aarnn::dynamics::apply_active_dendritic_compartment`) runs once per
//! hidden neuron per step, on the current that reaches the dendrite:
//!
//! ```text
//! drive   = 0.75 max(I, 0) + 0.25 max(stim, 0) bf
//! ca      <- ca d_ca + influx drive
//! trigger = over / (1 + over),  over = max(ca - threshold, 0)
//! plateau <- plateau d_p + trigger (1 - d_p)
//! I       <- I (1 + gain_p plateau bf)  (a quarter of the boost if I < 0)
//! ```
//!
//! The calcium state is a leaky integrator, so a FilterBilinear section
//! holds it exactly as it holds a synaptic branch (see
//! `kernel_synaptic_filter`). The question here is where the nonlinear
//! trigger goes. Four realisations are compared:
//!
//! - **host-trigger**: the host reads calcium through an ADC and computes
//!   trigger, plateau and gain digitally.
//! - **lut-trigger**: the chip's lookup table maps calcium to the trigger
//!   and a second section integrates the plateau; the host reads the
//!   plateau. TransferFunction and the routing between the stages are not
//!   decoded (ASSUMED layout).
//! - **comparator**: calcium is compared with the threshold by the CAB's
//!   comparator and the host samples the digital line. Every part of this
//!   path is decoded or measured on the Pi.Ka: the LUT input path, the
//!   FilterBilinear section, the comparator and the IO5 lines. But a
//!   comparator gives a binary trigger, not `over / (1 + over)`.
//! - **comparator-dither**: as above, with the comparator's reference
//!   swept by a periodic waveform shaped so that the fraction of time
//!   calcium exceeds it is `over / (1 + over)`. The host averages its
//!   samples. The comparison against a waveform is ASSUMED.
//!
//! Every figure is SIMULATED. As everywhere in AMES there are two verdicts:
//!
//! - *Functional*: the dendritic boost of the current (output minus input)
//!   matches the engine per step on held-out inputs.
//! - *Biological*: the steady plateau-vs-drive curve, the plateau onset,
//!   the absence of a plateau below threshold, the calcium and plateau time
//!   constants and the current gain match the model the kernel encodes.

use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::{
    ActiveDendriteSpec, DendriteStructureSignal, apply_active_dendritic_compartment,
};
use aarnn_rust::config::AarnnBioParams;

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, HOST_WRITE_LATENCY_US, MAX_STEPS, RailCount, SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const AD_SCHEMA: u32 = 1;
/// Digital lines from each AN231E04 that reach the Pi (IO5P and IO5N;
/// Pi.Ka wiring, docs/an231/pika-stacking-and-crowpi2.md).
pub const IO5_LINES_PER_CHIP: u32 = 2;
/// Plateau level that marks its onset on the ramp (5 % of its maximum).
const ONSET: f64 = 0.05;

// ---------------------------------------------------------------- reference

/// The kernel as the Runner configures it for one neuron.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdReference {
    pub dt_ms: f64,
    pub ca_tau_ms: f64,
    pub plateau_tau_ms: f64,
    /// Per-step decays, as the engine computes them.
    pub ca_decay: f64,
    pub plateau_decay: f64,
    pub influx: f64,
    pub threshold: f64,
    pub plateau_gain: f64,
    /// Morphology's branching factor (1 without morphology).
    pub branching_gain: f64,
}

impl AdReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64, branching_gain: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !(branching_gain.is_finite() && (1.0..=3.0).contains(&branching_gain)) {
            return Err(AmesError::invalid("branching gain outside [1, 3]"));
        }
        let spec = ActiveDendriteSpec::from_bio(bio);
        if !spec.enabled || spec.calcium_influx_gain <= 0.0 || spec.plateau_gain <= 0.0 {
            return Err(AmesError::invalid(
                "the active dendrite is disabled (enabled, influx > 0 and plateau gain > 0 are required)",
            ));
        }
        let ca_tau = spec.calcium_tau_ms.max(1.0);
        let pl_tau = spec.plateau_tau_ms.max(1.0);
        let dt = dt_ms.max(0.001);
        Ok(Self {
            dt_ms,
            ca_tau_ms: ca_tau,
            plateau_tau_ms: pl_tau,
            ca_decay: (-dt / ca_tau).exp(),
            plateau_decay: (-dt / pl_tau).exp(),
            influx: spec.calcium_influx_gain.max(0.0),
            threshold: spec.plateau_threshold.max(0.0),
            plateau_gain: spec.plateau_gain.max(0.0),
            branching_gain,
        })
    }

    fn spec(&self) -> ActiveDendriteSpec {
        ActiveDendriteSpec {
            enabled: true,
            calcium_tau_ms: self.ca_tau_ms,
            plateau_tau_ms: self.plateau_tau_ms,
            calcium_influx_gain: self.influx,
            plateau_threshold: self.threshold,
            plateau_gain: self.plateau_gain,
        }
    }

    fn bf(&self) -> f64 {
        self.branching_gain.clamp(1.0, 3.0)
    }

    /// The calcium deposit of one step, computed by the host from the
    /// current and the local stimulus it holds.
    pub fn deposit(&self, curr: f64, stim: f64) -> f64 {
        self.influx * (0.75 * curr.max(0.0) + 0.25 * stim.max(0.0) * self.bf())
    }

    pub fn trigger(&self, ca: f64) -> f64 {
        let over = (ca - self.threshold).max(0.0);
        over / (1.0 + over)
    }

    pub fn plateau_step(&self, plateau: f64, trigger: f64) -> f64 {
        (plateau * self.plateau_decay + trigger * (1.0 - self.plateau_decay)).clamp(0.0, 1.0)
    }

    pub fn gain(&self, plateau: f64) -> f64 {
        (1.0 + self.plateau_gain * plateau * self.bf()).clamp(1.0, 3.0)
    }

    pub fn apply(&self, curr: f64, plateau: f64) -> f64 {
        let g = self.gain(plateau);
        if curr >= 0.0 {
            curr * g
        } else {
            curr * (1.0 + 0.25 * (g - 1.0))
        }
    }

    /// Current whose steady calcium sits at the threshold (no local
    /// stimulus): the plateau's onset.
    pub fn i_threshold(&self) -> f64 {
        (self.threshold.max(1e-6) * (1.0 - self.ca_decay) / (0.75 * self.influx)).max(1e-9)
    }
}

/// Per-step output current, calcium and plateau.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AdTrace {
    pub out: Vec<f64>,
    pub ca: Vec<f64>,
    pub plateau: Vec<f64>,
}

/// The Runner's kernel step by step: the engine function itself.
pub fn engine(r: &AdReference, s: &AdStimulus) -> AdTrace {
    let spec = r.spec();
    let (mut ca, mut pl) = (0.0, 0.0);
    let mut tr = AdTrace::default();
    for k in 0..s.curr.len() {
        let mut c = s.curr[k];
        apply_active_dendritic_compartment(
            &mut c,
            &mut ca,
            &mut pl,
            r.dt_ms,
            spec,
            DendriteStructureSignal {
                local_stimulus: s.stim[k],
                branching_gain: r.branching_gain,
            },
        );
        tr.out.push(c);
        tr.ca.push(ca);
        tr.plateau.push(pl);
    }
    tr
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum AdKind {
    /// OU current with a slow local stimulus.
    Background,
    /// Sinusoidally modulated current.
    Modulated { mod_hz: f64 },
    /// Excitatory and inhibitory current bursts on a low background.
    Burst,
    /// Current held at each level (multiples of the onset current) until
    /// calcium and plateau settle: the plateau-vs-drive curve.
    Steps { levels: Vec<f64> },
    /// Current ramped slowly through the onset.
    Ramp { from: f64, to: f64 },
    /// Long current pulses, then silence: calcium and plateau decays.
    Pulse { level: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdStimulus {
    pub name: String,
    pub split: Split,
    pub kind: AdKind,
    pub curr: Vec<f64>,
    pub stim: Vec<f64>,
    /// Steps: (start, end, level in onset currents).
    pub segments: Vec<(usize, usize, f64)>,
    /// Pulses: the step each pulse ends, and the decay window after it.
    pub offs: Vec<usize>,
    pub window: usize,
}

impl AdStimulus {
    fn plain(name: &str, split: Split, kind: AdKind, curr: Vec<f64>, stim: Vec<f64>) -> Self {
        Self {
            name: name.into(),
            split,
            kind,
            curr,
            stim,
            segments: vec![],
            offs: vec![],
            window: 0,
        }
    }
}

fn steps(ms: f64, dt: f64) -> usize {
    sf::steps_for(ms, dt)
}

fn background(
    r: &AdReference,
    name: &str,
    split: Split,
    seed: u64,
    mean: f64,
    sigma: f64,
    stim_mean: f64,
) -> AdStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(6000.0, r.dt_ms);
    let it = r.i_threshold();
    let curr = sf::ou(&mut rng, n, r.dt_ms, mean * it, sigma * it);
    let stim = sf::ou(&mut rng, n, r.dt_ms, stim_mean * it, 0.5 * stim_mean * it)
        .into_iter()
        .map(|x| x.max(0.0))
        .collect();
    AdStimulus::plain(name, split, AdKind::Background, curr, stim)
}

fn modulated(r: &AdReference, name: &str, seed: u64, mod_hz: f64, lo: f64, hi: f64) -> AdStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(6000.0, r.dt_ms);
    let it = r.i_threshold();
    let noise = sf::ou(&mut rng, n, r.dt_ms, 0.0, 0.2 * it);
    let curr = (0..n)
        .map(|k| {
            let t = k as f64 * r.dt_ms / 1000.0;
            let x = 0.5 * (1.0 + (std::f64::consts::TAU * mod_hz * t).sin());
            (lo + (hi - lo) * x) * it + noise[k]
        })
        .collect();
    AdStimulus::plain(
        name,
        Split::HeldOut,
        AdKind::Modulated { mod_hz },
        curr,
        vec![0.0; n],
    )
}

fn bursts(r: &AdReference, name: &str, split: Split, seed: u64, max_amp: f64) -> AdStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(8000.0, r.dt_ms);
    let it = r.i_threshold();
    let mut curr = sf::ou(&mut rng, n, r.dt_ms, 0.3 * it, 0.2 * it);
    let mut t = steps(100.0, r.dt_ms);
    while t < n {
        let len = steps(20.0 + 60.0 * rng.f64(), r.dt_ms);
        let amp = if rng.f64() < 0.25 {
            -(1.0 + 3.0 * rng.f64())
        } else {
            3.0 + (max_amp - 3.0) * rng.f64()
        };
        for c in curr.iter_mut().skip(t).take(len) {
            *c += amp * it;
        }
        t += steps(300.0 + 500.0 * rng.f64(), r.dt_ms);
    }
    AdStimulus::plain(name, split, AdKind::Burst, curr, vec![0.0; n])
}

/// Long enough for calcium and plateau to settle.
fn settle_steps(r: &AdReference) -> usize {
    steps(6.0 * r.ca_tau_ms.max(r.plateau_tau_ms), r.dt_ms)
}

fn stepped(r: &AdReference, name: &str, split: Split, levels: &[f64]) -> AdStimulus {
    let it = r.i_threshold();
    let len = settle_steps(r);
    let n = levels.len() * len;
    let mut curr = vec![0.0; n];
    let mut segments = Vec::new();
    for (j, &level) in levels.iter().enumerate() {
        for c in curr.iter_mut().skip(j * len).take(len) {
            *c = level * it;
        }
        segments.push((j * len, (j + 1) * len, level));
    }
    AdStimulus {
        segments,
        ..AdStimulus::plain(
            name,
            split,
            AdKind::Steps {
                levels: levels.to_vec(),
            },
            curr,
            vec![0.0; n],
        )
    }
}

fn ramp(r: &AdReference, name: &str, split: Split, from: f64, to: f64) -> AdStimulus {
    let it = r.i_threshold();
    let n = steps(30.0 * r.plateau_tau_ms.max(r.ca_tau_ms), r.dt_ms);
    let curr = (0..n)
        .map(|k| (from + (to - from) * k as f64 / n as f64) * it)
        .collect();
    AdStimulus::plain(name, split, AdKind::Ramp { from, to }, curr, vec![0.0; n])
}

fn pulses(r: &AdReference, name: &str, split: Split, level: f64) -> AdStimulus {
    let it = r.i_threshold();
    let lead = steps(100.0, r.dt_ms);
    let on = steps(4.0 * r.ca_tau_ms, r.dt_ms);
    let window = steps(6.0 * r.plateau_tau_ms + 3.0 * r.ca_tau_ms, r.dt_ms);
    let count = 2;
    let n = lead + count * (on + window);
    let mut curr = vec![0.0; n];
    let mut offs = Vec::new();
    for p in 0..count {
        let start = lead + p * (on + window);
        for c in curr.iter_mut().skip(start).take(on) {
            *c = level * it;
        }
        offs.push(start + on);
    }
    AdStimulus {
        offs,
        window,
        ..AdStimulus::plain(name, split, AdKind::Pulse { level }, curr, vec![0.0; n])
    }
}

/// Training and held-out suites, in disjoint seed namespaces. The held-out
/// suite adds modulated currents, larger bursts, a stimulus with local
/// support, more and higher drive levels, and a different pulse level.
pub fn suite(r: &AdReference, split: Split, seed: u64) -> Vec<AdStimulus> {
    let s = |name: &str| util::mix(seed, util::tag(name));
    match split {
        Split::Train => vec![
            background(r, "bg-low", split, s("ad-train-bg0"), 0.8, 0.6, 0.0),
            background(r, "bg-high", split, s("ad-train-bg1"), 2.5, 1.5, 0.0),
            bursts(r, "burst-small", split, s("ad-train-burst"), 8.0),
            stepped(r, "steps-5", split, &[0.6, 1.1, 1.6, 3.0, 6.0]),
            ramp(r, "ramp-train", split, 0.4, 2.2),
            pulses(r, "pulse-3x", split, 3.0),
        ],
        Split::HeldOut => vec![
            background(r, "bg-support", split, s("ad-heldout-bg0"), 1.4, 1.0, 0.3),
            modulated(r, "mod-0.5hz", s("ad-heldout-mod0"), 0.5, 0.3, 4.0),
            modulated(r, "mod-2hz", s("ad-heldout-mod1"), 2.0, 0.5, 6.0),
            bursts(r, "burst-large", split, s("ad-heldout-burst0"), 12.0),
            stepped(r, "steps-7", split, &[0.5, 0.9, 1.2, 2.0, 4.0, 8.0, 12.0]),
            ramp(r, "ramp-heldout", split, 0.3, 2.6),
            pulses(r, "pulse-4x", split, 4.0),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TriggerSite {
    /// Calcium read through an ADC; trigger, plateau and gain on the host.
    Host,
    /// Calcium -> lookup table -> plateau section on the chip; the host
    /// reads the plateau. ASSUMED layout.
    Lut,
    /// Calcium compared with the threshold; the host samples the line.
    Comparator,
    /// Comparator against a shaped periodic reference; the host averages
    /// its samples. ASSUMED layout.
    Dither,
}

/// How the calcium section's full scale is set. Both come from the
/// training suite only; they trade resolution for headroom.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CaRange {
    /// The largest calcium on the training suite, times the headroom. Finer
    /// steps near the threshold, but drive the training never held long
    /// enough can clip calcium while the input still has room.
    Training,
    /// The steady state of a held full-scale input, influx * drive_fs /
    /// (1 - d_ca) (Cin = Cout): calcium can clip only when the input DAC
    /// does.
    InputFs,
}

impl CaRange {
    pub fn suffix(self) -> &'static str {
        match self {
            CaRange::Training => "",
            CaRange::InputFs => "/ca-input",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdGenome {
    pub trigger: TriggerSite,
    /// Calcium section clocks per step (1/K for a decimated section).
    pub ca_m: f64,
    /// Plateau section clocks per step (lut-trigger only).
    pub plateau_m: f64,
    /// Input range (and, with `CaRange::Training`, calcium range) as a
    /// multiple of the training maximum.
    pub headroom: f64,
    pub ca_range: CaRange,
    pub dac_bits: u8,
    /// ADC bits (host-trigger and lut-trigger).
    pub adc_bits: u8,
    /// Host writes phase-locked to the calcium clock (ASSUMED).
    pub host_sync: bool,
    /// Comparator samples per step (comparator classes).
    pub samples_per_step: u32,
    /// Sample clock of the dithering waveform (256 samples per period).
    pub dither_clock_hz: f64,
}

impl AdGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        for m in [self.ca_m, self.plateau_m] {
            if !(m.is_finite() && m > 0.0 && m <= 4096.0) {
                return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
            }
            if m < 1.0 && ((1.0 / m) - (1.0 / m).round()).abs() > 1e-6 {
                return Err(AmesError::invalid(
                    "fewer than one clock per step must be 1/K for a whole K",
                ));
            }
        }
        if !(1..=256).contains(&self.samples_per_step) {
            return Err(AmesError::invalid(
                "comparator samples per step outside 1..=256",
            ));
        }
        if !(self.dither_clock_hz.is_finite() && self.dither_clock_hz > 0.0) {
            return Err(AmesError::invalid("dither clock must be positive"));
        }
        Ok(())
    }
}

/// Signal ranges measured on the training suite (engine units).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdScales {
    pub deposit_max: f64,
    pub ca_max: f64,
    /// Calcium for the largest deposit held: deposit_max / (1 - d_ca), the
    /// input-ranged calcium full scale at headroom 1.
    pub ca_input_ss: f64,
}

pub fn scales(r: &AdReference, train: &[AdStimulus]) -> AdScales {
    let mut sc = AdScales {
        deposit_max: 1e-9,
        ca_max: 1e-9,
        ca_input_ss: 0.0,
    };
    for s in train {
        let tr = engine(r, s);
        for k in 0..s.curr.len() {
            sc.deposit_max = sc.deposit_max.max(r.deposit(s.curr[k], s.stim[k]));
            sc.ca_max = sc.ca_max.max(tr.ca[k]);
        }
    }
    sc.ca_input_ss = sc.deposit_max / (1.0 - r.ca_decay);
    sc
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdResources {
    pub opamps: u32,
    pub comparators: u32,
    pub luts: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    pub digital_outputs: u32,
    pub clock_domains: u32,
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// Parts of the path that are decoded or measured on the Pi.Ka, and
    /// parts that are not.
    pub decoded: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdDesign {
    pub genome: AdGenome,
    pub ca: BranchDesign,
    /// The on-chip plateau section (lut-trigger).
    pub plateau: Option<BranchDesign>,
    /// Lookup table (lut-trigger: per-step plateau deposit for each 8-bit
    /// calcium code, normalised to the plateau input; comparator-dither:
    /// the reference waveform, normalised to the calcium range).
    pub lut: Vec<f64>,
    /// Comparator reference (normalised calcium) and the capacitor ratio
    /// that sets it.
    pub threshold_norm: Option<f64>,
    pub dither_clock_hz: Option<f64>,
    pub resources: AdResources,
    pub violations: Vec<String>,
}

/// Calcium in engine units for a normalised section output.
fn ca_units(d: &AdDesign) -> f64 {
    d.ca.state_fs * d.ca.host_gain_correction
}

/// Normalised value of each 8-bit SAR code over the signed full scale.
fn sar_level(i: usize) -> f64 {
    i as f64 / 255.0 * 2.0 - 1.0
}

fn sar_code(x: f64) -> usize {
    (((x.clamp(-1.0, 1.0) + 1.0) / 2.0 * 255.0).round() as usize).min(255)
}

pub fn synthesize(
    r: &AdReference,
    g: &AdGenome,
    sc: &AdScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<AdDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let dt_s = r.dt_ms / 1000.0;
    let mut violations = Vec::new();
    let ca = sf::synth_section(
        &SectionSpec {
            name: "calcium",
            tau_ms: r.ca_tau_ms,
            decay: r.ca_decay,
            input_max: sc.deposit_max,
            state_max: sc.ca_max,
            headroom: g.headroom,
            f_want: g.ca_m / dt_s,
            host_sync: g.host_sync,
            on_chip: false,
            rail_at_input_ss: g.ca_range == CaRange::InputFs,
        },
        r.dt_ms,
        hold_ms,
        dev,
        &mut violations,
    );
    let mut d = AdDesign {
        genome: g.clone(),
        ca,
        plateau: None,
        lut: vec![],
        threshold_norm: None,
        dither_clock_hz: None,
        resources: AdResources {
            opamps: 1,
            comparators: 0,
            luts: 0,
            analogue_inputs: 1,
            analogue_outputs: 0,
            digital_outputs: 0,
            clock_domains: 1,
            per_chip: 0,
            limited_by: String::new(),
            host_writes_per_step: 1,
            host_reads_per_step: 0,
            decoded: vec![
                "FilterBilinear calcium section (measured on the Pi.Ka, 5 ms-1.02 s)".into(),
            ],
            assumed: vec![],
        },
        violations: vec![],
    };
    let cu = ca_units(&d);
    let th_norm = r.threshold / cu;
    let res = &mut d.resources;
    let lut_input = g.trigger == TriggerSite::Comparator;
    if lut_input {
        res.decoded
            .push("8-bit LUT input path into the filter (measured, gain within 0.9 %)".into());
    } else {
        res.assumed
            .push(format!("{}-bit external input DAC", g.dac_bits));
    }
    match g.trigger {
        TriggerSite::Host => {
            res.analogue_outputs = 1;
            res.host_reads_per_step = 1;
            res.assumed.push(format!(
                "{}-bit external ADC on the calcium output (the Pi.Ka has no ADC path)",
                g.adc_bits
            ));
        }
        TriggerSite::Lut => {
            let pl = sf::synth_section(
                &SectionSpec {
                    name: "plateau",
                    tau_ms: r.plateau_tau_ms,
                    decay: r.plateau_decay,
                    input_max: 1.0 - r.plateau_decay,
                    state_max: 1.0,
                    headroom: 1.1,
                    f_want: g.plateau_m / dt_s,
                    host_sync: true,
                    on_chip: true,
                    rail_at_input_ss: false,
                },
                r.dt_ms,
                hold_ms,
                dev,
                &mut violations,
            );
            // Each code's per-step plateau deposit (1 - d_p) trigger, in
            // the plateau input's normalised units, at the LUT's 8 bits.
            let in_fs =
                pl.input_fs / sf::onchip_block_gain(r.plateau_decay, pl.steps_per_update.max(1));
            let q = f64::from((1u32 << (dev.lut_bits.max(2) - 1)) - 1);
            d.lut = (0..256)
                .map(|i| {
                    let ca = sar_level(i) * cu;
                    let v = (1.0 - r.plateau_decay) * r.trigger(ca) / in_fs;
                    (v.clamp(-1.0, 1.0) * q).round() / q
                })
                .collect();
            d.plateau = Some(pl);
            res.opamps = 2;
            res.luts = 1;
            res.analogue_outputs = 1;
            res.host_reads_per_step = 1;
            res.clock_domains = 2;
            res.assumed.extend([
                "TransferFunction (8-bit SAR + LUT) on the calcium output: not decoded".to_string(),
                "plateau FilterBilinear fed from the LUT: routing not decoded".to_string(),
                format!("{}-bit external ADC on the plateau output", g.adc_bits),
            ]);
        }
        TriggerSite::Comparator | TriggerSite::Dither => {
            res.comparators = 1;
            res.digital_outputs = 1;
            res.host_reads_per_step = g.samples_per_step;
            res.decoded
                .push("IO5 digital line to the Pi (measured: rhythm slots)".into());
            if g.trigger == TriggerSite::Comparator {
                // The reference is a capacitor ratio of the comparator
                // (decoded: duty = acos((C1/C0)/1.472)/pi).
                let (q, clamped) = best_ratio(th_norm, dev.cap_units_max);
                if clamped || th_norm >= 1.0 {
                    violations.push(format!(
                        "comparator: threshold {th_norm:.4} of full scale is not realisable"
                    ));
                }
                d.threshold_norm = Some(q);
                res.decoded.push(
                    "comparator after the FilterBilinear (GainBilinearComparator layout, decoded)"
                        .into(),
                );
            } else {
                let (fw, _, _) = sf::realise_clock(g.dither_clock_hz, dev);
                if fw < dev.cab_clock_min_hz || fw > dev.cab_clock_max_hz {
                    violations.push(format!("dither: clock {fw:.0} Hz out of range"));
                }
                if th_norm >= 1.0 {
                    violations.push(format!(
                        "dither: threshold {th_norm:.4} of full scale is not realisable"
                    ));
                }
                d.dither_clock_hz = Some(fw);
                d.threshold_norm = Some(th_norm);
                // Reference th + r(phi), r = phi / (1 - phi), so that the
                // fraction of phases with ca - th > r is over / (1 + over).
                // The wave spans [th, rail] with 255 steps (8-bit LUT); a
                // level beyond the rail is never crossed (the duty
                // saturates at the largest phase below it).
                let step = (1.0 - th_norm).max(1e-9) / 254.0;
                d.lut = (0..256)
                    .map(|i| {
                        let phi = (i as f64 + 0.5) / 256.0;
                        let rr = phi / (1.0 - phi) / cu;
                        if rr > 1.0 - th_norm {
                            1.0 + step
                        } else {
                            th_norm + (rr / step).round() * step
                        }
                    })
                    .collect();
                res.luts = 1;
                res.clock_domains = 2;
                res.assumed.extend([
                    "PeriodicWave reference (decoded) offset to [threshold, rail] and routed to the comparator's second input: not decoded".to_string(),
                ]);
            }
        }
    }
    // Instances per chip and the resource that limits them.
    let by_opamps = dev.opamps / res.opamps.max(1);
    let analogue = res.analogue_inputs * u32::from(!lut_input) + res.analogue_outputs;
    let by_io = if analogue == 0 {
        u32::MAX
    } else {
        dev.io_cells / analogue
    };
    let mut limits = vec![(by_opamps, "op-amps"), (by_io, "analogue I/O cells")];
    if lut_input || g.trigger == TriggerSite::Lut {
        // One LUT per chip: one input path, or one transfer function.
        limits.push((dev.luts, "the chip's one LUT"));
    }
    if res.comparators > 0 {
        limits.push((dev.comparators, "comparators"));
        limits.push((IO5_LINES_PER_CHIP, "IO5 lines to the Pi"));
    }
    let (per_chip, by) = limits
        .into_iter()
        .min_by_key(|x| x.0)
        .unwrap_or((0, "op-amps"));
    res.per_chip = per_chip;
    res.limited_by = by.into();
    if !g.host_sync {
        res.decoded
            .push("free-running host writes (25 us measured latency)".into());
    } else {
        res.assumed
            .push("host writes phase-locked to the CAB clock".into());
    }
    d.violations = violations;
    Ok(d)
}

// ---------------------------------------------------------------- simulator

/// What the host knows each step.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AdEstimate {
    pub out: Vec<f64>,
    /// Calcium, when the design reads it (host-trigger).
    pub ca: Option<Vec<f64>>,
    pub plateau: Vec<f64>,
}

/// Value of a section at time t from its ticks (queries must not go back
/// in time).
struct TickReader<'a> {
    ticks: &'a [(f64, f64)],
    next: usize,
    value: f64,
}

impl<'a> TickReader<'a> {
    fn new(ticks: &'a [(f64, f64)], y0: f64) -> Self {
        Self {
            ticks,
            next: 0,
            value: y0,
        }
    }
    fn at(&mut self, t: f64) -> f64 {
        while self.next < self.ticks.len() && self.ticks[self.next].0 <= t {
            self.value = self.ticks[self.next].1;
            self.next += 1;
        }
        self.value
    }
}

/// Simulate a design. Returns the host's per-step estimate and the
/// fraction of samples at a rail.
pub fn simulate(
    d: &AdDesign,
    r: &AdReference,
    s: &AdStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(AdEstimate, f64)> {
    let n = s.curr.len();
    if n == 0 || n > MAX_STEPS || s.stim.len() != n {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps (stim {}); allowed 1..={MAX_STEPS}",
            s.name,
            s.stim.len()
        )));
    }
    let g = &d.genome;
    let dt = r.dt_ms;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("ad-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("ad-timing:{}", s.name)),
    ));
    let (write_t, read_t) = sf::host_times(n, dt, cfg, &mut trng);
    let lat = sf::host_latency_ms(cfg);
    let mut cnt = RailCount::default();
    // Calcium section.
    let si = sf::section_instance(&d.ca, dev, cfg, &mut rng);
    let t0 = sf::first_tick(&d.ca, g.host_sync, lat, dt, &mut trng);
    let v_in = sf::host_writes(
        (0..n).map(|k| r.deposit(s.curr[k], s.stim[k])),
        d.ca.steps_per_update.max(1) as usize,
        d.ca.input_fs,
        g.dac_bits,
        cfg.converters,
        &mut cnt,
    );
    let need_ticks = g.trigger != TriggerSite::Host;
    let mut ticks = Vec::new();
    let ca_at_reads = {
        let mut input = sf::held_input(&write_t, &v_in);
        sf::run_section(
            &si,
            t0,
            &mut input,
            &read_t,
            &mut trng,
            &mut cnt,
            need_ticks.then_some(&mut ticks),
            &format!("calcium diverged on {}", s.name),
        )?
    };
    let cu = ca_units(d);
    let mut est = AdEstimate::default();
    let host_plateau = |trig: &[f64], est: &mut AdEstimate| {
        let mut p = 0.0;
        for (k, &t) in trig.iter().enumerate() {
            p = r.plateau_step(p, t);
            est.plateau.push(p);
            est.out.push(r.apply(s.curr[k], p));
        }
    };
    match g.trigger {
        TriggerSite::Host => {
            let base = sf::quantise(si.y0(), g.adc_bits, cfg.converters);
            let ca: Vec<f64> = ca_at_reads
                .iter()
                .map(|&y| (sf::quantise(y, g.adc_bits, cfg.converters) - base) * cu)
                .collect();
            let trig: Vec<f64> = ca.iter().map(|&c| r.trigger(c)).collect();
            host_plateau(&trig, &mut est);
            est.ca = Some(ca);
        }
        TriggerSite::Lut => {
            let pd = d
                .plateau
                .as_ref()
                .ok_or_else(|| AmesError::invalid("lut-trigger design has no plateau section"))?;
            let sp = sf::section_instance(pd, dev, cfg, &mut rng);
            // The plateau clock is independent of the host and of the
            // calcium clock.
            let tp = sf::first_tick(pd, false, lat, dt, &mut trng);
            let mut reader = TickReader::new(&ticks, si.y0());
            let lut = &d.lut;
            let mut input = |t: f64| lut[sar_code(reader.at(t))];
            let ys = sf::run_section(
                &sp,
                tp,
                &mut input,
                &read_t,
                &mut trng,
                &mut cnt,
                None,
                &format!("plateau diverged on {}", s.name),
            )?;
            let base = sf::quantise(sp.y0(), g.adc_bits, cfg.converters);
            for (k, &y) in ys.iter().enumerate() {
                let p = ((sf::quantise(y, g.adc_bits, cfg.converters) - base)
                    * pd.state_fs
                    * pd.host_gain_correction)
                    .clamp(0.0, 1.0);
                est.plateau.push(p);
                est.out.push(r.apply(s.curr[k], p));
            }
        }
        TriggerSite::Comparator | TriggerSite::Dither => {
            let fs_v = dev.rail_v / 2.0;
            let off = if cfg.offsets {
                util::normal(&mut rng) * dev.comparator_offset_sigma_v / fs_v
            } else {
                0.0
            };
            let th = d.threshold_norm.unwrap_or(1.0) * sf::cap_mismatch(cfg, dev, &mut rng);
            let wave_gain = sf::cap_mismatch(cfg, dev, &mut rng);
            let period = d.dither_clock_hz.map(|f| 256.0 * 1000.0 / f);
            let phase0 = rng.f64();
            let ks = g.samples_per_step.max(1) as usize;
            let mut reader = TickReader::new(&ticks, si.y0());
            let mut trig = Vec::with_capacity(n);
            for k in 0..n {
                // Samples spread over the step after the write, the last at
                // the step's end (when the host needs the trigger).
                let start = k as f64 * dt + lat;
                let span = (k + 1) as f64 * dt - start;
                let mut high = 0usize;
                for j in 0..ks {
                    let ts = start
                        + span * (j + 1) as f64 / ks as f64
                        + sf::host_jitter_ms(cfg, &mut trng);
                    let ca = reader.at(ts) + off;
                    let reference = match (g.trigger, period) {
                        (TriggerSite::Dither, Some(per)) => {
                            let ph = (ts / per + phase0).rem_euclid(1.0);
                            let i = ((ph * 256.0) as usize).min(255);
                            d.lut[i] * wave_gain
                        }
                        _ => th,
                    };
                    if ca > reference {
                        high += 1;
                    }
                }
                trig.push(high as f64 / ks as f64);
            }
            host_plateau(&trig, &mut est);
        }
    }
    Ok((est, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdThresholds {
    /// Functional: per-step RMS error of the dendritic boost (output minus
    /// input current) over the engine boost's range on that stimulus
    /// (floored at a tenth of the largest boost the current could get).
    pub max_nrmse: f64,
    /// Biological: steady plateau-vs-drive curve (absolute, plateau in
    /// 0..1), onset current (relative), plateau below threshold
    /// (absolute), calcium and plateau time constants (relative), and the
    /// current gain (absolute).
    pub max_curve_err: f64,
    pub max_onset_err: f64,
    pub max_leak: f64,
    pub max_tau_err: f64,
    pub max_gain_err: f64,
}

impl Default for AdThresholds {
    fn default() -> Self {
        Self {
            max_nrmse: 0.05,
            max_curve_err: 0.05,
            max_onset_err: 0.05,
            max_leak: 0.05,
            max_tau_err: 0.05,
            max_gain_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AdMetrics {
    pub nrmse_mean: f64,
    pub nrmse_max: f64,
    /// RMS error of the whole output current over its range (reported):
    /// the host holds the input current exactly, so this is small for any
    /// design.
    pub out_nrmse_max: f64,
    pub curve_err: f64,
    pub onset_err: f64,
    pub leak: f64,
    /// `None` when the design exposes no calcium readout.
    pub ca_tau_err: Option<f64>,
    pub plateau_tau_err: f64,
    pub gain_err: f64,
    /// RMS plateau error over the settled windows of the steps (reported):
    /// the comparator classes' sampling noise.
    pub plateau_noise: f64,
    pub saturation: f64,
    pub per_stimulus: Vec<(String, f64)>,
}

impl AdMetrics {
    pub fn functional(&self, th: &AdThresholds) -> bool {
        self.nrmse_max <= th.max_nrmse
    }

    pub fn worst_ratio(&self, th: &AdThresholds) -> f64 {
        [
            self.nrmse_max / th.max_nrmse,
            self.curve_err / th.max_curve_err,
            self.onset_err / th.max_onset_err,
            self.leak / th.max_leak,
            self.ca_tau_err.unwrap_or(0.0) / th.max_tau_err,
            self.plateau_tau_err / th.max_tau_err,
            self.gain_err / th.max_gain_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn biological(&self, th: &AdThresholds) -> bool {
        self.curve_err <= th.max_curve_err
            && self.onset_err <= th.max_onset_err
            && self.leak <= th.max_leak
            && self.ca_tau_err.is_none_or(|e| e <= th.max_tau_err)
            && self.plateau_tau_err <= th.max_tau_err
            && self.gain_err <= th.max_gain_err
    }
}

fn range(x: &[f64]) -> f64 {
    x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - x.iter().cloned().fold(f64::INFINITY, f64::min)
}

/// Mean of the windows after each pulse end.
fn mean_window(x: &[f64], offs: &[usize], w: usize) -> Vec<f64> {
    let mut k = vec![0.0; w];
    let mut c = 0usize;
    for &o in offs {
        if o + w > x.len() {
            continue;
        }
        for i in 0..w {
            k[i] += x[o + i];
        }
        c += 1;
    }
    for v in &mut k {
        *v /= c.max(1) as f64;
    }
    k
}

/// Time constant fit relative to the engine's own fit on the same window.
fn tau_err(c: &[f64], e: &[f64], dt: f64) -> f64 {
    match (sf::fit_tau(c, dt), sf::fit_tau(e, dt)) {
        (Some(tc), Some(te)) => (tc / te - 1.0).abs(),
        _ => f64::INFINITY,
    }
}

/// Score a design on a suite.
pub fn evaluate(
    d: &AdDesign,
    r: &AdReference,
    stims: &[AdStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<AdMetrics> {
    metrics_with(r, stims, &mut |s| simulate(d, r, s, dev, cfg))
}

/// Score a source of estimates (a design of any device family) on a suite.
pub fn metrics_with(
    r: &AdReference,
    stims: &[AdStimulus],
    run: &mut dyn FnMut(&AdStimulus) -> Result<(AdEstimate, f64)>,
) -> Result<AdMetrics> {
    let mut m = AdMetrics::default();
    let mut nrmse = Vec::new();
    let mut noise_ss = (0.0, 0usize);
    let mut ca_tau: Option<f64> = None;
    let max_gain = (r.plateau_gain * r.bf()).min(2.0);
    for s in stims {
        let e = engine(r, s);
        let (c, sfrac) = run(s)?;
        m.saturation = m.saturation.max(sfrac);
        let be: Vec<f64> = e.out.iter().zip(&s.curr).map(|(o, i)| o - i).collect();
        let bc: Vec<f64> = c.out.iter().zip(&s.curr).map(|(o, i)| o - i).collect();
        let imax = s.curr.iter().fold(0.0f64, |a, x| a.max(x.abs()));
        let norm = range(&be).max(0.1 * max_gain * imax).max(1e-12);
        let x = sf::rms(&bc, &be) / norm;
        nrmse.push(x);
        m.per_stimulus.push((s.name.clone(), x));
        m.out_nrmse_max = m
            .out_nrmse_max
            .max(sf::rms(&c.out, &e.out) / range(&e.out).max(1e-12));
        for k in 0..s.curr.len() {
            m.gain_err = m
                .gain_err
                .max((r.gain(c.plateau[k]) - r.gain(e.plateau[k])).abs());
        }
        match &s.kind {
            AdKind::Steps { .. } => {
                let settle = sf::steps_for(2.0 * r.ca_tau_ms, r.dt_ms);
                for &(a, b, level) in &s.segments {
                    let w0 = b - (b - a) / 5;
                    let mean = |x: &[f64]| x[w0..b].iter().sum::<f64>() / (b - w0) as f64;
                    m.curve_err = m.curve_err.max((mean(&c.plateau) - mean(&e.plateau)).abs());
                    for k in w0..b {
                        noise_ss.0 += (c.plateau[k] - e.plateau[k]).powi(2);
                        noise_ss.1 += 1;
                    }
                    if level < 1.0 {
                        // Zipped slices, not indices: rustc 1.92 (LLVM 21)
                        // crashed vectorising this max reduction with the
                        // index live out of its bounds-check exit
                        // (`VPIRPhi::execute`) once the crate's codegen
                        // units were repartitioned. Same values.
                        let lo = (a + settle).min(b);
                        for (x, y) in c.plateau[lo..b].iter().zip(&e.plateau[lo..b]) {
                            m.leak = m.leak.max(x - y);
                        }
                    }
                }
            }
            AdKind::Ramp { .. } => {
                let onset = |p: &[f64]| p.iter().position(|&x| x > ONSET);
                m.onset_err = m
                    .onset_err
                    .max(match (onset(&c.plateau), onset(&e.plateau)) {
                        (Some(kc), Some(ke)) => (s.curr[kc] / s.curr[ke] - 1.0).abs(),
                        (None, None) => 0.0,
                        _ => 1.0,
                    });
            }
            AdKind::Pulse { .. } => {
                let pc = mean_window(&c.plateau, &s.offs, s.window);
                let pe = mean_window(&e.plateau, &s.offs, s.window);
                m.plateau_tau_err = m.plateau_tau_err.max(tau_err(&pc, &pe, r.dt_ms));
                if let Some(ca) = &c.ca {
                    let kc = mean_window(ca, &s.offs, s.window);
                    let ke = mean_window(&e.ca, &s.offs, s.window);
                    let t = tau_err(&kc, &ke, r.dt_ms);
                    ca_tau = Some(ca_tau.map_or(t, |x: f64| x.max(t)));
                }
            }
            _ => {}
        }
    }
    m.nrmse_mean = nrmse.iter().sum::<f64>() / nrmse.len().max(1) as f64;
    m.nrmse_max = nrmse.iter().cloned().fold(0.0, f64::max);
    m.plateau_noise = (noise_ss.0 / noise_ss.1.max(1) as f64).sqrt();
    m.ca_tau_err = ca_tau;
    Ok(m)
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdCandidate {
    pub name: String,
    pub description: String,
    pub design: AdDesign,
    pub train: AdMetrics,
    pub heldout: Vec<AdMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdReport {
    pub schema: u32,
    pub status: String,
    pub reference: AdReference,
    pub device: String,
    pub thresholds: AdThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: AdScales,
    pub candidates: Vec<AdCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
    /// Calcium ranging schemes; each class is run once per scheme.
    pub ca_ranges: Vec<CaRange>,
}

impl Default for AdExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            host_jitter_us: 20.0,
            host_latency_us: HOST_WRITE_LATENCY_US,
            ca_ranges: vec![CaRange::Training, CaRange::InputFs],
        }
    }
}

/// Clocks per step tried for the calcium and plateau sections: down to one
/// tick every 15 steps (66.7 Hz at dt = 1 ms, above the 62.7 Hz floor).
const CA_M_OPTIONS: [f64; 12] = [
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
];
const PL_M_OPTIONS: [f64; 10] = [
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
];
const HEADROOMS: [f64; 4] = [1.0, 1.5, 3.0, 6.0];
/// Dither waveform sample clocks: periods of 1.024 ms, 256 us and 64 us.
const DITHER_CLOCKS: [f64; 3] = [250.0e3, 1.0e6, 4.0e6];
const TUNE_INSTANCES: u64 = 8;
const TUNE_PASSES: usize = 3;

/// The candidate classes compared, each tuned on the training suite only,
/// once per calcium ranging scheme.
fn classes(ranges: &[CaRange]) -> Vec<(String, String, AdGenome)> {
    base_classes()
        .into_iter()
        .flat_map(|(name, description, g)| {
            ranges.iter().map(move |&ca_range| {
                let description = match ca_range {
                    CaRange::Training => description.to_string(),
                    CaRange::InputFs => format!(
                        "{description}; calcium ranged from the input full scale (clips only when the input does)"
                    ),
                };
                (
                    format!("{name}{}", ca_range.suffix()),
                    description,
                    AdGenome {
                        ca_range,
                        ..g.clone()
                    },
                )
            })
        })
        .collect()
}

fn base_classes() -> Vec<(&'static str, &'static str, AdGenome)> {
    let base = |trigger, dac, adc, sync, k| AdGenome {
        trigger,
        ca_m: 2.0,
        plateau_m: 0.5,
        headroom: 1.5,
        ca_range: CaRange::Training,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: sync,
        samples_per_step: k,
        dither_clock_hz: 1.0e6,
    };
    use TriggerSite::*;
    vec![
        (
            "host-trigger/12-bit",
            "calcium section, 12-bit DAC and ADC (ASSUMED external); trigger, plateau and gain on the host",
            base(Host, 12, 12, false, 1),
        ),
        (
            "host-trigger/12-bit/synced",
            "as host-trigger/12-bit with host writes phase-locked to the CAB clock (ASSUMED)",
            base(Host, 12, 12, true, 1),
        ),
        (
            "host-trigger/16-bit/synced",
            "as above with 16-bit converters (ASSUMED)",
            base(Host, 16, 16, true, 1),
        ),
        (
            "lut-trigger/12-bit/synced",
            "calcium -> TransferFunction LUT -> plateau section on the chip, 12-bit DAC and plateau ADC (ASSUMED layout)",
            base(Lut, 12, 12, true, 1),
        ),
        (
            "lut-trigger/16-bit/synced",
            "as above with 16-bit converters (ASSUMED layout)",
            base(Lut, 16, 16, true, 1),
        ),
        (
            "comparator/k1",
            "decoded and measured parts only: LUT input path (8-bit), calcium section, comparator at the threshold, IO5 line read once per step; binary trigger",
            base(Comparator, 8, 12, false, 1),
        ),
        (
            "comparator/k4",
            "as comparator/k1, line read 4 times per step",
            base(Comparator, 8, 12, false, 4),
        ),
        (
            "comparator/k16",
            "as comparator/k1, line read 16 times per step",
            base(Comparator, 8, 12, false, 16),
        ),
        (
            "comparator/k16/synced",
            "as comparator/k16 with phase-locked host writes (ASSUMED)",
            base(Comparator, 8, 12, true, 16),
        ),
        (
            "dither/k1",
            "comparator against a shaped periodic reference (ASSUMED), 12-bit external DAC, line read once per step",
            base(Dither, 12, 12, false, 1),
        ),
        (
            "dither/k4",
            "as dither/k1, line read 4 times per step",
            base(Dither, 12, 12, false, 4),
        ),
        (
            "dither/k16",
            "as dither/k1, line read 16 times per step",
            base(Dither, 12, 12, false, 16),
        ),
        (
            "dither/k16/synced",
            "as dither/k16 with phase-locked host writes (ASSUMED)",
            base(Dither, 12, 12, true, 16),
        ),
    ]
}

/// Coordinate descent on the training suite: the calcium clock, the
/// plateau clock (lut-trigger), the dither clock (comparator-dither) and
/// the headroom, chosen to minimise the worst metric-to-threshold ratio
/// over tuning instances drawn from the training namespace. A design with
/// violations scores 1e6 plus their number, so the search can still move
/// towards a realisable one.
fn tune(
    r: &AdReference,
    g0: &AdGenome,
    train: &[AdStimulus],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<AdGenome> {
    let sc = scales(r, train);
    let th = AdThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("ad-tune") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &AdGenome| -> Result<f64> {
        let d = synthesize(r, g, &sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(1.0e6 + d.violations.len() as f64);
        }
        // Functional failures rank last (see the synaptic-filter refine).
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
            sf::FUNCTIONAL_FAIL_RANK + w
        })
    };
    let pick = |gs: Vec<AdGenome>, best: (f64, AdGenome)| -> Result<(f64, AdGenome)> {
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
            CA_M_OPTIONS
                .iter()
                .filter(|&&m| m != b.ca_m)
                .map(|&m| AdGenome {
                    ca_m: m,
                    ..best.1.clone()
                })
                .collect(),
            best,
        )?;
        if best.1.trigger == TriggerSite::Lut {
            let b = best.1.clone();
            best = pick(
                PL_M_OPTIONS
                    .iter()
                    .filter(|&&m| m != b.plateau_m)
                    .map(|&m| AdGenome {
                        plateau_m: m,
                        ..b.clone()
                    })
                    .collect(),
                best,
            )?;
        }
        if best.1.trigger == TriggerSite::Dither {
            let b = best.1.clone();
            best = pick(
                DITHER_CLOCKS
                    .iter()
                    .filter(|&&f| f != b.dither_clock_hz)
                    .map(|&f| AdGenome {
                        dither_clock_hz: f,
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
                .map(|&h| AdGenome {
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
    branching_gain: f64,
    dev: &DeviceModel,
    cfg: &AdExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<AdReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = AdReference::from_bio(bio, dt_ms, branching_gain)?;
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    let th = AdThresholds::default();
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("ad-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("ad-heldout-device") ^ i))
        .collect();
    let sc = scales(&r, &train);
    let mut candidates = Vec::new();
    if cfg.ca_ranges.is_empty() {
        return Err(AmesError::invalid("no calcium ranging scheme to run"));
    }
    for (name, description, g0) in classes(&cfg.ca_ranges) {
        log(&format!("tuning {name} on the training suite"));
        let g = tune(&r, &g0, &train, dev, &tune_cfg, cfg.threads)?;
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let train_m = evaluate(&design, &r, &train, dev, &tune_cfg)?;
        let held: Vec<AdMetrics> = sf::par_map(&seeds, cfg.threads, |&s| {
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
        // A design that breaks a hardware rule does not pass, whatever its
        // simulated numbers.
        let ok = design.violations.is_empty();
        let functional_pass = held.iter().filter(|m| ok && m.functional(&th)).count();
        let biological_pass = held.iter().filter(|m| ok && m.biological(&th)).count();
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}, violations {v}",
            n = seeds.len(),
            v = design.violations.len()
        ));
        candidates.push(AdCandidate {
            name,
            description,
            design,
            train: train_m,
            heldout: held,
            functional_pass,
            biological_pass,
        });
    }
    Ok(AdReport {
        schema: AD_SCHEMA,
        status: "SIMULATED".into(),
        reference: r,
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED), also on each comparator read",
                cfg.host_latency_us,
                cfg.host_jitter_us
            ),
            "12- and 16-bit converters are ASSUMED external parts; the comparator class's 8-bit input is the chip's LUT path (measured gain within 0.9 %)".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), comparator offset 0.78 mV 1-sigma, 300 nV/rtHz noise".into(),
            "the host reads calcium or plateau at the end of each step, or samples the comparator line during it (one step of pipeline latency)".into(),
            "TransferFunction, the LUT-to-section routing and a comparator against a waveform are in no decoded design (lut-trigger and dither are ASSUMED layouts)".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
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
pub fn summary(rep: &AdReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# Active-dendrite kernel on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: the Runner's `apply_active_dendritic_compartment` at dt = {} ms, calcium tau {} ms, plateau tau {} ms, influx {}, threshold {}, plateau gain {}, branching gain {}. Device: {}. Held-out verdicts over {n} device instances.\n\n",
        r.dt_ms, r.ca_tau_ms, r.plateau_tau_ms, r.influx, r.threshold, r.plateau_gain, r.branching_gain, rep.device
    ));
    s.push_str("| Design | Clocks (Hz) | Functional | Biological | Boost NRMSE max | Curve | Onset | Leak | Ca tau | Plateau tau | Gain | Plateau noise | Per chip | Violations |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let worst = |f: &dyn Fn(&AdMetrics) -> f64| c.heldout.iter().map(f).fold(0.0, f64::max);
        let ca_tau = c
            .heldout
            .iter()
            .filter_map(|m| m.ca_tau_err)
            .fold(None, |a: Option<f64>, x| Some(a.map_or(x, |y| y.max(x))));
        let d = &c.design;
        let mut clocks = vec![format!("{:.0}", d.ca.f_clk_hz)];
        if let Some(p) = &d.plateau {
            clocks.push(format!("{:.0}", p.f_clk_hz));
        }
        if let Some(f) = d.dither_clock_hz {
            clocks.push(format!("wave {f:.0}"));
        }
        s.push_str(&format!(
            "| {} | {} | {}/{n} | {}/{n} | {} | {:.3} | {} | {:.3} | {} | {} | {:.3} | {:.3} | {} ({}) | {} |\n",
            c.name,
            clocks.join(" / "),
            c.functional_pass,
            c.biological_pass,
            pct(worst(&|m| m.nrmse_max)),
            worst(&|m| m.curve_err),
            pct(worst(&|m| m.onset_err)),
            worst(&|m| m.leak),
            ca_tau.map_or("n/a".into(), pct),
            pct(worst(&|m| m.plateau_tau_err)),
            worst(&|m| m.gain_err),
            worst(&|m| m.plateau_noise),
            d.resources.per_chip,
            d.resources.limited_by,
            d.violations.len()
        ));
    }
    s.push_str(&format!(
        "\nThresholds: functional boost NRMSE <= {:.0} %; biological plateau curve <= {:.2}, onset <= {:.0} %, leak below threshold <= {:.2}, calcium and plateau tau <= {:.0} %, gain <= {:.2}. A design with a violation passes nothing.\n\n",
        100.0 * th.max_nrmse,
        th.max_curve_err,
        100.0 * th.max_onset_err,
        th.max_leak,
        100.0 * th.max_tau_err,
        th.max_gain_err
    ));
    s.push_str("## Codes\n\n| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | headroom | other |\n|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let d = &c.design;
        let other = match (d.genome.trigger, d.threshold_norm) {
            (TriggerSite::Comparator, Some(t)) => format!("threshold {t:.4} of full scale"),
            (TriggerSite::Dither, Some(t)) => format!(
                "wave from {t:.4} of full scale, {} reads per step",
                d.genome.samples_per_step
            ),
            _ => String::new(),
        };
        for b in std::iter::once(&d.ca).chain(d.plateau.as_ref()) {
            // The calcium row also gives its rail in engine units (the
            // threshold is 1 unit by default).
            let other = if std::ptr::eq(b, &d.ca) {
                let rail = format!("calcium rail {:.2}", ca_units(d));
                if other.is_empty() {
                    rail
                } else {
                    format!("{rail}; {other}")
                }
            } else {
                other.clone()
            };
            s.push_str(&format!(
                "| {} | {} | {:.1} | {}/{} | {} | {} | {} | {} | {:.6} / {:.6} | {} | {} |\n",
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
                d.genome.headroom,
                other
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
    s.push_str("\n## Parts\n\n| Design | Decoded or measured | ASSUMED |\n|---|---|---|\n");
    for c in &rep.candidates {
        s.push_str(&format!(
            "| {} | {} | {} |\n",
            c.name,
            c.design.resources.decoded.join("; "),
            c.design.resources.assumed.join("; ")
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

    fn reference() -> AdReference {
        AdReference::from_bio(&AarnnBioParams::default(), 1.0, 1.0).unwrap()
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

    fn genome(trigger: TriggerSite, k: u32) -> AdGenome {
        AdGenome {
            trigger,
            ca_m: 2.0,
            plateau_m: 0.5,
            headroom: 1.5,
            ca_range: CaRange::Training,
            dac_bits: 16,
            adc_bits: 16,
            host_sync: true,
            samples_per_step: k,
            dither_clock_hz: 1.0e6,
        }
    }

    #[test]
    fn the_engine_reference_is_the_engine_kernel() {
        let r = reference();
        let s = stepped(&r, "t", Split::Train, &[3.0]);
        let e = engine(&r, &s);
        // First step: calcium = influx * 0.75 * I; then it settles at
        // three times the threshold.
        assert!((e.ca[0] - r.deposit(s.curr[0], 0.0)).abs() < 1e-12);
        let last = s.curr.len() - 1;
        assert!(
            (e.ca[last] / (3.0 * r.threshold) - 1.0).abs() < 1e-3,
            "{}",
            e.ca[last]
        );
        // Steady plateau = trigger(3 th) = 2 th / (1 + 2 th), within the
        // e^-6 left after six plateau time constants.
        let want = r.trigger(3.0 * r.threshold);
        assert!((e.plateau[last] - want).abs() < 5e-3, "{}", e.plateau[last]);
        assert!((e.out[last] - r.apply(s.curr[last], e.plateau[last])).abs() < 1e-12);
    }

    #[test]
    fn an_ideal_host_trigger_design_tracks_the_engine() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let d = synthesize(&r, &genome(TriggerSite::Host, 1), &sc, &dev, 20.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let m = evaluate(&d, &r, &train, &dev, &ideal()).unwrap();
        assert!(m.functional(&AdThresholds::default()), "{m:?}");
        assert!(m.biological(&AdThresholds::default()), "{m:?}");
    }

    #[test]
    fn a_binary_comparator_trigger_bends_the_plateau_curve() {
        // A comparator turns the graded trigger over / (1 + over) into a
        // step: just above threshold the plateau heads for 1 instead of a
        // small value. Ideal device, so this is the trigger's shape alone.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let d = synthesize(&r, &genome(TriggerSite::Comparator, 16), &sc, &dev, 20.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let m = evaluate(&d, &r, &train, &dev, &ideal()).unwrap();
        assert!(m.curve_err > 0.2, "{m:?}");
    }

    #[test]
    fn a_dithered_reference_restores_the_graded_trigger() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let d = synthesize(&r, &genome(TriggerSite::Dither, 16), &sc, &dev, 20.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let m = evaluate(&d, &r, &train, &dev, &ideal()).unwrap();
        assert!(m.curve_err < 0.05, "{m:?}");
        assert!(m.onset_err < 0.05, "{m:?}");
    }

    #[test]
    fn a_slow_plateau_needs_a_clock_slowed_sixfold() {
        // At plateau tau 1200 ms one tick every four steps (the old 250 Hz
        // floor) leaves 1 - d^4 below the codes' 1/256: no on-chip plateau
        // section holds it. One tick every 6 steps (166.7 Hz, above the
        // measured 62.7 Hz floor) or slower does. The host's digital plateau
        // needs no clock.
        let bio = AarnnBioParams {
            dendritic_ca_tau_ms: 400.0,
            dendritic_plateau_tau_ms: 1200.0,
            ..AarnnBioParams::default()
        };
        let r = AdReference::from_bio(&bio, 1.0, 1.0).unwrap();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        for pm in PL_M_OPTIONS {
            let g = AdGenome {
                plateau_m: pm,
                ca_m: 0.5,
                ..genome(TriggerSite::Lut, 1)
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            let fails = d.violations.iter().any(|v| v.starts_with("plateau"));
            assert_eq!(
                fails,
                pm > 1.0 / 6.0 + 1e-9,
                "plateau m {pm}: {:?}",
                d.violations
            );
        }
        let g = AdGenome {
            ca_m: 0.5,
            ..genome(TriggerSite::Host, 1)
        };
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        // Calcium at 400 ms needs a decimated clock, and a decimated clock
        // needs phase-locked host writes: free-running writes fail at every
        // clock.
        for m in CA_M_OPTIONS {
            let g = AdGenome {
                ca_m: m,
                host_sync: false,
                ..genome(TriggerSite::Host, 1)
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(!d.violations.is_empty(), "calcium m {m}");
        }
    }

    #[test]
    fn more_comparator_reads_per_step_cut_the_dither_noise() {
        // Each read of the dithered comparator is close to a Bernoulli
        // trial with p = trigger; the plateau averages them, so its noise
        // falls about as 1/sqrt(k), down to the floor that the waveform's
        // 8-bit levels leave (about 0.008 here). Host timing jitter only.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let steps: Vec<AdStimulus> = train
            .into_iter()
            .filter(|s| matches!(s.kind, AdKind::Steps { .. }))
            .collect();
        let cfg = SfSimConfig {
            host_timing: true,
            host_latency_us: HOST_WRITE_LATENCY_US,
            host_jitter_us: 20.0,
            ..ideal()
        };
        let noise = |k: u32| {
            let d = synthesize(&r, &genome(TriggerSite::Dither, k), &sc, &dev, 20.0).unwrap();
            evaluate(&d, &r, &steps, &dev, &cfg).unwrap().plateau_noise
        };
        let (n1, n16) = (noise(1), noise(16));
        assert!(n1 > 1.5 * n16, "k=1 {n1}, k=16 {n16}");
    }

    #[test]
    fn an_input_ranged_calcium_section_clips_only_with_its_input() {
        // Ranged from the input, the calcium rail is the steady state of a
        // held full-scale input (Cin = Cout), at every clock including a
        // decimated one. Ranged from the training maximum, a drive above
        // anything the training held (12 onset currents here) clips calcium
        // while the input still has room, and the plateau falls short.
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        for ca_m in [2.0, 1.0, 0.5] {
            let g = AdGenome {
                ca_m,
                ca_range: CaRange::InputFs,
                ..genome(TriggerSite::Host, 1)
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(d.violations.is_empty(), "m {ca_m}: {:?}", d.violations);
            assert_eq!(d.ca.codes.cin, d.ca.codes.cout, "m {ca_m}");
            let p_update = d.ca.step_decay.powi(d.ca.steps_per_update as i32);
            // The integrator leak adds G / f to Cout: a held full-scale
            // input then settles at Cout / (Cout + G / f) of the rail.
            let cout = f64::from(d.ca.codes.cout);
            let leaky = (cout + dev.integrator_leak_cout_hz / d.ca.f_clk_hz) / cout;
            let rail = d.ca.input_fs / (1.0 - p_update) * leaky;
            assert!((ca_units(&d) / rail - 1.0).abs() < 1e-9, "m {ca_m}");
        }
        // Calcium at 1 kHz (Cout 2), where the training-range Cin rounds to
        // a rail of about 8.4; at 2 kHz (Cout 1) Cin = 1 already widens it.
        let design = |ca_range| {
            let g = AdGenome {
                ca_m: 1.0,
                ca_range,
                ..genome(TriggerSite::Host, 1)
            };
            synthesize(&r, &g, &sc, &dev, 20.0).unwrap()
        };
        let (dt, di) = (design(CaRange::Training), design(CaRange::InputFs));
        // At headroom 1.5 the input reaches 1.5 * 8.4 onset currents.
        let (ct, ci) = (ca_units(&dt), ca_units(&di));
        assert!(ct < 12.0 && ci > 12.0, "rails: training {ct}, input {ci}");
        let s = vec![stepped(&r, "t", Split::HeldOut, &[2.0, 12.0])];
        let et = evaluate(&dt, &r, &s, &dev, &ideal()).unwrap();
        let ei = evaluate(&di, &r, &s, &dev, &ideal()).unwrap();
        assert!(et.curve_err > 0.02, "training range {et:?}");
        assert!(ei.curve_err < 0.01, "input range {ei:?}");
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        assert_eq!(a, suite(&r, Split::Train, 5));
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(h.iter().all(|y| y.name != x.name || y.curr != x.curr));
        }
        assert!(h.iter().any(|s| match &s.kind {
            AdKind::Steps { levels } => levels.len() >= 5 && levels.iter().any(|&l| l < 1.0),
            _ => false,
        }));
    }
}
