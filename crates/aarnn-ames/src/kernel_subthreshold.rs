// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The AARNN kernels on a subthreshold floating-gate FPAA (SIMULATED).
//!
//! The same kernels, references, suites and verdict code as the AN231E04
//! harnesses (`kernel_*` modules, through their `metrics_with`), with the
//! circuits built from weak-inversion primitives
//! ([`crate::circuit_ir::SubthresholdPrimitive`]) and simulated by
//! [`crate::subthreshold_simulator`] on the RASP 3.0 class device of
//! [`crate::fpaa_subthreshold`]:
//! - synaptic filter: three DPIs, the NMDA gate as a differential pair whose
//!   tail is the NMDA deposit, the sum by Kirchhoff's law;
//! - NMDA gate: the engine's logistic as a differential pair; the Mg2+
//!   block B(V) as a differential pair (slope 0.062 / mV, half point by the
//!   reference voltage) and the driving force (E - V) as a wide-range OTA;
//! - active dendrite: calcium and plateau DPIs, the trigger over / (1 + over)
//!   as a rectifying mirror and a translinear normaliser, the boost as a
//!   translinear product;
//! - adaptive threshold: the offset (shifted by its minimum) and the rate
//!   EMA as DPIs, spikes as charge pulses, the clamp as a node limiter;
//! - short-term plasticity: the deficits u - U and 1 - x as DPIs, the
//!   release u x as a translinear product, jumps as charge pulses;
//! - soma: a conductance-based (Pospischil) neuron with thermodynamic gates
//!   ([`crate::kernel_subthreshold_soma`]).
//!
//! Each class is tuned on training stimuli over training-namespace device
//! instances and judged on held-out stimuli over held-out instances, with
//! functional and biological verdicts kept apart. All thresholds PROPOSED.

use serde::{Deserialize, Serialize};

use aarnn_rust::config::AarnnBioParams;

use crate::circuit_ir::{SubthresholdElements, SubthresholdPrimitive as P};
use crate::error::{AmesError, Result};
use crate::fpaa_subthreshold::SubthresholdModel;
use crate::kernel_active_dendrite as ad;
use crate::kernel_adaptive_threshold as at;
use crate::kernel_nmda_gate as ng;
use crate::kernel_stp as stp;
use crate::kernel_subthreshold_soma as soma;
use crate::kernel_synaptic_filter::{self as sf, par_map};
use crate::stimulus::Split;
use crate::subthreshold_simulator::{
    Chip, ChipConfig, DiffPair, Dpi, DpiDesign, Gain, Ota, TempComp, level, quantise,
};
use crate::util;

pub const SUBTH_SCHEMA: u32 = 1;
/// Training-namespace instances each knob setting is tuned on.
const TUNE_INSTANCES: u64 = 8;
/// Classic DPI: state units at the signal full scale.
const Z_CLASSIC: f64 = 1000.0;
/// Rank of a setting that fails the functional verdict on any instance.
const FAIL_RANK: f64 = 1.0e3;
/// Membrane potential range of the voltage DAC (mV).
const VM_RANGE: (f64, f64) = (-100.0, 20.0);
/// Circuit input range of a wide-range OTA (V).
const OTA_RANGE_V: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubKernel {
    SynapticFilter,
    NmdaGate,
    ActiveDendrite,
    AdaptiveThreshold,
    Stp,
    Soma,
}

impl SubKernel {
    pub const ALL: [SubKernel; 6] = [
        SubKernel::SynapticFilter,
        SubKernel::NmdaGate,
        SubKernel::ActiveDendrite,
        SubKernel::AdaptiveThreshold,
        SubKernel::Stp,
        SubKernel::Soma,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SubKernel::SynapticFilter => "synaptic-filter",
            SubKernel::NmdaGate => "nmda-gate",
            SubKernel::ActiveDendrite => "active-dendrite",
            SubKernel::AdaptiveThreshold => "adaptive-threshold",
            SubKernel::Stp => "stp",
            SubKernel::Soma => "soma",
        }
    }

    pub fn from_name(s: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|k| k.name() == s)
            .ok_or_else(|| {
                AmesError::invalid(format!(
                    "unknown kernel {s} (synaptic-filter, nmda-gate, active-dendrite, adaptive-threshold, stp, soma)"
                ))
            })
    }
}

// ---------------------------------------------------------------- design

/// Design knobs of one class setting.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Knobs {
    /// DPI pedestal I_ped / I_tau (0: classic DPI).
    pub ped: f64,
    /// Full scales over the training maxima.
    pub headroom: f64,
    /// Driving-force compression: largest |V - E| over the OTA's linear
    /// range.
    pub x_max: f64,
    pub c_f: f64,
    pub external: bool,
    pub scale: f64,
    /// Host readout per step (`None`: the next stage is on chip; the trace
    /// is observed without error, as a probe).
    pub readout_bits: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Class {
    pub name: String,
    pub description: String,
    pub target: String,
    pub calibrated: bool,
    /// Biological time (no acceleration), host in the loop each step.
    pub realtime: bool,
    pub bits: Option<u8>,
    pub peds: Vec<f64>,
    pub heads: Vec<f64>,
    pub xmax: Vec<f64>,
}

impl Class {
    #[allow(clippy::too_many_arguments)]
    fn new(
        name: &str,
        description: &str,
        target: &str,
        calibrated: bool,
        realtime: bool,
        bits: Option<u8>,
        peds: &[f64],
        xmax: &[f64],
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            target: target.into(),
            calibrated,
            realtime,
            bits,
            peds: peds.to_vec(),
            heads: vec![1.5, 3.0],
            xmax: xmax.to_vec(),
        }
    }
}

const PEDS: [f64; 3] = [30.0, 100.0, 300.0];

/// Per-step host traffic of one kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Io {
    pub analog_in: u32,
    pub digital_in: u32,
    pub reads: u32,
}

/// One evaluation: the worst ratio over both verdicts and each metric's
/// ratio to its threshold (1 = the pass line).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Score {
    pub worst: f64,
    pub functional: bool,
    pub biological: bool,
    pub ratios: Vec<(String, f64)>,
    pub saturation: f64,
    /// NMDA gate: verdicts against the other target (engine vs biology).
    pub cross: Option<(bool, bool)>,
}

fn finite(x: f64) -> f64 {
    if x.is_nan() { f64::INFINITY } else { x }
}

fn score(ratios: Vec<(&str, f64)>, functional: bool, biological: bool, sat: f64) -> Score {
    let ratios: Vec<(String, f64)> = ratios
        .into_iter()
        .map(|(n, x)| (n.to_string(), finite(x)))
        .collect();
    Score {
        worst: ratios.iter().map(|r| r.1).fold(0.0, f64::max),
        functional,
        biological,
        ratios,
        saturation: sat,
        cross: None,
    }
}

pub(crate) trait Harness: Sync {
    fn kernel(&self) -> SubKernel;
    fn reference(&self) -> String;
    fn classes(&self) -> Vec<Class>;
    /// Shortest and longest biological time constant (ms).
    fn taus_ms(&self) -> (f64, f64);
    /// The DPI sections (and their currents) for power and range checks.
    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign>;
    fn elements(&self, c: &Class) -> SubthresholdElements;
    fn io(&self, c: &Class) -> Io;
    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score>;
}

fn nice_ceil(x: f64) -> f64 {
    if x <= 1.0 {
        return 1.0;
    }
    let e = x.log10().floor();
    let b = 10f64.powf(e);
    for m in [1.0, 2.0, 5.0, 10.0] {
        if m * b >= x * (1.0 - 1e-9) {
            return m * b;
        }
    }
    10.0 * b
}

/// Capacitor, placement and acceleration for a class: on chip at 1 pF
/// accelerated until the slowest time constant fits the lowest
/// well-programmed current; or biological time, on a 2 pF CAB capacitor if
/// it fits, else off chip.
pub fn op_point(dev: &SubthresholdModel, tau_max_ms: f64, realtime: bool) -> (f64, bool, f64) {
    if realtime {
        if dev.tau_max_s(2.0e-12) * 1e3 >= tau_max_ms {
            (2.0e-12, false, 1.0)
        } else {
            (dev.ext_cap_f, true, 1.0)
        }
    } else {
        let c = 1.0e-12;
        (c, false, nice_ceil(tau_max_ms * 1e-3 / dev.tau_max_s(c)))
    }
}

fn k_for(ped: f64, x_fs: f64) -> f64 {
    if ped > 1.0 {
        ped / x_fs.max(1e-12)
    } else {
        Z_CLASSIC / x_fs.max(1e-12)
    }
}

fn i_th(dev: &SubthresholdModel, z_max: f64) -> f64 {
    (dev.i_max_a / (2.0 * z_max.max(1.0))).clamp(dev.i_min_a, 1.0e-9)
}

#[allow(clippy::too_many_arguments)]
fn dpi_design(dev: &SubthresholdModel, k: &Knobs, tau_ms: f64, x_fs: f64, in_fs: f64) -> DpiDesign {
    let kk = k_for(k.ped, x_fs);
    let z0 = (k.ped - 1.0).max(0.0);
    DpiDesign {
        tau_ms,
        k: kk,
        ped: k.ped,
        c_f: k.c_f,
        scale: k.scale,
        i_th_a: i_th(dev, z0 + kk * x_fs),
        external: k.external,
        in_fs: in_fs.max(1e-12),
    }
}

/// Held analogue inputs: the finer of the 7-bit signal DAC and pulse-width
/// coding on the processor clock over one hardware step.
fn input_levels(dev: &SubthresholdModel, dt_ms: f64, scale: f64) -> f64 {
    let dac = f64::from((1u32 << dev.signal_dac_bits) - 1);
    dac.max(dev.pwm_levels(dt_ms * 1e-3 / scale))
}

fn vm_q(dev: &SubthresholdModel, vm: f64) -> (f64, bool) {
    quantise(
        vm,
        VM_RANGE.0,
        VM_RANGE.1,
        f64::from((1u32 << dev.signal_dac_bits) - 1),
    )
}

fn read(x: f64, lo: f64, hi: f64, bits: Option<u8>) -> (f64, bool) {
    match bits {
        Some(b) => quantise(x, lo, hi, f64::from((1u32 << b) - 1)),
        None => (x, false),
    }
}

/// `x` rounded to three significant figures, for the summary.
fn sig(x: f64) -> f64 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let p = 10f64.powi(2 - x.abs().log10().floor() as i32);
    (x * p).round() / p
}

fn max_abs<'a>(it: impl Iterator<Item = &'a f64>) -> f64 {
    it.fold(0.0f64, |m, x| m.max(x.abs())).max(1e-12)
}

fn els(list: &[(P, u32)]) -> SubthresholdElements {
    let mut e = SubthresholdElements::default();
    for &(p, n) in list {
        e += p.elements() * n;
    }
    e
}

// ---------------------------------------------------------------- synaptic filter

struct SfH {
    r: sf::SfReference,
    train: Vec<sf::SfStimulus>,
    held: Vec<sf::SfStimulus>,
    raw: f64,
    x: [f64; 3],
    dep: [f64; 3],
    out: f64,
}

impl SfH {
    fn new(bio: &AarnnBioParams, dt: f64, sens: f64, seed: u64) -> Result<Self> {
        let r = sf::SfReference::from_bio(bio, dt, sens)?;
        let train = sf::suite(&r, Split::Train, seed);
        let held = sf::suite(&r, Split::HeldOut, seed);
        let (mut x, mut dep, mut out, mut raw) = ([1e-12f64; 3], [1e-12f64; 3], 1e-12f64, 1e-12f64);
        for s in &train {
            let e = sf::engine(&r, s);
            for (xb, br) in x.iter_mut().zip(&e.branch) {
                *xb = xb.max(max_abs(br.iter()));
            }
            out = out.max(max_abs(e.out.iter()));
            for (rw, vm) in s.raw.iter().zip(&s.vm) {
                raw = raw.max(rw.abs());
                let d = r.branch_inputs(*rw, *vm, true);
                for b in 0..3 {
                    dep[b] = dep[b].max(d[b]);
                }
            }
        }
        Ok(Self {
            r,
            train,
            held,
            raw,
            x,
            dep,
            out,
        })
    }
}

impl Harness for SfH {
    fn kernel(&self) -> SubKernel {
        SubKernel::SynapticFilter
    }

    fn reference(&self) -> String {
        format!(
            "`apply_synaptic_filter` at dt = {} ms, tau AMPA/NMDA/GABA = {}/{}/{} ms, NMDA ratio {}, gate sensitivity {}",
            self.r.dt_ms,
            self.r.tau_ms[0],
            self.r.tau_ms[1],
            self.r.tau_ms[2],
            self.r.nmda_ratio,
            self.r.nmda_sensitivity
        )
    }

    fn classes(&self) -> Vec<Class> {
        vec![
            Class::new(
                "dpi-classic/open",
                "three classic DPIs (no pedestal), FG-programmed, no kernel calibration",
                "engine",
                false,
                false,
                None,
                &[0.0],
                &[0.0],
            ),
            Class::new(
                "dpi-pedestal/open",
                "DPIs on a pedestal (linear around it), FG-programmed",
                "engine",
                false,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "dpi-pedestal/cal",
                "DPIs on a pedestal, each tau and gain calibrated per chip",
                "engine",
                true,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "dpi-pedestal/cal/real-time/12-bit",
                "biological time, host reads the output each step (12-bit ramp ADC)",
                "engine",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.0],
            ),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        let t = self.r.tau_ms;
        (t[0].min(t[1]).min(t[2]), t[0].max(t[1]).max(t[2]))
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        (0..3)
            .map(|b| {
                dpi_design(
                    dev,
                    k,
                    self.r.tau_ms[b],
                    self.x[b] * k.headroom,
                    self.dep[b] * k.headroom,
                )
            })
            .collect()
    }

    fn elements(&self, _: &Class) -> SubthresholdElements {
        els(&[(P::Dpi, 3), (P::DiffPairSigmoid, 1), (P::CurrentMirror, 6)])
    }

    fn io(&self, c: &Class) -> Io {
        Io {
            analog_in: 3,
            digital_in: 0,
            reads: u32::from(c.bits.is_some()),
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let r = &self.r;
        let chip = Chip::new(dev, cfg);
        let ds = self.dpis(dev, k);
        let dt = r.dt_ms;
        let lv = input_levels(dev, dt, k.scale);
        let raw_fs = self.raw * k.headroom;
        let out_fs = self.out * k.headroom;
        let i_in: Vec<f64> = ds.iter().map(|d| d.currents(dev, dt)[3]).collect();
        let g_a = Gain::mirror(&chip, "sf/in-ampa", i_in[0], 1.0 - r.nmda_ratio).0;
        let g_n = Gain::mirror(&chip, "sf/in-nmda", i_in[1], r.nmda_ratio).0;
        let g_sum: Vec<f64> = (0..3)
            .map(|b| Gain::mirror(&chip, &format!("sf/sum-{b}"), ds[b].i_th_a, 1.0).0)
            .collect();
        let gate = DiffPair::new(&chip, "sf/nmda-gate", r.nmda_sensitivity, -40.0, i_in[1]);
        let og = r.output_gain();
        let stims = if split == Split::Train {
            &self.train
        } else {
            &self.held
        };
        let mut run = |s: &sf::SfStimulus| -> Result<(sf::SfTrace, f64)> {
            let mut d: Vec<Dpi> = (0..3)
                .map(|b| {
                    Dpi::new(&chip, &format!("sf/{}", sf::BRANCHES[b]), ds[b], dt)
                        .with_noise_stream(&chip, &format!("sf/{b}/{}", s.name))
                })
                .collect();
            let mut tr = sf::SfTrace::default();
            let mut clipped = 0usize;
            for (&raw, &vm) in s.raw.iter().zip(&s.vm) {
                let (exc, c1) = quantise(raw.max(0.0), 0.0, raw_fs, lv);
                let (inh, c2) = quantise((-raw).max(0.0), 0.0, raw_fs, lv);
                let (v, _) = vm_q(dev, vm);
                let dep = [
                    exc * (1.0 - r.nmda_ratio) * g_a,
                    exc * r.nmda_ratio * g_n * gate.frac(v),
                    inh,
                ];
                let mut xb = [0.0; 3];
                for b in 0..3 {
                    d[b].step(dep[b], dt);
                    xb[b] = d[b].x();
                    tr.branch[b].push(xb[b]);
                }
                let out = og * (xb[0] * g_sum[0] + xb[1] * g_sum[1] - xb[2] * g_sum[2]);
                let (o, c3) = read(out, -out_fs, out_fs, k.readout_bits);
                clipped += usize::from(c1 || c2 || c3);
                tr.out.push(o);
            }
            Ok((tr, clipped as f64 / s.raw.len().max(1) as f64))
        };
        let th = sf::SfThresholds::default();
        let m = sf::metrics_with(r, stims, c.bits.is_none(), &mut run)?;
        let tau = m
            .tau_err
            .map_or(0.0, |t| t.iter().cloned().fold(0.0, f64::max));
        Ok(score(
            vec![
                ("nrmse", m.nrmse_max / th.max_nrmse),
                ("charge", m.charge_err / th.max_charge_err),
                ("shape", m.shape_err / th.max_shape_err),
                ("gate", m.gate_err / th.max_gate_err),
                ("summation", m.summation_err / th.max_summation_err),
                ("tau", tau / th.max_tau_err),
            ],
            m.functional(&th),
            m.biological(&th),
            m.saturation,
        ))
    }
}

// ---------------------------------------------------------------- NMDA gate

struct NgH {
    r: ng::NgReference,
    train: Vec<ng::NgStimulus>,
    held: Vec<ng::NgStimulus>,
    t_train: [Vec<ng::NgTrace>; 2],
    t_held: [Vec<ng::NgTrace>; 2],
    raw: f64,
    /// Engine NMDA state and the biological conductance full scales.
    x: [f64; 2],
    dep: f64,
    out: [f64; 2],
    /// Largest |E - V| on the training suite (mV).
    drive_mv: f64,
}

impl NgH {
    fn new(bio: &AarnnBioParams, dt: f64, sens: f64, seed: u64) -> Result<Self> {
        let r = ng::NgReference::from_bio(bio, dt, sens)?;
        let train = ng::suite(&r, Split::Train, seed);
        let held = ng::suite(&r, Split::HeldOut, seed);
        let tr = |stims: &[ng::NgStimulus]| -> [Vec<ng::NgTrace>; 2] {
            [
                stims.iter().map(|s| ng::engine(&r, s)).collect(),
                stims.iter().map(|s| ng::biology(&r, s)).collect(),
            ]
        };
        let t_train = tr(&train);
        let t_held = tr(&held);
        let (mut raw, mut dep, mut drive) = (1e-12f64, 1e-12f64, 1.0f64);
        for s in &train {
            for (rw, vm) in s.raw.iter().zip(&s.vm) {
                raw = raw.max(rw.abs());
                dep = dep.max(r.open_deposit(*rw));
                drive = drive.max((r.mg.e_rev_mv - vm).abs());
            }
        }
        let st = |j: usize| max_abs(t_train[j].iter().flat_map(|t| t.state.iter()));
        let ou = |j: usize| max_abs(t_train[j].iter().flat_map(|t| t.out.iter()));
        let (x, out) = ([st(0), st(1)], [ou(0), ou(1)]);
        Ok(Self {
            r,
            train,
            held,
            t_train,
            t_held,
            raw,
            x,
            dep,
            out,
            drive_mv: drive,
        })
    }
}

impl Harness for NgH {
    fn kernel(&self) -> SubKernel {
        SubKernel::NmdaGate
    }

    fn reference(&self) -> String {
        format!(
            "NMDA branch of `apply_synaptic_filter` at dt = {} ms, tau {} ms, ratio {}, gate 1 / (1 + exp(-{} (V + 40))); biology (PROPOSED): Jahr-Stevens Mg2+ block, [Mg2+] {} mM, reversal {} mV, g B(V) (E - V) relative to its peak",
            self.r.dt_ms,
            self.r.tau_nmda_ms(),
            self.r.nmda_ratio,
            self.r.sensitivity,
            self.r.mg.mg_mm,
            self.r.mg.e_rev_mv
        )
    }

    fn classes(&self) -> Vec<Class> {
        vec![
            Class::new(
                "engine/dpi-classic/open",
                "differential-pair gate into a classic DPI, FG-programmed",
                "engine",
                false,
                false,
                None,
                &[0.0],
                &[0.0],
            ),
            Class::new(
                "engine/dpi-pedestal/open",
                "differential-pair gate into a pedestal DPI, FG-programmed",
                "engine",
                false,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "engine/dpi-pedestal/cal",
                "as above, calibrated per chip",
                "engine",
                true,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "engine/dpi-pedestal/cal/real-time/12-bit",
                "biological time, host reads the output each step (12-bit ramp ADC)",
                "engine",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "bio/dpi-pedestal/open",
                "conductance DPI, Mg2+ block as a differential pair, driving force as a wide-range OTA, FG-programmed",
                "biology",
                false,
                false,
                None,
                &PEDS,
                &[0.2, 0.35, 0.5],
            ),
            Class::new(
                "bio/dpi-pedestal/cal",
                "as above, calibrated per chip",
                "biology",
                true,
                false,
                None,
                &PEDS,
                &[0.2, 0.35, 0.5],
            ),
            Class::new(
                "bio/dpi-pedestal/cal/real-time/12-bit",
                "biological time, host reads the current each step (12-bit ramp ADC)",
                "biology",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.2, 0.35, 0.5],
            ),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        (self.r.tau_nmda_ms(), self.r.tau_nmda_ms())
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        vec![dpi_design(
            dev,
            k,
            self.r.tau_nmda_ms(),
            self.x[0].max(self.x[1]) * k.headroom,
            self.dep * k.headroom,
        )]
    }

    fn elements(&self, c: &Class) -> SubthresholdElements {
        if c.target == "biology" {
            els(&[
                (P::Dpi, 1),
                (P::DiffPairSigmoid, 1),
                (P::WideRangeOta, 1),
                (P::CurrentMirror, 2),
            ])
        } else {
            els(&[(P::Dpi, 1), (P::DiffPairSigmoid, 1), (P::CurrentMirror, 1)])
        }
    }

    fn io(&self, c: &Class) -> Io {
        Io {
            analog_in: 2,
            digital_in: 0,
            reads: u32::from(c.bits.is_some()),
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let r = &self.r;
        let bio = c.target == "biology";
        let j = usize::from(bio);
        let chip = Chip::new(dev, cfg);
        let dt = r.dt_ms;
        let d0 = dpi_design(
            dev,
            k,
            r.tau_nmda_ms(),
            self.x[j] * k.headroom,
            self.dep * k.headroom,
        );
        let lv = input_levels(dev, dt, k.scale);
        let raw_fs = self.raw * k.headroom;
        let out_fs = self.out[j] * k.headroom;
        let i_in = d0.currents(dev, dt)[3];
        let g_m = Gain::mirror(&chip, "ng/in", i_in, r.nmda_ratio).0;
        let gate = DiffPair::new(&chip, "ng/gate", r.sensitivity, -40.0, i_in);
        let block = DiffPair::new(
            &chip,
            "ng/mg-block",
            r.mg.k_per_mv,
            r.mg.half_block_mv(),
            d0.i_th_a * d0.ped.max(1.0),
        );
        let vl = self.drive_mv / k.x_max.max(1e-3);
        let ota = Ota::new(
            &chip,
            "ng/drive",
            vl,
            OTA_RANGE_V,
            d0.i_th_a * d0.ped.max(1.0),
        );
        let og = r.output_gain();
        let (stims, tg) = if split == Split::Train {
            (&self.train, &self.t_train)
        } else {
            (&self.held, &self.t_held)
        };
        let mut run = |s: &ng::NgStimulus| -> Result<(ng::NgTrace, f64)> {
            let mut d = Dpi::new(&chip, "ng/nmda", d0, dt)
                .with_noise_stream(&chip, &format!("ng/{}", s.name));
            let mut tr = ng::NgTrace::default();
            let mut clipped = 0usize;
            for (&raw, &vm) in s.raw.iter().zip(&s.vm) {
                let (exc, c1) = quantise(raw.max(0.0), 0.0, raw_fs, lv);
                let (v, _) = vm_q(dev, vm);
                let dep = r.open_deposit(exc) * g_m;
                let out = if bio {
                    d.step(dep, dt);
                    let g = d.x();
                    og * g * block.frac(v) * ota.out(r.mg.e_rev_mv - v) / r.mg.peak_drive_mv
                } else {
                    d.step(dep * gate.frac(v), dt);
                    og * d.x()
                };
                let (o, c2) = read(out, -out_fs, out_fs, k.readout_bits);
                clipped += usize::from(c1 || c2);
                tr.state.push(d.x());
                tr.out.push(o);
            }
            Ok((tr, clipped as f64 / s.raw.len().max(1) as f64))
        };
        let th = ng::NgThresholds::default();
        let targets: [&[ng::NgTrace]; 2] = [&tg[j], &tg[1 - j]];
        let ms = ng::metrics_with(r, stims, &targets, &mut run)?;
        let m = &ms[0];
        let mut sc = score(
            vec![
                ("nrmse", m.nrmse_max / th.max_nrmse),
                ("charge", m.charge_err / th.max_charge_err),
                ("shape", m.shape_err / th.max_shape_err),
                ("tau", m.tau_err / th.max_tau_err),
                ("gate", m.gate_err / th.max_gate_err),
                ("coincidence", m.coincidence_err / th.max_coincidence_err),
            ],
            m.functional(&th),
            m.biological(&th),
            m.saturation,
        );
        sc.cross = Some((ms[1].functional(&th), ms[1].biological(&th)));
        Ok(sc)
    }
}

// ---------------------------------------------------------------- active dendrite

struct AdH {
    r: ad::AdReference,
    train: Vec<ad::AdStimulus>,
    held: Vec<ad::AdStimulus>,
    curr: f64,
    stim: f64,
    ca: f64,
    dep: f64,
    boost: f64,
}

impl AdH {
    fn new(bio: &AarnnBioParams, dt: f64, bg: f64, seed: u64) -> Result<Self> {
        let r = ad::AdReference::from_bio(bio, dt, bg)?;
        let train = ad::suite(&r, Split::Train, seed);
        let held = ad::suite(&r, Split::HeldOut, seed);
        let (mut curr, mut stim, mut ca, mut dep, mut boost) =
            (1e-12f64, 1e-12f64, 1e-12f64, 1e-12f64, 1e-12f64);
        for s in &train {
            let e = ad::engine(&r, s);
            ca = ca.max(max_abs(e.ca.iter()));
            for k in 0..s.curr.len() {
                curr = curr.max(s.curr[k].abs());
                stim = stim.max(s.stim[k]);
                dep = dep.max(r.deposit(s.curr[k], s.stim[k]));
                boost = boost.max((e.out[k] - s.curr[k]).abs());
            }
        }
        Ok(Self {
            r,
            train,
            held,
            curr,
            stim,
            ca,
            dep,
            boost,
        })
    }

    fn bf(&self) -> f64 {
        self.r.branching_gain.clamp(1.0, 3.0)
    }
}

impl Harness for AdH {
    fn kernel(&self) -> SubKernel {
        SubKernel::ActiveDendrite
    }

    fn reference(&self) -> String {
        format!(
            "`apply_active_dendritic_compartment` at dt = {} ms, calcium tau {} ms, plateau tau {} ms, influx {}, threshold {}, plateau gain {}, branching gain {}",
            self.r.dt_ms,
            self.r.ca_tau_ms,
            self.r.plateau_tau_ms,
            self.r.influx,
            self.r.threshold,
            self.r.plateau_gain,
            self.r.branching_gain
        )
    }

    fn classes(&self) -> Vec<Class> {
        vec![
            Class::new(
                "native/open",
                "calcium and plateau DPIs, trigger by rectifying mirror and translinear normaliser, boost by translinear product; FG-programmed",
                "engine",
                false,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "native/cal",
                "as above, calibrated per chip",
                "engine",
                true,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "native/cal/real-time/12-bit",
                "biological time, host reads boost and plateau each step (12-bit ramp ADC)",
                "engine",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.0],
            ),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        let (a, b) = (self.r.ca_tau_ms, self.r.plateau_tau_ms);
        (a.min(b), a.max(b))
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        let r = &self.r;
        vec![
            dpi_design(
                dev,
                k,
                r.ca_tau_ms,
                self.ca * k.headroom,
                self.dep * k.headroom,
            ),
            dpi_design(
                dev,
                k,
                r.plateau_tau_ms,
                k.headroom,
                (1.0 - r.plateau_decay) * k.headroom,
            ),
        ]
    }

    fn elements(&self, _: &Class) -> SubthresholdElements {
        els(&[
            (P::Dpi, 2),
            (P::CurrentMirror, 4),
            (P::TranslinearNormaliser, 1),
            (P::TranslinearMultiplier, 2),
        ])
    }

    fn io(&self, c: &Class) -> Io {
        Io {
            analog_in: 2,
            digital_in: 0,
            reads: if c.bits.is_some() { 2 } else { 0 },
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        _c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let r = &self.r;
        let chip = Chip::new(dev, cfg);
        let dt = r.dt_ms;
        let ds = self.dpis(dev, k);
        let lv = input_levels(dev, dt, k.scale);
        let (cfs, sfs) = (self.curr * k.headroom, self.stim.max(1e-6) * k.headroom);
        let bfs = self.boost * k.headroom;
        let i_in = ds[0].currents(dev, dt)[3];
        let g1 = Gain::mirror(&chip, "ad/in-curr", i_in, 0.75).0;
        let g2 = Gain::mirror(&chip, "ad/in-stim", i_in, 0.25).0;
        let i_unit = ds[0].i_th_a * ds[0].k;
        let theta = level(
            &chip,
            "ad/threshold",
            r.threshold,
            i_unit * r.threshold.max(1e-3),
        );
        let unit = level(&chip, "ad/unit", 1.0, i_unit);
        let g_norm = Gain::translinear(&chip, "ad/normaliser", i_unit).0;
        let g_pos = Gain::translinear(&chip, "ad/boost+", i_unit).0;
        let g_neg = Gain::translinear(&chip, "ad/boost-", i_unit).0;
        let bf = self.bf();
        let gp = r.plateau_gain * bf;
        let dp = 1.0 - r.plateau_decay;
        let stims = if split == Split::Train {
            &self.train
        } else {
            &self.held
        };
        const SUB: usize = 4;
        let h = dt / SUB as f64;
        let probe = k.readout_bits.is_none();
        let mut run = |s: &ad::AdStimulus| -> Result<(ad::AdEstimate, f64)> {
            let mut ca = Dpi::new(&chip, "ad/ca", ds[0], dt)
                .with_noise_stream(&chip, &format!("ad/ca/{}", s.name));
            let mut pl = Dpi::new(&chip, "ad/plateau", ds[1], dt)
                .with_noise_stream(&chip, &format!("ad/pl/{}", s.name));
            let mut est = ad::AdEstimate {
                ca: probe.then(Vec::new),
                ..Default::default()
            };
            let mut clipped = 0usize;
            for (&cu, &st) in s.curr.iter().zip(&s.stim) {
                let (cq, c1) = quantise(cu, -cfs, cfs, 2.0 * lv);
                let (sq, c2) = quantise(st.max(0.0), 0.0, sfs, lv);
                let dep = r.influx * (0.75 * cq.max(0.0) * g1 + 0.25 * sq * bf * g2);
                for _ in 0..SUB {
                    ca.step(dep, h);
                    let over = (ca.x() - theta).max(0.0);
                    let trig = over * g_norm / (unit + over);
                    pl.step(trig * dp, h);
                }
                let p = pl.x();
                let boost = if cq >= 0.0 {
                    cq * gp * p * g_pos
                } else {
                    cq * 0.25 * gp * p * g_neg
                };
                let (b, c3) = read(boost, -bfs, bfs, k.readout_bits);
                let (pr, _) = read(p, 0.0, 1.0, k.readout_bits);
                clipped += usize::from(c1 || c2 || c3);
                est.out.push(cu + b);
                est.plateau.push(pr);
                if let Some(v) = est.ca.as_mut() {
                    v.push(ca.x());
                }
            }
            Ok((est, clipped as f64 / s.curr.len().max(1) as f64))
        };
        let th = ad::AdThresholds::default();
        let m = ad::metrics_with(r, stims, &mut run)?;
        Ok(score(
            vec![
                ("nrmse", m.nrmse_max / th.max_nrmse),
                ("curve", m.curve_err / th.max_curve_err),
                ("onset", m.onset_err / th.max_onset_err),
                ("leak", m.leak / th.max_leak),
                ("ca-tau", m.ca_tau_err.unwrap_or(0.0) / th.max_tau_err),
                ("plateau-tau", m.plateau_tau_err / th.max_tau_err),
                ("gain", m.gain_err / th.max_gain_err),
            ],
            m.functional(&th),
            m.biological(&th),
            m.saturation,
        ))
    }
}

// ---------------------------------------------------------------- adaptive threshold

struct AtH {
    r: at::AtReference,
    train: Vec<at::AtStimulus>,
    held: Vec<at::AtStimulus>,
    rate: f64,
}

impl AtH {
    fn new(bio: &AarnnBioParams, dt: f64, seed: u64) -> Result<Self> {
        let r = at::AtReference::from_bio(bio, dt)?;
        if r.increment < 0.0 {
            return Err(AmesError::invalid(
                "subthreshold harness: a negative threshold increment needs a sink pulse (not modelled)",
            ));
        }
        let train = at::suite(&r, Split::Train, seed);
        let held = at::suite(&r, Split::HeldOut, seed);
        let mut rate = 1e-6f64;
        for s in &train {
            rate = rate.max(max_abs(at::engine(&r, s).rate.iter()));
        }
        Ok(Self {
            r,
            train,
            held,
            rate,
        })
    }

    fn span(&self) -> f64 {
        (self.r.thr_max - self.r.thr_min).max(1e-6)
    }
}

impl Harness for AtH {
    fn kernel(&self) -> SubKernel {
        SubKernel::AdaptiveThreshold
    }

    fn reference(&self) -> String {
        let r = &self.r;
        format!(
            "the Runner's decay, `izh_transition` and record phases at dt = {} ms, threshold tau {} ms, increment {}, clamp [{}, {}], homeostasis tau {} ms, gain {}, target {} Hz; closed loop with the Izhikevich neuron on the host",
            r.dt_ms,
            r.thr_tau_ms,
            r.increment,
            r.thr_min,
            r.thr_max,
            r.homeo_tau_ms,
            r.gain,
            r.target_hz
        )
    }

    fn classes(&self) -> Vec<Class> {
        vec![
            Class::new(
                "pedestal/open",
                "offset (signed around its pedestal) and rate as pedestal DPIs, spikes as charge pulses, clamp as a node limiter; FG-programmed",
                "engine",
                false,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "pedestal/cal",
                "as above, calibrated per chip",
                "engine",
                true,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "pedestal/cal/real-time/12-bit",
                "biological time, host reads the offset each step (12-bit ramp ADC)",
                "engine",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.0],
            ),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        let (a, b) = (self.r.thr_tau_ms, self.r.homeo_tau_ms);
        (a.min(b), a.max(b))
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        let r = &self.r;
        let c0 = r.thr_decay * r.gain * r.target;
        vec![
            dpi_design(
                dev,
                k,
                r.thr_tau_ms,
                self.span() * k.headroom.min(1.5),
                (c0.abs() + r.gain * self.rate) * k.headroom,
            ),
            dpi_design(
                dev,
                k,
                r.homeo_tau_ms,
                self.rate * k.headroom,
                (1.0 - r.homeo_decay) * k.headroom,
            ),
        ]
    }

    fn elements(&self, _: &Class) -> SubthresholdElements {
        els(&[(P::Dpi, 2), (P::CurrentMirror, 5)])
    }

    fn io(&self, c: &Class) -> Io {
        Io {
            analog_in: 0,
            digital_in: 1,
            reads: u32::from(c.bits.is_some()),
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        _c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let r = &self.r;
        let chip = Chip::new(dev, cfg);
        let dt = r.dt_ms;
        let ds = self.dpis(dev, k);
        let [it0, _, _, _] = ds[0].currents(dev, dt);
        let [it1, _, _, _] = ds[1].currents(dev, dt);
        let d = r.thr_decay;
        let homeo = r.homeostasis();
        // The offset is signed around the pedestal (a pedestal DPI reads
        // below its rest), so the only constant deposit is the target's.
        let c0 = if homeo {
            level(&chip, "at/c0", -d * r.gain * r.target, it0)
        } else {
            0.0
        };
        let g_rate = if homeo {
            Gain::mirror(&chip, "at/rate-to-thr", it1, d * r.gain).0 * d * r.gain
        } else {
            0.0
        };
        let g_inc = Gain::pulse(&chip, "at/increment", it0, it0).0;
        let g_spk = Gain::pulse(&chip, "at/rate-pulse", it1, it1).0;
        let stims = if split == Split::Train {
            &self.train
        } else {
            &self.held
        };
        let (min, max) = (r.thr_min, r.thr_max);
        let mut run = |s: &at::AtStimulus| -> Result<(at::AtTrace, f64)> {
            let tag = format!("{}/{}", s.name, s.spikes.iter().filter(|&&x| x).count());
            let mut y = Dpi::new(&chip, "at/offset", ds[0], dt)
                .with_clamp(&chip, "at/offset", min, max)
                .with_noise_stream(&chip, &format!("at/y/{tag}"));
            let mut rate = Dpi::new(&chip, "at/rate", ds[1], dt)
                .with_noise_stream(&chip, &format!("at/r/{tag}"));
            let mut nrn = at::Neuron::rest(r);
            let mut tr = at::AtTrace::default();
            let mut clipped = 0usize;
            for kk in 0..s.len() {
                let dep = c0 + g_rate * rate.x();
                y.step(dep, dt);
                rate.step(0.0, dt);
                let thr_in = y.x();
                let (used, c1) = read(thr_in, min, r.thr_max, k.readout_bits);
                let fired = if s.closed_loop() {
                    nrn.step(r, s.current[kk], used)
                } else {
                    s.spikes[kk]
                };
                tr.clamped.push(r.clamps(thr_in, fired));
                if fired {
                    y.pulse(r.increment, g_inc);
                    if homeo {
                        rate.pulse(1.0 - r.homeo_decay, g_spk);
                    }
                }
                clipped += usize::from(c1);
                tr.used.push(used);
                tr.spikes.push(fired);
                tr.thr.push(y.x());
                tr.rate.push(rate.x());
            }
            Ok((tr, clipped as f64 / s.len().max(1) as f64))
        };
        let th = at::AtThresholds::default();
        let m = at::metrics_with(r, stims, &mut run)?;
        Ok(score(
            vec![
                ("nrmse", m.nrmse_max / th.max_nrmse),
                ("peak", m.peak_err / th.max_peak_err),
                ("inc-tau", m.inc_tau_err / th.max_tau_err),
                ("setpoint", m.setpoint_err / th.max_setpoint_err),
                ("homeo-tau", m.homeo_tau_err.unwrap_or(0.0) / th.max_tau_err),
                ("clamp-occ", m.clamp_occ_err / th.max_clamp_occ),
                ("cl-rate", m.cl_rate_err / th.max_cl_rate_err),
                ("cl-adapt", m.cl_adapt_err / th.max_cl_adapt_err),
                ("cl-late", m.cl_setpoint_err / th.max_cl_setpoint_err),
            ],
            m.functional(&th),
            m.biological(&th),
            m.saturation,
        ))
    }
}

// ---------------------------------------------------------------- STP

struct StpH {
    r: stp::StpReference,
    train: Vec<stp::StpStimulus>,
    held: Vec<stp::StpStimulus>,
    rel: f64,
}

impl StpH {
    fn new(bio: &AarnnBioParams, dt: f64, seed: u64) -> Result<Self> {
        let r = stp::StpReference::from_bio(bio, dt)?;
        let train = stp::suite(&r, Split::Train, seed);
        let held = stp::suite(&r, Split::HeldOut, seed);
        let mut rel = 1e-6f64;
        for s in &train {
            rel = rel.max(max_abs(stp::engine(&r, s).release.iter()));
        }
        Ok(Self {
            r,
            train,
            held,
            rel,
        })
    }
}

impl Harness for StpH {
    fn kernel(&self) -> SubKernel {
        SubKernel::Stp
    }

    fn reference(&self) -> String {
        format!(
            "`aarnn::plasticity::stp_step` at dt = {} ms, U {}, facilitation tau {} ms, recovery tau {} ms; release over U",
            self.r.dt_ms, self.r.u, self.r.tau_facil_ms, self.r.tau_rec_ms
        )
    }

    fn classes(&self) -> Vec<Class> {
        vec![
            Class::new(
                "deficit/open",
                "u - U and 1 - x as pedestal DPIs, release u x by a translinear product, jumps as charge pulses; FG-programmed",
                "engine",
                false,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "deficit/cal",
                "as above, calibrated per chip",
                "engine",
                true,
                false,
                None,
                &PEDS,
                &[0.0],
            ),
            Class::new(
                "deficit/cal/real-time/12-bit",
                "biological time, host reads each release (12-bit ramp ADC)",
                "engine",
                true,
                true,
                Some(12),
                &PEDS,
                &[0.0],
            ),
        ]
    }

    fn taus_ms(&self) -> (f64, f64) {
        let (a, b) = (self.r.tau_facil_ms, self.r.tau_rec_ms);
        (a.min(b), a.max(b))
    }

    fn dpis(&self, dev: &SubthresholdModel, k: &Knobs) -> Vec<DpiDesign> {
        let r = &self.r;
        let v_fs = (1.0 - r.u).max(1e-3) * k.headroom.min(1.5);
        vec![
            dpi_design(dev, k, r.tau_facil_ms, v_fs, v_fs * (1.0 - r.facil_decay)),
            dpi_design(dev, k, r.tau_rec_ms, k.headroom.min(1.5), 1.0 - r.rec_decay),
        ]
    }

    fn elements(&self, _: &Class) -> SubthresholdElements {
        els(&[
            (P::Dpi, 2),
            (P::TranslinearMultiplier, 1),
            (P::CurrentMirror, 4),
        ])
    }

    fn io(&self, c: &Class) -> Io {
        Io {
            analog_in: 0,
            digital_in: 1,
            reads: u32::from(c.bits.is_some()),
        }
    }

    fn eval(
        &self,
        dev: &SubthresholdModel,
        k: &Knobs,
        _c: &Class,
        cfg: ChipConfig,
        split: Split,
    ) -> Result<Score> {
        let r = &self.r;
        let chip = Chip::new(dev, cfg);
        let dt = r.dt_ms;
        let ds = self.dpis(dev, k);
        let i_unit = ds[1].i_th_a * ds[1].k;
        let u_r = level(&chip, "stp/U", r.u, i_unit * r.u);
        let one = level(&chip, "stp/unit", 1.0, i_unit);
        let g_tl = Gain::translinear(&chip, "stp/release", i_unit).0;
        let g_y = Gain::pulse(&chip, "stp/deplete", i_unit, ds[1].i_tau_a(dev)).0;
        let g_v = Gain::pulse(&chip, "stp/facilitate", i_unit * r.u, ds[0].i_tau_a(dev)).0;
        let rel_fs = self.rel * k.headroom;
        let stims = if split == Split::Train {
            &self.train
        } else {
            &self.held
        };
        let mut run = |s: &stp::StpStimulus| -> Result<(stp::StpTrace, f64)> {
            let tag = format!("{}/{}", s.name, s.spikes.iter().filter(|&&x| x).count());
            let mut v = Dpi::new(&chip, "stp/v", ds[0], dt)
                .with_noise_stream(&chip, &format!("stp/v/{tag}"));
            let mut y = Dpi::new(&chip, "stp/y", ds[1], dt)
                .with_noise_stream(&chip, &format!("stp/y/{tag}"));
            let mut tr = stp::StpTrace::default();
            let mut clipped = 0usize;
            for &sp in &s.spikes {
                v.step(0.0, dt);
                y.step(0.0, dt);
                let mut rel = 0.0;
                if sp {
                    let u = u_r + v.x();
                    let x = one - y.x();
                    rel = (u * x * g_tl).clamp(0.0, 1.0);
                    y.pulse(rel, g_y);
                    v.pulse((u_r * (1.0 - u)).max(0.0), g_v);
                }
                let (rq, c1) = read(rel / r.norm(), 0.0, rel_fs, k.readout_bits);
                clipped += usize::from(c1 && sp);
                tr.release.push(if sp { rq } else { 0.0 });
                tr.u.push(u_r + v.x());
                tr.x.push(one - y.x());
            }
            Ok((tr, clipped as f64 / s.len().max(1) as f64))
        };
        let th = stp::StpThresholds::default();
        let m = stp::metrics_with(r, stims, stp::Target::Engine, &mut run)?;
        Ok(score(
            vec![
                ("nrmse", m.nrmse_max / th.max_nrmse),
                ("ppr", m.ppr_err / th.max_ppr_err),
                ("steady", m.steady_err / th.max_steady_err),
                ("rec-tau", m.rec_tau_err / th.max_rec_tau_err),
                ("facil-tau", m.facil_tau_err / th.max_facil_tau_err),
                ("first", m.first_err / th.max_first_err),
            ],
            m.functional(&th),
            m.biological(&th),
            m.saturation,
        ))
    }
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempPoint {
    pub comp: TempComp,
    pub delta_k: f64,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub worst_max: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Timing {
    pub tau_min_ms: f64,
    pub tau_max_ms: f64,
    pub c_pf: f64,
    pub external_cap: bool,
    /// Acceleration used (hardware runs this many times biological time).
    pub scale: f64,
    /// Smallest acceleration at which the slowest tau fits the lowest
    /// well-programmed current on this capacitor.
    pub scale_min: f64,
    /// Largest acceleration before the largest current leaves weak
    /// inversion.
    pub scale_max_current: f64,
    /// Largest acceleration at which the processor streams the inputs (and
    /// the ramp ADC reads the outputs) every step.
    pub scale_max_io: f64,
    pub i_min_a: f64,
    pub i_max_a: f64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Resources {
    pub elements: SubthresholdElements,
    pub cabs: f64,
    pub adc_channels: u32,
    pub dac_lines: u32,
    pub pwm_lines: u32,
    pub pins: u32,
    pub per_chip: u32,
    pub binding: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Power {
    /// Bias currents of one kernel times the supply.
    pub analogue_w: f64,
    /// Its converters.
    pub io_w: f64,
    /// A full chip of this kernel, with the processor when it streams.
    pub chip_w: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubCandidate {
    pub kernel: SubKernel,
    pub class: Class,
    pub knobs: Knobs,
    /// Worst ratio of the design on an ideal chip (no mismatch, noise or
    /// temperature), held-out suite.
    pub design_floor: f64,
    pub train_worst: f64,
    pub heldout: Vec<Score>,
    pub functional_pass: usize,
    pub biological_pass: usize,
    /// Largest ratio of each metric over the held-out instances.
    pub ratios: Vec<(String, f64)>,
    pub binding: String,
    pub cross_pass: Option<(usize, usize)>,
    pub timing: Timing,
    pub resources: Resources,
    pub power: Power,
    pub temperature: Vec<TempPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelReport {
    pub kernel: SubKernel,
    pub reference: String,
    pub candidates: Vec<SubCandidate>,
    /// Soma only: the thermodynamic gate fit against Hodgkin-Huxley.
    #[serde(default)]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubthReport {
    pub schema: u32,
    pub status: String,
    pub device: SubthresholdModel,
    pub config: SubthConfig,
    pub device_seeds: Vec<u64>,
    pub kernels: Vec<KernelReport>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubthConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub dt_ms: f64,
    pub nmda_sensitivity: f64,
    pub branching_gain: f64,
    pub temp_delta_k: f64,
    pub kernels: Vec<SubKernel>,
}

impl Default for SubthConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            dt_ms: 1.0,
            nmda_sensitivity: 0.04,
            branching_gain: 1.0,
            temp_delta_k: 10.0,
            kernels: SubKernel::ALL.to_vec(),
        }
    }
}

fn chip_cfg(seed: u64, delta_k: f64, comp: TempComp, calibrated: bool) -> ChipConfig {
    ChipConfig {
        seed,
        delta_k,
        comp,
        calibrated,
        noise: true,
        ideal: false,
    }
}

fn heldout_seeds(cfg: &SubthConfig) -> Vec<u64> {
    (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag(&format!("subth/heldout/{i}"))))
        .collect()
}

fn timing(dev: &SubthresholdModel, h: &dyn Harness, c: &Class, k: &Knobs, dt_ms: f64) -> Timing {
    let (tmin, tmax) = h.taus_ms();
    let cur: Vec<f64> = h
        .dpis(dev, k)
        .iter()
        .flat_map(|d| {
            let [a, b, i_th, e] = d.currents(dev, dt_ms);
            [a, b, i_th * (d.z0() + d.k * d.in_fs.max(0.0)), e]
        })
        .filter(|x| *x > 0.0)
        .collect();
    let i_lo = cur.iter().cloned().fold(f64::INFINITY, f64::min);
    let i_hi = cur.iter().cloned().fold(0.0, f64::max);
    let io = h.io(c);
    let n_io = f64::from((io.analog_in + io.digital_in).max(1));
    let step_s = dt_ms * 1e-3;
    let mut s_io = dev.mcu_clock_hz * step_s / (f64::from(dev.mcu_cycles_per_io) * n_io);
    if let Some(b) = c.bits {
        s_io = s_io.min(step_s / (f64::from(io.reads.max(1)) * dev.adc_conversion_s(b)));
    }
    let s_min = tmax * 1e-3 / dev.tau_max_s(k.c_f);
    let s_cur = k.scale * dev.i_max_a / i_hi.max(1e-30);
    let mut note = Vec::new();
    if i_lo < dev.i_min_a * 0.999 {
        note.push(format!(
            "lowest bias {:.2} pA is below the {:.0} pA programming floor",
            i_lo * 1e12,
            dev.i_min_a * 1e12
        ));
    }
    if k.scale > s_io {
        note.push(format!(
            "lock-step host streaming needs <= {s_io:.0}x; at {:.0}x the inputs must come from on-chip sources",
            k.scale
        ));
    }
    if k.scale > s_cur {
        note.push("largest current leaves weak inversion".into());
    }
    if k.external {
        note.push("time constants on an off-chip capacitor (one pin each)".into());
    }
    Timing {
        tau_min_ms: tmin,
        tau_max_ms: tmax,
        c_pf: k.c_f * 1e12,
        external_cap: k.external,
        scale: k.scale,
        scale_min: s_min,
        scale_max_current: s_cur,
        scale_max_io: s_io,
        i_min_a: i_lo,
        i_max_a: i_hi,
        note: note.join("; "),
    }
}

fn resources(
    dev: &SubthresholdModel,
    h: &dyn Harness,
    c: &Class,
    k: &Knobs,
    t: &Timing,
) -> (Resources, Power) {
    let e = h.elements(c);
    let io = h.io(c);
    let adc = if c.bits.is_some() { io.reads } else { 0 };
    let lv_pwm = dev.pwm_levels(1e-3 / k.scale) > f64::from((1u32 << dev.signal_dac_bits) - 1);
    // Membrane potential inputs are voltages: always a signal DAC.
    let vm_lines = u32::from(matches!(
        h.kernel(),
        SubKernel::SynapticFilter | SubKernel::NmdaGate
    ));
    let current_in = io.analog_in - vm_lines;
    let (dac, pwm) = if lv_pwm {
        (vm_lines, current_in)
    } else {
        (io.analog_in, 0)
    };
    let pins = if k.external {
        h.dpis(dev, k).len() as u32
    } else {
        0
    };
    // An off-chip time-constant capacitor takes a pin, not CAB capacitors.
    let cap_f = if k.external {
        dev.cab_cap_f * 2.0
    } else {
        k.c_f
    };
    let cabs = (f64::from(e.transistors) / f64::from(dev.transistors_per_cab))
        .max(f64::from(e.otas) / f64::from(dev.otas_per_cab))
        .max(f64::from(e.caps) * cap_f / (dev.cab_cap_f * 2.0) / f64::from(dev.caps_per_cab))
        + f64::from(adc * dev.ramp_adc_cabs);
    let clbs = adc * dev.ramp_adc_clbs + 2 * pwm;
    let mut lim: Vec<(String, u32)> =
        vec![("CABs".into(), (f64::from(dev.cabs) / cabs).floor() as u32)];
    if clbs > 0 {
        lim.push(("CLBs".into(), dev.clbs / clbs));
    }
    if dac > 0 {
        lim.push(("signal DACs".into(), dev.signal_dacs / dac));
    }
    if pins > 0 {
        lim.push(("analogue pins".into(), dev.analog_pins / pins));
    }
    if t.scale_max_io.is_finite() && t.scale <= t.scale_max_io {
        lim.push((
            "processor I/O".into(),
            (t.scale_max_io / t.scale).floor() as u32,
        ));
    }
    let (binding, per_chip) = lim
        .iter()
        .min_by_key(|x| x.1)
        .cloned()
        .unwrap_or(("CABs".into(), 0));
    let i_sum: f64 = h
        .dpis(dev, k)
        .iter()
        .map(|d| {
            let [a, b, i_th, f] = d.currents(dev, 1.0);
            a + b + i_th * (d.z0() + 0.5 * d.k * d.in_fs) + 0.5 * f
        })
        .sum::<f64>()
        + f64::from(e.otas) * dev.ota_bias_a;
    let analogue_w = dev.supply_v * i_sum;
    let io_w = f64::from(adc) * dev.adc_power_w + f64::from(dac) * dev.dac_power_w;
    let streams = io.analog_in + io.digital_in + adc > 0;
    let chip_w =
        f64::from(per_chip) * (analogue_w + io_w) + if streams { dev.mcu_power_w } else { 0.0 };
    (
        Resources {
            elements: e,
            cabs,
            adc_channels: adc,
            dac_lines: dac,
            pwm_lines: pwm,
            pins,
            per_chip,
            binding,
        },
        Power {
            analogue_w,
            io_w,
            chip_w,
        },
    )
}

fn rank(s: &[Score]) -> f64 {
    let fails = s.iter().filter(|x| !x.functional).count() as f64;
    let w = s.iter().map(|x| x.worst).fold(0.0, f64::max);
    fails * FAIL_RANK + w.min(FAIL_RANK - 1.0)
}

pub(crate) fn run_harness(
    h: &dyn Harness,
    dev: &SubthresholdModel,
    cfg: &SubthConfig,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<SubCandidate>> {
    let (_, tmax) = h.taus_ms();
    let held = heldout_seeds(cfg);
    let mut out = Vec::new();
    for c in h.classes() {
        let (c_f, external, scale) = op_point(dev, tmax, c.realtime);
        let mut grid = Vec::new();
        for &ped in &c.peds {
            for &headroom in &c.heads {
                for &x_max in &c.xmax {
                    grid.push(Knobs {
                        ped,
                        headroom,
                        x_max,
                        c_f,
                        external,
                        scale,
                        readout_bits: c.bits,
                    });
                }
            }
        }
        let jobs: Vec<(usize, u64)> = (0..grid.len())
            .flat_map(|g| {
                (0..TUNE_INSTANCES).map(move |i| {
                    (
                        g,
                        util::mix(cfg.seed, util::tag(&format!("subth/train/{i}"))),
                    )
                })
            })
            .collect();
        let res = par_map(&jobs, cfg.threads, |&(g, seed)| {
            h.eval(
                dev,
                &grid[g],
                &c,
                chip_cfg(seed, 0.0, TempComp::Global, c.calibrated),
                Split::Train,
            )
        })?;
        let n = TUNE_INSTANCES as usize;
        // A design whose largest current leaves weak inversion is outside
        // the model: it is chosen only when the class has nothing else.
        let outside = |g: usize| {
            let t = timing(dev, h, &c, &grid[g], cfg.dt_ms);
            if grid[g].scale > t.scale_max_current {
                (n as f64 + 1.0) * FAIL_RANK
            } else {
                0.0
            }
        };
        let (best, train_rank) = (0..grid.len())
            .map(|g| (g, rank(&res[g * n..(g + 1) * n]) + outside(g)))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap_or((0, f64::INFINITY));
        let k = grid[best];
        // Held-out, the ideal chip, and the temperature sweep.
        let mut hj: Vec<ChipConfig> = vec![ChipConfig::ideal()];
        hj.extend(
            held.iter()
                .map(|&s| chip_cfg(s, 0.0, TempComp::Global, c.calibrated)),
        );
        let comps = [TempComp::None, TempComp::Global, TempComp::Full];
        let deltas = [-cfg.temp_delta_k, cfg.temp_delta_k];
        for comp in comps {
            for dk in deltas {
                hj.extend(held.iter().map(|&s| chip_cfg(s, dk, comp, c.calibrated)));
            }
        }
        let hr = par_map(&hj, cfg.threads, |&cc| {
            h.eval(dev, &k, &c, cc, Split::HeldOut)
        })?;
        let m = held.len();
        let floor = hr[0].worst;
        let heldout: Vec<Score> = hr[1..=m].to_vec();
        let mut temperature = Vec::new();
        let mut idx = 1 + m;
        for comp in comps {
            for dk in deltas {
                let s = &hr[idx..idx + m];
                idx += m;
                temperature.push(TempPoint {
                    comp,
                    delta_k: dk,
                    functional_pass: s.iter().filter(|x| x.functional).count(),
                    biological_pass: s.iter().filter(|x| x.biological).count(),
                    worst_max: s.iter().map(|x| x.worst).fold(0.0, f64::max),
                });
            }
        }
        let mut ratios: Vec<(String, f64)> = heldout
            .first()
            .map(|s| s.ratios.iter().map(|r| (r.0.clone(), 0.0)).collect())
            .unwrap_or_default();
        for s in &heldout {
            for (a, b) in ratios.iter_mut().zip(&s.ratios) {
                a.1 = a.1.max(b.1);
            }
        }
        let binding = ratios
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|r| r.0.clone())
            .unwrap_or_default();
        let cross_pass = heldout.first().and_then(|s| s.cross).map(|_| {
            (
                heldout
                    .iter()
                    .filter(|s| s.cross.is_some_and(|c| c.0))
                    .count(),
                heldout
                    .iter()
                    .filter(|s| s.cross.is_some_and(|c| c.1))
                    .count(),
            )
        });
        let t = timing(dev, h, &c, &k, cfg.dt_ms);
        let (resources, power) = resources(dev, h, &c, &k, &t);
        let fp = heldout.iter().filter(|s| s.functional).count();
        let bp = heldout.iter().filter(|s| s.biological).count();
        log(&format!(
            "{} {}: functional {fp}/{m}, biological {bp}/{m}, binding {binding}",
            h.kernel().name(),
            c.name
        ));
        out.push(SubCandidate {
            kernel: h.kernel(),
            class: c,
            knobs: k,
            design_floor: floor,
            train_worst: train_rank,
            functional_pass: fp,
            biological_pass: bp,
            heldout,
            ratios,
            binding,
            cross_pass,
            timing: t,
            resources,
            power,
            temperature,
        });
    }
    Ok(out)
}

/// Run the subthreshold experiment on the selected kernels.
pub fn run(
    bio: &AarnnBioParams,
    dev: &SubthresholdModel,
    cfg: &SubthConfig,
    log: &mut dyn FnMut(&str),
) -> Result<SubthReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device seeds must be in 1..=64"));
    }
    if !(cfg.temp_delta_k.is_finite() && cfg.temp_delta_k > 0.0 && cfg.temp_delta_k <= 60.0) {
        return Err(AmesError::invalid("temperature step must be in (0, 60] K"));
    }
    let mut kernels = Vec::new();
    for &kn in &cfg.kernels {
        log(&format!("kernel {}", kn.name()));
        let h: Box<dyn Harness> = match kn {
            SubKernel::SynapticFilter => {
                Box::new(SfH::new(bio, cfg.dt_ms, cfg.nmda_sensitivity, cfg.seed)?)
            }
            SubKernel::NmdaGate => {
                Box::new(NgH::new(bio, cfg.dt_ms, cfg.nmda_sensitivity, cfg.seed)?)
            }
            SubKernel::ActiveDendrite => {
                Box::new(AdH::new(bio, cfg.dt_ms, cfg.branching_gain, cfg.seed)?)
            }
            SubKernel::AdaptiveThreshold => Box::new(AtH::new(bio, cfg.dt_ms, cfg.seed)?),
            SubKernel::Stp => Box::new(StpH::new(bio, cfg.dt_ms, cfg.seed)?),
            SubKernel::Soma => Box::new(soma::SomaH::new(dev, cfg.seed)?),
        };
        let candidates = run_harness(h.as_ref(), dev, cfg, log)?;
        let notes = if kn == SubKernel::Soma {
            soma::notes(dev, cfg.seed)?
        } else {
            vec![]
        };
        kernels.push(KernelReport {
            kernel: kn,
            reference: h.reference(),
            candidates,
            notes,
        });
    }
    Ok(SubthReport {
        schema: SUBTH_SCHEMA,
        status: "SIMULATED; thresholds PROPOSED; device figures as cited in docs/ames/subthreshold-fpaa.md (many ASSUMED)".into(),
        device: dev.clone(),
        config: cfg.clone(),
        device_seeds: heldout_seeds(cfg),
        kernels,
    })
}

// ---------------------------------------------------------------- summary

fn pass(n: usize, m: usize) -> String {
    format!("{n}/{m}")
}

fn ratio(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.2}")
    } else {
        "inf".into()
    }
}

fn power(w: f64) -> String {
    if w >= 1e-3 {
        format!("{:.1} mW", w * 1e3)
    } else if w >= 1e-6 {
        format!("{:.1} uW", w * 1e6)
    } else {
        format!("{:.1} nW", w * 1e9)
    }
}

pub fn summary(rep: &SubthReport) -> String {
    let mut s = String::new();
    let m = rep.device_seeds.len();
    s.push_str("# AARNN kernels on a subthreshold floating-gate FPAA (SIMULATED)\n\n");
    s.push_str(&format!(
        "Device: {} ({} nm, {} CABs). Held-out verdicts over {m} device instances; tuning over {} training instances. Temperature: +-{} K from the programming temperature with no, global (FG bootstrap reference) or full (re-targeted) compensation. All thresholds PROPOSED; many device figures ASSUMED (see the fact table).\n\n",
        rep.device.name,
        rep.device.process_nm,
        rep.device.cabs,
        TUNE_INSTANCES,
        rep.config.temp_delta_k
    ));
    s.push_str("| Kernel | Design | Target | Functional | Biological | Worst ratio | Binding metric | Design floor | Scale (x bio) | C (pF) | Per chip | Power / kernel | Chip power | +-T none (bio) | +-T global (bio) | +-T full (bio) |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for k in &rep.kernels {
        for c in &k.candidates {
            let w = c.heldout.iter().map(|x| x.worst).fold(0.0, f64::max);
            let tp = |comp: TempComp| -> String {
                let v: Vec<&TempPoint> = c.temperature.iter().filter(|t| t.comp == comp).collect();
                v.iter()
                    .map(|t| format!("{}/{m}", t.biological_pass))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}{} | {} ({}) | {} | {} | {} | {} | {} |\n",
                k.kernel.name(),
                c.class.name,
                c.class.target,
                pass(c.functional_pass, m),
                pass(c.biological_pass, m),
                ratio(w),
                c.binding,
                ratio(c.design_floor),
                c.timing.scale,
                c.timing.c_pf,
                if c.timing.external_cap { " ext" } else { "" },
                c.resources.per_chip,
                c.resources.binding,
                power(c.power.analogue_w + c.power.io_w),
                power(c.power.chip_w),
                tp(TempComp::None),
                tp(TempComp::Global),
                tp(TempComp::Full),
            ));
        }
    }
    for k in &rep.kernels {
        s.push_str(&format!(
            "\n## {}\n\nReference: {}.\n\n",
            k.kernel.name(),
            k.reference
        ));
        for c in &k.candidates {
            s.push_str(&format!(
                "- **{}**: {}. Knobs: pedestal {}, headroom {}, x_max {}. Held-out worst ratio per metric: {}.{} Timing: tau {}-{} ms, scale {}x (min {}x by capacitor, max {}x by current, max {}x by streamed I/O), biases {:.3}-{:.2} nA{}. Resources: {} transistors, {} OTAs, {} capacitor units, {:.2} CABs, {} ADC, {} DAC, {} PWM, {} pins.\n",
                c.class.name,
                c.class.description,
                c.knobs.ped,
                c.knobs.headroom,
                c.knobs.x_max,
                c.ratios
                    .iter()
                    .map(|(n, x)| format!("{n} {}", ratio(*x)))
                    .collect::<Vec<_>>()
                    .join(", "),
                c.cross_pass
                    .map(|(f, b)| format!(" Against the other target: functional {f}/{m}, biological {b}/{m}."))
                    .unwrap_or_default(),
                sig(c.timing.tau_min_ms),
                sig(c.timing.tau_max_ms),
                c.timing.scale,
                sig(c.timing.scale_min),
                sig(c.timing.scale_max_current),
                sig(c.timing.scale_max_io),
                c.timing.i_min_a * 1e9,
                c.timing.i_max_a * 1e9,
                if c.timing.note.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", c.timing.note)
                },
                c.resources.elements.transistors,
                c.resources.elements.otas,
                c.resources.elements.caps,
                c.resources.cabs,
                c.resources.adc_channels,
                c.resources.dac_lines,
                c.resources.pwm_lines,
                c.resources.pins,
            ));
        }
        for n in &k.notes {
            s.push_str(&format!("- {n}\n"));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_scales_and_operating_points() {
        assert_eq!(nice_ceil(0.3), 1.0);
        assert_eq!(nice_ceil(27.1), 50.0);
        assert_eq!(nice_ceil(20.0), 20.0);
        let dev = SubthresholdModel::default();
        let (c, ext, s) = op_point(&dev, 100.0, false);
        assert!(!ext && c == 1e-12 && s == 50.0);
        let (_, ext, s) = op_point(&dev, 2000.0, true);
        assert!(ext && s == 1.0);
    }

    #[test]
    fn ideal_synaptic_filter_passes_on_the_ideal_chip() {
        let bio = AarnnBioParams::default();
        let h = SfH::new(&bio, 1.0, 0.04, 1).unwrap();
        let dev = SubthresholdModel::default();
        let c = &h.classes()[1];
        let (c_f, external, scale) = op_point(&dev, 100.0, false);
        let k = Knobs {
            ped: 100.0,
            headroom: 1.5,
            x_max: 0.0,
            c_f,
            external,
            scale,
            readout_bits: None,
        };
        let s = h
            .eval(&dev, &k, c, ChipConfig::ideal(), Split::HeldOut)
            .unwrap();
        assert!(s.functional && s.biological, "{s:?}");
    }
}
