// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Faster-than-biological operation and time-multiplexing of the AMES
//! kernels (`ames experiment time-multiplex`).
//!
//! **Acceleration.** A switched-capacitor kernel run K times faster keeps
//! every per-tick quantity (capacitor ratios, poles, LUT codes, rails) and
//! changes only what is fixed in absolute time. Run with all clocks raised
//! K x and all time constants compressed K x, it behaves exactly as the
//! same kernel at biological speed on a *time-scaled device*:
//!
//! - every frequency limit and the master clock divided by K (the CAB
//!   clock range, the comparator's limit and the 16 MHz divider lattice);
//! - the integrator leak G (Cout units x Hz) divided by K: it acts as G / f
//!   per tick, and the clock is K x higher;
//! - the noise density multiplied by sqrt(K): per-tick noise grows as the
//!   square root of the clock;
//! - comparator delays, host write latency and host jitter multiplied by
//!   K: they are fixed in seconds but K x longer in biological time.
//!
//! The experiment reruns each kernel harness, unchanged, on that device
//! for K = 1, 2, 4, ... and keeps the largest K at which an on-chip design
//! still passes both verdicts on every held-out instance. Limits the
//! harnesses do not model (SAR conversion rate, converter rates) are
//! checked here. Two host paths are compared: the measured Pi.Ka path and
//! an ASSUMED timed sequencer.
//!
//! **Multiplexing.** The AN231E04 cannot read or write an integrator's
//! state directly. Swapping virtual instances on one circuit needs, per
//! state, a read through an output cell and an external ADC (the Pi.Ka has
//! none) and a restore. Three restore strategies and temporal batching
//! (run instance A for T_seg biological ms at K x speed, then B, ...) are
//! costed against the update-frame rate.
//!
//! **Scale-up.** Chips, power and host I/O for 86e9 neurons and 1e14-1e15
//! synapses, and for the estate's Pi.Ka stack.
//!
//! Everything is SIMULATED or ASSUMED; every metric is PROPOSED. A design
//! that passes only the functional verdict at high K is reported as
//! functional only, never as biological mimicry.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use aarnn_rust::config::AarnnBioParams;

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::DeviceModel;
use crate::kernel_synaptic_filter as sf;
use crate::{
    kernel_active_dendrite, kernel_adaptive_threshold, kernel_nmda_gate, kernel_soma, kernel_stp,
};

pub const TM_SCHEMA: u32 = 1;
/// Largest acceleration tried by default.
pub const K_MAX: f64 = 4096.0;
/// Speed of the 8-bit SAR behind the TransferFunction and Multiplier CAMs
/// (ASSUMED: not in the datasheet extract).
pub const SAR_RATE_SPS: f64 = 1.0e6;
/// Segment lengths for temporal batching (biological ms).
pub const T_SEGS_MS: [f64; 7] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0];
/// The engine's step, and the shortest synaptic plus axonal delay a
/// recurrent network can rely on (ms): a batch segment longer than this
/// breaks causality between neurons that talk within it.
pub const LOOP_DELAY_MS: f64 = 1.0;

/// Neurons in the human brain: 86.1 +- 8.1 billion (Azevedo et al. 2009,
/// J Comp Neurol 513:532-541, isotropic fractionator, four adult males).
pub const HUMAN_NEURONS: f64 = 86.1e9;
pub const HUMAN_NEURONS_SD: f64 = 8.1e9;
/// Synapses: a range, not a number (order-of-magnitude estimates from
/// neocortical synapse densities; ASSUMED range).
pub const HUMAN_SYNAPSES: [f64; 2] = [1.0e14, 1.0e15];
/// Converter bits for state save and restore (ASSUMED: the harnesses'
/// best external converters).
pub const SWAP_CONVERTER_BITS: i32 = 16;
/// Round-trip gain error of a read-and-restore chain left after the
/// host's startup calibration (ASSUMED).
pub const SWAP_GAIN_CAL: f64 = 1.0e-4;
/// Auto-nulled op-amp offset (V, DS21 typical), as the harnesses use it.
pub const AUTONULLED_OFFSET_V: f64 = 250.0e-6;
/// PROPOSED swap budget: a multiplexed state may lose at most one fifth of
/// the harnesses' 5 % tolerances to swapping, on its effective time
/// constant and on its value (fraction of full scale); the rest stays for
/// the device errors the harnesses already count.
pub const SWAP_TAU_BUDGET: f64 = 0.01;
pub const SWAP_STATE_BUDGET: f64 = 0.01;
/// Mean firing rates for the synaptic-event load (Hz).
pub const MEAN_RATES_HZ: [f64; 3] = [0.1, 1.0, 10.0];
/// Pi.Ka: four AN231E04 per HAT (VERIFIED, PIKA-QS).
pub const CHIPS_PER_PIKA: f64 = 4.0;
/// HATs per Pi (UNVERIFIED: the estate's working figure; the boards share
/// SPI0 CE0 and chain chips by ADDR1, so stacking needs distinct addresses).
pub const PIKAS_PER_PI: f64 = 8.0;
/// Pi.Ka price per HAT (SECONDARY, vendor page).
pub const PIKA_USD: f64 = 156.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kernel {
    SynapticFilter,
    NmdaGate,
    ActiveDendrite,
    AdaptiveThreshold,
    Stp,
    Soma,
}

impl Kernel {
    pub const ALL: [Kernel; 6] = [
        Kernel::SynapticFilter,
        Kernel::NmdaGate,
        Kernel::ActiveDendrite,
        Kernel::AdaptiveThreshold,
        Kernel::Stp,
        Kernel::Soma,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::SynapticFilter => "synaptic-filter",
            Self::NmdaGate => "nmda-gate",
            Self::ActiveDendrite => "active-dendrite",
            Self::AdaptiveThreshold => "adaptive-threshold",
            Self::Stp => "stp",
            Self::Soma => "soma",
        }
    }

    pub fn from_name(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == s)
    }
}

/// How the host reaches the chips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HostPath {
    pub name: String,
    /// Write latency and its 1-sigma jitter (us), as the harnesses use them.
    pub latency_us: f64,
    pub jitter_us: f64,
    /// One configuration update frame (us), the sustained frame rate of
    /// one bus (per second) and the chips sharing that bus.
    pub frame_us: f64,
    pub frames_per_s: f64,
    pub chips_per_bus: f64,
    /// External converters for per-step inputs and for state save/restore.
    pub adc_read_us: f64,
    pub dac_rate_sps: f64,
    pub adc_rate_sps: f64,
    pub source: String,
}

impl HostPath {
    pub fn measured() -> Self {
        Self {
            name: "measured Pi.Ka path".into(),
            latency_us: sf::HOST_WRITE_LATENCY_US,
            jitter_us: 20.0,
            frame_us: 107.0,
            frames_per_s: 885.0,
            chips_per_bus: CHIPS_PER_PIKA * PIKAS_PER_PI,
            adc_read_us: 10.0,
            dac_rate_sps: 1.0e6,
            adc_rate_sps: 1.0e6,
            source: "write latency 25 us, update frames of 53-107 us (the worst is used) and 885 frames/s sustained by a local client (MEASURED, crowpi2, 5 Dec 2026); jitter 20 us 1-sigma (ASSUMED); one SPI bus shared by a stack of 8 HATs (32 chips, UNVERIFIED stack); external 1 MS/s DAC and ADC with a 10 us read (ASSUMED: the Pi.Ka has no ADC path)".into(),
        }
    }

    pub fn sequencer() -> Self {
        Self {
            name: "timed sequencer (ASSUMED)".into(),
            latency_us: 1.0,
            jitter_us: 0.05,
            frame_us: 5.0,
            frames_per_s: 1.0e5,
            chips_per_bus: 1.0,
            adc_read_us: 1.0,
            dac_rate_sps: 1.0e6,
            adc_rate_sps: 1.0e6,
            source: "an FPGA or MCU per chip that clocks DAC writes, ADC reads and update frames itself: 1 us latency, 50 ns jitter, 5 us per parameter update (the datasheet's 'a few us', AN309), 1e5 frames/s, 1 MS/s converters (all ASSUMED)".into(),
        }
    }
}

/// The device as a K x faster run sees it in biological time.
pub fn time_scaled(dev: &DeviceModel, k: f64) -> DeviceModel {
    let mut d = dev.clone();
    d.aclk_hz /= k;
    d.cab_clock_min_hz /= k;
    d.cab_clock_max_hz /= k;
    d.comparator_clock_max_hz /= k;
    d.integrator_leak_cout_hz /= k;
    d.integrator_leak_sigma_cout_hz /= k;
    d.noise_v_per_rthz *= k.sqrt();
    d.comparator_delay_extra_s *= k;
    d.autonull_s *= k;
    d.reconfig_param_s *= k;
    d.reconfig_full_s *= k;
    if k != 1.0 {
        d.name = format!("{} at K = {k}", dev.name);
    }
    d
}

/// Seeds, instances and threads for every harness run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RunOptions {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
}

/// Run one harness on a device and host timing; returns its report as JSON.
pub fn run_kernel(
    k: Kernel,
    bio: &AarnnBioParams,
    dev: &DeviceModel,
    o: RunOptions,
    latency_us: f64,
    jitter_us: f64,
) -> Result<Value> {
    let mut quiet = |_: &str| {};
    let (seed, device_seeds, threads) = (o.seed, o.device_seeds, o.threads);
    let v = match k {
        Kernel::SynapticFilter => serde_json::to_value(sf::run(
            bio,
            1.0,
            0.04,
            dev,
            &sf::SfExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
            },
            &mut quiet,
        )?),
        Kernel::NmdaGate => serde_json::to_value(kernel_nmda_gate::run(
            bio,
            1.0,
            0.04,
            dev,
            &kernel_nmda_gate::NgExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
            },
            &mut quiet,
        )?),
        Kernel::ActiveDendrite => serde_json::to_value(kernel_active_dendrite::run(
            bio,
            1.0,
            1.0,
            dev,
            &kernel_active_dendrite::AdExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
                ..Default::default()
            },
            &mut quiet,
        )?),
        Kernel::AdaptiveThreshold => serde_json::to_value(kernel_adaptive_threshold::run(
            bio,
            1.0,
            dev,
            &kernel_adaptive_threshold::AtExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
            },
            &mut quiet,
        )?),
        Kernel::Stp => serde_json::to_value(kernel_stp::run(
            bio,
            1.0,
            dev,
            &kernel_stp::StpExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
            },
            &mut quiet,
        )?),
        Kernel::Soma => serde_json::to_value(kernel_soma::run(
            bio,
            1.0,
            dev,
            &kernel_soma::SomaExperimentConfig {
                seed,
                device_seeds,
                threads,
                host_jitter_us: jitter_us,
                host_latency_us: latency_us,
                skip_biology: true,
            },
            &mut quiet,
        )?),
    };
    v.map_err(|e| AmesError::invalid(format!("report to JSON: {e}")))
}

fn walk<'a>(v: &'a Value, out: &mut Vec<(&'a str, &'a Value)>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                out.push((k.as_str(), x));
                walk(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                walk(x, out);
            }
        }
        _ => {}
    }
}

/// What the experiment needs from one harness candidate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CandidateView {
    pub name: String,
    pub functional_pass: usize,
    pub biological_pass: usize,
    /// Fastest CAB clock in the design at biological speed (Hz); 0 for a
    /// host-only design.
    pub f_max_hz: f64,
    /// Switched-capacitor states (sections and integrators).
    pub states: usize,
    pub opamps: u64,
    pub per_chip: u64,
    pub sars: u64,
    pub comparators: u64,
    pub host_writes_per_step: u64,
    pub host_reads_per_step: u64,
    /// Longest time constant in the design (ms).
    pub tau_max_ms: f64,
    /// The harness's first synthesis violation, if any.
    pub violation: Option<String>,
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

/// Read the candidates of a harness report.
pub fn candidates(report: &Value) -> Vec<CandidateView> {
    let Some(cs) = report.get("candidates").and_then(Value::as_array) else {
        return vec![];
    };
    cs.iter()
        .map(|c| {
            let mut kv = Vec::new();
            if let Some(d) = c.get("design") {
                walk(d, &mut kv);
            }
            let f_of = |key: &str| {
                kv.iter()
                    .filter(|(k, _)| *k == key)
                    .map(|(_, v)| num(v))
                    .fold(0.0, f64::max)
            };
            let sections = kv.iter().filter(|(k, _)| *k == "f_clk_hz").count();
            let soma_chip = kv.iter().any(|(k, _)| *k == "f_v_hz");
            let res = c.get("design").and_then(|d| d.get("resources"));
            let r_u = |key: &str| {
                res.and_then(|r| r.get(key))
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
            };
            let a = f_of("a_realised");
            let tau = f_of("tau_ms").max(if a > 0.0 { 1.0 / a } else { 0.0 });
            let pass = |key: &str| c.get(key).and_then(Value::as_u64).unwrap_or(0) as usize;
            CandidateView {
                name: c.get("name").and_then(Value::as_str).unwrap_or("").into(),
                functional_pass: pass("functional_pass"),
                biological_pass: pass("biological_pass"),
                f_max_hz: f_of("f_clk_hz").max(f_of("f_v_hz")),
                states: sections + if soma_chip { 2 } else { 0 },
                opamps: r_u("opamps"),
                per_chip: r_u("per_chip"),
                sars: r_u("sars"),
                comparators: r_u("comparators"),
                host_writes_per_step: r_u("host_writes_per_step"),
                host_reads_per_step: r_u("host_reads_per_step"),
                tau_max_ms: tau,
                violation: c
                    .get("design")
                    .and_then(|d| d.get("violations"))
                    .and_then(Value::as_array)
                    .and_then(|v| v.first())
                    .and_then(Value::as_str)
                    .map(str::to_string),
            }
        })
        .collect()
}

/// Which verdicts a design must pass on every held-out instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Criterion {
    /// Functional (against the harness's target) and biological.
    Both,
    /// The biological verdict, whatever the functional one says.
    Biological,
    /// The functional verdict, whatever the biological one says.
    Functional,
}

impl Criterion {
    pub const ALL: [Criterion; 3] = [
        Criterion::Both,
        Criterion::Biological,
        Criterion::Functional,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Both => "both verdicts",
            Self::Biological => "biological verdict only",
            Self::Functional => "functional verdict only",
        }
    }

    pub fn passes(self, o: &Outcome, n: usize) -> bool {
        o.limit.is_none()
            && match self {
                Self::Both => o.functional == n && o.biological == n,
                Self::Biological => o.biological == n,
                Self::Functional => o.functional == n,
            }
    }
}

/// Outcome of one on-chip candidate at one K.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub name: String,
    /// Held-out instances passing each verdict.
    pub functional: usize,
    pub biological: usize,
    /// A limit checked here, not in the harness, that the design breaks.
    pub limit: Option<String>,
    /// "both verdicts", "functional only", "biological only", or why it
    /// fails.
    pub result: String,
}

/// One kernel at one K on one host path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KPoint {
    pub k: f64,
    pub n: usize,
    /// Every on-chip candidate, in the harness's order.
    pub outcomes: Vec<Outcome>,
}

impl KPoint {
    /// The first on-chip candidate (harness order) meeting a criterion.
    pub fn first(&self, c: Criterion) -> Option<&Outcome> {
        self.outcomes.iter().find(|o| c.passes(o, self.n))
    }
}

/// Limits the harnesses do not model, at K x speed.
pub fn limit_check(c: &CandidateView, k: f64, host: &HostPath) -> Option<String> {
    if let Some(v) = &c.violation {
        return Some(format!("synthesis: {v}"));
    }
    if c.sars > 0 && c.f_max_hz * k > SAR_RATE_SPS {
        return Some(format!(
            "SAR conversion: {:.0} conversions/s needed, {SAR_RATE_SPS:.0} ASSUMED",
            c.f_max_hz * k
        ));
    }
    let w = c.host_writes_per_step as f64 * 1000.0 * k;
    if w > host.dac_rate_sps {
        return Some(format!("input DAC: {w:.0} samples/s needed"));
    }
    let r = c.host_reads_per_step as f64 * 1000.0 * k;
    if r > host.adc_rate_sps {
        return Some(format!("readout ADC: {r:.0} samples/s needed"));
    }
    None
}

/// Evaluate a harness report at K: every on-chip candidate's verdicts and
/// the limits checked here. Host-only candidates are left out.
pub fn k_point(report: &Value, k: f64, n: usize, host: &HostPath) -> KPoint {
    let outcomes = candidates(report)
        .iter()
        .filter(|c| c.f_max_hz > 0.0)
        .map(|c| {
            let limit = limit_check(c, k, host);
            let (f, b) = (c.functional_pass, c.biological_pass);
            let result = match (&limit, f == n, b == n) {
                (Some(why), _, _) => why.clone(),
                (None, true, true) => "both verdicts".into(),
                (None, true, false) => format!("functional only (biological {b}/{n})"),
                (None, false, true) => format!("biological only (functional {f}/{n})"),
                (None, false, false) => {
                    format!("verdicts: functional {f}/{n}, biological {b}/{n}")
                }
            };
            Outcome {
                name: c.name.clone(),
                functional: f,
                biological: b,
                limit,
                result,
            }
        })
        .collect();
    KPoint { k, n, outcomes }
}

/// The acceleration sweep for one criterion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerdictSweep {
    pub criterion: Criterion,
    /// Largest K (from 1, doubling, unbroken) with an on-chip design
    /// meeting the criterion; 0 if none does at K = 1.
    pub k_max: f64,
    /// That design (the harness's first passing one at K max) and its
    /// resources.
    pub design: Option<String>,
    pub view: Option<CandidateView>,
    /// What fails at the next K up.
    pub binding: String,
}

/// A kernel's acceleration sweep on one host path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelSweep {
    pub kernel: Kernel,
    pub host: String,
    pub points: Vec<KPoint>,
    /// One per [`Criterion::ALL`], in that order.
    pub verdicts: Vec<VerdictSweep>,
    /// The criterion ablated: both verdicts if a design meets them, else
    /// the biological verdict alone; none if neither is met at K = 1.
    pub ablated: Option<Criterion>,
    /// Ablations at the first K that design fails: the factors that, kept
    /// at the last passing K, let it meet the criterion again (empty if
    /// none alone does, or if a converter limit binds).
    pub binding_factors: Vec<Factor>,
    pub ablations: Vec<Ablation>,
}

impl KernelSweep {
    pub fn verdict(&self, c: Criterion) -> &VerdictSweep {
        self.verdicts
            .iter()
            .find(|v| v.criterion == c)
            .expect("one sweep per criterion")
    }

    /// The design used downstream: both verdicts if any, else the
    /// biological verdict alone; with `functional`, else the functional one.
    pub fn primary(&self, functional: bool) -> Option<&VerdictSweep> {
        let order: &[Criterion] = if functional {
            &Criterion::ALL
        } else {
            &[Criterion::Both, Criterion::Biological]
        };
        order
            .iter()
            .map(|&c| self.verdict(c))
            .find(|v| v.k_max > 0.0 && v.view.is_some())
    }
}

/// What the time-scaled device changes, grouped for the ablations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Factor {
    /// The 16 MHz master clock and its divider lattice, the CAB clock floor
    /// and ceiling.
    ClockLattice,
    /// The comparator's clock limit and extra delay.
    Comparator,
    /// The integrator leak and its spread.
    Leak,
    /// The noise density.
    Noise,
    /// Host write latency and jitter, auto-null and reconfiguration times.
    HostTiming,
}

impl Factor {
    pub const ALL: [Factor; 5] = [
        Factor::ClockLattice,
        Factor::Comparator,
        Factor::Leak,
        Factor::Noise,
        Factor::HostTiming,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::ClockLattice => "clock lattice",
            Self::Comparator => "comparator",
            Self::Leak => "leak",
            Self::Noise => "noise",
            Self::HostTiming => "host latency and jitter",
        }
    }
}

/// The device at K with one factor kept at `k_keep`; host latency and
/// jitter (us) to use with it.
pub fn time_scaled_except(
    dev: &DeviceModel,
    host: &HostPath,
    k: f64,
    keep: Factor,
    k_keep: f64,
) -> (DeviceModel, f64, f64) {
    let mut d = time_scaled(dev, k);
    let a = time_scaled(dev, k_keep);
    let (mut lat, mut jit) = (host.latency_us * k, host.jitter_us * k);
    match keep {
        Factor::ClockLattice => {
            d.aclk_hz = a.aclk_hz;
            d.cab_clock_min_hz = a.cab_clock_min_hz;
            d.cab_clock_max_hz = a.cab_clock_max_hz;
        }
        Factor::Comparator => {
            d.comparator_clock_max_hz = a.comparator_clock_max_hz;
            d.comparator_delay_extra_s = a.comparator_delay_extra_s;
        }
        Factor::Leak => {
            d.integrator_leak_cout_hz = a.integrator_leak_cout_hz;
            d.integrator_leak_sigma_cout_hz = a.integrator_leak_sigma_cout_hz;
        }
        Factor::Noise => d.noise_v_per_rthz = a.noise_v_per_rthz,
        Factor::HostTiming => {
            d.autonull_s = a.autonull_s;
            d.reconfig_param_s = a.reconfig_param_s;
            d.reconfig_full_s = a.reconfig_full_s;
            (lat, jit) = (host.latency_us * k_keep, host.jitter_us * k_keep);
        }
    }
    (d, lat, jit)
}

/// One ablation: the design at K with one factor kept at the last passing K.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ablation {
    pub factor: Factor,
    pub result: String,
}

fn why_fails(p: &KPoint, design: Option<&str>) -> String {
    let named = design.and_then(|d| p.outcomes.iter().find(|o| o.name == d));
    match named.or_else(|| p.outcomes.first()) {
        Some(o) => format!("K = {}: {}: {}", p.k, o.name, o.result),
        None => format!("K = {}: no on-chip design", p.k),
    }
}

/// Sweep K = 1, 2, 4, ... up to `k_max` until no on-chip design meets any
/// criterion, then ablate the primary design at the first K it fails.
#[allow(clippy::too_many_arguments)]
pub fn sweep(
    kernel: Kernel,
    bio: &AarnnBioParams,
    dev: &DeviceModel,
    host: &HostPath,
    o: RunOptions,
    k_max: f64,
    log: &mut dyn FnMut(&str),
) -> Result<KernelSweep> {
    let n = o.device_seeds;
    let mut points: Vec<KPoint> = Vec::new();
    let mut verdicts: Vec<VerdictSweep> = Criterion::ALL
        .into_iter()
        .map(|criterion| VerdictSweep {
            criterion,
            k_max: 0.0,
            design: None,
            view: None,
            binding: String::new(),
        })
        .collect();
    let mut open = [true; 3];
    let mut k = 1.0;
    while k <= k_max {
        let rep = run_kernel(
            kernel,
            bio,
            &time_scaled(dev, k),
            o,
            host.latency_us * k,
            host.jitter_us * k,
        )?;
        let views = candidates(&rep);
        let p = k_point(&rep, k, n, host);
        log(&format!(
            "{} on the {} at K = {k}: {}",
            kernel.name(),
            host.name,
            Criterion::ALL
                .map(|c| format!(
                    "{}: {}",
                    c.name(),
                    p.first(c).map_or("none", |x| x.name.as_str())
                ))
                .join("; ")
        ));
        for (i, v) in verdicts.iter_mut().enumerate() {
            if !open[i] {
                continue;
            }
            match p.first(v.criterion) {
                Some(x) => {
                    v.k_max = k;
                    v.design = Some(x.name.clone());
                    v.view = views.iter().find(|c| c.name == x.name).cloned();
                }
                None => {
                    v.binding = why_fails(&p, v.design.as_deref());
                    open[i] = false;
                }
            }
        }
        points.push(p);
        if !open.iter().any(|&x| x) {
            break;
        }
        k *= 2.0;
    }
    let top = format!("K = {k_max} reached (the sweep's limit)");
    for (i, v) in verdicts.iter_mut().enumerate() {
        if open[i] {
            v.binding.clone_from(&top);
        }
    }
    // Ablate the primary design at the first K it fails, unless a
    // converter limit (checked here, not in the harness) names the cause.
    let ablated = [Criterion::Both, Criterion::Biological]
        .into_iter()
        .find(|&c| verdicts.iter().any(|v| v.criterion == c && v.k_max > 0.0));
    let (mut factors, mut ablations) = (Vec::new(), Vec::new());
    if let Some(crit) = ablated {
        let v = verdicts
            .iter()
            .find(|v| v.criterion == crit)
            .expect("criterion");
        let (kb, k_fail) = (v.k_max, 2.0 * v.k_max);
        let design = v.design.clone().unwrap_or_default();
        let failed = points
            .iter()
            .find(|p| p.k == k_fail)
            .and_then(|p| p.outcomes.iter().find(|x| x.name == design));
        if let Some(f) = failed {
            let converter = f.limit.as_deref().is_some_and(|l| {
                ["SAR conversion", "input DAC", "readout ADC"]
                    .iter()
                    .any(|c| l.starts_with(c))
            });
            if !converter {
                for factor in Factor::ALL {
                    let (dv, lat, jit) = time_scaled_except(dev, host, k_fail, factor, kb);
                    let rep = run_kernel(kernel, bio, &dv, o, lat, jit)?;
                    let p = k_point(&rep, k_fail, n, host);
                    let x = p.outcomes.iter().find(|x| x.name == design);
                    let result = x.map_or("design missing".into(), |x| x.result.clone());
                    log(&format!(
                        "{} at K = {k_fail} with the {} kept at K = {kb}: {result}",
                        kernel.name(),
                        factor.name()
                    ));
                    if x.is_some_and(|x| crit.passes(x, n)) {
                        factors.push(factor);
                    }
                    ablations.push(Ablation { factor, result });
                }
            }
        }
    }
    Ok(KernelSweep {
        kernel,
        host: host.name.clone(),
        points,
        verdicts,
        ablated,
        binding_factors: factors,
        ablations,
    })
}

// ---------------------------------------------------------------- multiplexing

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Swap {
    /// Read each state (output cell + external ADC), restore by switching
    /// the section to a fast tracking configuration, driving the value
    /// through the input DAC and switching back (two update frames).
    DriveToState,
    /// Read, reset the integrator (one frame) and re-integrate from zero:
    /// the host drives the saved value at the input until the section has
    /// settled to half an 8-bit LSB, ln(512) of the longest time constants
    /// at K x speed.
    ResetReintegrate,
    /// Keep each waiting instance's states on spare op-amps (held sections
    /// or sample-and-holds) and reroute (one frame per swap).
    HeldSections,
}

impl Swap {
    pub const ALL: [Swap; 3] = [
        Swap::DriveToState,
        Swap::ResetReintegrate,
        Swap::HeldSections,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::DriveToState => "drive to state",
            Self::ResetReintegrate => "reset and re-integrate",
            Self::HeldSections => "held sections",
        }
    }
}

/// Time constants a reset-and-re-integrate restore waits: the section's
/// step response settles to half an 8-bit LSB.
pub fn restore_taus() -> f64 {
    512f64.ln()
}

/// What one save-and-restore does to a state, per swap: a gain error
/// (relative), an offset (fraction of full scale) and a random error (1
/// sigma, fraction of full scale). Full scale is half the rail, as in the
/// harnesses' simulators.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SwapError {
    pub gain: f64,
    pub offset_fs: f64,
    pub sigma_fs: f64,
}

/// Per-swap errors (ASSUMED models, see the assumptions list).
///
/// - Drive to state and reset-and-re-integrate pass the state through the
///   host: an output cell, the external ADC, the host and the input DAC.
///   The host calibrates the chain's gain and offset at startup (residual
///   gain [`SWAP_GAIN_CAL`], residual offset half a converter LSB); each
///   swap adds the ADC's and DAC's quantisation and the read's noise over
///   the ADC's bandwidth.
/// - Held sections move the state between op-amps through two capacitor
///   transfers, out of the host's reach: each transfer's capacitor-ratio
///   mismatch and auto-nulled offset stay in the state, and each adds the
///   op-amp noise over the fastest CAB clock's band.
pub fn swap_error(strategy: Swap, dev: &DeviceModel, host: &HostPath) -> SwapError {
    let fs = dev.rail_v / 2.0;
    let lsb = 2.0 / 2f64.powi(SWAP_CONVERTER_BITS);
    let q = lsb / 12f64.sqrt();
    match strategy {
        Swap::DriveToState | Swap::ResetReintegrate => {
            let read = dev.noise_v_per_rthz * (host.adc_rate_sps / 2.0).sqrt() / fs;
            SwapError {
                gain: SWAP_GAIN_CAL,
                offset_fs: lsb / 2.0,
                sigma_fs: (2.0 * q * q + read * read).sqrt(),
            }
        }
        Swap::HeldSections => {
            let tick = dev.noise_v_per_rthz * (dev.cab_clock_max_hz / 2.0).sqrt() / fs;
            SwapError {
                gain: 2.0 * dev.cap_ratio_sigma,
                offset_fs: 2.0 * AUTONULLED_OFFSET_V / fs,
                sigma_fs: 2f64.sqrt() * tick,
            }
        }
    }
}

/// A state with time constant `tau_ms` swapped once per `t_seg_ms`
/// segment: the effective time constant's relative error, and the state's
/// accumulated error (offset bias plus 1-sigma random walk, fraction of
/// full scale). Between swaps the state decays by d = exp(-T_seg / tau);
/// each swap multiplies it by (1 + gain), adds the offset and the random
/// error. A state whose gain error outruns its decay never settles
/// (infinite errors).
pub fn swap_budget(e: &SwapError, tau_ms: f64, t_seg_ms: f64) -> (f64, f64) {
    let d = (-t_seg_ms / tau_ms.max(1e-9)).exp();
    let g = d * (1.0 + e.gain);
    if g >= 1.0 {
        return (f64::INFINITY, f64::INFINITY);
    }
    let tau_err = (-t_seg_ms / g.ln()) / tau_ms - 1.0;
    let state = e.offset_fs / (1.0 - g) + e.sigma_fs / (1.0 - g * g).sqrt();
    (tau_err.abs(), state)
}

/// Virtual instances one chip serves with one strategy.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MPoint {
    pub t_seg_ms: f64,
    pub strategy: Swap,
    /// Virtual instances per active instance that time, update frames and
    /// spare op-amps allow (1: no multiplexing).
    pub m_timing: u64,
    /// Effective time-constant error and accumulated state error that
    /// swapping once per segment adds to the slowest state (PROPOSED
    /// budget: [`SWAP_TAU_BUDGET`], [`SWAP_STATE_BUDGET`]).
    /// None: unbounded (the gain error outruns the decay).
    pub swap_tau_err: Option<f64>,
    pub swap_state_err: Option<f64>,
    /// M once the swap budget is applied: `m_timing` if the budget holds,
    /// else 1.
    pub m: u64,
    /// Instances one chip serves (packing x M, or packing + held).
    pub per_chip: u64,
    /// Swap time per instance (us) and what bounds M.
    pub swap_us: f64,
    pub bound: String,
    /// Added latency (ms): an instance's inputs for a segment are needed
    /// before its burst and its outputs exist only after it.
    pub added_latency_ms: f64,
    /// The segment exceeds the loop delay: neurons talking within one
    /// segment lose causality (not biomimicry for recurrent circuits).
    pub breaks_loop: bool,
}

/// What one design needs to be multiplexed.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MuxDesign {
    pub k: f64,
    pub states: usize,
    pub tau_max_ms: f64,
    pub opamps: u64,
    pub per_chip: u64,
}

/// M for one strategy. The `per_chip` active instances on a chip run their
/// bursts (T_seg / K each) in parallel; their swaps share the chip's ADC
/// and bus, so they run in series; the bus's frames are shared by
/// `chips_per_bus` chips. M is then cut to 1 if swapping breaks the
/// PROPOSED swap budget on the design's slowest state.
pub fn multiplex(
    strategy: Swap,
    t_seg_ms: f64,
    d: &MuxDesign,
    dev: &DeviceModel,
    host: &HostPath,
) -> MPoint {
    let n = d.states.max(1) as f64;
    let active = d.per_chip.max(1) as f64;
    let (swap_us, frames) = match strategy {
        Swap::DriveToState => (
            n * (host.adc_read_us + 2.0 * host.frame_us + 1e6 / host.dac_rate_sps + 2.0),
            2.0 * n,
        ),
        Swap::ResetReintegrate => (
            n * (host.adc_read_us + host.frame_us)
                + restore_taus() * d.tau_max_ms * 1000.0 / d.k.max(1.0),
            n,
        ),
        Swap::HeldSections => (host.frame_us, 1.0),
    };
    let seg_us = t_seg_ms * 1000.0;
    let burst_us = seg_us / d.k.max(1.0);
    let m_time = (seg_us / (burst_us + active * swap_us)).floor();
    let frames_per_chip = host.frames_per_s / host.chips_per_bus.max(1.0) * t_seg_ms / 1000.0;
    let m_frames = (frames_per_chip / (active * frames)).floor();
    let spare = u64::from(dev.opamps).saturating_sub(d.opamps * d.per_chip.max(1));
    let held = spare / d.states.max(1) as u64;
    let m_held = if strategy == Swap::HeldSections {
        (1.0 + held as f64 / active).floor()
    } else {
        f64::INFINITY
    };
    let m_t = m_time.min(m_frames).min(m_held);
    let mut bound = if m_t <= 1.0 && m_frames < 1.0 {
        format!(
            "update frames: {:.2} per chip per segment ({:.0}/s on a bus of {:.0} chips)",
            frames_per_chip, host.frames_per_s, host.chips_per_bus
        )
    } else if m_t == m_held {
        format!("spare op-amps hold {held} waiting instance(s)")
    } else if m_t == m_frames {
        format!(
            "update frames ({:.0}/s on a bus of {:.0} chips)",
            host.frames_per_s, host.chips_per_bus
        )
    } else {
        "time: bursts plus swaps fill the segment".to_string()
    };
    let m_timing = m_t.max(1.0) as u64;
    let (tau_err, state_err) = swap_budget(
        &swap_error(strategy, dev, host),
        d.tau_max_ms.max(t_seg_ms),
        t_seg_ms,
    );
    let within = tau_err <= SWAP_TAU_BUDGET && state_err <= SWAP_STATE_BUDGET;
    let m = if within { m_timing } else { 1 };
    if m_timing > 1 && !within {
        bound = format!(
            "swap error: tau {:.2} %, state {:.2} % of full scale per {t_seg_ms} ms segment (timing alone allows M {m_timing})",
            100.0 * tau_err,
            100.0 * state_err
        );
    }
    let per_chip = if strategy == Swap::HeldSections {
        d.per_chip.max(1)
            + if m > 1 {
                held.min((m - 1) * d.per_chip.max(1))
            } else {
                0
            }
    } else {
        d.per_chip.max(1) * m
    };
    MPoint {
        t_seg_ms,
        strategy,
        m_timing,
        swap_tau_err: tau_err.is_finite().then_some(tau_err),
        swap_state_err: state_err.is_finite().then_some(state_err),
        m,
        per_chip,
        swap_us,
        bound,
        added_latency_ms: if m > 1 { t_seg_ms } else { 0.0 },
        breaks_loop: m > 1 && t_seg_ms > LOOP_DELAY_MS,
    }
}

/// The strategy serving the most instances per chip at one T_seg.
pub fn best_mux(t_seg_ms: f64, d: &MuxDesign, dev: &DeviceModel, host: &HostPath) -> MPoint {
    Swap::ALL
        .into_iter()
        .map(|s| multiplex(s, t_seg_ms, d, dev, host))
        .reduce(|a, p| if a.per_chip >= p.per_chip { a } else { p })
        .expect("three strategies")
}

/// A stateless stage (the TransferFunction LUT, a Multiplier, a
/// comparator) shared by many instances: no state to swap, so each
/// evaluation costs one input write, one conversion and one output read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatelessMux {
    pub host: String,
    /// Evaluations one stage serves per 1 ms engine step.
    pub per_step: f64,
    pub bound: String,
}

pub fn stateless_mux(host: &HostPath) -> StatelessMux {
    let read_rate = host.adc_rate_sps.min(1e6 / host.adc_read_us.max(1e-9));
    let rates = [
        (SAR_RATE_SPS, "the SAR (ASSUMED 1 MS/s)"),
        (host.dac_rate_sps, "the input DAC"),
        (read_rate, "the output read"),
    ];
    let (rate, what) = rates
        .into_iter()
        .reduce(|a, b| if b.0 < a.0 { b } else { a })
        .expect("three rates");
    StatelessMux {
        host: host.name.clone(),
        per_step: (rate / 1000.0).floor(),
        bound: what.into(),
    }
}

// ---------------------------------------------------------------- scale-up

/// One kernel at human scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScaleRow {
    pub kernel: Kernel,
    /// Design used (both verdicts, else the biological verdict alone), or
    /// none: the kernel stays on the host.
    pub design: Option<String>,
    pub criterion: Criterion,
    pub opamps: u64,
    /// Instances per chip by packing alone (K = 1, M = 1).
    pub packed_per_chip: u64,
    pub k: f64,
    pub strategy: Option<Swap>,
    pub m: u64,
    /// Instances per chip with acceleration and multiplexing.
    pub per_chip: u64,
    /// Chips with one instance per chip (the baseline), by packing alone,
    /// and with acceleration and multiplexing; power for each.
    pub chips_baseline: f64,
    pub chips_packed: f64,
    pub chips: f64,
    pub watts_baseline: f64,
    pub watts_packed: f64,
    pub watts: f64,
    /// Converter samples per second (per-step inputs and outputs), which
    /// neither K nor M reduces.
    pub io_samples_per_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScaleUp {
    pub host: String,
    pub t_seg_ms: f64,
    pub rows: Vec<ScaleRow>,
    pub chips_baseline: f64,
    pub chips_packed: f64,
    pub chips: f64,
    pub watts_baseline: f64,
    pub watts_packed: f64,
    pub watts: f64,
    pub io_samples_per_s: f64,
    /// Converters at the host path's rates.
    pub converters: f64,
    pub pikas: f64,
    pub pis: f64,
    pub cost_usd: f64,
    /// Neurons (with every on-chip kernel) one Pi.Ka and one stacked Pi
    /// hold.
    pub neurons_per_pika: f64,
    pub neurons_per_pi: f64,
    /// Kernels that stay on the host (no on-chip design passing the
    /// biological verdict).
    pub host_kernels: Vec<Kernel>,
    /// Short-term plasticity kept per synapse, as each terminal keeps its
    /// own release state in biology (the engine keeps it per presynaptic
    /// neuron): (synapses, chips by packing, chips with K and M).
    pub stp_per_synapse: Vec<(f64, f64, f64)>,
}

fn chip_watts(dev: &DeviceModel, opamps_used: f64) -> f64 {
    (dev.supply_v
        * (dev.idd_base_ma + dev.idd_per_opamp_ma * opamps_used.min(f64::from(dev.opamps)))
        / 1000.0)
        .min(dev.p_max_w)
}

/// Chips, power and I/O for [`HUMAN_NEURONS`] with one instance of each
/// on-chip kernel per neuron.
pub fn scale_up(
    sweeps: &[KernelSweep],
    host: &HostPath,
    t_seg_ms: f64,
    dev: &DeviceModel,
) -> ScaleUp {
    let mut rows = Vec::new();
    let mut host_kernels = Vec::new();
    let mut stp_per_synapse = Vec::new();
    for sw in sweeps.iter().filter(|s| s.host == host.name) {
        let Some((v, c)) = sw
            .primary(false)
            .and_then(|v| v.view.as_ref().map(|c| (v, c)))
        else {
            host_kernels.push(sw.kernel);
            continue;
        };
        let md = MuxDesign {
            k: v.k_max.max(1.0),
            states: c.states.max(1),
            tau_max_ms: c.tau_max_ms,
            opamps: c.opamps,
            per_chip: c.per_chip.max(1),
        };
        let p = best_mux(t_seg_ms, &md, dev, host);
        let packed = c.per_chip.max(1);
        let chips = HUMAN_NEURONS / p.per_chip as f64;
        if sw.kernel == Kernel::Stp {
            stp_per_synapse = HUMAN_SYNAPSES
                .iter()
                .map(|&s| (s, s / packed as f64, s / p.per_chip as f64))
                .collect();
        }
        let used = (c.opamps * packed) as f64
            + if p.strategy == Swap::HeldSections && p.m > 1 {
                (p.per_chip - packed) as f64 * c.states as f64
            } else {
                0.0
            };
        rows.push(ScaleRow {
            kernel: sw.kernel,
            design: Some(c.name.clone()),
            criterion: v.criterion,
            opamps: c.opamps,
            packed_per_chip: packed,
            k: md.k,
            strategy: (p.m > 1).then_some(p.strategy),
            m: p.m,
            per_chip: p.per_chip,
            chips_baseline: HUMAN_NEURONS,
            chips_packed: HUMAN_NEURONS / packed as f64,
            chips,
            watts_baseline: HUMAN_NEURONS * chip_watts(dev, c.opamps as f64),
            watts_packed: HUMAN_NEURONS / packed as f64
                * chip_watts(dev, (c.opamps * packed) as f64),
            watts: chips * chip_watts(dev, used),
            io_samples_per_s: (c.host_writes_per_step + c.host_reads_per_step) as f64
                * 1000.0
                * HUMAN_NEURONS,
        });
    }
    let chips: f64 = rows.iter().map(|r| r.chips).sum();
    let chips_packed: f64 = rows.iter().map(|r| r.chips_packed).sum();
    let io: f64 = rows.iter().map(|r| r.io_samples_per_s).sum();
    let per_neuron: f64 = rows.iter().map(|r| 1.0 / r.per_chip as f64).sum();
    let per_pika = if per_neuron > 0.0 {
        CHIPS_PER_PIKA / per_neuron
    } else {
        0.0
    };
    ScaleUp {
        host: host.name.clone(),
        t_seg_ms,
        chips_baseline: rows.iter().map(|r| r.chips_baseline).sum(),
        chips_packed,
        chips,
        watts_baseline: rows.iter().map(|r| r.watts_baseline).sum(),
        watts_packed: rows.iter().map(|r| r.watts_packed).sum(),
        watts: rows.iter().map(|r| r.watts).sum(),
        io_samples_per_s: io,
        converters: io / host.dac_rate_sps.min(host.adc_rate_sps),
        pikas: chips / CHIPS_PER_PIKA,
        pis: chips / CHIPS_PER_PIKA / PIKAS_PER_PI,
        cost_usd: chips / CHIPS_PER_PIKA * PIKA_USD,
        neurons_per_pika: per_pika.floor(),
        neurons_per_pi: (per_pika * PIKAS_PER_PI).floor(),
        host_kernels,
        stp_per_synapse,
        rows,
    }
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TmExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub kernels: Vec<Kernel>,
    pub k_max: f64,
}

impl Default for TmExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            kernels: Kernel::ALL.to_vec(),
            k_max: K_MAX,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KernelMultiplex {
    pub kernel: Kernel,
    pub host: String,
    pub design: MuxDesign,
    /// The verdicts the design passes at this K: both, else the
    /// biological alone, else (no biological design) the functional alone.
    pub criterion: Criterion,
    pub points: Vec<MPoint>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TmReport {
    pub schema: u32,
    pub status: String,
    pub device: String,
    pub hosts: Vec<HostPath>,
    pub sweeps: Vec<KernelSweep>,
    pub multiplex: Vec<KernelMultiplex>,
    /// A stateless stage shared by many instances, per host path.
    pub stateless: Vec<StatelessMux>,
    /// Scale-up per host at T_seg = the loop delay and at 10 ms.
    pub scale: Vec<ScaleUp>,
    /// Synaptic events per second the host must add up (digital):
    /// (synapses, mean rate in Hz, events per second).
    pub synaptic_events: Vec<(f64, f64, f64)>,
    pub assumptions: Vec<String>,
}

pub fn run(
    bio: &AarnnBioParams,
    dev: &DeviceModel,
    cfg: &TmExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<TmReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    if cfg.kernels.is_empty() {
        return Err(AmesError::invalid("no kernels"));
    }
    if !(cfg.k_max >= 1.0 && cfg.k_max <= 65536.0) {
        return Err(AmesError::invalid("k_max outside 1..=65536"));
    }
    let o = RunOptions {
        seed: cfg.seed,
        device_seeds: cfg.device_seeds,
        threads: cfg.threads,
    };
    let hosts = vec![HostPath::measured(), HostPath::sequencer()];
    let mut sweeps = Vec::new();
    for h in &hosts {
        for &k in &cfg.kernels {
            log(&format!("sweeping {} on the {}", k.name(), h.name));
            sweeps.push(sweep(k, bio, dev, h, o, cfg.k_max, log)?);
        }
    }
    Ok(analyse(dev, hosts, sweeps))
}

/// Everything after the sweeps: multiplexing, stateless stages, scale-up
/// and the report (cheap; `--from-report` reruns it on saved sweeps).
pub fn analyse(dev: &DeviceModel, hosts: Vec<HostPath>, sweeps: Vec<KernelSweep>) -> TmReport {
    let mut multiplex_out = Vec::new();
    for h in &hosts {
        for sw in sweeps.iter().filter(|s| s.host == h.name) {
            let Some((v, c)) = sw
                .primary(true)
                .and_then(|v| v.view.as_ref().map(|c| (v, c)))
            else {
                continue;
            };
            let md = MuxDesign {
                k: v.k_max.max(1.0),
                states: c.states.max(1),
                tau_max_ms: c.tau_max_ms,
                opamps: c.opamps,
                per_chip: c.per_chip.max(1),
            };
            let points = T_SEGS_MS
                .iter()
                .flat_map(|&t| Swap::ALL.into_iter().map(move |s| (t, s)))
                .map(|(t, s)| multiplex(s, t, &md, dev, h))
                .collect();
            multiplex_out.push(KernelMultiplex {
                kernel: sw.kernel,
                host: h.name.clone(),
                design: md,
                criterion: v.criterion,
                points,
            });
        }
    }
    let mut scale = Vec::new();
    for h in &hosts {
        for t in [LOOP_DELAY_MS, 10.0] {
            scale.push(scale_up(&sweeps, h, t, dev));
        }
    }
    let synaptic_events = HUMAN_SYNAPSES
        .iter()
        .flat_map(|&s| MEAN_RATES_HZ.iter().map(move |&r| (s, r, s * r)))
        .collect();
    TmReport {
        schema: TM_SCHEMA,
        status: "SIMULATED".into(),
        device: dev.name.clone(),
        stateless: hosts.iter().map(stateless_mux).collect(),
        hosts,
        sweeps,
        multiplex: multiplex_out,
        scale,
        synaptic_events,
        assumptions: vec![
            "time-scaling equivalence: a K x faster run equals the biological-speed run on a device with frequency limits and the 16 MHz lattice divided by K, leak divided by K, noise density times sqrt(K), and comparator delay, host latency and jitter times K".into(),
            "binding factors: at the first K the biological design fails, the harness reruns with one factor at a time kept at the last passing K; a factor binds if that alone restores both verdicts on every instance".into(),
            format!("8-bit SAR conversion at most {SAR_RATE_SPS:.0} per second (ASSUMED)"),
            "op-amp settling within a tick at any clock up to the device's CAB maximum (4 MHz for most CAMs, datasheet)".into(),
            "state save needs an output cell and an external ADC per chip (the Pi.Ka exposes each chip to the Pi only through two digital lines); restore needs a tracking configuration of each section, and held sections need switched routing between op-amps (neither decoded)".into(),
            format!("swap errors (ASSUMED): drive to state and reset-and-re-integrate pass each state through {SWAP_CONVERTER_BITS}-bit ADC and DAC, with the chain's gain calibrated by the host to {SWAP_GAIN_CAL:e} and its offset to half an LSB, plus the read's noise over the ADC's band; held sections take two capacitor transfers per swap, each with 0.1 % ratio mismatch and a {:.0} uV auto-nulled offset the host cannot reach, uncorrected", AUTONULLED_OFFSET_V * 1e6),
            format!("swap budget (PROPOSED): at most {:.0} % error on the slowest state's effective time constant and {:.0} % of full scale on its value, one fifth of the harnesses' 5 % tolerances; the harness verdicts were not rerun with swap errors injected, so M > 1 is an estimate, not a verdict", SWAP_TAU_BUDGET * 100.0, SWAP_STATE_BUDGET * 100.0),
            format!("reset-and-re-integrate waits {:.2} time constants (settled to half an 8-bit LSB)", restore_taus()),
            "swaps on one chip run in series (one ADC, one bus); bursts of the chip's packed instances run in parallel".into(),
            "power: 3.3 V x (4.6 mA + 5.2 mA per op-amp in use), capped at 0.25 W per chip (datasheet fit), independent of the clock (op-amp bias dominates, ASSUMED)".into(),
            format!("Pi.Ka: {CHIPS_PER_PIKA} chips per HAT (VERIFIED), {PIKAS_PER_PI} HATs per Pi (UNVERIFIED), US${PIKA_USD} per HAT (SECONDARY)"),
            format!("neurons: {:.1}e9 +- {:.1}e9 (Azevedo et al. 2009); synapses 1e14-1e15 (ASSUMED range)", HUMAN_NEURONS / 1e9, HUMAN_NEURONS_SD / 1e9),
            "one instance of each kernel per neuron, as the engine keeps them (synaptic filter per neuron site, STP per presynaptic neuron); synapses are weights summed by the host; STP per synapse shown separately".into(),
            format!("temporal batching keeps causality only if a segment is no longer than the shortest delay between neurons that talk within it ({LOOP_DELAY_MS} ms: the engine's step)"),
        ],
    }
}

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

fn k_s(k: f64) -> String {
    if k == 0.0 {
        "none".into()
    } else {
        format!("{k}")
    }
}

fn pct(x: Option<f64>) -> String {
    x.map_or("unbounded".into(), |x| format!("{:.2} %", 100.0 * x))
}

fn best_at(km: &KernelMultiplex, t: f64) -> Option<&MPoint> {
    km.points
        .iter()
        .filter(|p| p.t_seg_ms == t)
        .reduce(|a, p| if a.per_chip >= p.per_chip { a } else { p })
}

pub fn summary(rep: &TmReport) -> String {
    let mut s = String::new();
    s.push_str("# Faster than biological speed and time-multiplexing (SIMULATED)\n\n");
    s.push_str(&format!(
        "Device: {}. Each kernel harness reruns unchanged on the time-scaled device for K = 1, 2, 4, ... (clocks K x faster, time constants K x shorter in real time). Verdicts are the harnesses' own (held-out, every device instance); every metric and verdict is PROPOSED. A design passing only the functional verdict is not biomimicry.\n\n",
        rep.device
    ));
    s.push_str("## Host paths\n\n");
    for h in &rep.hosts {
        s.push_str(&format!("- **{}**: {}\n", h.name, h.source));
    }
    s.push_str("\n## Acceleration per kernel\n\n");
    s.push_str("K max is the largest K (from 1, doubling, unbroken) at which an on-chip design meets the criterion on every held-out instance; the design is the harness's first passing one at K max. The binding factor comes from ablations at the next K: the factor that, kept at K max, alone restores the criterion.\n\n");
    s.push_str("| Kernel | Host path | K max, both verdicts | Design | What fails at the next K | Binding factor (ablation) |\n|---|---|---|---|---|---|\n");
    let factors = |sw: &KernelSweep| {
        if sw.ablations.is_empty() {
            "not ablated".to_string()
        } else if sw.binding_factors.is_empty() {
            "no single factor".to_string()
        } else {
            sw.binding_factors
                .iter()
                .map(|f| f.name())
                .collect::<Vec<_>>()
                .join(" or ")
        }
    };
    for sw in &rep.sweeps {
        let v = sw.verdict(Criterion::Both);
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            sw.kernel.name(),
            sw.host,
            k_s(v.k_max),
            v.design.as_deref().unwrap_or("none"),
            v.binding,
            if sw.ablated == Some(Criterion::Both) {
                factors(sw)
            } else {
                "not ablated".into()
            }
        ));
    }
    s.push_str("\nEach verdict alone (a design passing only the biological verdict follows the converged reference, not the engine; one passing only the functional verdict is not biomimicry):\n\n| Kernel | Host path | K max, biological | Design | What fails at the next K | Binding factor (ablation) | K max, functional | Design | What fails at the next K |\n|---|---|---|---|---|---|---|---|---|\n");
    for sw in &rep.sweeps {
        let (b, f) = (
            sw.verdict(Criterion::Biological),
            sw.verdict(Criterion::Functional),
        );
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            sw.kernel.name(),
            sw.host,
            k_s(b.k_max),
            b.design.as_deref().unwrap_or("none"),
            b.binding,
            if sw.ablated == Some(Criterion::Biological) {
                factors(sw)
            } else {
                "see both verdicts".into()
            },
            k_s(f.k_max),
            f.design.as_deref().unwrap_or("none"),
            f.binding
        ));
    }
    s.push_str("\nAblations (the ablated design at the next K, one factor kept at K max):\n\n| Kernel | Host path | Criterion | Factor kept | Result |\n|---|---|---|---|---|\n");
    for sw in &rep.sweeps {
        for a in &sw.ablations {
            s.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                sw.kernel.name(),
                sw.host,
                sw.ablated.map_or("", Criterion::name),
                a.factor.name(),
                a.result
            ));
        }
    }
    s.push_str("\n## Multiplexing\n\n");
    s.push_str(&format!("Instances one chip serves with the best strategy per segment length, at the kernel's K max, for the design passing both verdicts, else the biological verdict alone, else (marked) the functional verdict alone. M counts only if swapping once per segment keeps the slowest state within the PROPOSED swap budget ({:.0} % on its time constant, {:.0} % of full scale on its value); where the budget cuts M to 1, the M timing alone would allow is given. Segments longer than the loop delay break causality between neurons in the same batch (marked †).\n\n", SWAP_TAU_BUDGET * 100.0, SWAP_STATE_BUDGET * 100.0));
    for h in &rep.hosts {
        s.push_str(&format!(
            "**{}**\n\n| Kernel | K | States | Slowest tau (ms) | Packed per chip |",
            h.name
        ));
        for t in T_SEGS_MS {
            s.push_str(&format!(" T_seg {t} ms |"));
        }
        s.push_str("\n|---|---|---|---|---|");
        s.push_str(&"---|".repeat(T_SEGS_MS.len()));
        s.push('\n');
        for km in rep.multiplex.iter().filter(|m| m.host == h.name) {
            s.push_str(&format!(
                "| {}{} | {} | {} | {} | {} |",
                km.kernel.name(),
                match km.criterion {
                    Criterion::Both => "",
                    Criterion::Biological => " (biological verdict only)",
                    Criterion::Functional => " (functional verdict only)",
                },
                km.design.k,
                km.design.states,
                sci(km.design.tau_max_ms),
                km.design.per_chip
            ));
            for t in T_SEGS_MS {
                let timing = km
                    .points
                    .iter()
                    .filter(|p| p.t_seg_ms == t)
                    .map(|p| p.m_timing)
                    .max()
                    .unwrap_or(1);
                match best_at(km, t) {
                    Some(p) if p.m > 1 => s.push_str(&format!(
                        " {} ({}, M {}){} |",
                        p.per_chip,
                        p.strategy.name(),
                        p.m,
                        if p.breaks_loop { " †" } else { "" }
                    )),
                    Some(p) if timing > 1 => {
                        s.push_str(&format!(" {} (M 1; timing alone M {timing}) |", p.per_chip))
                    }
                    Some(p) => s.push_str(&format!(" {} (M 1) |", p.per_chip)),
                    None => s.push_str(" n/a |"),
                }
            }
            s.push('\n');
        }
        s.push('\n');
    }
    s.push_str("Per strategy at T_seg = 1 ms and 10 ms: M (M from timing alone; swap time; swap error on the time constant and on the state; what bounds M):\n\n| Kernel | Host path | T_seg (ms) | Drive to state | Reset and re-integrate | Held sections |\n|---|---|---|---|---|---|\n");
    for km in &rep.multiplex {
        for t in [1.0, 10.0] {
            let cell = |sw: Swap| {
                km.points
                    .iter()
                    .find(|p| p.t_seg_ms == t && p.strategy == sw)
                    .map_or("n/a".into(), |p| {
                        format!(
                            "{} ({}; {} us; {}, {}; {})",
                            p.m,
                            p.m_timing,
                            sci(p.swap_us),
                            pct(p.swap_tau_err),
                            pct(p.swap_state_err),
                            p.bound
                        )
                    })
            };
            s.push_str(&format!(
                "| {} | {} | {t} | {} | {} | {} |\n",
                km.kernel.name(),
                km.host,
                cell(Swap::DriveToState),
                cell(Swap::ResetReintegrate),
                cell(Swap::HeldSections)
            ));
        }
    }
    s.push_str(&format!("\nRound-trip gain error a swap may leave and still keep the slowest state's time constant within {:.0} % (about budget x T_seg / tau), against {SWAP_GAIN_CAL:e} assumed for a host-calibrated chain and 2 x 0.1 % for held sections:\n\n| Kernel | Slowest tau (ms) | T_seg 1 ms | T_seg 10 ms |\n|---|---|---|---|\n", SWAP_TAU_BUDGET * 100.0));
    let mut seen = Vec::new();
    for km in &rep.multiplex {
        if seen.contains(&km.kernel) {
            continue;
        }
        seen.push(km.kernel);
        let tau = km.design.tau_max_ms;
        let allowed = |t: f64| {
            let tau = tau.max(t);
            // Solve |T / (T / tau - ln(1 + g)) / tau - 1| = budget for g.
            let x = t / tau;
            let g = (x - x / (1.0 + SWAP_TAU_BUDGET)).exp_m1();
            sci(g)
        };
        s.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            km.kernel.name(),
            sci(tau),
            allowed(1.0),
            allowed(10.0)
        ));
    }
    s.push_str("\nA stateless stage (the LUT, a Multiplier or a comparator with no state behind it) has nothing to swap; one serves many instances per step, at the cost of one input write and one output read each:\n\n| Host path | Evaluations per stage per 1 ms step | Bound |\n|---|---|---|\n");
    for st in &rep.stateless {
        s.push_str(&format!(
            "| {} | {} | {} |\n",
            st.host,
            sci(st.per_step),
            st.bound
        ));
    }
    s.push_str(&format!(
        "\n## Scale-up to {:.1}e9 neurons\n\n",
        HUMAN_NEURONS / 1e9
    ));
    s.push_str(&format!("One instance of each on-chip kernel per neuron, with designs passing both verdicts, else the biological verdict alone (marked); a kernel with neither stays on the host. Chips with one instance per chip (the baseline), by packing alone, and with the kernel's K max and the best multiplexing strategy at the segment length shown. Every chip and power figure scales with the neuron count: +- {:.1} % (+- {:.1}e9, Azevedo et al. 2009).\n\n", 100.0 * HUMAN_NEURONS_SD / HUMAN_NEURONS, HUMAN_NEURONS_SD / 1e9));
    s.push_str("| Host path | T_seg (ms) | Kernel | Design | Packed per chip | K | M (strategy) | Per chip | Chips, 1 per instance | Chips, packing | Chips, K and M | Power (W), 1 per instance | Power (W), packing | Power (W), K and M | Converter samples/s |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for su in &rep.scale {
        for r in &su.rows {
            s.push_str(&format!(
                "| {} | {} | {} | {}{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                su.host,
                su.t_seg_ms,
                r.kernel.name(),
                r.design.as_deref().unwrap_or("host"),
                if r.criterion == Criterion::Biological {
                    " (biological verdict only)"
                } else {
                    ""
                },
                r.packed_per_chip,
                r.k,
                r.strategy
                    .map_or("1".into(), |st| format!("{} ({})", r.m, st.name())),
                r.per_chip,
                sci(r.chips_baseline),
                sci(r.chips_packed),
                sci(r.chips),
                sci(r.watts_baseline),
                sci(r.watts_packed),
                sci(r.watts),
                sci(r.io_samples_per_s)
            ));
        }
        s.push_str(&format!(
            "| {} | {} | **all on-chip kernels** | | | | | | {} | {} | {} | {} | {} | {} | {} |\n",
            su.host,
            su.t_seg_ms,
            sci(su.chips_baseline),
            sci(su.chips_packed),
            sci(su.chips),
            sci(su.watts_baseline),
            sci(su.watts_packed),
            sci(su.watts),
            sci(su.io_samples_per_s)
        ));
    }
    s.push_str("\n| Host path | T_seg (ms) | Chips, 1 per instance | Chips, packing | Chips, K and M | Pi.Ka HATs | Stacked Pis | Cost (US$, HATs) | Power (W) | Converters at 1 MS/s | Neurons per Pi.Ka | Neurons per stacked Pi | Kernels on the host |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for su in &rep.scale {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            su.host,
            su.t_seg_ms,
            sci(su.chips_baseline),
            sci(su.chips_packed),
            sci(su.chips),
            sci(su.pikas),
            sci(su.pis),
            sci(su.cost_usd),
            sci(su.watts),
            sci(su.converters),
            su.neurons_per_pika,
            su.neurons_per_pi,
            if su.host_kernels.is_empty() {
                "none".to_string()
            } else {
                su.host_kernels
                    .iter()
                    .map(|k| k.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ));
    }
    if rep.scale.iter().any(|su| !su.stp_per_synapse.is_empty()) {
        s.push_str("\nShort-term plasticity per synapse (biology keeps a release state per terminal; the engine keeps one per presynaptic neuron):\n\n| Host path | T_seg (ms) | Synapses | Chips, packing | Chips, K and M |\n|---|---|---|---|---|\n");
        for su in &rep.scale {
            for (syn, packed, chips) in &su.stp_per_synapse {
                s.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    su.host,
                    su.t_seg_ms,
                    sci(*syn),
                    sci(*packed),
                    sci(*chips)
                ));
            }
        }
    }
    s.push_str("\nSynaptic events the hosts must add up (digital; neither K nor M touches them):\n\n| Synapses | Mean rate (Hz) | Events/s |\n|---|---|---|\n");
    for (syn, rate, ev) in &rep.synaptic_events {
        s.push_str(&format!("| {} | {rate} | {} |\n", sci(*syn), sci(*ev)));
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

    fn dev() -> DeviceModel {
        An231e04::pika_measured().model
    }

    #[test]
    fn time_scaling_at_one_is_the_device() {
        let d = dev();
        assert_eq!(time_scaled(&d, 1.0), d);
        let t = time_scaled(&d, 8.0);
        assert!((t.cab_clock_max_hz * 8.0 - d.cab_clock_max_hz).abs() < 1e-6);
        assert!((t.integrator_leak_cout_hz * 8.0 - d.integrator_leak_cout_hz).abs() < 1e-12);
        assert!((t.noise_v_per_rthz / d.noise_v_per_rthz - 8f64.sqrt()).abs() < 1e-12);
    }

    fn md(k: f64) -> MuxDesign {
        MuxDesign {
            k,
            states: 2,
            tau_max_ms: 50.0,
            opamps: 4,
            per_chip: 1,
        }
    }

    #[test]
    fn the_measured_bus_cannot_swap_within_a_step() {
        let h = HostPath::measured();
        for s in Swap::ALL {
            let p = multiplex(s, 1.0, &md(64.0), &dev(), &h);
            assert_eq!(p.m, 1, "{s:?}");
            assert!(!p.breaks_loop);
        }
    }

    #[test]
    fn multiplexing_is_bounded_by_k_and_frames() {
        let h = HostPath::sequencer();
        let d = dev();
        // Drive to state: 2 states x (1 + 2 x 5 + 1 + 2) us = 28 us per swap.
        let p = multiplex(Swap::DriveToState, 1.0, &md(1024.0), &d, &h);
        assert!((p.swap_us - 28.0).abs() < 1e-9);
        // 100 frames per ms, 4 frames per swap: at most 25.
        assert_eq!(p.m, 25);
        assert!(p.bound.starts_with("update frames"));
        // At K = 1 there is no time left for a second instance.
        assert_eq!(multiplex(Swap::DriveToState, 1.0, &md(1.0), &d, &h).m, 1);
        // Held sections: 8 op-amps, 4 used, 2 states: two waiting instances
        // by timing, but two uncorrected 0.1 % transfers per 1 ms swap
        // stretch a 50 ms time constant by about 11 %: no multiplexing.
        let p = multiplex(Swap::HeldSections, 1.0, &md(1024.0), &d, &h);
        assert_eq!((p.m_timing, p.m, p.per_chip), (3, 1, 1));
        assert!(p.swap_tau_err.is_some_and(|t| t > 0.1) && p.bound.starts_with("swap error"));
        // An unbounded error round-trips through JSON.
        let p = multiplex(
            Swap::HeldSections,
            1.0,
            &MuxDesign {
                tau_max_ms: 5000.0,
                ..md(1024.0)
            },
            &d,
            &h,
        );
        assert_eq!(p.swap_tau_err, None);
        let back: MPoint = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        // Longer segments add latency and break the loop.
        let p = multiplex(Swap::DriveToState, 10.0, &md(1024.0), &d, &h);
        assert!(p.m > 25 && p.breaks_loop && p.added_latency_ms == 10.0);
    }

    #[test]
    fn k_point_reads_candidates() {
        let rep = serde_json::json!({
            "candidates": [
                {"name": "host", "functional_pass": 8, "biological_pass": 8,
                 "design": {"resources": {"opamps": 0, "per_chip": 0}}},
                {"name": "a", "functional_pass": 8, "biological_pass": 8,
                 "design": {"branches": [{"f_clk_hz": 1000.0, "tau_ms": 5.0}],
                            "resources": {"opamps": 1, "per_chip": 3, "host_writes_per_step": 1, "host_reads_per_step": 1},
                            "violations": []}},
                {"name": "b", "functional_pass": 8, "biological_pass": 2,
                 "design": {"chip": {"f_v_hz": 8000.0, "a_realised": 0.02},
                            "resources": {"opamps": 4, "per_chip": 1, "sars": 1},
                            "violations": []}}
            ]
        });
        let c = candidates(&rep);
        assert_eq!(c.len(), 3);
        assert_eq!((c[1].states, c[1].tau_max_ms), (1, 5.0));
        assert_eq!((c[2].states, c[2].tau_max_ms), (2, 50.0));
        let h = HostPath::sequencer();
        let p = k_point(&rep, 1.0, 8, &h);
        let first = |p: &KPoint, c| p.first(c).map(|o| o.name.clone());
        assert_eq!(first(&p, Criterion::Both).as_deref(), Some("a"));
        assert_eq!(first(&p, Criterion::Biological).as_deref(), Some("a"));
        assert_eq!(first(&p, Criterion::Functional).as_deref(), Some("a"));
        assert_eq!(p.outcomes.len(), 2);
        assert_eq!(p.outcomes[1].result, "functional only (biological 2/8)");
        // b's SAR runs out at 8 kHz x 128 > 1 MS/s.
        let p = k_point(&rep, 128.0, 8, &h);
        assert!(p.outcomes[1].result.starts_with("SAR conversion"));
        assert!(!Criterion::Functional.passes(&p.outcomes[1], 8));
        // a's input DAC runs out above K = 1000.
        let p = k_point(&rep, 2048.0, 8, &h);
        assert!(p.first(Criterion::Both).is_none());
        assert!(p.outcomes[0].result.starts_with("input DAC"));
    }

    #[test]
    fn swap_budget_grows_with_tau_over_segment() {
        let none = SwapError {
            gain: 0.0,
            offset_fs: 0.0,
            sigma_fs: 0.0,
        };
        let (t, x) = swap_budget(&none, 100.0, 1.0);
        assert!(t < 1e-12 && x == 0.0);
        let e = SwapError {
            gain: 1e-4,
            offset_fs: 0.0,
            sigma_fs: 0.0,
        };
        let (fast, _) = swap_budget(&e, 5.0, 1.0);
        let (slow, _) = swap_budget(&e, 1000.0, 1.0);
        assert!(fast < 1e-3 && slow > 0.1, "{fast} {slow}");
        // Longer segments swap less often.
        assert!(swap_budget(&e, 1000.0, 10.0).0 < slow / 5.0);
        // A gain error that outruns the decay never settles.
        let big = SwapError { gain: 0.01, ..e };
        assert!(swap_budget(&big, 1000.0, 1.0).0.is_infinite());
    }

    #[test]
    fn swap_errors_by_strategy() {
        let (d, h) = (dev(), HostPath::sequencer());
        let host = swap_error(Swap::DriveToState, &d, &h);
        let held = swap_error(Swap::HeldSections, &d, &h);
        assert_eq!(host, swap_error(Swap::ResetReintegrate, &d, &h));
        assert!((held.gain - 2.0e-3).abs() < 1e-12);
        assert!(held.gain > 10.0 * host.gain && held.offset_fs > host.offset_fs);
        // A 2 ms state survives held sections at 1 ms segments; a 5 ms
        // (AMPA) state is just over the budget, a 100 ms one far over it.
        assert!(swap_budget(&held, 2.0, 1.0).0 < SWAP_TAU_BUDGET);
        assert!(swap_budget(&held, 5.0, 1.0).0 > SWAP_TAU_BUDGET);
        assert!(swap_budget(&held, 100.0, 1.0).0 > SWAP_TAU_BUDGET);
        assert!((restore_taus() - 6.238).abs() < 1e-3);
    }

    #[test]
    fn ablation_keeps_one_factor() {
        let (d, h) = (dev(), HostPath::measured());
        let (leak, lat, jit) = time_scaled_except(&d, &h, 8.0, Factor::Leak, 4.0);
        let at8 = time_scaled(&d, 8.0);
        let at4 = time_scaled(&d, 4.0);
        assert_eq!(leak.integrator_leak_cout_hz, at4.integrator_leak_cout_hz);
        assert_eq!(leak.noise_v_per_rthz, at8.noise_v_per_rthz);
        assert_eq!((lat, jit), (h.latency_us * 8.0, h.jitter_us * 8.0));
        let (ht, lat, _) = time_scaled_except(&d, &h, 8.0, Factor::HostTiming, 4.0);
        assert_eq!(lat, h.latency_us * 4.0);
        assert_eq!(ht.cab_clock_max_hz, at8.cab_clock_max_hz);
        let (cl, _, _) = time_scaled_except(&d, &h, 8.0, Factor::ClockLattice, 1.0);
        assert_eq!(cl.aclk_hz, d.aclk_hz);
        assert_eq!(cl.integrator_leak_cout_hz, at8.integrator_leak_cout_hz);
    }

    #[test]
    fn stateless_stage_is_bound_by_converters() {
        let s = stateless_mux(&HostPath::sequencer());
        assert_eq!(s.per_step, 1000.0);
        let m = stateless_mux(&HostPath::measured());
        assert_eq!(m.per_step, 100.0);
        assert_eq!(m.bound, "the output read");
    }

    fn view(name: &str, per_chip: u64, opamps: u64, tau: f64) -> CandidateView {
        CandidateView {
            name: name.into(),
            functional_pass: 8,
            biological_pass: 8,
            f_max_hz: 1000.0,
            states: 1,
            opamps,
            per_chip,
            sars: 0,
            comparators: 0,
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            tau_max_ms: tau,
            violation: None,
        }
    }

    fn sweep_of(kernel: Kernel, host: &HostPath, pass: Criterion, c: CandidateView) -> KernelSweep {
        let verdicts = Criterion::ALL
            .into_iter()
            .map(|criterion| {
                let ok =
                    criterion == pass || (pass == Criterion::Both && criterion != Criterion::Both);
                VerdictSweep {
                    criterion,
                    k_max: if ok { 64.0 } else { 0.0 },
                    design: ok.then(|| c.name.clone()),
                    view: ok.then(|| c.clone()),
                    binding: String::new(),
                }
            })
            .collect();
        KernelSweep {
            kernel,
            host: host.name.clone(),
            points: vec![],
            verdicts,
            ablated: None,
            binding_factors: vec![],
            ablations: vec![],
        }
    }

    #[test]
    fn scale_up_counts_baseline_packing_and_multiplexing() {
        let (d, h) = (dev(), HostPath::sequencer());
        let sweeps = vec![
            sweep_of(
                Kernel::SynapticFilter,
                &h,
                Criterion::Both,
                view("a", 2, 3, 5.0),
            ),
            sweep_of(Kernel::Stp, &h, Criterion::Both, view("b", 4, 2, 5.0)),
            sweep_of(
                Kernel::Soma,
                &h,
                Criterion::Functional,
                view("c", 1, 8, 50.0),
            ),
            sweep_of(
                Kernel::NmdaGate,
                &h,
                Criterion::Biological,
                view("d", 1, 8, 5.0),
            ),
        ];
        let su = scale_up(&sweeps, &h, 1.0, &d);
        // A functional-only design stays on the host; a biological-only
        // one is used and marked.
        assert_eq!(su.host_kernels, vec![Kernel::Soma]);
        assert_eq!(su.rows.len(), 3);
        assert_eq!(su.rows[2].criterion, Criterion::Biological);
        assert!((su.chips_baseline - 3.0 * HUMAN_NEURONS).abs() < 1.0);
        assert!((su.chips_packed - HUMAN_NEURONS * (0.5 + 0.25 + 1.0)).abs() < 1.0);
        assert!(su.chips < su.chips_packed && su.watts < su.watts_baseline);
        assert_eq!(su.stp_per_synapse.len(), HUMAN_SYNAPSES.len());
        assert!((su.stp_per_synapse[0].1 - HUMAN_SYNAPSES[0] / 4.0).abs() < 1.0);
        // The summary renders deterministically and marks its status.
        let rep = TmReport {
            schema: TM_SCHEMA,
            status: "SIMULATED".into(),
            device: d.name.clone(),
            hosts: vec![h.clone()],
            sweeps,
            multiplex: vec![],
            stateless: vec![stateless_mux(&h)],
            scale: vec![su],
            synaptic_events: vec![(1e14, 1.0, 1e14)],
            assumptions: vec!["x".into()],
        };
        let a = summary(&rep);
        assert_eq!(a, summary(&rep));
        assert!(a.contains("SIMULATED") && a.contains("PROPOSED"));
        assert!(a.contains("| soma | timed sequencer (ASSUMED) | none |"));
    }

    #[test]
    fn kernel_names_round_trip() {
        for k in Kernel::ALL {
            assert_eq!(Kernel::from_name(k.name()), Some(k));
        }
        assert_eq!(Kernel::from_name("dendrite"), None);
    }

    #[test]
    fn run_rejects_bad_configs() {
        let bio = AarnnBioParams::default();
        let mut quiet = |_: &str| {};
        let bad = [
            TmExperimentConfig {
                device_seeds: 0,
                ..Default::default()
            },
            TmExperimentConfig {
                kernels: vec![],
                ..Default::default()
            },
            TmExperimentConfig {
                k_max: 0.5,
                ..Default::default()
            },
        ];
        for c in bad {
            assert!(run(&bio, &dev(), &c, &mut quiet).is_err());
        }
    }
}
