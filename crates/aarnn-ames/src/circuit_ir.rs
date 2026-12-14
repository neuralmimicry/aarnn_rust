// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Vendor-neutral circuit IR (AMES module `circuit-ir`).
//!
//! A [`Circuit`] is a dataflow graph of analogue primitives (integrators,
//! summers, nonlinear transfer functions, multipliers, comparators), digital
//! blocks (FPGA-side state updated at a fixed period with fixed-point
//! state), host/FPGA event ports (synaptic events with delays and amplitude
//! coding), signal scaling (biological units per circuit volt), clock
//! domains, constraints, calibration parameters and digital interfaces.
//!
//! Nothing here names a vendor. Device backends ([`crate::hardware_compiler`])
//! translate blocks into device resources (for the AN231E04: CAMs placed in
//! CABs) and report which parts need vendor tooling.
//!
//! Semantics (shared by the simulator and every backend):
//! - values are in biological units (mV for membranes, AARNN current units
//!   for currents, dimensionless traces); `scale` maps them to volts;
//! - `Integrator`: dy/dt = sum(gain_i * x_i) + constant - leak * (y - rest),
//!   time in biological ms, output clipped to [lo, hi];
//! - combinational blocks (`Sum`, `Nonlinear`, `Product`) are evaluated in
//!   index order within a step and read integrators' previous outputs;
//!   integrators read the step's combinational values and the previous
//!   integrator values (two-phase, Jacobi), comparators read the new values
//!   and trigger resets at the end of the step;
//! - an event adds `jump * gate` to an integrator's state at its arrival.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::biological_reference::Target;
use crate::error::{AmesError, Result};

pub const CIRCUIT_SCHEMA: u32 = 1;
pub const MAX_BLOCKS: usize = 4096;
pub const MAX_EVENT_PORTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum Domain {
    /// Analogue fabric; `clock` indexes [`Circuit::clocks`]. A circuit with
    /// no clocks (continuous-time fabric) ignores it.
    Analogue { clock: u8 },
    /// Digital fabric (FPGA): state updated every `period_ms` (biological
    /// time) and held as `bits`-bit fixed point over the block's range.
    Digital { period_ms: f64, bits: u8 },
}

impl Domain {
    pub fn is_analogue(&self) -> bool {
        matches!(self, Domain::Analogue { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case")]
pub enum Receptor {
    Ampa,
    Nmda,
    Gaba,
    /// AMPA and NMDA merged into one excitatory trace.
    Excitatory,
    /// Excitation and inhibition merged into one signed trace.
    Bipolar,
}

/// The biological structure a block stands for (spec section 2 table).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum BioRole {
    SomaMembrane,
    SomaNonlinearity,
    Recovery,
    AdaptiveThreshold,
    AxonHillock,
    DendriticMembrane { compartments: Vec<usize> },
    SynapticTrace { receptor: Receptor, site: Target },
    SynapticCurrent { site: Target },
    NmdaGate { site: Target },
    ActiveDendrite { site: Target, part: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "fn")]
pub enum NonlinearFn {
    /// y = x^2
    Square,
    /// y = 1 / (1 + exp(-slope (x - x_half)))
    Sigmoid { slope: f64, x_half: f64 },
    /// y = over / (1 + over), over = max(x - threshold, 0)
    Saturating { threshold: f64 },
    /// y = clamp(x, lo, hi)
    Clamp { lo: f64, hi: f64 },
    /// y = max(x, 0)
    Rectify,
}

impl NonlinearFn {
    pub fn eval(&self, x: f64) -> f64 {
        match *self {
            NonlinearFn::Square => x * x,
            NonlinearFn::Sigmoid { slope, x_half } => {
                1.0 / (1.0 + (-(slope * (x - x_half)).clamp(-60.0, 60.0)).exp())
            }
            NonlinearFn::Saturating { threshold } => {
                let o = (x - threshold).max(0.0);
                o / (1.0 + o)
            }
            NonlinearFn::Clamp { lo, hi } => x.clamp(lo, hi),
            NonlinearFn::Rectify => x.max(0.0),
        }
    }
}

/// How a nonlinear function is realised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NonlinearImpl {
    /// Exact (digital, or an ideal continuous-time reference).
    Ideal,
    /// Multiplier CAM: y = x * q(x), second operand quantised by the SAR.
    Multiplier,
    /// Transfer-function CAM: SAR-quantised input addresses a look-up table.
    Lut,
    /// Gain stage with output limiting / rectifier CAM (piecewise-linear
    /// functions only: Clamp, Rectify).
    PiecewiseLinear,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "mode", content = "value")]
pub enum ResetMode {
    SetTo(f64),
    Add(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResetOn {
    /// Any threshold crossing (including refractory-blocked ones).
    Crossing,
    /// A crossing that produced a spike.
    Fire,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Reset {
    pub trigger: usize,
    pub on: ResetOn,
    pub mode: ResetMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "prim")]
pub enum Primitive {
    Integrator {
        leak_per_ms: f64,
        rest: f64,
        init: f64,
        lo: f64,
        hi: f64,
        reset: Option<Reset>,
        /// Second reset (e.g. recovery and threshold both reset on a spike
        /// use one each; the membrane uses one).
        reset2: Option<Reset>,
    },
    Sum,
    Nonlinear {
        f: NonlinearFn,
        implementation: NonlinearImpl,
    },
    /// y = input 0 x input 1 (input gains apply to each operand).
    Product,
    Comparator {
        threshold: f64,
        hysteresis: f64,
        refractory_ms: f64,
    },
}

impl Primitive {
    pub fn is_integrator(&self) -> bool {
        matches!(self, Primitive::Integrator { .. })
    }
    pub fn is_comparator(&self) -> bool {
        matches!(self, Primitive::Comparator { .. })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Term {
    pub from: usize,
    pub gain: f64,
}

/// Mapping between biological units and circuit volts: v = (x - offset) / units_per_volt.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SignalScale {
    pub units_per_volt: f64,
    pub offset: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: String,
    pub role: BioRole,
    pub domain: Domain,
    pub prim: Primitive,
    pub inputs: Vec<Term>,
    pub constant: f64,
    pub scale: SignalScale,
}

/// Where synaptic events are scheduled and amplitude-coded.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum EventPath {
    /// Host (e.g. Raspberry Pi GPIO pulses), timing resolution in hardware
    /// seconds.
    Host { resolution_hw_s: f64 },
    /// FPGA event scheduler.
    Fpga { resolution_hw_s: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPort {
    pub synapse: usize,
    pub block: usize,
    pub jump: f64,
    /// Multiply the jump by this block's output at arrival (NMDA gate).
    pub gate: Option<usize>,
    pub delay_ms: f64,
    pub path: EventPath,
    /// Amplitude resolution of the event (pulse-width or DAC code).
    pub amplitude_bits: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurrentPort {
    pub target: Target,
    pub block: usize,
    pub gain: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Probes {
    pub soma_v: usize,
    pub spike: usize,
    /// For each reference compartment, the block whose output represents it.
    pub compartments: Vec<Option<usize>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClockDomain {
    pub id: u8,
    pub f_hw_hz: f64,
    /// Divider chain from the master clock (sys, clk), when planned.
    pub sys_div: u32,
    pub clk_div: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Constraint {
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CalibrationParam {
    pub block: usize,
    pub name: String,
    pub value: f64,
    pub unit: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DigitalInterface {
    pub name: String,
    /// `event-in`, `spike-out`, `dac`, `adc`, `probe-out`.
    pub kind: String,
    pub count: u32,
    pub bits: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Circuit {
    pub schema: u32,
    pub name: String,
    pub variant: String,
    pub reference_id: String,
    /// Hardware seconds per biological second (1 = real time, 0.01 = 100x
    /// accelerated).
    pub time_scale: f64,
    pub clocks: Vec<ClockDomain>,
    pub blocks: Vec<Block>,
    pub events: Vec<EventPort>,
    pub currents: Vec<CurrentPort>,
    pub probes: Probes,
    pub constraints: Vec<Constraint>,
    pub calibration: Vec<CalibrationParam>,
    pub digital_interfaces: Vec<DigitalInterface>,
    pub provenance: BTreeMap<String, String>,
    /// Device auto-null enabled for analogue op-amps.
    #[serde(default)]
    pub autonull: bool,
}

fn finite(name: &str, v: f64) -> Result<()> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(AmesError::invalid(format!("{name} is not finite")))
    }
}

impl Circuit {
    /// Structural validation; simulators and backends require it.
    pub fn validate(&self) -> Result<()> {
        let n = self.blocks.len();
        if n == 0 || n > MAX_BLOCKS {
            return Err(AmesError::Limit(format!(
                "circuit has {n} blocks; allowed 1..={MAX_BLOCKS}"
            )));
        }
        if self.events.len() > MAX_EVENT_PORTS {
            return Err(AmesError::Limit(format!(
                "{} event ports; the limit is {MAX_EVENT_PORTS}",
                self.events.len()
            )));
        }
        if !(self.time_scale.is_finite() && self.time_scale > 0.0 && self.time_scale <= 1.0) {
            return Err(AmesError::invalid(
                "time_scale must be in (0, 1] (real time or accelerated)",
            ));
        }
        for c in &self.clocks {
            if !(c.f_hw_hz.is_finite() && c.f_hw_hz > 0.0) {
                return Err(AmesError::invalid("clock frequency must be > 0"));
            }
        }
        for (i, b) in self.blocks.iter().enumerate() {
            finite(&format!("{}.constant", b.id), b.constant)?;
            if !(b.scale.units_per_volt.is_finite() && b.scale.units_per_volt > 0.0) {
                return Err(AmesError::invalid(format!("{}: bad signal scale", b.id)));
            }
            if let Domain::Analogue { clock } = b.domain
                && !self.clocks.is_empty()
                && usize::from(clock) >= self.clocks.len()
            {
                return Err(AmesError::invalid(format!(
                    "{}: clock {clock} does not exist",
                    b.id
                )));
            }
            if let Domain::Digital { period_ms, bits } = b.domain
                && !(period_ms.is_finite() && period_ms > 0.0 && (4..=32).contains(&bits))
            {
                return Err(AmesError::invalid(format!("{}: bad digital domain", b.id)));
            }
            for t in &b.inputs {
                if t.from >= n {
                    return Err(AmesError::invalid(format!(
                        "{}: input from missing block {}",
                        b.id, t.from
                    )));
                }
                finite(&format!("{}.gain", b.id), t.gain)?;
            }
            match b.prim {
                Primitive::Integrator {
                    leak_per_ms,
                    rest,
                    init,
                    lo,
                    hi,
                    reset,
                    reset2,
                } => {
                    for (k, v) in [("leak", leak_per_ms), ("rest", rest), ("init", init)] {
                        finite(&format!("{}.{k}", b.id), v)?;
                    }
                    if leak_per_ms < 0.0 || lo.is_nan() || hi.is_nan() || lo >= hi {
                        return Err(AmesError::invalid(format!(
                            "{}: integrator needs leak >= 0 and lo < hi",
                            b.id
                        )));
                    }
                    for r in [reset, reset2].into_iter().flatten() {
                        if r.trigger >= n || !self.blocks[r.trigger].prim.is_comparator() {
                            return Err(AmesError::invalid(format!(
                                "{}: reset trigger {} is not a comparator",
                                b.id, r.trigger
                            )));
                        }
                    }
                }
                Primitive::Product => {
                    if b.inputs.len() != 2 {
                        return Err(AmesError::invalid(format!(
                            "{}: product needs exactly 2 inputs",
                            b.id
                        )));
                    }
                }
                Primitive::Comparator {
                    threshold,
                    hysteresis,
                    refractory_ms,
                } => {
                    finite(&format!("{}.threshold", b.id), threshold)?;
                    if !(hysteresis >= 0.0 && refractory_ms >= 0.0) {
                        return Err(AmesError::invalid(format!(
                            "{}: negative hysteresis/refractory",
                            b.id
                        )));
                    }
                    if b.inputs.is_empty() {
                        return Err(AmesError::invalid(format!("{}: comparator input", b.id)));
                    }
                }
                Primitive::Sum | Primitive::Nonlinear { .. } => {}
            }
            let _ = i;
        }
        for e in &self.events {
            if e.block >= n || !self.blocks[e.block].prim.is_integrator() {
                return Err(AmesError::invalid(format!(
                    "event port for synapse {} must target an integrator",
                    e.synapse
                )));
            }
            if e.gate.is_some_and(|g| g >= n) {
                return Err(AmesError::invalid("event gate block missing"));
            }
            finite("event jump", e.jump)?;
            finite("event delay", e.delay_ms)?;
            if e.delay_ms < 0.0 || !(1..=24).contains(&e.amplitude_bits) {
                return Err(AmesError::invalid(
                    "event delay/amplitude bits out of range",
                ));
            }
        }
        for c in &self.currents {
            if c.block >= n || !self.blocks[c.block].prim.is_integrator() {
                return Err(AmesError::invalid("current port must target an integrator"));
            }
        }
        if self.probes.soma_v >= n
            || self.probes.spike >= n
            || !self.blocks[self.probes.spike].prim.is_comparator()
        {
            return Err(AmesError::invalid("probes reference missing blocks"));
        }
        if self.probes.compartments.iter().flatten().any(|&b| b >= n) {
            return Err(AmesError::invalid(
                "compartment probe references a missing block",
            ));
        }
        Ok(())
    }

    /// Analogue / digital block counts by primitive kind (for reports).
    pub fn census(&self) -> BTreeMap<String, usize> {
        let mut m = BTreeMap::new();
        for b in &self.blocks {
            let dom = if b.domain.is_analogue() {
                "analogue"
            } else {
                "digital"
            };
            let kind = match b.prim {
                Primitive::Integrator { .. } => "integrator",
                Primitive::Sum => "sum",
                Primitive::Nonlinear { implementation, .. } => match implementation {
                    NonlinearImpl::Multiplier => "nonlinear-multiplier",
                    NonlinearImpl::Lut => "nonlinear-lut",
                    NonlinearImpl::PiecewiseLinear => "nonlinear-pwl",
                    NonlinearImpl::Ideal => "nonlinear-ideal",
                },
                Primitive::Product => "product",
                Primitive::Comparator { .. } => "comparator",
            };
            *m.entry(format!("{dom}/{kind}")).or_insert(0) += 1;
        }
        m
    }
}

// ---------------------------------------------------------------- subthreshold

/// Continuous-time weak-inversion primitives of a floating-gate FPAA
/// (RASP-class). Kept apart from [`Primitive`]: these are transistor-level
/// building blocks with their own physics (exponential currents, log-domain
/// states), simulated by [`crate::subthreshold_simulator`], not by the
/// switched-capacitor block semantics above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubthresholdPrimitive {
    /// Differential-pair integrator (log-domain low-pass, Bartolozzi and
    /// Indiveri 2007): `tau (1 + I_th / I) dI/dt + I = I_th I_in / I_tau -
    /// I_th`, tau = C U_T / (kappa I_tau). With a constant pedestal input it
    /// is linear around its operating point.
    Dpi,
    /// Differential pair: a tail current split as a logistic of the input
    /// voltage difference, slope kappa / U_T (a Boltzmann function).
    DiffPairSigmoid,
    /// FG-input (capacitively attenuated) wide-linear-range OTA: a
    /// transconductance with tanh compression, I = G V_L tanh(dV / V_L).
    WideRangeOta,
    /// Translinear loop: a product of currents over a unit current.
    TranslinearMultiplier,
    /// Translinear normaliser `I_unit I_x / (I_unit + I_x)`.
    TranslinearNormaliser,
    /// FG current mirror: a programmed current ratio (sums and subtractions
    /// are free by Kirchhoff's current law; a mirror inverts or scales).
    CurrentMirror,
    /// Integrating capacitor (a membrane or a slow state).
    Capacitor,
    /// Open-loop OTA comparator with FG-trimmed offset.
    Comparator,
}

/// Elements one subthreshold primitive uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SubthresholdElements {
    pub transistors: u32,
    pub otas: u32,
    /// Capacitor units of the CAB size.
    pub caps: u32,
    pub fg_biases: u32,
}

impl std::ops::AddAssign for SubthresholdElements {
    fn add_assign(&mut self, o: Self) {
        self.transistors += o.transistors;
        self.otas += o.otas;
        self.caps += o.caps;
        self.fg_biases += o.fg_biases;
    }
}

impl std::ops::Mul<u32> for SubthresholdElements {
    type Output = Self;
    fn mul(self, k: u32) -> Self {
        Self {
            transistors: self.transistors * k,
            otas: self.otas * k,
            caps: self.caps * k,
            fg_biases: self.fg_biases * k,
        }
    }
}

impl SubthresholdPrimitive {
    pub const ALL: [SubthresholdPrimitive; 8] = [
        SubthresholdPrimitive::Dpi,
        SubthresholdPrimitive::DiffPairSigmoid,
        SubthresholdPrimitive::WideRangeOta,
        SubthresholdPrimitive::TranslinearMultiplier,
        SubthresholdPrimitive::TranslinearNormaliser,
        SubthresholdPrimitive::CurrentMirror,
        SubthresholdPrimitive::Capacitor,
        SubthresholdPrimitive::Comparator,
    ];

    /// Element count of one instance (transistor counts from the standard
    /// circuits: DPI 4 + pedestal source + readout mirror; differential pair
    /// 2 + tail; translinear loop 4 + output mirror).
    pub fn elements(self) -> SubthresholdElements {
        let e = |transistors, otas, caps, fg_biases| SubthresholdElements {
            transistors,
            otas,
            caps,
            fg_biases,
        };
        match self {
            SubthresholdPrimitive::Dpi => e(6, 0, 2, 3),
            SubthresholdPrimitive::DiffPairSigmoid => e(3, 0, 0, 2),
            SubthresholdPrimitive::WideRangeOta => e(0, 1, 2, 2),
            SubthresholdPrimitive::TranslinearMultiplier => e(6, 0, 0, 2),
            SubthresholdPrimitive::TranslinearNormaliser => e(5, 0, 0, 2),
            SubthresholdPrimitive::CurrentMirror => e(2, 0, 0, 1),
            SubthresholdPrimitive::Capacitor => e(0, 0, 2, 0),
            SubthresholdPrimitive::Comparator => e(0, 1, 0, 1),
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            SubthresholdPrimitive::Dpi => "DPI log-domain low-pass (synapse, trace, slow state)",
            SubthresholdPrimitive::DiffPairSigmoid => "differential-pair sigmoid (Boltzmann gate)",
            SubthresholdPrimitive::WideRangeOta => {
                "wide-linear-range FG-OTA (conductance x driving force)"
            }
            SubthresholdPrimitive::TranslinearMultiplier => "translinear product of currents",
            SubthresholdPrimitive::TranslinearNormaliser => "translinear normaliser x / (1 + x)",
            SubthresholdPrimitive::CurrentMirror => {
                "FG current mirror (ratio, inversion, rectification)"
            }
            SubthresholdPrimitive::Capacitor => "integrating capacitor (membrane)",
            SubthresholdPrimitive::Comparator => "OTA comparator",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonlinear_functions() {
        assert_eq!(NonlinearFn::Square.eval(-3.0), 9.0);
        assert!(
            (NonlinearFn::Sigmoid {
                slope: 1.0,
                x_half: 0.0
            }
            .eval(0.0)
                - 0.5)
                .abs()
                < 1e-12
        );
        assert_eq!(NonlinearFn::Saturating { threshold: 1.0 }.eval(0.5), 0.0);
        assert_eq!(NonlinearFn::Saturating { threshold: 1.0 }.eval(2.0), 0.5);
        assert_eq!(NonlinearFn::Rectify.eval(-1.0), 0.0);
    }
}
