// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The whole brain in hardware circuits (`ames experiment whole-brain`).
//!
//! The time-multiplex study kept the six kernels as separate circuits with
//! the host writing every input and reading every output each step. This
//! study fuses a neuron's kernels into one analogue chain, with only the
//! neuron's own boundary leaving the chips, and asks:
//!
//! 1. **Where to cut.** Traffic per neuron and brain-wide at each candidate
//!    boundary on the path bouton -> synaptic gap -> dendrite -> soma ->
//!    axon hillock -> axon -> bouton, with fan-out.
//! 2. **Exact sharing.** Which stages the engine computes linearly (one
//!    circuit per receptor type per compartment) and which must stay per
//!    synapse, checked numerically with the engine's own functions.
//! 3. **Fused-neuron resources.** The harnesses' on-chip designs composed
//!    into one chain on AN231E04s: op-amps, comparators, SARs, LUTs, I/O
//!    cells, clocks (with the two system prescalers checked) and capacitors.
//! 4. **End-to-end verdicts.** The fused core chain (three receptor
//!    filters, NMDA gate, adaptive threshold, soma) simulated tick by tick
//!    on held-out device instances, functional against the engine's
//!    composed neuron and biological against the converged composition.
//! 5. **Synapses** and 6. **a bill of materials**, with a derived spec for
//!    a purpose-built analogue chip.
//!
//! Every figure is SIMULATED, every metric and verdict PROPOSED, every
//! unmeasured device figure ASSUMED. No hardware is touched. This is not a
//! provenance record.

use ndarray::Array1;
use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::{
    ActiveDendriteSpec, DendriteStructureSignal, NmdaGate, SynapticDriveParams,
    apply_active_dendritic_compartment, apply_synaptic_filter,
};
use aarnn_rust::aarnn::plasticity::{
    ShortTermPlasticityParams, ShortTermPlasticityState, stp_step,
};
use aarnn_rust::config::AarnnBioParams;

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::fpaa_subthreshold::SubthresholdModel;
use crate::kernel_nmda_gate::{GateImpl, GateStage, q_lut, sar_level, stage_instance};
use crate::kernel_soma::{
    self as soma, ChipDesign, FImpl, ResetMode, SomaDesign, SomaGenome, SomaKind, SomaMetrics,
    SomaReference, SomaStimulus, SomaThresholds, SomaTrace,
};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, ClockPlan as SfClockPlan, GateSite, SectionSpec, SfDesign, SfGenome,
    SfKind, SfReference, SfSimConfig, SfStimulus, SumSite,
};
use crate::stimulus::Split;
use crate::time_multiplex::{
    HUMAN_NEURONS, HUMAN_NEURONS_SD, HUMAN_SYNAPSES, HostPath, MEAN_RATES_HZ,
};
use crate::util;

pub const WB_SCHEMA: u32 = 1;
/// The soma designs taken from the soma harness (its biological pick and
/// its functional pick at 32 kHz).
pub const SOMA_BIO_DESIGN: &str = "lut-split-pwl/chip-reset/timed-refractory/bio-tuned";
pub const SOMA_ENGINE_DESIGN: &str = "lut-split/chip-reset/engine-tuned";
/// The synaptic-filter design taken from its harness (analogue sum, one
/// readout; the readout becomes the on-chip summing stage here).
pub const SF_DESIGN: &str = "step-locked/analogue-sum/12-16-bit/synced";
/// Gate sensitivity of the engine's legacy NMDA input gate (per mV), as the
/// synaptic-filter and NMDA-gate harnesses use it.
pub const LEGACY_SENSITIVITY: f64 = 0.04;
/// Excitatory and inhibitory afferents of the stimulus neuron.
pub const N_EXC: usize = 100;
pub const N_INH: usize = 25;
/// Background rate of each inhibitory afferent (Hz).
pub const INH_BACKGROUND_HZ: f64 = 5.0;
/// Address bits of a spike event for 86.1e9 neurons.
pub const ADDRESS_BITS: f64 = 37.0;
/// Bits of a release amplitude carried with a spike (ASSUMED).
pub const AMPLITUDE_BITS: f64 = 8.0;
/// Bits of a summed current or a membrane potential crossing a boundary
/// (the synaptic-filter design's 16-bit readout).
pub const ANALOGUE_BITS: f64 = 16.0;
/// Bits of a per-synapse conductance sample (the 12-bit input DACs).
pub const SYNAPSE_SAMPLE_BITS: f64 = 12.0;
/// Fraction of a neuron's synapses whose target shares its chip when chips
/// hold many neurons (ASSUMED, unverified: cortical connectivity is mostly
/// local, e.g. Braitenberg and Schuez 1998 †).
pub const F_LOCAL_ASSUMED: f64 = 0.75;
/// Headroom of the adaptive-threshold sections over their training maxima
/// (ASSUMED, one of the adaptive-threshold harness's options).
pub const AT_HEADROOM: f64 = 1.5;
/// Steps per tick of the decimated homeostasis section (the
/// adaptive-threshold harness's passing cascade: 125 Hz).
pub const SLOW_STEPS_PER_TICK: u32 = 8;
/// Spike-count lines into the homeostasis section (binary-weighted input
/// capacitors, ASSUMED layout).
pub const COUNT_BITS: u32 = 3;
/// Converter samples per second of the host I/O in the time-multiplex
/// study (its summary: 1.4-1.5e15).
pub const TM_HOST_IO_SAMPLES: [f64; 2] = [1.4e15, 1.5e15];

// ---------------------------------------------------------------- chain

/// The NMDA voltage dependence the chain uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GateForm {
    /// The legacy input sigmoid 1 / (1 + exp(-0.04 (V + 40))) on each
    /// deposit: the synaptic-filter and NMDA-gate harnesses' engine form.
    Legacy,
    /// The Mg2+ block B(V) (E - V) on the NMDA state (Jahr and Stevens
    /// 1990): the engine's default network gate and the biological form.
    MgBlock,
}

impl GateForm {
    pub const ALL: [GateForm; 2] = [GateForm::Legacy, GateForm::MgBlock];

    pub fn name(self) -> &'static str {
        match self {
            GateForm::Legacy => "legacy-gate",
            GateForm::MgBlock => "mg-block",
        }
    }

    fn gate_impl(self) -> GateImpl {
        match self {
            GateForm::Legacy => GateImpl::Lut,
            GateForm::MgBlock => GateImpl::BioLut,
        }
    }
}

/// One neuron as the Runner configures it: receptor filters, NMDA gate,
/// adaptive threshold and Izhikevich soma.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chain {
    pub gate: GateForm,
    pub sensitivity: f64,
    pub soma: SomaReference,
    pub sf: SfReference,
}

impl Chain {
    pub fn new(bio: &AarnnBioParams, dt_ms: f64, gate: GateForm) -> Result<Self> {
        Ok(Self {
            gate,
            sensitivity: LEGACY_SENSITIVITY,
            soma: SomaReference::from_bio(bio, dt_ms)?,
            sf: SfReference::from_bio(bio, dt_ms, LEGACY_SENSITIVITY)?,
        })
    }

    pub fn dt(&self) -> f64 {
        self.soma.dt_ms
    }

    fn params(&self) -> SynapticDriveParams {
        SynapticDriveParams {
            nmda_ratio: self.sf.nmda_ratio,
            synaptic_gain: self.sf.synaptic_gain,
            decay_ampa: self.sf.decay[0],
            decay_nmda: self.sf.decay[1],
            decay_gaba: self.sf.decay[2],
            neuromod_excitability_gain: self.sf.neuromod_gain,
        }
    }

    pub fn nmda_gate(&self) -> NmdaGate {
        match self.gate {
            GateForm::Legacy => NmdaGate::legacy(self.sensitivity),
            GateForm::MgBlock => NmdaGate::default(),
        }
    }

    /// The factor on the NMDA charge at a held membrane potential.
    pub fn gate_value(&self, v: f64) -> f64 {
        self.nmda_gate().charge_factor(Some(v))
    }

    pub fn output_gain(&self) -> f64 {
        self.sf.output_gain()
    }
}

/// The engine's `apply_synaptic_filter` for one site, state kept.
struct Filter {
    raw: Array1<f64>,
    a: Array1<f64>,
    n: Array1<f64>,
    g: Array1<f64>,
    vm: Array1<f64>,
    gate: NmdaGate,
    p: SynapticDriveParams,
}

impl Filter {
    fn new(c: &Chain) -> Self {
        Self {
            raw: Array1::zeros(1),
            a: Array1::zeros(1),
            n: Array1::zeros(1),
            g: Array1::zeros(1),
            vm: Array1::zeros(1),
            gate: c.nmda_gate(),
            p: c.params(),
        }
    }

    fn step(&mut self, raw: f64, vm: f64) -> f64 {
        self.raw[0] = raw;
        self.vm[0] = vm;
        let p = self.p;
        let out = apply_synaptic_filter(
            &self.raw,
            &mut self.a,
            &mut self.n,
            &mut self.g,
            Some(&self.vm),
            self.gate,
            |_| p,
        );
        out[0]
    }
}

/// Spikes and per-step signals of a composed reference run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ComposedTrace {
    pub spikes: Vec<f64>,
    /// Synaptic current the soma received at each step.
    pub current: Vec<f64>,
    /// Membrane potential the filter's gate saw at each step.
    pub vm: Vec<f64>,
    /// Threshold offset the soma used at each step (engine reference only).
    pub thr: Vec<f64>,
    /// Steps on which the engine's clamp of the threshold offset acted
    /// (above and below; engine reference only).
    pub clamped_hi: usize,
    pub clamped_lo: usize,
}

/// The engine's composed neuron at dt: the filter (gate at the membrane
/// potential the step starts from), then the threshold decay, the
/// Izhikevich transition and the threshold commit. Spikes at step middles.
pub fn engine_composed(c: &Chain, exc: &[f64], inh: &[f64]) -> ComposedTrace {
    let r = &c.soma;
    let mut f = Filter::new(c);
    let mut st = soma_thr_default();
    let mut n = crate::kernel_adaptive_threshold::Neuron::rest(&r.at);
    let mut tr = ComposedTrace::default();
    for k in 0..exc.len() {
        let vm = n.v;
        let i = f.step(exc[k] - inh[k], vm);
        let used = st.decay(&r.at);
        let pre = st.thr;
        let fired = n.step(&r.at, i, used);
        if r.at.clamps(pre, fired) {
            let hi = pre > r.at.thr_max || (fired && pre + r.at.increment > r.at.thr_max);
            if hi {
                tr.clamped_hi += 1;
            } else {
                tr.clamped_lo += 1;
            }
        }
        st.commit(&r.at, fired);
        if fired {
            tr.spikes.push((k as f64 + 0.5) * r.dt_ms);
        }
        tr.current.push(i);
        tr.vm.push(vm);
        tr.thr.push(used);
    }
    tr
}

fn soma_thr_default() -> crate::kernel_adaptive_threshold::ThrState {
    crate::kernel_adaptive_threshold::ThrState::default()
}

/// The composition of the harnesses' biological references: the engine's
/// filter per step (its biological verdict is the engine kernel's), gate
/// at the converged membrane potential the step starts from, the current
/// held over the step into the soma integrated to convergence at `h_ms`
/// exactly as `kernel_soma::converged` does (refractoriness in ms, the
/// threshold offset and rate decaying continuously).
pub fn converged_composed(c: &Chain, exc: &[f64], inh: &[f64], h_ms: f64) -> ComposedTrace {
    let r = &c.soma;
    let p = r.p();
    let at = &r.at;
    let dt = r.dt_ms;
    let n_sub = ((dt / h_ms).round() as usize).max(1);
    let h = dt / n_sub as f64;
    let frac = h / dt;
    let d_thr = at.thr_decay.powf(frac);
    let d_rate = at.homeo_decay.powf(frac);
    let (a, b, cc, d) = (
        p.recovery_time_constant_a,
        p.recovery_sensitivity_b,
        p.membrane_reset_potential_c,
        p.recovery_increment_d,
    );
    let (mut v, mut u) = (r.rest_v, r.rest_u);
    let (mut thr, mut rate) = (0.0f64, 0.0f64);
    let mut last: Option<f64> = None;
    let mut f = Filter::new(c);
    let mut tr = ComposedTrace::default();
    for k in 0..exc.len() {
        let vm = v;
        let i = f.step(exc[k] - inh[k], vm);
        for j in 0..n_sub {
            let t = k as f64 * dt + (j + 1) as f64 * h;
            thr *= d_thr;
            rate *= d_rate;
            if at.homeostasis() {
                thr += at.gain * (rate - at.target) * frac;
            }
            thr = at.clamp(thr);
            let nv = v + h * (soma::f_quad(v) - u + i - thr);
            u += h * a * (b * nv - u);
            v = nv;
            if v >= p.v_th {
                let blocked = last.is_some_and(|tl| t - tl < r.refractory_ms - 1e-9);
                v = cc;
                if !blocked {
                    u += d;
                    thr = at.clamp(thr + at.increment);
                    rate += 1.0 - at.homeo_decay;
                    last = Some(t);
                    tr.spikes.push(t);
                }
            }
            if !v.is_finite() {
                v = cc;
            }
        }
        tr.current.push(i);
        tr.vm.push(vm);
    }
    tr
}

// ---------------------------------------------------------------- stimuli

/// A synaptic stimulus: per-step summed excitatory and inhibitory input
/// (weights times spikes) from Poisson afferents, with the soma suite's
/// kinds for scoring.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WbStimulus {
    /// Kind, name and split for scoring; `current` holds the engine's
    /// composed synaptic current once the references have run.
    pub soma: SomaStimulus,
    pub exc: Vec<f64>,
    pub inh: Vec<f64>,
}

impl WbStimulus {
    pub fn raw(&self) -> Vec<f64> {
        self.exc.iter().zip(&self.inh).map(|(e, i)| e - i).collect()
    }
}

/// Nominal mean currents per unit of afferent rate.
struct Drive {
    w_exc: Vec<f64>,
    w_inh: Vec<f64>,
    /// Mean current per Hz of every excitatory afferent (gate at rest),
    /// and per Hz of every inhibitory one.
    q_exc: f64,
    q_inh: f64,
}

impl Drive {
    fn new(c: &Chain, seed: u64) -> Self {
        let mut rng = fastrand::Rng::with_seed(util::mix(seed, util::tag("wb-afferents")));
        let w_exc: Vec<f64> = (0..N_EXC).map(|_| 0.5 + rng.f64()).collect();
        let w_inh: Vec<f64> = (0..N_INH).map(|_| 0.5 + rng.f64()).collect();
        let dt_s = c.dt() / 1000.0;
        let r = c.sf.nmda_ratio;
        let gain = c.output_gain();
        let g_rest = c.gate_value(c.soma.rest_v);
        let per_unit =
            gain * ((1.0 - r) / (1.0 - c.sf.decay[0]) + r * g_rest / (1.0 - c.sf.decay[1]));
        let q_exc = w_exc.iter().sum::<f64>() * dt_s * per_unit;
        let q_inh = w_inh.iter().sum::<f64>() * dt_s * gain / (1.0 - c.sf.decay[2]);
        Self {
            w_exc,
            w_inh,
            q_exc,
            q_inh,
        }
    }

    /// Excitatory rate (Hz) for a nominal net current of `mult` rheobases
    /// over the inhibitory background.
    fn exc_hz(&self, c: &Chain, mult: f64) -> f64 {
        ((mult * c.soma.rheobase + self.q_inh * INH_BACKGROUND_HZ) / self.q_exc).max(0.0)
    }

    fn sample(&self, rng: &mut fastrand::Rng, w: &[f64], hz: f64, dt: f64) -> f64 {
        let p = (hz * dt / 1000.0).clamp(0.0, 1.0);
        w.iter().filter(|_| rng.f64() < p).sum()
    }

    fn fill(
        &self,
        rng: &mut fastrand::Rng,
        dt: f64,
        exc_hz: &[f64],
        inh_hz: &[f64],
    ) -> (Vec<f64>, Vec<f64>) {
        let e = exc_hz
            .iter()
            .map(|&hz| self.sample(rng, &self.w_exc, hz, dt))
            .collect();
        let i = inh_hz
            .iter()
            .map(|&hz| self.sample(rng, &self.w_inh, hz, dt))
            .collect();
        (e, i)
    }
}

const PULSE_WIDTH_MS: f64 = 2.0;

const REFERENCES_ROW: &str = "engine composed";

/// Background input before every stimulus (and silence before every
/// volley-threshold probe), so that the neuron starts from its resting
/// steady state: the engine starts the threshold offset at 0, and it settles
/// to its rest value over its 200 ms time constant. Every reference and
/// design sees the same pre-roll.
pub const PREROLL_MS: f64 = 1000.0;

fn shift_kind(k: &mut SomaKind, ms: f64) {
    match k {
        SomaKind::Step { onset_ms, .. } | SomaKind::Ramp { onset_ms, .. } => *onset_ms += ms,
        SomaKind::Noise { .. } => {}
        SomaKind::Pulses { onsets_ms, .. } => onsets_ms.iter_mut().for_each(|x| *x += ms),
        SomaKind::Hyper {
            onset_ms,
            release_ms,
            ..
        } => {
            *onset_ms += ms;
            *release_ms += ms;
        }
    }
}

/// Smallest synchronous excitatory volley (summed weight over
/// `PULSE_WIDTH_MS`) that makes the engine's composed neuron spike from
/// rest (after the pre-roll) within 15 ms.
pub fn volley_threshold(c: &Chain) -> f64 {
    let dt = c.dt();
    let n = sf::steps_for(PREROLL_MS + 40.0, dt);
    let w = sf::steps_for(PULSE_WIDTH_MS, dt).max(1);
    let k0 = sf::steps_for(PREROLL_MS + 10.0, dt);
    let fires = |amp: f64| {
        let mut exc = vec![0.0; n];
        for x in &mut exc[k0..k0 + w] {
            *x = amp / w as f64;
        }
        let tr = engine_composed(c, &exc, &vec![0.0; n]);
        tr.spikes
            .iter()
            .any(|&t| (PREROLL_MS + 10.0..PREROLL_MS + 25.0).contains(&t))
    };
    let mut hi = 1.0;
    while !fires(hi) && hi < 1.0e5 {
        hi *= 2.0;
    }
    let mut lo = 0.0;
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if fires(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// The synaptic analogue of the soma suite: rate steps, a rate ramp, an
/// OU-modulated rate, synchronous volleys around threshold and an
/// inhibitory step with release. Amplitudes in rheobases of nominal mean
/// current (gate at rest); held-out amplitudes and seeds differ from
/// training.
pub fn suite(c: &Chain, split: Split, seed: u64) -> Vec<WbStimulus> {
    let dt = c.dt();
    let rh = c.soma.rheobase;
    let drive = Drive::new(c, seed);
    let train = split == Split::Train;
    let sp = if train { "train" } else { "heldout" };
    let n_of = |ms: f64| sf::steps_for(ms, dt);
    let rng_for = |name: &str| {
        fastrand::Rng::with_seed(util::mix(
            seed,
            util::tag(&format!("wb-stim:{sp}:{}:{name}", c.gate.name())),
        ))
    };
    let mk = |name: String, kind: SomaKind, exc: Vec<f64>, inh: Vec<f64>| WbStimulus {
        soma: SomaStimulus {
            name,
            split,
            kind,
            current: Vec::new(),
        },
        exc,
        inh,
    };
    let mut out = Vec::new();
    let mults: &[f64] = if train {
        &[1.2, 1.6, 2.5, 4.0, 6.0]
    } else {
        &[1.1, 1.4, 2.0, 3.0, 5.0]
    };
    for &m in mults {
        let (pre, dur, post) = (100.0, 1000.0, 300.0);
        let n = n_of(pre + dur + post);
        let mut e_hz = vec![0.0; n];
        for x in &mut e_hz[n_of(pre)..n_of(pre + dur)] {
            *x = drive.exc_hz(c, m);
        }
        let name = format!("step-{m}");
        let (e, i) = drive.fill(&mut rng_for(&name), dt, &e_hz, &vec![INH_BACKGROUND_HZ; n]);
        out.push(mk(
            name,
            SomaKind::Step {
                onset_ms: pre,
                dur_ms: dur,
                mult: m,
            },
            e,
            i,
        ));
    }
    let (top, dur) = if train { (5.0, 2000.0) } else { (4.0, 1500.0) };
    let pre = 100.0;
    let n = n_of(pre + dur + 100.0);
    let (a, nd) = (n_of(pre), n_of(dur));
    let mut e_hz = vec![0.0; n];
    for j in 0..nd {
        e_hz[a + j] = drive.exc_hz(c, top * (j as f64 + 0.5) / nd as f64);
    }
    let name = format!("ramp-{top}");
    let (e, i) = drive.fill(&mut rng_for(&name), dt, &e_hz, &vec![INH_BACKGROUND_HZ; n]);
    out.push(mk(
        name,
        SomaKind::Ramp {
            onset_ms: pre,
            dur_ms: dur,
            top_mult: top,
        },
        e,
        i,
    ));
    let (mean, sd) = if train { (1.0, 0.6) } else { (1.3, 0.8) };
    let name = format!("noise-{mean}-{sd}");
    let mut rng = rng_for(&name);
    let n = n_of(3000.0);
    let ou = sf::ou(&mut rng, n, dt, mean * rh, sd * rh);
    let e_hz: Vec<f64> = ou.iter().map(|&x| drive.exc_hz(c, x / rh)).collect();
    let (e, i) = drive.fill(&mut rng, dt, &e_hz, &vec![INH_BACKGROUND_HZ; n]);
    out.push(mk(
        name,
        SomaKind::Noise {
            mean_mult: mean,
            sd_mult: sd,
        },
        e,
        i,
    ));
    let r_th = volley_threshold(c);
    let pm: &[f64] = if train {
        &[0.7, 1.0, 1.3, 2.0]
    } else {
        &[0.85, 1.15, 1.6]
    };
    let (period, count) = (250.0, 12usize);
    let n = n_of(100.0 + period * count as f64);
    let name = "volleys".to_string();
    let mut rng = rng_for(&name);
    let (mut e, i) = drive.fill(&mut rng, dt, &vec![0.0; n], &vec![INH_BACKGROUND_HZ; n]);
    let w = n_of(PULSE_WIDTH_MS).max(1);
    let mut onsets = Vec::new();
    let mut ms = Vec::new();
    for j in 0..count {
        let on = 100.0 + period * j as f64;
        let m = pm[j % pm.len()];
        let k0 = n_of(on);
        for x in &mut e[k0..k0 + w] {
            *x += m * r_th / w as f64;
        }
        onsets.push(on);
        ms.push(m);
    }
    out.push(mk(
        name,
        SomaKind::Pulses {
            onsets_ms: onsets,
            width_ms: PULSE_WIDTH_MS,
            mults: ms,
        },
        e,
        i,
    ));
    let m = if train { -2.0 } else { -3.0 };
    let (on, rel) = (100.0, 500.0);
    let n = n_of(rel + 400.0);
    let mut i_hz = vec![INH_BACKGROUND_HZ; n];
    let hyper_hz = INH_BACKGROUND_HZ + (-m) * rh / drive.q_inh;
    for x in &mut i_hz[n_of(on)..n_of(rel)] {
        *x = hyper_hz;
    }
    let name = format!("hyper-{m}");
    let (e, i) = drive.fill(&mut rng_for(&name), dt, &vec![0.0; n], &i_hz);
    out.push(mk(
        name,
        SomaKind::Hyper {
            onset_ms: on,
            release_ms: rel,
            mult: m,
        },
        e,
        i,
    ));
    let n_pre = n_of(PREROLL_MS);
    for s in &mut out {
        let mut rng = rng_for(&format!("{}:preroll", s.soma.name));
        let (e0, i0) = drive.fill(
            &mut rng,
            dt,
            &vec![0.0; n_pre],
            &vec![INH_BACKGROUND_HZ; n_pre],
        );
        s.exc = e0.into_iter().chain(s.exc.drain(..)).collect();
        s.inh = i0.into_iter().chain(s.inh.drain(..)).collect();
        shift_kind(&mut s.soma.kind, PREROLL_MS);
    }
    out
}

// ---------------------------------------------------------------- design

/// The harness genomes the fused chain is built from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FusedGenomes {
    pub sf: SfGenome,
    pub soma_bio: SomaGenome,
    pub soma_engine: SomaGenome,
    /// Where the genomes came from.
    pub source: String,
}

impl FusedGenomes {
    /// The harnesses' picks as a rerun of both harnesses (seed 1, 8
    /// instances) gives them on 10 Dec 2026. Used by tests and when the
    /// harnesses are not rerun.
    pub fn pinned() -> Self {
        Self {
            sf: SfGenome {
                clocks: SfClockPlan::StepLocked {
                    m: [32.0, 1.0, 8.0],
                },
                gate: GateSite::Host,
                sum: SumSite::Analogue,
                headroom: 1.5,
                dac_bits: 12,
                adc_bits: 16,
                host_sync: true,
            },
            soma_bio: SomaGenome {
                fimpl: FImpl::LutSplitPwl,
                f_hz: 32000.0,
                reset: ResetMode::Chip,
                dac_bits: 16,
                u_headroom: 1.25,
                timed_refractory: true,
            },
            soma_engine: SomaGenome {
                fimpl: FImpl::LutSplit,
                f_hz: 32000.0,
                reset: ResetMode::Chip,
                dac_bits: 16,
                u_headroom: 1.25,
                timed_refractory: false,
            },
            source: "pinned: the harnesses' picks as their rerun (seed 1, 8 instances) gave them on 10 Dec 2026".into(),
        }
    }
}

/// How the summing stage's weights are calibrated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Calibration {
    /// Each path's weight makes the charge the soma integrates from one
    /// unit event equal the engine's (design time, nominal codes).
    Charge,
    /// The harnesses' calibration: the section state sampled at the step's
    /// end equals the engine's per-step value (what a host readout sees).
    StepSampled,
}

impl Calibration {
    pub fn name(self) -> &'static str {
        match self {
            Calibration::Charge => "charge-matched",
            Calibration::StepSampled => "step-sampled",
        }
    }
}

/// A system-prescaler and divider plan for one chip's clocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipClocks {
    pub chip: String,
    pub clocks_hz: Vec<f64>,
    /// System prescalers used (at most two on the AN231E04).
    pub sys_prescalers: Vec<u32>,
    /// (clock, system prescaler, CAB divider) for each distinct clock.
    pub assignments: Vec<(f64, u32, u32)>,
    pub ok: bool,
    pub note: String,
}

fn sys_divisors() -> impl Iterator<Item = u32> {
    std::iter::once(1).chain((1..=255).map(|c| 2 * c))
}

/// Find system prescalers (at most two) and even CAB dividers that realise
/// every clock exactly from ACLK.
pub fn plan_chip_clocks(chip: &str, freqs: &[f64], dev: &DeviceModel) -> ChipClocks {
    let mut fs: Vec<f64> = freqs.to_vec();
    fs.sort_by(f64::total_cmp);
    fs.dedup_by(|a, b| ((*a - *b) / *b).abs() < 1e-9);
    let div_of = |f: f64, s: u32| -> Option<u32> {
        let d = dev.aclk_hz / (f64::from(s) * f);
        let dr = d.round();
        ((d - dr).abs() < 1e-6 * d.max(1.0)
            && dr >= 2.0
            && dr <= f64::from(dev.div_max)
            && (dr as u32).is_multiple_of(2))
        .then_some(dr as u32)
    };
    let opts: Vec<Vec<u32>> = fs
        .iter()
        .map(|&f| sys_divisors().filter(|&s| div_of(f, s).is_some()).collect())
        .collect();
    let mut found: Option<Vec<u32>> = None;
    'single: for s in sys_divisors() {
        if opts.iter().all(|o| o.contains(&s)) {
            found = Some(vec![s]);
            break 'single;
        }
    }
    if found.is_none() {
        'pair: for s1 in sys_divisors() {
            for s2 in sys_divisors().filter(|&x| x > s1) {
                if opts.iter().all(|o| o.contains(&s1) || o.contains(&s2)) {
                    found = Some(vec![s1, s2]);
                    break 'pair;
                }
            }
        }
    }
    let distinct = fs.len() as u32;
    match found {
        Some(sys) => {
            let assignments = fs
                .iter()
                .map(|&f| {
                    let s = sys
                        .iter()
                        .copied()
                        .find(|&s| div_of(f, s).is_some())
                        .unwrap_or(sys[0]);
                    (f, s, div_of(f, s).unwrap_or(0))
                })
                .collect();
            let ok = distinct <= dev.clock_domains;
            ChipClocks {
                chip: chip.into(),
                clocks_hz: fs,
                sys_prescalers: sys,
                assignments,
                ok,
                note: if ok {
                    format!("{distinct} clocks, exact from ACLK")
                } else {
                    format!("{distinct} clocks exceed {} domains", dev.clock_domains)
                },
            }
        }
        None => ChipClocks {
            chip: chip.into(),
            clocks_hz: fs,
            sys_prescalers: vec![],
            assignments: vec![],
            ok: false,
            note: "no pair of system prescalers realises every clock exactly".into(),
        },
    }
}

/// One chip of the fused neuron and what it uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipBudget {
    pub chip: String,
    pub blocks: Vec<String>,
    pub opamps: u32,
    pub comparators: u32,
    pub sars: u32,
    pub luts: u32,
    /// Capacitor estimate (ASSUMED per-block counts, see `blocks`).
    pub caps_est: u32,
    pub analogue_io: u32,
    pub digital_lines: u32,
    pub io_cells: u32,
    pub clock_domains: u32,
    pub sys_prescalers: u32,
    pub power_w: f64,
    pub over: Vec<String>,
}

impl ChipBudget {
    pub fn fits(&self) -> bool {
        self.over.is_empty()
    }
}

fn chip_watts(dev: &DeviceModel, opamps: u32) -> f64 {
    (dev.supply_v * (dev.idd_base_ma + dev.idd_per_opamp_ma * f64::from(opamps.min(dev.opamps)))
        / 1000.0)
        .min(dev.p_max_w)
}

fn check_budget(b: &mut ChipBudget, dev: &DeviceModel) {
    let lims = [
        ("op-amps", b.opamps, dev.opamps),
        ("comparators", b.comparators, dev.comparators),
        ("SARs", b.sars, dev.sars),
        ("LUTs", b.luts, dev.luts),
        ("capacitors (estimate)", b.caps_est, dev.caps),
        ("I/O cells", b.io_cells, dev.io_cells),
        ("clock domains", b.clock_domains, dev.clock_domains),
        ("system prescalers", b.sys_prescalers, 2),
    ];
    b.over = lims
        .iter()
        .filter(|(_, used, have)| used > have)
        .map(|(n, used, have)| format!("{n}: {used} > {have}"))
        .collect();
    b.power_w = chip_watts(dev, b.opamps);
}

/// The fused core chain: chip F (front end) and chip S (soma).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FusedDesign {
    pub name: String,
    pub gate: GateForm,
    pub calibration: Calibration,
    pub soma_design: String,
    pub sf: SfDesign,
    pub soma: SomaDesign,
    pub gate_stage: GateStage,
    /// The LUT holds gate / scale (the Mg2+ block's drive reaches -2.6 x
    /// its peak at +30 mV, outside the LUT's +-1).
    pub lut_scale: f64,
    /// The gate's SAR samples the membrane potential once per step, at the
    /// step's start, and the LUT value is held for the step, as the engine
    /// and the converged composition hold it. If false, the gate follows
    /// the membrane continuously (the NMDA section's tick for the legacy
    /// input gate, every membrane tick for the Mg2+ block).
    pub gate_sampled: bool,
    /// Diagnostic only: the receptor filters' summed output is replaced by
    /// the engine's step-held synaptic current (the stimulus's `current`),
    /// written once per step; the threshold path stays on the chips.
    pub diag_step_held_current: bool,
    /// Ablation: the boundary writes the excitatory and inhibitory sums as
    /// separate receptor pools (biology's form) instead of the Runner's
    /// rectified signed sum (the form both references use).
    pub separate_pools: bool,
    /// Adaptive threshold in parallel form: alpha F + beta S + the rest
    /// offset, F and S spike trains through the threshold and homeostasis
    /// decays (`AtReference::parallel_coeffs`).
    pub fast: BranchDesign,
    pub slow: BranchDesign,
    pub alpha: f64,
    pub beta: f64,
    pub rest_offset: f64,
    /// Normalised input per spike, wanted and as realised by an integer
    /// input-capacitor code (fast: one latch; slow: per counted spike).
    pub fast_unit: (f64, f64),
    pub slow_unit: (f64, f64),
    /// DAC full scales of the summed excitatory and inhibitory inputs.
    pub exc_fs: f64,
    pub inh_fs: f64,
    /// Realised / wanted ratio of the soma's current input (no host to
    /// compensate it: folded into the summing weights).
    pub e_i: f64,
    /// Engine units per normalised output of each path (ampa, nmda, gaba,
    /// fast, slow) under the calibration.
    pub kappa: [f64; 5],
    /// Summing weights wanted and realised: stage 1 (ampa, nmda, gaba,
    /// stage 2) and stage 2 (fast, slow, constant). Stage 2 is gain-staged
    /// to its full range and enters stage 1 through its own ratio, so the
    /// small threshold weights stay within the 8-bit codes.
    pub weights: [f64; 7],
    pub realised: [f64; 7],
    pub clocks: Vec<ChipClocks>,
    pub chips: Vec<ChipBudget>,
    pub unseen_layouts: Vec<String>,
    pub violations: Vec<String>,
}

fn ideal_cfg(seed: u64) -> SfSimConfig {
    SfSimConfig {
        mismatch: false,
        offsets: false,
        autonull: true,
        noise: false,
        converters: false,
        host_timing: false,
        ..SfSimConfig::device(seed)
    }
}

/// Charge (ms x normalised output) of a nominal section for a unit input
/// held `held` ticks.
fn section_charge(bd: &BranchDesign, dev: &DeviceModel, u_unit: f64, held: usize) -> f64 {
    let mut rng = fastrand::Rng::with_seed(0);
    let si = sf::section_instance(bd, dev, &ideal_cfg(0), &mut rng);
    let n_max = held + ((60.0 / (1.0 - si.p).max(1e-9)) as usize).min(2_000_000);
    let (mut y, mut u_prev, mut q) = (0.0f64, 0.0f64, 0.0f64);
    for t in 0..n_max {
        let u = if t < held { u_unit } else { 0.0 };
        y = si.p * y + si.g * 0.5 * (u + u_prev);
        q += y * si.period_ms;
        u_prev = u;
    }
    q
}

fn spike_steps(spikes: &[f64], n: usize, dt: f64) -> Vec<bool> {
    let mut s = vec![false; n];
    for &t in spikes {
        let k = ((t / dt) - 1e-9).ceil().max(1.0) as usize - 1;
        if k < n {
            s[k] = true;
        }
    }
    s
}

fn code_unit(cin: f64, want: f64) -> f64 {
    (cin * want).round().clamp(1.0, 255.0) / cin
}

/// Compose the harness designs into the fused chain, sized on the training
/// suite's composed references.
#[allow(clippy::too_many_arguments)]
pub fn synthesize_fused(
    c: &Chain,
    g: &FusedGenomes,
    bio_soma: bool,
    cal: Calibration,
    train: &[WbStimulus],
    eng: &[ComposedTrace],
    conv: &[ComposedTrace],
    dev: &DeviceModel,
    jitter_us: f64,
) -> Result<FusedDesign> {
    let r = &c.soma;
    let dt = c.dt();
    let mut violations = Vec::new();
    // Synaptic filter: the harness genome on this suite's ranges.
    let sf_stims: Vec<SfStimulus> = train
        .iter()
        .zip(eng)
        .map(|(s, e)| SfStimulus {
            name: s.soma.name.clone(),
            split: Split::Train,
            kind: SfKind::Background,
            events: vec![],
            window: 0,
            raw: s.raw(),
            vm: e.vm.clone(),
        })
        .collect();
    let sc = sf::scales(&c.sf, &sf_stims);
    let d_sf = sf::synthesize(&c.sf, &g.sf, &sc, dev, jitter_us)?;
    violations.extend(
        d_sf.violations
            .iter()
            .map(|v| format!("synaptic filter: {v}")),
    );
    if d_sf.branches.iter().any(|b| b.steps_per_update > 1) {
        violations.push("synaptic filter: a decimated branch needs block sums at the boundary (not modelled here)".into());
    }
    let r_n = c.sf.nmda_ratio;
    let exc_fs = d_sf.branches[0].input_fs / (1.0 - r_n);
    let exc_fs_n = d_sf.branches[1].input_fs / r_n;
    if ((exc_fs - exc_fs_n) / exc_fs).abs() > 1e-9 {
        violations.push(format!(
            "AMPA and NMDA input scales differ ({exc_fs:.4} vs {exc_fs_n:.4}): one DAC cannot feed both"
        ));
    }
    let inh_fs = d_sf.branches[2].input_fs;
    // Soma: the harness genome on this suite's ranges.
    let genome = if bio_soma {
        &g.soma_bio
    } else {
        &g.soma_engine
    };
    if genome.reset != ResetMode::Chip {
        return Err(AmesError::invalid(
            "the fused chain has no host to write the soma's reset",
        ));
    }
    let soma_stims: Vec<SomaStimulus> = train
        .iter()
        .zip(eng)
        .map(|(s, e)| SomaStimulus {
            current: e.current.clone(),
            ..s.soma.clone()
        })
        .collect();
    let te: Vec<SomaTrace> = soma_stims
        .iter()
        .map(|s| soma::engine(r, &s.current))
        .collect();
    let tc: Vec<SomaTrace> = train
        .iter()
        .zip(conv)
        .map(|(_, cv)| soma::converged(r, &cv.current, soma::CONVERGED_H_MS, None))
        .collect();
    let all: Vec<&SomaTrace> = te.iter().chain(&tc).collect();
    let ssc = soma::scales(r, &all, &soma_stims);
    let d_soma = soma::synthesize(r, genome, &ssc, dev)?;
    violations.extend(d_soma.violations.iter().map(|v| format!("soma: {v}")));
    let cd = d_soma
        .chip
        .as_ref()
        .ok_or_else(|| AmesError::invalid("soma design has no chip"))?;
    let e_i = cd
        .ratios
        .iter()
        .find(|x| x.name.starts_with("current into v"))
        .map_or(1.0, |x| {
            if x.want > 0.0 {
                x.realised / x.want
            } else {
                1.0
            }
        });
    // NMDA gate stage on the soma's membrane potential (x = (v - mid) / half).
    let vm_of = |x: f64| cd.v_mid + cd.v_half * x;
    let lut_scale = (0..256)
        .map(|i| c.gate_value(vm_of(sar_level(i))).abs())
        .fold(1.0f64, f64::max);
    let lut: Vec<f64> = (0..256)
        .map(|i| q_lut(c.gate_value(vm_of(sar_level(i))) / lut_scale))
        .collect();
    let transfer_err = (0..=2000)
        .map(|i| {
            let x = -1.0 + 2.0 * f64::from(i) / 2000.0;
            let code = crate::kernel_nmda_gate::sar_code(x);
            (lut[code] * lut_scale - c.gate_value(vm_of(x))).abs()
        })
        .fold(0.0, f64::max);
    let gate_stage = GateStage {
        vm_mid_mv: cd.v_mid,
        vm_half_mv: cd.v_half,
        lut,
        pwl: None,
        threshold: None,
        transfer_err,
    };
    // Adaptive threshold, parallel form.
    let at = &r.at;
    let [alpha, beta] = at
        .parallel_coeffs()
        .ok_or_else(|| AmesError::invalid("equal threshold and homeostasis decays"))?;
    let (mut fast_max, mut slow_max) = (1.0f64, 1.0f64);
    for (s, (e, cv)) in train.iter().zip(eng.iter().zip(conv)) {
        let n = s.exc.len();
        for sp in [
            spike_steps(&e.spikes, n, dt),
            spike_steps(&cv.spikes, n, dt),
        ] {
            let (mut fa, mut sl) = (0.0f64, 0.0f64);
            for b in sp {
                let x = if b { 1.0 } else { 0.0 };
                fa = at.thr_decay * fa + x;
                sl = at.homeo_decay * sl + x;
                fast_max = fast_max.max(fa);
                slow_max = slow_max.max(sl);
            }
        }
    }
    let hold_ms = dt - 6.0 * jitter_us.max(0.0) / 1000.0;
    let fast = sf::synth_section(
        &SectionSpec {
            name: "fast",
            tau_ms: at.thr_tau_ms,
            decay: at.thr_decay,
            input_max: 1.0,
            state_max: fast_max,
            headroom: AT_HEADROOM,
            f_want: 1000.0 / dt,
            host_sync: true,
            on_chip: false,
            rail_at_input_ss: false,
        },
        dt,
        hold_ms,
        dev,
        &mut violations,
    );
    let slow = sf::synth_section(
        &SectionSpec {
            name: "slow",
            tau_ms: at.homeo_tau_ms,
            decay: at.homeo_decay,
            input_max: 1.0,
            state_max: slow_max,
            headroom: AT_HEADROOM,
            f_want: 1000.0 / dt / f64::from(SLOW_STEPS_PER_TICK),
            host_sync: true,
            on_chip: false,
            rail_at_input_ss: false,
        },
        dt,
        hold_ms,
        dev,
        &mut violations,
    );
    if slow.steps_per_update != SLOW_STEPS_PER_TICK {
        violations.push(format!(
            "slow: {} steps per tick instead of {SLOW_STEPS_PER_TICK}",
            slow.steps_per_update
        ));
    }
    let fu_want = 1.0 / fast.input_fs;
    let fast_unit = (fu_want, code_unit(f64::from(fast.codes.cin), fu_want));
    let su_want = 1.0 / slow.input_fs;
    let slow_unit = (su_want, code_unit(f64::from(slow.codes.cin), su_want));
    let max_count = f64::from((1u32 << COUNT_BITS) - 1);
    if slow_unit.1 * f64::from(slow.codes.cin) * max_count > 255.0 {
        violations.push("slow: the largest spike count needs an input code above 255".into());
    }
    let rest_offset = at.used_at_rest();
    // Calibration: engine units per normalised output of each path.
    let m_of = |bd: &BranchDesign| -> usize {
        if bd.steps_per_update > 1 {
            1
        } else {
            (bd.f_clk_hz * dt / 1000.0).round().max(1.0) as usize
        }
    };
    let d = c.sf.decay;
    let kappa = match cal {
        Calibration::Charge => {
            let ch = |bd: &BranchDesign, u: f64, held: usize, q_eng: f64| {
                q_eng / section_charge(bd, dev, u, held)
            };
            [
                ch(
                    &d_sf.branches[0],
                    1.0 / exc_fs,
                    m_of(&d_sf.branches[0]),
                    (1.0 - r_n) * dt / (1.0 - d[0]),
                ),
                ch(
                    &d_sf.branches[1],
                    1.0 / exc_fs,
                    m_of(&d_sf.branches[1]),
                    r_n * dt / (1.0 - d[1]),
                ),
                ch(
                    &d_sf.branches[2],
                    1.0 / inh_fs,
                    m_of(&d_sf.branches[2]),
                    dt / (1.0 - d[2]),
                ),
                ch(
                    &fast,
                    fast_unit.1,
                    1,
                    at.thr_decay * dt / (1.0 - at.thr_decay),
                ),
                ch(
                    &slow,
                    slow_unit.1,
                    1,
                    at.thr_decay * dt / (1.0 - at.homeo_decay),
                ),
            ]
        }
        Calibration::StepSampled => {
            let k = |bd: &BranchDesign| bd.state_fs * bd.host_gain_correction;
            [
                k(&d_sf.branches[0]),
                k(&d_sf.branches[1]),
                k(&d_sf.branches[2]),
                at.thr_decay * k(&fast) * fast_unit.0 / fast_unit.1,
                at.thr_decay * k(&slow) * slow_unit.0 / slow_unit.1,
            ]
        }
    };
    let gain = c.output_gain();
    let den = cd.i_half * e_i;
    // Stage 2 (fast, slow, constant): sections stay within +-1, so its
    // output stays within +-1 / 1.25 when scaled by s.
    let t2 = [
        -alpha * kappa[3] / den,
        -beta * kappa[4] / den,
        -rest_offset / den,
    ];
    let s2 = 1.25 * t2.iter().map(|w| w.abs()).sum::<f64>();
    let weights = [
        gain * kappa[0] / den,
        gain * kappa[1] * lut_scale / den,
        -gain * kappa[2] / den,
        s2,
        t2[0] / s2,
        t2[1] / s2,
        t2[2] / s2,
    ];
    let mut realised = [0.0; 7];
    for (i, &w) in weights.iter().enumerate() {
        let (q, cl) = best_ratio(w.abs(), dev.cap_units_max);
        if cl && w != 0.0 {
            violations.push(format!("summing weight {i} ({w:.5}) outside 1/255..255"));
        }
        realised[i] = q.copysign(w);
    }
    // Clocks.
    let f_sum = cd.f_v_hz;
    let mut f_front: Vec<f64> = d_sf.branches.iter().map(|b| b.f_clk_hz).collect();
    f_front.push(slow.f_clk_hz);
    f_front.push(f_sum);
    let clocks = vec![
        plan_chip_clocks("F", &f_front, dev),
        plan_chip_clocks("S", &[cd.f_v_hz, cd.f_u_hz, fast.f_clk_hz], dev),
    ];
    for ck in &clocks {
        if !ck.ok {
            violations.push(format!("chip {} clocks: {}", ck.chip, ck.note));
        }
    }
    // Budgets.
    let sr = &d_soma.resources;
    let nrect = d_soma.genome.fimpl.rectifiers() as u32;
    let lut_s = u32::from(d_soma.genome.fimpl.uses_lut());
    let split = u32::from(d_soma.genome.fimpl.split());
    let extra_summer = sr.opamps > 2 + lut_s + split + nrect;
    let v_inputs = if extra_summer { 3 } else { 2 + lut_s + nrect };
    let caps_s = (dev.caps_integrator_base + v_inputs)
        + (dev.caps_integrator_base + 1)
        + 2 * split
        + dev.caps_lut * lut_s
        + dev.caps_pwl * nrect
        + if extra_summer { 1 + lut_s + nrect } else { 0 }
        + (dev.caps_integrator_base + 1);
    let mut chip_s = ChipBudget {
        chip: "S (soma)".into(),
        blocks: vec![
            format!(
                "soma {} ({} op-amps)",
                d_soma.genome.fimpl_name(),
                sr.opamps
            ),
            "fast threshold section (1 kHz, spike-latch input on chip)".into(),
        ],
        opamps: sr.opamps + 1,
        comparators: sr.comparators,
        sars: sr.sars,
        luts: sr.luts,
        caps_est: caps_s,
        analogue_io: 3,
        digital_lines: 2,
        io_cells: 3 + 1,
        clock_domains: clocks[1].clocks_hz.len() as u32,
        sys_prescalers: clocks[1].sys_prescalers.len() as u32,
        power_w: 0.0,
        over: vec![],
    };
    check_budget(&mut chip_s, dev);
    let caps_f = 3 * (dev.caps_integrator_base + 1)
        + (dev.caps_integrator_base + COUNT_BITS)
        + dev.caps_lut
        + dev.caps_multiplier
        + (1 + 4)
        + (1 + 3);
    let mut chip_f = ChipBudget {
        chip: "F (front end)".into(),
        blocks: vec![
            "AMPA, NMDA, GABA sections".into(),
            format!(
                "NMDA gate: TransferFunction (SAR + LUT) on V, Multiplier on the NMDA {}",
                if c.gate == GateForm::Legacy {
                    "input"
                } else {
                    "output"
                }
            ),
            "slow homeostasis section (125 Hz, spike count on 3 digital lines)".into(),
            "two summing stages (ampa, nmda, gaba, stage 2; fast, slow, constant)".into(),
        ],
        opamps: 3 + 2 + 1 + 2,
        comparators: 1,
        sars: 2,
        luts: 1,
        caps_est: caps_f,
        analogue_io: 5,
        digital_lines: COUNT_BITS,
        io_cells: 5 + COUNT_BITS.div_ceil(2),
        clock_domains: clocks[0].clocks_hz.len() as u32,
        sys_prescalers: clocks[0].sys_prescalers.len() as u32,
        power_w: 0.0,
        over: vec![],
    };
    check_budget(&mut chip_f, dev);
    for ch in [&chip_f, &chip_s] {
        for o in &ch.over {
            violations.push(format!("chip {}: {o}", ch.chip));
        }
    }
    let mut unseen = vec![
        "analogue link between chips (an output cell into another chip's input cell, buffered)".to_string(),
        "SumInv summing stages with four and three inputs".into(),
        "TransferFunction CAM (8-bit SAR + LUT) on the membrane potential and Multiplier CAM".into(),
        "spike latch: the soma comparator switching a reference charge into an SC section, cleared at the section's tick".into(),
        "binary-weighted input capacitors switched by digital lines (spike count)".into(),
        "a constant reference input into a summing stage".into(),
    ];
    unseen.extend(sr.unseen_layouts.iter().cloned());
    Ok(FusedDesign {
        name: format!(
            "fused/{}/{}/{}",
            c.gate.name(),
            if bio_soma { "bio-soma" } else { "engine-soma" },
            cal.name()
        ),
        gate: c.gate,
        calibration: cal,
        soma_design: if bio_soma {
            SOMA_BIO_DESIGN.into()
        } else {
            SOMA_ENGINE_DESIGN.into()
        },
        sf: d_sf,
        soma: d_soma.clone(),
        gate_stage,
        lut_scale,
        gate_sampled: true,
        diag_step_held_current: false,
        separate_pools: false,
        fast,
        slow,
        alpha,
        beta,
        rest_offset,
        fast_unit,
        slow_unit,
        exc_fs,
        inh_fs,
        e_i,
        kappa,
        weights,
        realised,
        clocks,
        chips: vec![chip_f, chip_s],
        unseen_layouts: unseen,
        violations,
    })
}

trait FimplName {
    fn fimpl_name(&self) -> &'static str;
}

impl FimplName for SomaGenome {
    fn fimpl_name(&self) -> &'static str {
        match self.fimpl {
            FImpl::LutSplitPwl => "lut-split-pwl",
            FImpl::LutSplit => "lut-split",
            FImpl::LutFull => "lut-full",
            FImpl::Pwq => "pwq",
            FImpl::Pwl1 => "pwl1",
            FImpl::HostEngine => "host-engine",
            FImpl::HostFine => "host-fine",
        }
    }
}

// ---------------------------------------------------------------- simulator

/// One SC section ticking on its own clock.
struct Sec {
    p: f64,
    g: f64,
    os: f64,
    noise: f64,
    period: f64,
    t: f64,
    y: f64,
    u_prev: f64,
}

impl Sec {
    fn new(si: sf::SectionInstance, t0: f64) -> Self {
        Self {
            p: si.p,
            g: si.g,
            os: si.os,
            noise: si.noise_sigma,
            period: si.period_ms,
            t: t0,
            y: si.y0(),
            u_prev: si.os,
        }
    }

    fn tick(&mut self, u: f64, rng: &mut fastrand::Rng, rails: &mut (usize, usize)) {
        let u = u + self.os;
        self.y = self.p * self.y + self.g * 0.5 * (u + self.u_prev);
        if self.noise > 0.0 {
            self.y += util::normal(rng) * self.noise;
        }
        rails.0 += 1;
        if self.y.abs() >= 1.0 {
            rails.1 += 1;
            self.y = self.y.clamp(-1.0, 1.0);
        }
        self.u_prev = u;
        self.t += self.period;
    }
}

/// Spikes of one run of the fused chain and its rail counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FusedRun {
    pub spikes: Vec<f64>,
    pub soma_ticks: usize,
    pub u_railed: usize,
    /// (samples, railed) of the sections and the summing stages, and of
    /// the boundary DACs.
    pub section_rails: (usize, usize),
    pub sum_rails: (usize, usize),
    pub dac_rails: (usize, usize),
    /// Per step, the mean synaptic current and threshold offset the
    /// membrane received (engine units; the offset with its sign flipped).
    pub current: Vec<f64>,
    pub thr: Vec<f64>,
    /// Membrane potential and recovery at each step's end.
    pub vm: Vec<f64>,
    pub u: Vec<f64>,
}

/// Device draws of one chain instance.
struct Instance {
    front: [sf::SectionInstance; 4],
    fast: sf::SectionInstance,
    stage: crate::kernel_nmda_gate::StageInstance,
    fast_unit_g: f64,
    slow_unit_g: f64,
    w: [f64; 7],
    os1: f64,
    os2: f64,
    link_v: (f64, f64),
    link_fast: (f64, f64),
    link_i: (f64, f64),
    soma: soma::Inst,
}

fn draw(d: &FusedDesign, dev: &DeviceModel, cf: &SfSimConfig, cs: &SfSimConfig) -> Instance {
    let mut rf = fastrand::Rng::with_seed(util::mix(cf.mismatch_seed, util::tag("wb-chip-f")));
    let mut rs = fastrand::Rng::with_seed(util::mix(cs.mismatch_seed, util::tag("wb-chip-s")));
    let front = [
        sf::section_instance(&d.sf.branches[0], dev, cf, &mut rf),
        sf::section_instance(&d.sf.branches[1], dev, cf, &mut rf),
        sf::section_instance(&d.sf.branches[2], dev, cf, &mut rf),
        sf::section_instance(&d.slow, dev, cf, &mut rf),
    ];
    let stage = stage_instance(d.gate.gate_impl(), dev, cf, &mut rf);
    let slow_unit_g = sf::cap_mismatch(cf, dev, &mut rf);
    let mut w = [0.0; 7];
    for (i, x) in w.iter_mut().enumerate() {
        *x = d.realised[i] * sf::cap_mismatch(cf, dev, &mut rf);
    }
    let os1 = sf::opamp_offset(cf, dev, &mut rf);
    let os2 = sf::opamp_offset(cf, dev, &mut rf);
    let link = |cfg: &SfSimConfig, rng: &mut fastrand::Rng| {
        (
            sf::cap_mismatch(cfg, dev, rng),
            sf::opamp_offset(cfg, dev, rng),
        )
    };
    let link_v = link(cf, &mut rf);
    let link_fast = link(cf, &mut rf);
    let fast = sf::section_instance(&d.fast, dev, cs, &mut rs);
    let fast_unit_g = sf::cap_mismatch(cs, dev, &mut rs);
    let link_i = link(cs, &mut rs);
    let cd = d
        .soma
        .chip
        .as_ref()
        .expect("fused designs have a soma chip");
    Instance {
        front,
        fast,
        stage,
        fast_unit_g,
        slow_unit_g,
        w,
        os1,
        os2,
        link_v,
        link_fast,
        link_i,
        soma: soma::instance(cd, dev, cs),
    }
}

/// Simulate the fused chain tick by tick: boundary DAC writes of the summed
/// excitatory and inhibitory input once per step, chip F's sections on
/// their own clocks, the summing stages and the analogue links each
/// membrane tick, chip S's membrane at its clock with the on-chip reset,
/// the spike latch into the fast section and the spike count into the
/// slow one. `cf` draws chip F and the boundary timing, `cs` chip S.
pub fn simulate_fused(
    d: &FusedDesign,
    c: &Chain,
    s: &WbStimulus,
    dev: &DeviceModel,
    cf: &SfSimConfig,
    cs: &SfSimConfig,
) -> Result<FusedRun> {
    let cd: &ChipDesign = d
        .soma
        .chip
        .as_ref()
        .ok_or_else(|| AmesError::invalid("fused design without a soma chip"))?;
    let r = &c.soma;
    let p = r.p();
    let dt = r.dt_ms;
    let n = s.exc.len();
    if n == 0 || n > sf::MAX_STEPS || s.inh.len() != n {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps; allowed 1..={}",
            s.soma.name,
            sf::MAX_STEPS
        )));
    }
    let inst = draw(d, dev, cf, cs);
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cf.mismatch_seed,
        util::tag(&format!("wb-timing:{}", s.soma.name)),
    ));
    let mut nrng_f = fastrand::Rng::with_seed(util::mix(
        cf.mismatch_seed,
        util::tag(&format!("wb-front-noise:{}", s.soma.name)),
    ));
    let mut nrng_s = fastrand::Rng::with_seed(util::mix(
        cs.mismatch_seed,
        util::tag(&format!("wb-soma-noise:{}", s.soma.name)),
    ));
    let mut srng = fastrand::Rng::with_seed(util::mix(
        cs.mismatch_seed,
        util::tag(&format!("wb-soma-timing:{}", s.soma.name)),
    ));
    let lat = sf::host_latency_ms(cf);
    let legacy = d.gate == GateForm::Legacy;
    // Sections: ampa, nmda, gaba, slow on chip F; fast on chip S.
    let bds = [
        &d.sf.branches[0],
        &d.sf.branches[1],
        &d.sf.branches[2],
        &d.slow,
    ];
    let mut secs: Vec<Sec> = Vec::with_capacity(5);
    for (i, bd) in bds.iter().enumerate() {
        let mut si = inst.front[i];
        if i == 1 && legacy {
            si.os += inst.stage.mult_os;
        }
        let t0 = sf::first_tick(bd, true, lat, dt, &mut trng);
        secs.push(Sec::new(si, t0));
    }
    let t0 = sf::first_tick(&d.fast, true, lat, dt, &mut trng);
    secs.push(Sec::new(inst.fast, t0));
    let mut run = FusedRun::default();
    let mut section_rails = (0usize, 0usize);
    let (mut sum_rails, mut dac_rails) = ((0usize, 0usize), (0usize, 0usize));
    let (h_v, h_u) = (1000.0 / cd.f_v_hz, 1000.0 / cd.f_u_hz);
    let (v_lo, v_hi) = (cd.v_mid - cd.v_half, cd.v_mid + cd.v_half);
    let (u_lo, u_hi) = (cd.u_mid - cd.u_half, cd.u_mid + cd.u_half);
    let refr = r.at.refractory_steps.map(|x| x.max(0) as usize);
    let timed = d.soma.genome.timed_refractory;
    let si = &inst.soma;
    let (mut v, mut u) = (r.rest_v, r.rest_u);
    let mut tick: u64 = 0;
    let mut next_u = h_u;
    let mut last: Option<usize> = None;
    let mut release = f64::NEG_INFINITY;
    let (mut prev_e, mut prev_i) = (0.0f64, 0.0f64);
    let mut latch = false;
    let mut count: u32 = 0;
    let max_count = (1u32 << COUNT_BITS) - 1;
    let conv = cf.converters;
    let x_of = |v: f64| ((v - cd.v_mid) / cd.v_half) * inst.link_v.0 + inst.link_v.1;
    for k in 0..n {
        // The Runner's form: the signed sum, rectified into the excitatory
        // and inhibitory receptor inputs.
        let raw = s.exc[k] - s.inh[k];
        let (ex, ix) = if d.separate_pools {
            (s.exc[k], s.inh[k])
        } else {
            (raw.max(0.0), (-raw).max(0.0))
        };
        let cur_e = sf::quantise(ex / d.exc_fs, d.sf.genome.dac_bits, conv);
        let cur_i = sf::quantise(ix / d.inh_fs, d.sf.genome.dac_bits, conv);
        for x in [ex / d.exc_fs, ix / d.inh_fs] {
            dac_rails.0 += 1;
            if x.abs() > 1.0 {
                dac_rails.1 += 1;
            }
        }
        let t_w =
            (k as f64 * dt + lat + sf::host_jitter_ms(cf, &mut trng)).max(k as f64 * dt + 1e-6);
        let end = (k + 1) as f64 * dt + 1e-9;
        let mut fired = false;
        let g_step = inst.stage.gate(&d.gate_stage, x_of(v));
        let (mut acc_i, mut acc_t, mut acc_n) = (0.0f64, 0.0f64, 0usize);
        loop {
            let t = (tick + 1) as f64 * h_v;
            if t > end {
                break;
            }
            tick += 1;
            // Front-end and fast-section ticks up to t, in time order.
            loop {
                let (mut idx, mut tmin) = (usize::MAX, f64::INFINITY);
                for (i, sec) in secs.iter().enumerate() {
                    if sec.t <= t && sec.t < tmin {
                        idx = i;
                        tmin = sec.t;
                    }
                }
                if idx == usize::MAX {
                    break;
                }
                let (e_h, i_h) = if tmin >= t_w {
                    (cur_e, cur_i)
                } else {
                    (prev_e, prev_i)
                };
                let input = match idx {
                    0 => e_h,
                    1 => {
                        if legacy {
                            let g = if d.gate_sampled {
                                g_step
                            } else {
                                inst.stage.gate(&d.gate_stage, x_of(v))
                            };
                            e_h * g * inst.stage.mult_gain
                        } else {
                            e_h
                        }
                    }
                    2 => i_h,
                    3 => {
                        let c_now = std::mem::take(&mut count).min(max_count);
                        f64::from(c_now) * d.slow_unit.1 * inst.slow_unit_g
                    }
                    _ => {
                        let l = std::mem::take(&mut latch);
                        if l {
                            d.fast_unit.1 * inst.fast_unit_g
                        } else {
                            0.0
                        }
                    }
                };
                let rng = if idx == 4 { &mut nrng_s } else { &mut nrng_f };
                secs[idx].tick(input, rng, &mut section_rails);
            }
            // Summing stages and links.
            let y_fast = secs[4].y * inst.link_fast.0 + inst.link_fast.1;
            let mut z2 = inst.w[4] * y_fast + inst.w[5] * secs[3].y + inst.w[6] + inst.os2;
            sum_rails.0 += 2;
            if z2.abs() >= 1.0 {
                sum_rails.1 += 1;
                z2 = z2.clamp(-1.0, 1.0);
            }
            let nmda_out = if legacy {
                secs[1].y
            } else {
                let g = if d.gate_sampled {
                    g_step
                } else {
                    inst.stage.gate(&d.gate_stage, x_of(v))
                };
                secs[1].y * g * inst.stage.mult_gain + inst.stage.mult_os
            };
            let syn = if d.diag_step_held_current {
                s.soma.current.get(k).copied().unwrap_or(0.0) / (d.e_i * cd.i_half)
            } else {
                inst.w[0] * secs[0].y + inst.w[1] * nmda_out + inst.w[2] * secs[2].y
            };
            let mut z = syn + inst.w[3] * z2 + inst.os1;
            if z.abs() >= 1.0 {
                sum_rails.1 += 1;
                z = z.clamp(-1.0, 1.0);
            }
            let i_in = d.e_i * cd.i_half * (z * inst.link_i.0 + inst.link_i.1);
            acc_i += d.e_i * cd.i_half * (z - inst.w[3] * z2) * inst.link_i.0;
            acc_t -= d.e_i * cd.i_half * inst.w[3] * z2 * inst.link_i.0;
            acc_n += 1;
            // Membrane tick (chip reset), as the soma harness's chip.
            let f = soma::f_chip(cd, si, v);
            let mut nv = v + h_v * (f - cd.e_u * si.g_u * u + si.g_i * i_in + si.i_os);
            if si.noise_mv > 0.0 {
                nv += si.noise_mv * util::normal(&mut nrng_s);
            }
            v = (cd.v_mid + (nv - cd.v_mid) * si.p_leak_v).clamp(v_lo, v_hi);
            while next_u <= t + 1e-9 {
                u = cd.u_mid + si.u_p * (u - cd.u_mid) + si.u_g * (v - cd.v_mid) + si.u_os;
                if u < u_lo || u > u_hi {
                    u = u.clamp(u_lo, u_hi);
                    run.u_railed += 1;
                }
                next_u += h_u;
            }
            if v >= p.v_th + si.cmp_off_mv {
                let blocked = if timed {
                    t < release
                } else {
                    fired || last.is_some_and(|ks| refr.is_some_and(|nr| k - ks <= nr))
                };
                if !blocked {
                    fired = true;
                    last = Some(k);
                    if timed {
                        release = t + r.refractory_ms + sf::host_jitter_ms(cs, &mut srng);
                    }
                    run.spikes.push(t);
                    latch = true;
                    count += 1;
                }
                v = si.reset_mv;
                if !blocked {
                    u += cd.kick * si.g_kick;
                }
            }
        }
        prev_e = cur_e;
        prev_i = cur_i;
        let m = acc_n.max(1) as f64;
        run.current.push(acc_i / m);
        run.thr.push(acc_t / m);
        run.vm.push(v);
        run.u.push(u);
    }
    run.soma_ticks = tick as usize;
    run.section_rails = section_rails;
    run.sum_rails = sum_rails;
    run.dac_rails = dac_rails;
    Ok(run)
}

// ---------------------------------------------------------------- scoring

/// Verdict metrics of one instance over a suite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InstanceScore {
    pub functional: SomaMetrics,
    pub biological: SomaMetrics,
    pub section_rail: f64,
    pub sum_rail: f64,
    pub dac_rail: f64,
}

#[allow(clippy::too_many_arguments)]
fn score_fused(
    d: &FusedDesign,
    c: &Chain,
    stims: &[WbStimulus],
    eng: &[ComposedTrace],
    conv: &[ComposedTrace],
    dev: &DeviceModel,
    cf: &SfSimConfig,
    cs: &SfSimConfig,
    th: &SomaThresholds,
) -> Result<InstanceScore> {
    let mut mf = SomaMetrics::default();
    let mut mb = SomaMetrics::default();
    let (mut sf_, mut sb) = (Vec::new(), Vec::new());
    let (mut railed, mut ticks) = (0usize, 0usize);
    let (mut sec, mut sum, mut dac) = ((0usize, 0usize), (0usize, 0usize), (0usize, 0usize));
    for (i, s) in stims.iter().enumerate() {
        let run = simulate_fused(d, c, s, dev, cf, cs)?;
        railed += run.u_railed;
        ticks += run.soma_ticks;
        for (acc, x) in [
            (&mut sec, run.section_rails),
            (&mut sum, run.sum_rails),
            (&mut dac, run.dac_rails),
        ] {
            acc.0 += x.0;
            acc.1 += x.1;
        }
        let cq = soma::to_steps(&run.spikes, c.dt());
        soma::score_one(
            &mut mf,
            &mut sf_,
            &s.soma,
            &cq,
            &eng[i].spikes,
            &th.functional,
        );
        soma::score_one(
            &mut mb,
            &mut sb,
            &s.soma,
            &run.spikes,
            &conv[i].spikes,
            &th.biological,
        );
    }
    soma::finish_steps(&mut mf, &sf_, &th.functional);
    soma::finish_steps(&mut mb, &sb, &th.biological);
    let rail = railed as f64 / ticks.max(1) as f64;
    mf.u_rail = rail;
    mb.u_rail = rail;
    let frac = |x: (usize, usize)| x.1 as f64 / x.0.max(1) as f64;
    Ok(InstanceScore {
        functional: mf,
        biological: mb,
        section_rail: frac(sec),
        sum_rail: frac(sum),
        dac_rail: frac(dac),
    })
}

/// Pass counts and worst ratios of a design over instances.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerdictRow {
    pub design: String,
    pub what: String,
    pub instances: usize,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub worst_functional: f64,
    pub worst_biological: f64,
    /// The metric with the largest ratio over its limit, per verdict.
    pub binding_functional: String,
    pub binding_biological: String,
    /// Every metric over its limit on the worst instance, with its ratio.
    pub over_functional: String,
    pub over_biological: String,
    pub max_section_rail: f64,
    pub max_sum_rail: f64,
    pub max_dac_rail: f64,
    pub scores: Vec<InstanceScore>,
}

fn metric_ratios(m: &SomaMetrics, l: &soma::Limits) -> [(&'static str, f64); 10] {
    [
        ("F-I", m.fi_err),
        ("first ISI", m.isi_err),
        ("latency", m.latency_err),
        ("adaptation", m.adapt_err / l.adapt),
        ("bursts", m.burst_err / l.burst),
        ("rheobase", m.rheo_err / l.rheo),
        (
            "coincidence",
            (1.0 - m.coincidence) / (1.0 - l.coincidence).max(1e-9),
        ),
        ("pulses", m.pulse_err / l.pulse),
        ("rebound", m.rebound_err / (l.rebound + 0.5)),
        ("u rail", m.u_rail / l.u_rail),
    ]
}

fn over_limits(m: &SomaMetrics, l: &soma::Limits) -> String {
    let v: Vec<String> = metric_ratios(m, l)
        .iter()
        .filter(|(_, x)| x.is_nan() || *x > 1.0)
        .map(|(n, x)| format!("{n} {}", ratio(*x)))
        .collect();
    if v.is_empty() {
        "none".into()
    } else {
        v.join(", ")
    }
}

fn binding(m: &SomaMetrics, l: &soma::Limits) -> String {
    metric_ratios(m, l)
        .iter()
        .map(|(n, x)| (*n, if x.is_finite() { *x } else { f64::INFINITY }))
        .fold(("none", 0.0f64), |a, b| if b.1 > a.1 { b } else { a })
        .0
        .to_string()
}

fn row(design: &str, what: &str, scores: Vec<InstanceScore>, th: &SomaThresholds) -> VerdictRow {
    let wf = |s: &InstanceScore| s.functional.worst_ratio(&th.functional);
    let wb = |s: &InstanceScore| s.biological.worst_ratio(&th.biological);
    let worst_f = scores.iter().map(wf).fold(0.0, f64::max);
    let worst_b = scores.iter().map(wb).fold(0.0, f64::max);
    let arg = |f: &dyn Fn(&InstanceScore) -> f64| {
        scores.iter().max_by(|a, b| f(a).total_cmp(&f(b))).cloned()
    };
    let bf = arg(&wf).map_or("n/a".into(), |s| binding(&s.functional, &th.functional));
    let bb = arg(&wb).map_or("n/a".into(), |s| binding(&s.biological, &th.biological));
    let of = arg(&wf).map_or("n/a".into(), |s| over_limits(&s.functional, &th.functional));
    let ob = arg(&wb).map_or("n/a".into(), |s| over_limits(&s.biological, &th.biological));
    VerdictRow {
        design: design.into(),
        what: what.into(),
        instances: scores.len(),
        functional_pass: scores
            .iter()
            .filter(|s| s.functional.pass(&th.functional))
            .count(),
        biological_pass: scores
            .iter()
            .filter(|s| s.biological.pass(&th.biological))
            .count(),
        worst_functional: worst_f,
        worst_biological: worst_b,
        binding_functional: bf,
        binding_biological: bb,
        over_functional: of,
        over_biological: ob,
        max_section_rail: scores.iter().map(|s| s.section_rail).fold(0.0, f64::max),
        max_sum_rail: scores.iter().map(|s| s.sum_rail).fold(0.0, f64::max),
        max_dac_rail: scores.iter().map(|s| s.dac_rail).fold(0.0, f64::max),
        scores,
    }
}

// ---------------------------------------------------------------- Q1, Q2

/// Traffic across one boundary for one case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Traffic {
    pub synapses: f64,
    pub rate_hz: f64,
    /// Distinct target chips per spike (F).
    pub fanout: f64,
    pub locality: String,
    /// Per neuron and brain-wide.
    pub events_per_neuron: f64,
    pub bits_per_neuron: f64,
    pub conversions_per_neuron: f64,
    pub events: f64,
    pub bits: f64,
    pub conversions: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoundaryRow {
    pub cut: String,
    pub signal: String,
    /// What the per-neuron circuit owns with this cut, and what it implies.
    pub ownership: String,
    pub valid_for: String,
    pub cases: Vec<Traffic>,
}

/// Traffic at each candidate cut, per neuron and brain-wide, for synapse
/// counts, mean rates and two fan-out cases. Conversions count one ADC and
/// one DAC per analogue sample crossing a digital link.
pub fn boundaries(f_v_hz: f64) -> Vec<BoundaryRow> {
    let n = HUMAN_NEURONS;
    let mk_cases = |f: &dyn Fn(f64, f64, f64) -> (f64, f64, f64)| -> Vec<Traffic> {
        let mut out = Vec::new();
        for &s in &HUMAN_SYNAPSES {
            let k = s / n;
            for &rate in &MEAN_RATES_HZ {
                for (fan, loc) in [
                    (k, "none: every synapse on another chip (F = k)".to_string()),
                    (
                        1.0 + (1.0 - F_LOCAL_ASSUMED) * k,
                        format!(
                            "{:.0} % of targets on the source chip † (F = 1 + {:.2} k)",
                            100.0 * F_LOCAL_ASSUMED,
                            1.0 - F_LOCAL_ASSUMED
                        ),
                    ),
                ] {
                    let (e, b, cv) = f(k, rate, fan);
                    out.push(Traffic {
                        synapses: s,
                        rate_hz: rate,
                        fanout: fan,
                        locality: loc,
                        events_per_neuron: e,
                        bits_per_neuron: b,
                        conversions_per_neuron: cv,
                        events: e * n,
                        bits: b * n,
                        conversions: cv * n,
                    });
                }
            }
        }
        out
    };
    let syn_bits = |k: f64| (k * n).log2().ceil();
    // Synapses whose target sits on another chip (all of them when F = k,
    // the non-local fraction otherwise).
    let off_chip = |k: f64, fan: f64| if fan < k { fan - 1.0 } else { k };
    vec![
        BoundaryRow {
            cut: "axon, after the hillock".into(),
            signal: "the neuron's spike as an address event, multicast to each target chip".into(),
            ownership: "the circuit holds the neuron's synapses (weights at the target), dendrite, soma and hillock; one input stream (incoming events) and one output (its spike)".into(),
            valid_for: "engine and biology".into(),
            cases: mk_cases(&|_, r, fan| (r * fan, r * fan * ADDRESS_BITS, 0.0)),
        },
        BoundaryRow {
            cut: "axon terminal, after presynaptic STP".into(),
            signal: "spike plus one release amplitude per spike".into(),
            ownership: "as the axon cut, with one STP circuit per neuron on the axon side".into(),
            valid_for: "engine only (STP per presynaptic neuron); biology's STP is per terminal and target-dependent".into(),
            cases: mk_cases(&|_, r, fan| (r * fan, r * fan * (ADDRESS_BITS + AMPLITUDE_BITS), 0.0)),
        },
        BoundaryRow {
            cut: "bouton -> synaptic gap".into(),
            signal: "a release event per synapse (STP and stochastic release at the source)".into(),
            ownership: "the circuit holds every bouton of its axon: the per-synapse release must travel to each off-chip target".into(),
            valid_for: "engine and biology (release per synapse)".into(),
            cases: mk_cases(&|k, r, fan| {
                let e = r * off_chip(k, fan);
                (e, e * (syn_bits(k) + AMPLITUDE_BITS), 0.0)
            }),
        },
        BoundaryRow {
            cut: "synaptic gap -> dendrite".into(),
            signal: "each synapse's conductance, sampled once per engine step".into(),
            ownership: "the circuit holds its boutons and gaps; every off-chip synapse's analogue conductance crosses".into(),
            valid_for: "engine and biology".into(),
            cases: mk_cases(&|k, _, fan| {
                let e = off_chip(k, fan) * 1000.0;
                (e, e * SYNAPSE_SAMPLE_BITS, 2.0 * e)
            }),
        },
        BoundaryRow {
            cut: "dendrite -> soma (plus the axon cut)".into(),
            signal: "the summed synaptic current once per engine step, plus the spike events".into(),
            ownership: "the nonlinear dendrite sums its inputs, so it cannot be split among presynaptic circuits: this cut adds a crossing inside the neuron".into(),
            valid_for: "engine and biology".into(),
            cases: mk_cases(&|_, r, fan| {
                let e = 1000.0 + r * fan;
                (e, 1000.0 * ANALOGUE_BITS + r * fan * ADDRESS_BITS, 2.0 * 1000.0)
            }),
        },
        BoundaryRow {
            cut: "soma -> hillock (plus the axon cut)".into(),
            signal: format!("the membrane potential at the membrane clock ({f_v_hz:.0} Hz), plus the spike events"),
            ownership: "splits the membrane from its threshold: the reset must also come back".into(),
            valid_for: "engine and biology".into(),
            cases: mk_cases(&|_, r, fan| {
                let e = f_v_hz + r * fan;
                (e, f_v_hz * ANALOGUE_BITS + r * fan * ADDRESS_BITS, 2.0 * f_v_hz)
            }),
        },
    ]
}

/// One numerical sharing check with the engine's functions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharingCheck {
    pub stage: String,
    pub engine_form: String,
    pub shared_per: String,
    pub evidence: String,
    pub biology: String,
}

fn superposition_err(c: &Chain, a: &[f64], b: &[f64], vm: &[f64]) -> (f64, f64) {
    let run = |x: &dyn Fn(usize) -> f64| -> Vec<f64> {
        let mut f = Filter::new(c);
        (0..a.len()).map(|k| f.step(x(k), vm[k])).collect()
    };
    let ya = run(&|k| a[k]);
    let yb = run(&|k| b[k]);
    let yab = run(&|k| a[k] + b[k]);
    let err = (0..a.len())
        .map(|k| (yab[k] - ya[k] - yb[k]).abs())
        .fold(0.0, f64::max);
    let peak = yab.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    (err, peak)
}

/// Linearity and sharing of each stage, with the engine's own functions.
pub fn sharing_checks(
    bio: &AarnnBioParams,
    chains: &[(Chain, Vec<WbStimulus>, Vec<ComposedTrace>)],
    seed: u64,
) -> Vec<SharingCheck> {
    let mut out = Vec::new();
    let mut rng = fastrand::Rng::with_seed(util::mix(seed, util::tag("wb-sharing")));
    let n = 3000;
    let a: Vec<f64> = (0..n)
        .map(|_| {
            if rng.f64() < 0.3 {
                rng.f64() * 3.0
            } else {
                0.0
            }
        })
        .collect();
    let b: Vec<f64> = (0..n)
        .map(|_| {
            if rng.f64() < 0.3 {
                rng.f64() * 3.0
            } else {
                0.0
            }
        })
        .collect();
    let vm: Vec<f64> = (0..n)
        .map(|k| -65.0 + 25.0 * (k as f64 / 200.0).sin())
        .collect();
    for (c, held, eng) in chains {
        let (err, peak) = superposition_err(c, &a, &b, &vm);
        out.push(SharingCheck {
            stage: format!("AMPA/NMDA/GABA filters with the {} (excitatory inputs, membrane potential varying)", c.gate.name()),
            engine_form: match c.gate {
                GateForm::Legacy => "first-order LTI filters; the gate scales each deposit by g(V) at the step's V".into(),
                GateForm::MgBlock => "first-order LTI filters; B(V)(E - V) multiplies the total NMDA state".into(),
            },
            shared_per: "receptor type per compartment (one filter for all synapses of a type)".into(),
            evidence: format!(
                "superposition f(a + b) - f(a) - f(b): largest {err:.2e} on outputs up to {peak:.1} ({n} steps, two independent input trains, V swept -90..-40 mV)"
            ),
            biology: "receptor kinetics superpose while the conductances are small; the voltage factor is common to the compartment".into(),
        });
        if c.gate == GateForm::Legacy {
            let (mut both, mut steps) = (0usize, 0usize);
            let (mut diff, mut total) = (0.0f64, 0.0f64);
            for (s, e) in held.iter().zip(eng) {
                let mut f_net = Filter::new(c);
                let mut f_e = Filter::new(c);
                let mut f_i = Filter::new(c);
                for k in 0..s.exc.len() {
                    steps += 1;
                    if s.exc[k] > 0.0 && s.inh[k] > 0.0 {
                        both += 1;
                    }
                    let vmk = e.vm[k];
                    let net = f_net.step(s.exc[k] - s.inh[k], vmk);
                    let sep = f_e.step(s.exc[k], vmk) + f_i.step(-s.inh[k], vmk);
                    diff += (net - sep).abs();
                    total += sep.abs();
                }
            }
            out.push(SharingCheck {
                stage: "excitation and inhibition arriving in the same step".into(),
                engine_form: "the Runner sums signed weights into one raw value per neuron and rectifies the net (exc = max(raw, 0), inh = max(-raw, 0))".into(),
                shared_per: "neuron (one raw value)".into(),
                evidence: format!(
                    "held-out suite: {:.1} % of steps carry both; the net-rectified current differs from separate receptor pools by {:.2} % of the total |current| (engine V)",
                    100.0 * both as f64 / steps.max(1) as f64,
                    100.0 * diff / total.max(1e-12)
                ),
                biology: "AMPA/NMDA and GABA are separate receptor pools on separate synapses (Dale's principle): inhibition does not cancel excitation before the receptors. The fused boundary keeps the engine form; see proposed changes".into(),
            });
        }
    }
    // Active dendrite.
    let mut spec = ActiveDendriteSpec::from_bio(bio);
    spec.enabled = true;
    let st = DendriteStructureSignal {
        local_stimulus: 0.0,
        branching_gain: 1.0,
    };
    let dend = |x: f64| {
        let (mut ca, mut pl) = (0.0, 0.0);
        let mut last = 0.0;
        for _ in 0..1500 {
            let mut cur = x;
            apply_active_dendritic_compartment(&mut cur, &mut ca, &mut pl, 1.0, spec, st);
            last = cur;
        }
        last
    };
    let (da, db, dab) = (dend(2.0), dend(6.0), dend(8.0));
    out.push(SharingCheck {
        stage: "active dendrite (calcium, plateau, boost)".into(),
        engine_form: "trigger over / (1 + over) of the calcium state, plateau gain multiplying the compartment's current".into(),
        shared_per: "dendritic compartment (it acts on the summed current; not shareable across compartments)".into(),
        evidence: format!(
            "steady output for inputs 2, 6 and 8: {da:.3}, {db:.3}, {dab:.3}; f(2) + f(6) - f(8) = {:.3} ({:.1} % of f(8))",
            da + db - dab,
            100.0 * (da + db - dab).abs() / dab.abs().max(1e-12)
        ),
        biology: "dendritic spikes and plateaus are local to a branch (Losonczy and Magee 2006 †; Polsky et al. 2004 †): one circuit per branch, not per neuron".into(),
    });
    // STP.
    let ppr = |u: f64, tau_rec: f64, tau_f: f64| {
        let pr = ShortTermPlasticityParams {
            baseline_utilization: u,
            recovery_decay: (-1.0 / tau_rec).exp(),
            facilitation_decay: (-1.0 / tau_f).exp(),
        };
        let mut s = ShortTermPlasticityState {
            utilization: u,
            available_resources: 1.0,
        };
        let mut rel = Vec::new();
        for k in 0..200 {
            let r = stp_step(&mut s, k % 50 == 0, pr);
            if k % 50 == 0 {
                rel.push(r);
            }
        }
        rel[1] / rel[0].max(1e-12)
    };
    let p_dep = ppr(0.5, 800.0, 10.0);
    let p_fac = ppr(0.05, 100.0, 700.0);
    let p_eng = ppr(bio.stp_u, bio.stp_tau_rec_ms, bio.stp_tau_facil_ms);
    out.push(SharingCheck {
        stage: "short-term plasticity (release fraction)".into(),
        engine_form: "Tsodyks-Markram u and x per presynaptic neuron (`stp_step`, one parameter set per neuron)".into(),
        shared_per: "engine: presynaptic neuron (exact: every synapse of the neuron sees the same u x). Biology: synapse".into(),
        evidence: format!(
            "paired-pulse ratio at 20 Hz with `stp_step`: engine defaults {p_eng:.2}; a depressing set (U 0.5, tau_rec 800 ms) {p_dep:.2}; a facilitating set (U 0.05, tau_f 700 ms) {p_fac:.2}. One shared circuit gives one ratio for all targets"
        ),
        biology: "the same axon depresses onto one target type and facilitates onto another (Markram et al. 1998 †; Reyes et al. 1998 †): target-dependent STP must sit at the terminal, per synapse or per (axon, target class)".into(),
    });
    out.push(SharingCheck {
        stage: "probabilistic release".into(),
        engine_form: "a Bernoulli draw per synapse index and step (`should_release`)".into(),
        shared_per: "synapse (its expectation is shareable, its realisation is not)".into(),
        evidence:
            "the draw is keyed by the synapse index: two synapses of one axon release independently"
                .into(),
        biology: "release is stochastic per active zone".into(),
    });
    out.push(SharingCheck {
        stage: "axonal delay and attenuation".into(),
        engine_form: "a delay in steps and a multiplicative attenuation per path (`compute_delay_and_attenuation`)".into(),
        shared_per: "path: the attenuation folds into the weight exactly; the delay is a timestamp on the event".into(),
        evidence: "multiplicative factor on the delivered weight; integer step delay".into(),
        biology: "conduction delays per axon branch; no analogue circuit needed for either".into(),
    });
    out.push(SharingCheck {
        stage: "neuromodulatory gain, adaptive threshold, soma".into(),
        engine_form:
            "a gain on the filter's output; the offset and the Izhikevich state per neuron".into(),
        shared_per: "neuron".into(),
        evidence: "by construction".into(),
        biology: "per neuron (the gain may be shared across a region)".into(),
    });
    out
}

// ---------------------------------------------------------------- Q5, Q6

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BomRow {
    pub architecture: String,
    pub chips: f64,
    pub power_w: Option<f64>,
    pub boundary_conversions_per_s: Option<f64>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynapseBound {
    pub device: String,
    pub weight_store: String,
    pub chips_by_synapses: Option<[f64; 2]>,
    pub chips_by_neurons: f64,
    pub binding: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DerivedChip {
    pub chips: f64,
    pub neurons_per_chip: f64,
    pub synapses_per_chip: [f64; 2],
    pub spikes_out_per_s: [f64; 2],
    /// Synaptic events arriving per chip per second (all synapses at the
    /// mean rate), min-max over synapse counts and rates.
    pub events_in_per_s: [f64; 2],
    /// Address-event bits per second off each chip (F = k), min-max.
    pub aer_bits_out_per_s: [f64; 2],
    /// Capacitance per neuron for the state time constants at the bias
    /// currents shown (subthreshold, tau = C U_T / (kappa I)).
    pub cap_per_neuron_pf: Vec<(f64, f64)>,
    /// Capacitor area per chip (mm2) at each bias, for the capacitance
    /// densities assumed (high density, low density).
    pub cap_area_mm2: Vec<(f64, [f64; 2])>,
    /// Bias power per chip (W) and brain-wide (W) at each bias, for the OTA
    /// count per neuron of the RASP mapping.
    pub bias_w_per_chip: Vec<(f64, f64)>,
    pub bias_w_brain: Vec<(f64, f64)>,
    pub area_note: String,
}

/// MOS capacitance density range (F per um2; ASSUMED, unverified).
pub const CAP_DENSITY_F_PER_UM2: [f64; 2] = [10.0e-15, 5.0e-15];
/// The largest die a lithography reticle exposes in one shot (mm2;
/// ASSUMED, unverified: about 26 x 33 mm).
pub const RETICLE_MM2: f64 = 858.0;

/// Capacitance (pF) for time constant `tau_ms` at bias `i_a`.
pub fn cap_for_tau_pf(sub: &SubthresholdModel, tau_ms: f64, i_a: f64) -> f64 {
    let ut = 0.025_852; // kT/q at 300 K
    tau_ms * 1e-3 * sub.kappa * i_a / ut * 1e12
}

/// The state time constants of one neuron as the engine keeps it (ms).
pub fn neuron_taus(
    bio: &AarnnBioParams,
    at: &crate::kernel_adaptive_threshold::AtReference,
) -> Vec<(String, f64)> {
    let a = at.izh.recovery_time_constant_a.max(1e-9);
    vec![
        ("AMPA".into(), bio.ampa_tau_ms),
        ("NMDA".into(), bio.nmda_tau_ms),
        ("GABA".into(), bio.gaba_tau_ms),
        ("threshold offset".into(), at.thr_tau_ms),
        ("homeostatic rate".into(), at.homeo_tau_ms),
        ("recovery u (1/a)".into(), 1.0 / a),
        ("dendritic calcium".into(), bio.dendritic_ca_tau_ms),
        ("dendritic plateau".into(), bio.dendritic_plateau_tau_ms),
        ("STP recovery".into(), bio.stp_tau_rec_ms),
        ("STP facilitation".into(), bio.stp_tau_facil_ms),
    ]
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WbExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    /// Rerun the soma and synaptic-filter harnesses to take their designs
    /// (otherwise the pinned genomes).
    pub harness: bool,
}

impl Default for WbExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            harness: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChainResult {
    pub gate: GateForm,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub volley_threshold: f64,
    /// Steps on which the engine's clamp of the threshold offset acted, of
    /// all steps (held-out suite).
    pub clamp_hi_fraction: f64,
    pub clamp_lo_fraction: f64,
    pub designs: Vec<FusedDesign>,
    pub rows: Vec<VerdictRow>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WbReport {
    pub schema: u32,
    pub status: String,
    pub device: String,
    pub seed: u64,
    pub device_seeds: Vec<u64>,
    pub boundary_timing: HostPath,
    pub genomes: FusedGenomes,
    pub thresholds: SomaThresholds,
    pub boundaries: Vec<BoundaryRow>,
    pub sharing: Vec<SharingCheck>,
    pub chains: Vec<ChainResult>,
    pub synapse_bounds: Vec<SynapseBound>,
    pub bom: Vec<BomRow>,
    pub derived: Vec<DerivedChip>,
    pub rasp: Vec<String>,
    pub assumptions: Vec<String>,
    pub open_items: Vec<String>,
    pub proposed_changes: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
enum Variant {
    Design,
    StepHeldCurrent,
    ContinuousGate,
    SeparatePools,
}

fn device_cfg(seed: u64, host: &HostPath) -> SfSimConfig {
    SfSimConfig {
        host_latency_us: host.latency_us,
        host_jitter_us: host.jitter_us,
        ..SfSimConfig::device(seed)
    }
}

fn pick_genomes(
    bio: &AarnnBioParams,
    dev: &DeviceModel,
    cfg: &WbExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<FusedGenomes> {
    if !cfg.harness {
        return Ok(FusedGenomes::pinned());
    }
    log("running the soma harness (biology comparison skipped) for its designs");
    let srep = soma::run(
        bio,
        1.0,
        dev,
        &soma::SomaExperimentConfig {
            seed: cfg.seed,
            device_seeds: cfg.device_seeds,
            threads: cfg.threads,
            skip_biology: true,
            ..Default::default()
        },
        &mut |m| log(&format!("soma harness: {m}")),
    )?;
    let find_soma = |name: &str| -> Result<SomaGenome> {
        srep.candidates
            .iter()
            .find(|c| c.name == name)
            .map(|c| c.design.genome.clone())
            .ok_or_else(|| AmesError::invalid(format!("soma harness has no design {name}")))
    };
    log("running the synaptic-filter harness for its design");
    let frep = sf::run(
        bio,
        1.0,
        LEGACY_SENSITIVITY,
        dev,
        &sf::SfExperimentConfig {
            seed: cfg.seed,
            device_seeds: cfg.device_seeds,
            threads: cfg.threads,
            ..Default::default()
        },
        &mut |m| log(&format!("synaptic-filter harness: {m}")),
    )?;
    let sfg = frep
        .candidates
        .iter()
        .find(|c| c.name == SF_DESIGN)
        .map(|c| c.design.genome.clone())
        .ok_or_else(|| {
            AmesError::invalid(format!("synaptic-filter harness has no design {SF_DESIGN}"))
        })?;
    Ok(FusedGenomes {
        sf: sfg,
        soma_bio: find_soma(SOMA_BIO_DESIGN)?,
        soma_engine: find_soma(SOMA_ENGINE_DESIGN)?,
        source: format!(
            "rerun of the soma and synaptic-filter harnesses (seed {}, {} instances, measured Pi.Ka host path, as their own runs)",
            cfg.seed, cfg.device_seeds
        ),
    })
}

pub fn run(
    bio: &AarnnBioParams,
    dev: &DeviceModel,
    cfg: &WbExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<WbReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let genomes = pick_genomes(bio, dev, cfg, log)?;
    let host = HostPath::sequencer();
    let th = SomaThresholds::default();
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("wb-heldout-device") ^ i))
        .collect();
    let mut chains = Vec::new();
    let mut sharing_in = Vec::new();
    let mut f_v = 32000.0;
    for gate in GateForm::ALL {
        let c = Chain::new(bio, 1.0, gate)?;
        log(&format!("{}: suites and composed references", gate.name()));
        let mut train = suite(&c, Split::Train, cfg.seed);
        let mut held = suite(&c, Split::HeldOut, cfg.seed);
        let refs = |st: &[WbStimulus]| -> Result<(Vec<ComposedTrace>, Vec<ComposedTrace>)> {
            let e: Vec<ComposedTrace> = st
                .iter()
                .map(|s| engine_composed(&c, &s.exc, &s.inh))
                .collect();
            let cv = sf::par_map(st, cfg.threads, |s| {
                Ok(converged_composed(&c, &s.exc, &s.inh, soma::CONVERGED_H_MS))
            })?;
            Ok((e, cv))
        };
        let (train_e, train_c) = refs(&train)?;
        let (held_e, held_c) = refs(&held)?;
        for (s, e) in train.iter_mut().zip(&train_e) {
            s.soma.current = e.current.clone();
        }
        for (s, e) in held.iter_mut().zip(&held_e) {
            s.soma.current = e.current.clone();
        }
        let steps: usize = held.iter().map(|s| s.exc.len()).sum();
        let (hi, lo): (usize, usize) = held_e
            .iter()
            .fold((0, 0), |a, t| (a.0 + t.clamped_hi, a.1 + t.clamped_lo));
        let mut rows = Vec::new();
        // References against each other.
        {
            let mut m = SomaMetrics::default();
            let mut st = Vec::new();
            for (i, s) in held.iter().enumerate() {
                soma::score_one(
                    &mut m,
                    &mut st,
                    &s.soma,
                    &held_e[i].spikes,
                    &held_c[i].spikes,
                    &th.biological,
                );
            }
            soma::finish_steps(&mut m, &st, &th.biological);
            let sc = InstanceScore {
                functional: SomaMetrics::default(),
                biological: m,
                section_rail: 0.0,
                sum_rail: 0.0,
                dac_rail: 0.0,
            };
            rows.push(row(
                REFERENCES_ROW,
                "references only: the engine's composed neuron against the converged composition (biological limits)",
                vec![sc],
                &th,
            ));
        }
        let mut designs = Vec::new();
        for bio_soma in [true, false] {
            for cal in [Calibration::Charge, Calibration::StepSampled] {
                let d = synthesize_fused(
                    &c,
                    &genomes,
                    bio_soma,
                    cal,
                    &train,
                    &train_e,
                    &train_c,
                    dev,
                    host.jitter_us,
                )?;
                f_v = d.soma.chip.as_ref().map_or(f_v, |cd| cd.f_v_hz);
                log(&format!("{}: {} violations", d.name, d.violations.len()));
                // The soma part alone on this suite (the harness's design and
                // host-written current I - thr, sequencer timing).
                if cal == Calibration::Charge {
                    let stims: Vec<SomaStimulus> = held.iter().map(|s| s.soma.clone()).collect();
                    let te: Vec<SomaTrace> = stims
                        .iter()
                        .map(|s| soma::engine(&c.soma, &s.current))
                        .collect();
                    let tc: Vec<SomaTrace> = sf::par_map(&stims, cfg.threads, |s| {
                        Ok(soma::converged(
                            &c.soma,
                            &s.current,
                            soma::CONVERGED_H_MS,
                            None,
                        ))
                    })?;
                    let part = sf::par_map(&seeds, cfg.threads, |&sd| {
                        let (mf, mb) = soma::evaluate(
                            &d.soma,
                            &c.soma,
                            &stims,
                            &te,
                            &tc,
                            dev,
                            &device_cfg(sd, &host),
                            &th,
                        );
                        Ok(InstanceScore {
                            functional: mf,
                            biological: mb,
                            section_rail: 0.0,
                            sum_rail: 0.0,
                            dac_rail: 0.0,
                        })
                    })?;
                    rows.push(row(
                        &format!("soma part: {}", d.soma_design),
                        "the soma design alone, the engine's synaptic current and the threshold offset written by the boundary (host form), scored against the soma's own references on that current",
                        part,
                        &th,
                    ));
                }
                // (run, chip F ideal, chip S ideal, instances, variant)
                let mut ablations: Vec<(&str, bool, bool, usize, Variant)> =
                    vec![("full device", false, false, seeds.len(), Variant::Design)];
                if cal == Calibration::Charge {
                    ablations.push(("chip F ideal", true, false, seeds.len(), Variant::Design));
                    ablations.push(("chip S ideal", false, true, seeds.len(), Variant::Design));
                }
                ablations.push((
                    "both chips ideal (design floor)",
                    true,
                    true,
                    1,
                    Variant::Design,
                ));
                if cal == Calibration::Charge {
                    ablations.push((
                        "both chips ideal, receptor filters replaced by the engine's step-held current (diagnostic)",
                        true,
                        true,
                        1,
                        Variant::StepHeldCurrent,
                    ));
                    ablations.push((
                        "both chips ideal, separate excitatory and inhibitory pools at the boundary (biology's form, not the references')",
                        true,
                        true,
                        1,
                        Variant::SeparatePools,
                    ));
                    if gate == GateForm::MgBlock {
                        ablations.push((
                            "full device, Mg2+ block following V continuously instead of per step",
                            false,
                            false,
                            seeds.len(),
                            Variant::ContinuousGate,
                        ));
                    }
                }
                for (what, f_ideal, s_ideal, count, variant) in ablations {
                    let mut dv = d.clone();
                    match variant {
                        Variant::Design => {}
                        Variant::StepHeldCurrent => dv.diag_step_held_current = true,
                        Variant::ContinuousGate => dv.gate_sampled = false,
                        Variant::SeparatePools => dv.separate_pools = true,
                    }
                    let scores = sf::par_map(&seeds[..count], cfg.threads, |&sd| {
                        let dc = device_cfg(sd, &host);
                        let cf = if f_ideal { ideal_cfg(sd) } else { dc };
                        let cs = if s_ideal { ideal_cfg(sd) } else { dc };
                        score_fused(&dv, &c, &held, &held_e, &held_c, dev, &cf, &cs, &th)
                    })?;
                    let r = row(&d.name, what, scores, &th);
                    log(&format!(
                        "{} [{what}]: functional {}/{}, biological {}/{}",
                        d.name, r.functional_pass, r.instances, r.biological_pass, r.instances
                    ));
                    rows.push(r);
                }
                designs.push(d);
            }
        }
        chains.push(ChainResult {
            gate,
            train_suite_hash: util::content_hash(&train)?,
            heldout_suite_hash: util::content_hash(&held)?,
            volley_threshold: volley_threshold(&c),
            clamp_hi_fraction: hi as f64 / steps.max(1) as f64,
            clamp_lo_fraction: lo as f64 / steps.max(1) as f64,
            designs,
            rows,
        });
        sharing_in.push((c, held, held_e));
    }
    let sharing = sharing_checks(bio, &sharing_in, cfg.seed);
    let boundaries = boundaries(f_v);
    // Bill of materials.
    let chips_per_neuron = 2.0;
    let best_full = chains
        .iter()
        .flat_map(|c| c.rows.iter())
        .filter(|r| r.what == "full device" && r.design.starts_with("fused/"))
        .map(|r| (r.functional_pass, r.biological_pass, r.instances))
        .fold((0, 0, 0), |a, b| (a.0.max(b.0), a.1.max(b.1), a.2.max(b.2)));
    let fused_power = chains
        .first()
        .and_then(|c| c.designs.first())
        .map_or(0.0, |d| d.chips.iter().map(|c| c.power_w).sum::<f64>());
    let sub = SubthresholdModel::default();
    let mut bom = vec![
        BomRow {
            architecture: "time-multiplex study: one kernel instance per chip (baseline)".into(),
            chips: 5.2e11,
            power_w: Some(30.5e9),
            boundary_conversions_per_s: Some(TM_HOST_IO_SAMPLES[0]),
            status: "from docs/ames/time-multiplex.md (30-31 GW)".into(),
        },
        BomRow {
            architecture: "time-multiplex study: packing, K = 1".into(),
            chips: 3.4e11,
            power_w: Some(28.0e9),
            boundary_conversions_per_s: Some(TM_HOST_IO_SAMPLES[0]),
            status: "from docs/ames/time-multiplex.md (27-29 GW)".into(),
        },
        BomRow {
            architecture: "time-multiplex study: timed sequencer, causal multiplexing".into(),
            chips: 2.7e11,
            power_w: Some(19.0e9),
            boundary_conversions_per_s: Some(TM_HOST_IO_SAMPLES[0]),
            status: "from docs/ames/time-multiplex.md".into(),
        },
        BomRow {
            architecture: "time-multiplex study: 10 ms batches (not causal)".into(),
            chips: 1.5e10,
            power_w: Some(1.8e9),
            boundary_conversions_per_s: Some(TM_HOST_IO_SAMPLES[0]),
            status: "from docs/ames/time-multiplex.md".into(),
        },
        BomRow {
            architecture: "fused core chain on AN231E04 (this study): 2 chips per neuron".into(),
            chips: chips_per_neuron * HUMAN_NEURONS,
            power_w: Some(fused_power * HUMAN_NEURONS),
            boundary_conversions_per_s: Some(2.0 * 1000.0 * HUMAN_NEURONS),
            status: format!(
                "SIMULATED core chain (filters, gate, threshold, soma), no active dendrite or STP; best end to end on the full device: functional {}/{}, biological {}/{}",
                best_full.0, best_full.2, best_full.1, best_full.2
            ),
        },
        BomRow {
            architecture: "full chain on AN231E04 with active dendrite and STP: at least 3 chips per neuron".into(),
            chips: 3.0 * HUMAN_NEURONS,
            power_w: Some(3.0 * chip_watts(dev, dev.opamps) * HUMAN_NEURONS),
            boundary_conversions_per_s: Some(2.0 * 1000.0 * HUMAN_NEURONS),
            status: "estimate, not simulated: a third LUT (active-dendrite trigger) and the op-amp count (16 used) force a third chip".into(),
        },
    ];
    let rasp_cabs_per_neuron = 6.5 + 4.67 + 10.67;
    let rasp_pins_per_neuron = 3.0 + 2.0;
    let rasp_per_chip = (f64::from(sub.cabs) / rasp_cabs_per_neuron)
        .floor()
        .min((f64::from(sub.analog_pins) / rasp_pins_per_neuron).floor());
    let rasp_chips = (HUMAN_NEURONS / rasp_per_chip).ceil();
    let rasp_bias_w =
        rasp_cabs_per_neuron * f64::from(sub.otas_per_cab) * sub.ota_bias_a * sub.supply_v;
    bom.push(BomRow {
        architecture: format!(
            "fused chain on a RASP 3.0-class FG FPAA: {rasp_per_chip:.0} neurons per chip (CABs and pins)"
        ),
        chips: rasp_chips,
        power_w: Some(rasp_bias_w * HUMAN_NEURONS + sub.mcu_power_w * rasp_chips),
        boundary_conversions_per_s: Some(2.0 * 1000.0 * HUMAN_NEURONS),
        status: "bound only: no subthreshold soma passes (the harness's conductance-based soma fails even on an ideal chip), so no fused chain was simulated".into(),
    });
    let mut derived = Vec::new();
    let taus = neuron_taus(bio, &Chain::new(bio, 1.0, GateForm::Legacy)?.soma.at);
    for chips in [1.0e6, 1.0e7] {
        let npc = HUMAN_NEURONS / chips;
        let spc = [HUMAN_SYNAPSES[0] / chips, HUMAN_SYNAPSES[1] / chips];
        let rmin = MEAN_RATES_HZ[0];
        let rmax = MEAN_RATES_HZ[MEAN_RATES_HZ.len() - 1];
        let biases = [1.0e-12, 10.0e-12, 100.0e-12];
        let caps: Vec<(f64, f64)> = biases
            .iter()
            .map(|&i| {
                (
                    i,
                    taus.iter().map(|(_, t)| cap_for_tau_pf(&sub, *t, i)).sum(),
                )
            })
            .collect();
        let cap_area_mm2 = caps
            .iter()
            .map(|&(i, pf)| {
                let f = pf * 1e-12 * npc;
                (
                    i,
                    [
                        f / CAP_DENSITY_F_PER_UM2[0] * 1e-6,
                        f / CAP_DENSITY_F_PER_UM2[1] * 1e-6,
                    ],
                )
            })
            .collect();
        let otas = rasp_cabs_per_neuron * f64::from(sub.otas_per_cab);
        let bias_w_per_chip = biases
            .iter()
            .map(|&i| (i, otas * i * sub.supply_v * npc))
            .collect();
        let bias_w_brain = biases
            .iter()
            .map(|&i| (i, otas * i * sub.supply_v * HUMAN_NEURONS))
            .collect();
        derived.push(DerivedChip {
            chips,
            neurons_per_chip: npc,
            synapses_per_chip: spc,
            spikes_out_per_s: [npc * rmin, npc * rmax],
            events_in_per_s: [spc[0] * rmin, spc[1] * rmax],
            aer_bits_out_per_s: [
                npc * rmin * (HUMAN_SYNAPSES[0] / HUMAN_NEURONS).min(chips) * ADDRESS_BITS,
                npc * rmax * (HUMAN_SYNAPSES[1] / HUMAN_NEURONS).min(chips) * ADDRESS_BITS,
            ],
            cap_per_neuron_pf: caps,
            cap_area_mm2,
            bias_w_per_chip,
            bias_w_brain,
            area_note: format!(
                "Capacitance from the engine's state time constants ({}), tau = C U_T / (kappa I) with kappa {:.1} and U_T 25.85 mV. MOS capacitance density 5-10 fF/um2 (ASSUMED †): 1 pF is 100-200 um2; one reticle is about {RETICLE_MM2:.0} mm2 (ASSUMED †). Bias power: {:.1} OTAs per neuron (the RASP mapping: {rasp_cabs_per_neuron:.2} CABs x {}) at {:.1} V, signal and AER power not counted.",
                taus.iter().map(|(n, t)| format!("{n} {t:.0} ms")).collect::<Vec<_>>().join(", "),
                sub.kappa,
                otas,
                sub.otas_per_cab,
                sub.supply_v
            ),
        });
    }
    let synapse_bounds = vec![
        SynapseBound {
            device: "AN231E04".into(),
            weight_store: "none on the chip that holds a value: an SC capacitor forgets a held weight within about 3.8 s (triplet harness, PR #115 †: not rechecked here). Weights stay digital at the boundary (sequencer memory, 1e14-1e15 x 16 bits ASSUMED: 0.2-2 PB)".into(),
            chips_by_synapses: None,
            chips_by_neurons: chips_per_neuron * HUMAN_NEURONS,
            binding: "neurons (2 chips each); per-synapse STP on chip would need 3.3e13-3.3e14 chips (time-multiplex study)".into(),
        },
        SynapseBound {
            device: "RASP 3.0-class FG FPAA".into(),
            weight_store: format!("floating gates, non-volatile: {} FG parameters per chip (cited)", sub.fg_parameters),
            chips_by_synapses: Some([
                HUMAN_SYNAPSES[0] / f64::from(sub.fg_parameters),
                HUMAN_SYNAPSES[1] / f64::from(sub.fg_parameters),
            ]),
            chips_by_neurons: rasp_chips,
            binding: "neurons (analogue pins for off-chip capacitors at biological time, and CABs), by 13-130x over synapses".into(),
        },
    ];
    let rasp = vec![
        format!("per neuron at biological time: synaptic filter 6.5 CABs and 3 off-chip capacitors, adaptive threshold 4.67 CABs and 2, soma 10.67 CABs: {rasp_cabs_per_neuron:.2} CABs and {rasp_pins_per_neuron:.0} analogue pins, so {rasp_per_chip:.0} neurons per chip"),
        "the subthreshold soma (conductance-based) fails both verdicts even on an ideal chip (design floor 15): the fused chain has no passing soma on this device class, so its end-to-end verdict fails by construction and was not simulated".into(),
        format!("FG reprogramming takes {:.1} s per targeted device (ASSUMED): synaptic weights cannot follow plasticity at biological rates by reprogramming", sub.fg_target_s),
        format!("bias power at {:.0} nA per OTA and {:.1} V: {:.2} uW per neuron; the on-chip processor ({:.0} mW per chip, ASSUMED) dominates", sub.ota_bias_a * 1e9, sub.supply_v, rasp_bias_w * 1e6, sub.mcu_power_w * 1e3),
    ];
    let assumptions = vec![
        format!("boundary timing: {} ({})", host.name, host.source),
        "the boundary sums each step's incoming weighted events into one excitatory and one inhibitory value (the Runner's signed sum, rectified) and writes them through two 12-bit DACs (the synaptic-filter design's input DACs) once per step, phase-locked to the CAB clocks".into(),
        "analogue links between chips: one output cell into one input cell, with a capacitor-ratio gain error (0.1 % 1-sigma) and an auto-nulled offset (250 uV 1-sigma), no added noise".into(),
        "summing stages: capacitor-ratio weights (8-bit codes, best ratio p/q with p, q <= 255), each with 0.1 % mismatch and one op-amp offset; at most four inputs per op-amp, so two stages".into(),
        "the TransferFunction CAM (8-bit SAR + LUT) reads the membrane potential through the link; the Multiplier CAM multiplies by the LUT value; both as the NMDA-gate harness models them".into(),
        "the soma comparator latches a spike, which switches a reference charge into the fast threshold section at its next 1 kHz tick and clears; the boundary counts spikes per 8 ms block onto three digital lines (binary-weighted input capacitors of the slow section)".into(),
        format!("adaptive-threshold sections sized with headroom {AT_HEADROOM} over the training suite's spike-train maxima; the integer input code per spike is compensated in the summing weight"),
        "the threshold offset's rest value (the homeostatic set-point's steady state) enters as a constant reference into the threshold summing stage, which is gain-staged to its full range and weighted back into the current stage; the engine's start-up transient of that offset (from 0 to its rest value over 200 ms) is not realisable (it needs a DC input of about 1:630 of a spike's charge into the fast section), so every stimulus, reference and design starts after a 1 s pre-roll at rest".into(),
        "the NMDA gate's SAR samples the membrane potential once per step at the step's start and holds the LUT value for the step, as the engine and the converged composition hold the gate (conversion phase ASSUMED controllable); one ablation lets the Mg2+ block follow V continuously".into(),
        "the soma's timed refractory release, its u-kick gating and the step counter for counted refractoriness are boundary-sequencer functions (digital)".into(),
        "capacitor counts per chip are estimates (2 per integrator plus 1 per input, 1 per summing stage plus 1 per input, the device model's LUT, PWL and Multiplier counts)".into(),
        "power counts the AN231E04s only (3.3 V x (4.6 mA + 5.2 mA per op-amp)); not the sequencers, DACs or memory".into(),
        "synapses 1e14-1e15 (the time-multiplex range †: e.g. Tang et al. 2001 for neocortex, Drachman 2005; not rechecked); mean rates 0.1-10 Hz".into(),
    ];
    let open_items = vec![
        "active dendrite and STP are not in the simulated chain: the active dendrite needs a third LUT (its passing on-chip design is lut-trigger) and STP has no host-free on-chip design in its harness (all passing designs compute the jump on the host)".into(),
        "the engine's clamp of the threshold offset ([-2, 5]) is not realised: the parallel form has no single state to clamp, and the cascade form that could clamp at a rail needs a spike-to-threshold ratio chain of about 1:4000 that 8-bit capacitor codes cannot realise (see the clamp fractions)".into(),
        "the Mg2+-block form of the chain is scored against the engine with the Mg2+ block and its converged composition, not against a conductance-based synapse model".into(),
        "only the engine defaults were run (RS preset, default time constants)".into(),
        "the soma designs were tuned on the soma harness's smooth current suite; on synaptic (Poisson) current they fail adaptation and coincidence even alone (the soma-part rows), so the soma harness's verdicts do not cover synaptic input".into(),
        "both soma designs' u range (the harness genome's headroom) is short of what this suite needs; the violation is listed with each design and u at a rail is scored".into(),
        "the engine-tuned soma's f(V) is flat (about 4) above -40 mV, where the engine's 1 ms Euler step never lingers; with the Mg2+ block, whose current reverses above 0 mV, the fused chain locks at about +10 mV after its first spike".into(),
        "the Mg2+-block chain holds the gate for a step at the membrane potential the step starts from, as both references do; when that sample catches a spike's upstroke the held gate is far from its value over the rest of the step, so small timing differences between chain and reference are amplified (the continuous-gate ablation does better on the full device than the per-step design does at its floor)".into(),
        "the derived chip spec is a requirement, not a design: no circuit at that density was simulated".into(),
        "the weight-retention figure for the AN231E04 (about 3.8 s) is from the triplet harness (PR #115) and was not rechecked here".into(),
    ];
    let proposed_changes = vec![
        "separate excitatory and inhibitory receptor pools in the Runner (sum excitatory and inhibitory weights separately instead of rectifying the signed net), as in biology; the fused boundary would then carry the two sums as they are".into(),
        "score the synaptic filter's biological verdict on the charge the soma integrates in continuous time, not only on the step-sampled readout, wherever the filter feeds an on-chip soma".into(),
        "a composed-neuron verdict in the kernel harnesses: compose each passing kernel with its neighbours on the neuron and require the end-to-end verdict, since a part's verdict does not carry over".into(),
        "a continuous-time composed reference for the biological verdict: synaptic events at their times within the step, receptor currents integrated with the membrane and the Mg2+ block following V, instead of the engine's filter value and gate held over the step".into(),
        "the soma harness's stimulus suite: add synaptic (Poisson-driven) currents and check f(V) over the whole range a composed neuron visits, up to the spike threshold".into(),
    ];
    Ok(WbReport {
        schema: WB_SCHEMA,
        status: "SIMULATED".into(),
        device: dev.name.clone(),
        seed: cfg.seed,
        device_seeds: seeds,
        boundary_timing: host,
        genomes,
        thresholds: th,
        boundaries,
        sharing,
        chains,
        synapse_bounds,
        bom,
        derived,
        rasp,
        assumptions,
        open_items,
        proposed_changes,
    })
}

// ---------------------------------------------------------------- summary

fn sci(x: f64) -> String {
    if !x.is_finite() {
        return "n/a".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let e = x.abs().log10().floor() as i32;
    if (-2..4).contains(&e) {
        return format!("{}", (x * 100.0).round() / 100.0);
    }
    format!("{:.1}e{e}", x / 10f64.powi(e))
}

fn watts(w: f64) -> String {
    if w >= 1e9 {
        format!("{:.1} GW", w / 1e9)
    } else if w >= 1e6 {
        format!("{:.1} MW", w / 1e6)
    } else if w >= 1e3 {
        format!("{:.1} kW", w / 1e3)
    } else if w >= 1.0 {
        format!("{w:.1} W")
    } else if w >= 1e-3 {
        format!("{:.1} mW", w * 1e3)
    } else if w >= 1e-6 {
        format!("{:.1} uW", w * 1e6)
    } else {
        format!("{:.1} nW", w * 1e9)
    }
}

/// An area or count to two significant figures.
fn sig2(x: f64) -> String {
    if !x.is_finite() || x == 0.0 {
        return sci(x);
    }
    let e = x.abs().log10().floor() as i32;
    let r = (x / 10f64.powi(e - 1)).round() * 10f64.powi(e - 1);
    if (0..4).contains(&e) {
        format!("{r:.0}")
    } else if e < 0 {
        format!("{r:.*}", (1 - e) as usize)
    } else {
        format!("{:.1}e{e}", r / 10f64.powi(e))
    }
}

fn ratio(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.2}")
    } else {
        "inf".into()
    }
}

pub fn summary(rep: &WbReport) -> String {
    let mut s = String::new();
    let n = rep.device_seeds.len();
    s.push_str("# The whole brain in hardware circuits (SIMULATED)\n\n");
    s.push_str(&format!(
        "Device: {}. Boundary: {}. Held-out verdicts over {n} device instances; every metric and verdict PROPOSED; unmeasured figures ASSUMED. Genomes: {}.\n\n",
        rep.device, rep.boundary_timing.name, rep.genomes.source
    ));
    // Q1.
    s.push_str("## 1. Where to cut\n\n");
    s.push_str(&format!(
        "Brain-wide traffic at 1 Hz mean rate for {:.1}e9 neurons; k = synapses per neuron, F = distinct target chips per spike. Conversions count an ADC and a DAC per analogue sample crossing a digital link.\n\n",
        HUMAN_NEURONS / 1e9
    ));
    s.push_str("| Cut | Signal | Valid for | Events/s (1e14 syn, F = k) | Bits/s | Conversions/s | Events/s (1e15 syn, F = k) | Bits/s | Events/s (1e14, local †) |\n|---|---|---|---|---|---|---|---|---|\n");
    for b in &rep.boundaries {
        let pick = |syn: f64, local: bool| {
            b.cases.iter().find(|c| {
                c.synapses == syn && c.rate_hz == 1.0 && (c.locality.starts_with("none") != local)
            })
        };
        let (a, bb, l) = (
            pick(HUMAN_SYNAPSES[0], false),
            pick(HUMAN_SYNAPSES[1], false),
            pick(HUMAN_SYNAPSES[0], true),
        );
        if let (Some(a), Some(bb), Some(l)) = (a, bb, l) {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                b.cut,
                b.signal,
                b.valid_for,
                sci(a.events),
                sci(a.bits),
                sci(a.conversions),
                sci(bb.events),
                sci(bb.bits),
                sci(l.events)
            ));
        }
    }
    s.push_str(&format!(
        "\nThe time-multiplex study's host I/O was {}-{} conversions/s.\n\n",
        sci(TM_HOST_IO_SAMPLES[0]),
        sci(TM_HOST_IO_SAMPLES[1])
    ));
    // Q2.
    s.push_str("## 2. Exact sharing\n\n| Stage | Engine form | Shared per | Evidence (engine functions) | Biology |\n|---|---|---|---|---|\n");
    for c in &rep.sharing {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            c.stage, c.engine_form, c.shared_per, c.evidence, c.biology
        ));
    }
    // Q3.
    s.push_str("\n## 3. Fused-neuron resources (AN231E04)\n\n");
    for ch in &rep.chains {
        for d in ch
            .designs
            .iter()
            .filter(|d| d.calibration == Calibration::Charge)
        {
            s.push_str(&format!("### {}\n\n", d.name));
            s.push_str("| Chip | Blocks | Op-amps | Comparators | SARs | LUTs | Caps (est.) | Analogue I/O | Digital lines | I/O cells | Clocks | SYS prescalers | Power | Over |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
            for b in &d.chips {
                s.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.3} W | {} |\n",
                    b.chip,
                    b.blocks.join("; "),
                    b.opamps,
                    b.comparators,
                    b.sars,
                    b.luts,
                    b.caps_est,
                    b.analogue_io,
                    b.digital_lines,
                    b.io_cells,
                    b.clock_domains,
                    b.sys_prescalers,
                    b.power_w,
                    if b.over.is_empty() {
                        "fits".to_string()
                    } else {
                        b.over.join(", ")
                    }
                ));
            }
            s.push('\n');
            for ck in &d.clocks {
                let a: Vec<String> = ck
                    .assignments
                    .iter()
                    .map(|(f, sy, dv)| format!("{f:.1} Hz = 16 MHz / ({sy} x {dv})"))
                    .collect();
                s.push_str(&format!(
                    "- chip {} clocks: {} ({}; SYS {:?})\n",
                    ck.chip,
                    a.join(", "),
                    ck.note,
                    ck.sys_prescalers
                ));
            }
            s.push_str(&format!(
                "- soma current input ratio realised / wanted {:.4} (folded into the weights); gate LUT scale {:.2}, transfer error {:.3}; threshold alpha {:.4}, beta {:.4}, rest offset {:.4}\n- spike units (want / code): fast {:.4} / {:.4}, slow {:.4} / {:.4}; DAC full scales exc {:.2}, inh {:.2}\n- weights wanted (stage 1: ampa, nmda, gaba, stage 2; stage 2: fast, slow, constant): {}\n- realised: {}\n- violations: {}\n\n",
                d.e_i,
                d.lut_scale,
                d.gate_stage.transfer_err,
                d.alpha,
                d.beta,
                d.rest_offset,
                d.fast_unit.0,
                d.fast_unit.1,
                d.slow_unit.0,
                d.slow_unit.1,
                d.exc_fs,
                d.inh_fs,
                d.weights.iter().map(|w| format!("{w:.5}")).collect::<Vec<_>>().join(", "),
                d.realised.iter().map(|w| format!("{w:.5}")).collect::<Vec<_>>().join(", "),
                if d.violations.is_empty() {
                    "none".to_string()
                } else {
                    d.violations.join("; ")
                }
            ));
        }
    }
    // Q4.
    s.push_str(&format!("## 4. End-to-end verdicts\n\nFunctional: spikes against the engine's composed neuron at dt = 1 ms; biological: against the converged composition. The soma harness's metrics and limits (F-I, first ISI, latency, adaptation, bursts, rheobase on the ramp, coincidence on noise, volley responses, rebound, u at a rail). Every stimulus starts after a {PREROLL_MS:.0} ms pre-roll at rest. A ratio is the metric over its limit (pass at 1 or below). Ideal runs and diagnostics use one instance.\n\n"));
    for ch in &rep.chains {
        s.push_str(&format!(
            "### {} chain\n\nVolley threshold {:.2} (summed weight over 2 ms). The engine's threshold clamp acts on {:.3} % (upper) and {:.3} % (lower) of held-out steps.\n\n",
            ch.gate.name(),
            ch.volley_threshold,
            100.0 * ch.clamp_hi_fraction,
            100.0 * ch.clamp_lo_fraction
        ));
        s.push_str("| Design | Run | Functional | Biological | Worst func / bio | Over the limit, worst instance: functional | biological | Rails: sections / sums / DACs |\n|---|---|---|---|---|---|---|---|\n");
        for r in &ch.rows {
            let refs = r.design == REFERENCES_ROW;
            s.push_str(&format!(
                "| {} | {} | {} | {}/{} | {} / {} | {} | {} | {:.4} / {:.4} / {:.4} |\n",
                r.design,
                r.what,
                if refs {
                    "n/a".to_string()
                } else {
                    format!("{}/{}", r.functional_pass, r.instances)
                },
                r.biological_pass,
                r.instances,
                if refs {
                    "n/a".to_string()
                } else {
                    ratio(r.worst_functional)
                },
                ratio(r.worst_biological),
                if refs {
                    "n/a"
                } else {
                    r.over_functional.as_str()
                },
                r.over_biological,
                r.max_section_rail,
                r.max_sum_rail,
                r.max_dac_rail
            ));
        }
        s.push('\n');
    }
    // Q5.
    s.push_str("## 5. Synapses\n\n| Device | Weight store | Chips by synapses | Chips by neurons | Binding |\n|---|---|---|---|---|\n");
    for b in &rep.synapse_bounds {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            b.device,
            b.weight_store,
            b.chips_by_synapses
                .map_or("none on chip".into(), |x| format!(
                    "{}-{}",
                    sci(x[0]),
                    sci(x[1])
                )),
            sci(b.chips_by_neurons),
            b.binding
        ));
    }
    s.push_str("\nRASP 3.0-class notes:\n\n");
    for x in &rep.rasp {
        s.push_str(&format!("- {x}\n"));
    }
    // Q6.
    s.push_str(&format!(
        "\n## 6. Bill of materials ({:.1}e9 neurons, +- {:.1} %)\n\n| Architecture | Chips | Power | Boundary conversions/s | Status |\n|---|---|---|---|---|\n",
        HUMAN_NEURONS / 1e9,
        100.0 * HUMAN_NEURONS_SD / HUMAN_NEURONS
    ));
    for b in &rep.bom {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            b.architecture,
            sci(b.chips),
            b.power_w.map_or("n/a".into(), watts),
            b.boundary_conversions_per_s.map_or("n/a".into(), sci),
            b.status
        ));
    }
    s.push_str("\n### Derived purpose-built analogue chip (a requirement, not a design)\n\n| Chips | Neurons per chip | Synapses per chip | Spikes out per chip per s | Synaptic events in per chip per s | AER bits out per chip per s (F = k) | State capacitance per neuron at 1 / 10 / 100 pA | Capacitor area per chip (mm2) at 1 / 10 / 100 pA | Bias power per chip at 1 / 10 / 100 pA | Bias power, whole brain |\n|---|---|---|---|---|---|---|---|---|---|\n");
    for d in &rep.derived {
        s.push_str(&format!(
            "| {} | {} | {}-{} | {}-{} | {}-{} | {}-{} | {} | {} | {} | {} |\n",
            sci(d.chips),
            sci(d.neurons_per_chip),
            sci(d.synapses_per_chip[0]),
            sci(d.synapses_per_chip[1]),
            sci(d.spikes_out_per_s[0]),
            sci(d.spikes_out_per_s[1]),
            sci(d.events_in_per_s[0]),
            sci(d.events_in_per_s[1]),
            sci(d.aer_bits_out_per_s[0]),
            sci(d.aer_bits_out_per_s[1]),
            d.cap_per_neuron_pf
                .iter()
                .map(|(_, c)| format!("{c:.0} pF"))
                .collect::<Vec<_>>()
                .join(" / "),
            d.cap_area_mm2
                .iter()
                .map(|(_, a)| format!("{}-{}", sig2(a[0]), sig2(a[1])))
                .collect::<Vec<_>>()
                .join(" / "),
            d.bias_w_per_chip
                .iter()
                .map(|(_, w)| watts(*w))
                .collect::<Vec<_>>()
                .join(" / "),
            d.bias_w_brain
                .iter()
                .map(|(_, w)| watts(*w))
                .collect::<Vec<_>>()
                .join(" / ")
        ));
    }
    if let Some(d) = rep.derived.first() {
        s.push_str(&format!("\n{}\n", d.area_note));
        let dies: Vec<String> = d
            .cap_per_neuron_pf
            .iter()
            .map(|&(i, pf)| {
                let f = pf * 1e-12 * HUMAN_NEURONS;
                let a = |dens: f64| f / dens * 1e-6 / RETICLE_MM2;
                format!(
                    "{} pA: {}-{} dies",
                    sig2(i * 1e12),
                    sig2(a(CAP_DENSITY_F_PER_UM2[0])),
                    sig2(a(CAP_DENSITY_F_PER_UM2[1]))
                )
            })
            .collect();
        s.push_str(&format!(
            "\nThe state capacitors alone, for the whole brain, fill this many full-reticle dies: {}. With dies no larger than one reticle, fewer chips than that cannot hold the engine's time constants at that bias.\n",
            dies.join("; ")
        ));
    }
    s.push_str("\n## ASSUMED\n\n");
    for a in &rep.assumptions {
        s.push_str(&format!("- {a}\n"));
    }
    s.push_str("\n## Open items\n\n");
    for a in &rep.open_items {
        s.push_str(&format!("- {a}\n"));
    }
    s.push_str("\n## Proposed changes (for the user to decide)\n\nNo existing verdict, metric, threshold or engine behaviour was changed.\n\n");
    for (i, a) in rep.proposed_changes.iter().enumerate() {
        s.push_str(&format!("{}. {a}\n", i + 1));
    }
    s.push_str("\n† unverified figure or citation.\n");
    s
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fpaa_resource_model::An231e04;

    fn chain(gate: GateForm) -> Chain {
        Chain::new(&AarnnBioParams::default(), 1.0, gate).unwrap()
    }

    fn dev() -> DeviceModel {
        An231e04::pika_measured().model
    }

    #[test]
    fn composed_references_are_the_harness_references() {
        for gate in GateForm::ALL {
            let c = chain(gate);
            let st = suite(&c, Split::HeldOut, 3);
            for s in st.iter().take(3) {
                let e = engine_composed(&c, &s.exc, &s.inh);
                let se = soma::engine(&c.soma, &e.current);
                assert_eq!(se.spikes, e.spikes, "{}", s.soma.name);
                let cv = converged_composed(&c, &s.exc, &s.inh, 0.05);
                let sc = soma::converged(&c.soma, &cv.current, 0.05, None);
                assert_eq!(sc.spikes, cv.spikes, "{}", s.soma.name);
            }
        }
    }

    #[test]
    fn suites_drive_the_neuron_and_are_deterministic() {
        let c = chain(GateForm::Legacy);
        let a = suite(&c, Split::HeldOut, 5);
        let b = suite(&c, Split::HeldOut, 5);
        assert_eq!(a, b);
        let t = suite(&c, Split::Train, 5);
        assert_ne!(a[0].exc, t[0].exc);
        let big = a.iter().find(|s| s.soma.name == "step-5").unwrap();
        let e = engine_composed(&c, &big.exc, &big.inh);
        assert!(e.spikes.len() > 20, "{}", e.spikes.len());
        let hyper = a.iter().find(|s| s.soma.name.starts_with("hyper")).unwrap();
        let e = engine_composed(&c, &hyper.exc, &hyper.inh);
        assert!(e.current[sf::steps_for(PREROLL_MS, 1.0) + 300] < -c.soma.rheobase);
    }

    #[test]
    fn clock_plans_need_two_prescalers_for_the_front_end() {
        let d = dev();
        let f = plan_chip_clocks("F", &[32000.0, 8000.0, 1000.0, 125.0, 32000.0], &d);
        assert!(f.ok, "{:?}", f);
        assert_eq!(f.sys_prescalers.len(), 2);
        let s = plan_chip_clocks("S", &[32000.0, 16.0e6 / 6500.0, 1000.0], &d);
        assert!(s.ok && s.sys_prescalers.len() == 1, "{:?}", s);
        for (f, sy, dv) in &s.assignments {
            assert!((16.0e6 / (f64::from(*sy) * f64::from(*dv)) - f).abs() < 1e-6);
        }
    }

    #[test]
    fn summary_number_formats() {
        assert_eq!(sig2(894.07), "890");
        assert_eq!(sig2(1788.14), "1800");
        assert_eq!(sig2(0.0123), "0.012");
        assert_eq!(sig2(1.8e5), "1.8e5");
        assert_eq!(watts(1.4e-4), "140.0 uW");
        assert_eq!(watts(14.103), "14.1 W");
        assert_eq!(watts(2.63e10), "26.3 GW");
    }

    #[test]
    fn boundaries_rank_the_axon_cut_cheapest() {
        let rows = boundaries(32000.0);
        let axon = &rows[0];
        for r in &rows[2..] {
            for (a, b) in axon.cases.iter().zip(&r.cases) {
                assert!(a.bits < b.bits, "{} vs {}", axon.cut, r.cut);
            }
        }
        let c = axon
            .cases
            .iter()
            .find(|c| c.synapses == 1e14 && c.rate_hz == 1.0 && c.locality.starts_with("none"))
            .unwrap();
        assert!((c.events - 1e14).abs() / 1e14 < 1e-9);
    }

    #[test]
    fn an_ideal_fused_chain_runs_deterministically() {
        let c = chain(GateForm::Legacy);
        let train = suite(&c, Split::Train, 2);
        let te: Vec<ComposedTrace> = train
            .iter()
            .map(|s| engine_composed(&c, &s.exc, &s.inh))
            .collect();
        let tc: Vec<ComposedTrace> = train
            .iter()
            .map(|s| converged_composed(&c, &s.exc, &s.inh, 0.05))
            .collect();
        let d = synthesize_fused(
            &c,
            &FusedGenomes::pinned(),
            false,
            Calibration::Charge,
            &train,
            &te,
            &tc,
            &dev(),
            0.05,
        )
        .unwrap();
        assert_eq!(d.chips.len(), 2);
        assert!(d.chips.iter().all(|b| b.opamps <= 8), "{:?}", d.chips);
        let s = train.iter().find(|s| s.soma.name == "step-4").unwrap();
        let ideal = ideal_cfg(1);
        let a = simulate_fused(&d, &c, s, &dev(), &ideal, &ideal).unwrap();
        let b = simulate_fused(&d, &c, s, &dev(), &ideal, &ideal).unwrap();
        assert_eq!(a, b);
        let e = engine_composed(&c, &s.exc, &s.inh);
        let (na, ne) = (a.spikes.len() as f64, e.spikes.len() as f64);
        assert!(
            ne > 10.0 && (na - ne).abs() / ne < 0.5,
            "chip {na} engine {ne}"
        );
    }

    #[test]
    fn gain_staged_threshold_holds_the_rest_offset() {
        let c = chain(GateForm::Legacy);
        let train = suite(&c, Split::Train, 4);
        let te: Vec<ComposedTrace> = train
            .iter()
            .map(|s| engine_composed(&c, &s.exc, &s.inh))
            .collect();
        let tc: Vec<ComposedTrace> = train
            .iter()
            .map(|s| converged_composed(&c, &s.exc, &s.inh, 0.05))
            .collect();
        let d = synthesize_fused(
            &c,
            &FusedGenomes::pinned(),
            true,
            Calibration::Charge,
            &train,
            &te,
            &tc,
            &dev(),
            0.05,
        )
        .unwrap();
        assert!(
            !d.violations.iter().any(|v| v.contains("summing weight")),
            "{:?}",
            d.violations
        );
        let mut hyper = suite(&c, Split::HeldOut, 4)
            .into_iter()
            .find(|s| s.soma.name.starts_with("hyper"))
            .unwrap();
        let e = engine_composed(&c, &hyper.exc, &hyper.inh);
        hyper.soma.current = e.current.clone();
        let ideal = ideal_cfg(3);
        let run = simulate_fused(&d, &c, &hyper, &dev(), &ideal, &ideal).unwrap();
        let n = sf::steps_for(PREROLL_MS, 1.0);
        let tail = |x: &[f64]| x[n - 100..n].iter().sum::<f64>() / 100.0;
        let (te_, tf) = (tail(&e.thr), tail(&run.thr));
        assert!(
            (te_ - d.rest_offset).abs() < 0.01,
            "engine {te_} rest {}",
            d.rest_offset
        );
        assert!((tf - te_).abs() < 0.01, "chip {tf} engine {te_}");
        // With the engine's step-held current the threshold path and the
        // soma reproduce the engine's spike count on a step.
        let step = suite(&c, Split::HeldOut, 4)
            .into_iter()
            .find(|s| s.soma.name == "step-2")
            .unwrap();
        let mut sd = d.clone();
        sd.diag_step_held_current = true;
        let mut st = step.clone();
        let es = engine_composed(&c, &st.exc, &st.inh);
        st.soma.current = es.current.clone();
        let r = simulate_fused(&sd, &c, &st, &dev(), &ideal, &ideal).unwrap();
        let (nr, ne) = (r.spikes.len() as i64, es.spikes.len() as i64);
        assert!((nr - ne).abs() <= 1, "chip {nr} engine {ne}");
    }

    #[test]
    fn section_charge_matches_a_held_unit_input() {
        let d = dev();
        let mut v = Vec::new();
        let bd = sf::synth_section(
            &SectionSpec {
                name: "t",
                tau_ms: 10.0,
                decay: (-0.1f64).exp(),
                input_max: 1.0,
                state_max: 10.0,
                headroom: 1.0,
                f_want: 8000.0,
                host_sync: true,
                on_chip: false,
                rail_at_input_ss: false,
            },
            1.0,
            0.9,
            &d,
            &mut v,
        );
        let q = section_charge(&bd, &d, 1.0 / bd.input_fs, 8);
        let engine = 1.0 / (1.0 - (-0.1f64).exp());
        // The step-sampled state and the continuous charge differ by the
        // within-step decay, but stay within ~10 % of each other.
        let step_sampled = q * bd.state_fs * bd.host_gain_correction;
        assert!(
            (step_sampled / engine - 1.0).abs() < 0.15,
            "{step_sampled} vs {engine}"
        );
    }
}
