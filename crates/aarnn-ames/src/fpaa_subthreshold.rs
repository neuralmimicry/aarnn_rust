// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Subthreshold floating-gate FPAA (AMES device family 2).
//!
//! The reference part is the Georgia Tech RASP 3.0 SoC FPAA: 350 nm CMOS,
//! 98 computational analogue blocks (CABs) and 98 configurable logic blocks
//! (CLBs), every switch and bias a programmed floating-gate (FG) pFET, an
//! open-core MSP430 on chip. Its circuits run in continuous time with the
//! transistors in weak inversion, where a drain current is exponential in
//! the gate voltage. That gives the textbook neuromorphic primitives
//! natively: the differential-pair integrator (DPI) low-pass, the
//! differential-pair sigmoid (Boltzmann), translinear products and
//! normalisers, and current-mode summing by Kirchhoff's current law.
//!
//! Every number carries a status as in [`crate::fpaa_resource_model`]:
//! `verified` (read in the cited paper), `secondary` (abstract, project page
//! or another paper quoting it), `derived` (arithmetic on cited numbers) or
//! `assumed` (no source found; a placeholder for measurement). Sources:
//! - GEORGE16: S. George, S. Kim, S. Shah, J. Hasler, M. Collins, F. Adil,
//!   R. Wunderlich, S. Nease, S. Ramakrishnan, "A Programmable and
//!   Configurable Mixed-Mode FPAA SoC", IEEE TVLSI 24(6):2253-2261, 2016.
//! - KIM16: S. Kim, J. Hasler, S. George, "Integrated Floating-Gate
//!   Programming Environment for System-Level ICs", IEEE TVLSI, 2016.
//! - SHAH18: S. Shah, H. Toreyin, J. Hasler, A. Natarajan, "Temperature
//!   Sensitivity and Compensation on a Reconfigurable Platform", IEEE TVLSI
//!   26(3):604-607, 2018.
//! - NAT18: A. Natarajan, J. Hasler, "Hodgkin-Huxley Neuron and FPAA
//!   Dynamics", IEEE TBioCAS 12(4):918-926, 2018.
//! - WOSET20: J. Hasler, A. Natarajan, "An Open-Source ToolSet for FPAA
//!   Design", WOSET 2020.
//! - CICC22: J. Hasler, "The Rise of SoC FPAA Devices", IEEE CICC 2022.
//! - CHICCA14: E. Chicca, F. Stefanini, C. Bartolozzi, G. Indiveri,
//!   "Neuromorphic Electronic Circuits for Building Autonomous Cognitive
//!   Systems", Proc. IEEE 102(9):1367-1388, 2014.
//! - BI07: C. Bartolozzi, G. Indiveri, "Synaptic Dynamics in Analog VLSI",
//!   Neural Comput. 19(10):2581-2603, 2007.
//! - GT-FPAA: Georgia Tech FPAA tools page (hasler.ece.gatech.edu), read
//!   9 Dec 2026.

use serde::{Deserialize, Serialize};

use crate::circuit_ir::{Circuit, NonlinearFn, NonlinearImpl, Primitive};
use crate::fpaa_resource_model::{DeviceModel, Fact, FactStatus, FpaaDevice, Usage};

/// Boltzmann constant over the electron charge (V/K).
pub const K_OVER_Q: f64 = 8.617_333e-5;
/// Electron charge (C).
pub const Q_E: f64 = 1.602_176_634e-19;

/// Physical and programming parameters of a subthreshold FG FPAA.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubthresholdModel {
    pub name: String,
    pub process_nm: u32,
    pub cabs: u32,
    pub clbs: u32,
    pub bles_per_clb: u32,
    /// Per-CAB element budget (ASSUMED; the papers list the element types,
    /// not their counts).
    pub otas_per_cab: u32,
    pub transistors_per_cab: u32,
    pub caps_per_cab: u32,
    pub cab_cap_f: f64,
    pub fg_parameters: u32,
    pub signal_dacs: u32,
    pub signal_dac_bits: u8,
    /// Compiled ramp ADC: bits, CABs and CLBs per channel, offset.
    pub ramp_adc_bits: u8,
    pub ramp_adc_cabs: u32,
    pub ramp_adc_clbs: u32,
    pub ramp_adc_offset_v: f64,
    /// Ramp counter rate (counts per second), from the programming ADC.
    pub ramp_count_hz: f64,
    pub analog_pins: u32,
    pub digital_pins: u32,
    pub mcu_clock_hz: f64,
    /// Processor cycles per DAC write or ADC read on the step loop.
    pub mcu_cycles_per_io: u32,
    pub supply_v: f64,
    /// Calibration (programming) temperature.
    pub t0_k: f64,
    pub kappa: f64,
    pub kappa_sigma_global: f64,
    pub kappa_sigma_local: f64,
    /// Lowest current the on-chip programmer targets to its stated accuracy.
    pub i_min_a: f64,
    /// Upper end of weak inversion for CAB devices.
    pub i_max_a: f64,
    /// FG current programming error (1 sigma, relative) at or above
    /// `i_min_a`; it grows as sqrt(i_min / I) below.
    pub prog_sigma: f64,
    /// Residual after a per-instance kernel-level calibration (measure the
    /// time constant and gain, re-target the FG biases).
    pub cal_sigma: f64,
    pub cap_abs_sigma: f64,
    pub cap_local_sigma: f64,
    /// Input offset of an FG-trimmed differential pair or OTA (V, 1 sigma).
    pub offset_trim_sigma_v: f64,
    pub offset_cal_sigma_v: f64,
    pub translinear_sigma: f64,
    /// Slow (1/f) gain wander over a run, relative, 1 sigma.
    pub flicker_sigma: f64,
    /// Junction leakage at a capacitor node at `t0_k` (A), its log-normal
    /// spread, and the temperature rise that doubles it (K).
    pub leak_a: f64,
    pub leak_sigma_ln: f64,
    pub leak_doubling_k: f64,
    /// Leakage of a pad (ESD diodes) when a capacitor sits off chip (A).
    pub pad_leak_a: f64,
    pub ext_cap_f: f64,
    /// Temperature drift of time constants (d ln f / dT, per K) biased from
    /// a DAC or fixed FG charge, and from the FG bootstrap (PTAT) reference.
    pub fc_drift_none_per_k: f64,
    pub fc_drift_global_per_k: f64,
    /// Residual per bias after temperature-indexed re-targeting, per 10 K.
    pub full_comp_sigma: f64,
    /// Current at which the measured drift applies; other currents follow
    /// the FG-mirror law I_out = I_in A^(T0/T) relative to it.
    pub i_ref_a: f64,
    /// Bias of a subthreshold OTA used as buffer, comparator or follower.
    pub ota_bias_a: f64,
    /// Power of a compiled ramp ADC channel, a signal DAC, and the
    /// processor when it runs a step loop (W).
    pub adc_power_w: f64,
    pub dac_power_w: f64,
    pub mcu_power_w: f64,
    pub fg_measure_s: f64,
    pub fg_target_s: f64,
}

impl Default for SubthresholdModel {
    fn default() -> Self {
        Self {
            name: "RASP 3.0 SoC FPAA (subthreshold FG)".into(),
            process_nm: 350,
            cabs: 98,
            clbs: 98,
            bles_per_clb: 8,
            otas_per_cab: 3,
            transistors_per_cab: 6,
            caps_per_cab: 4,
            cab_cap_f: 0.5e-12,
            fg_parameters: 600_000,
            signal_dacs: 16,
            signal_dac_bits: 7,
            ramp_adc_bits: 12,
            ramp_adc_cabs: 1,
            ramp_adc_clbs: 4,
            ramp_adc_offset_v: 0.045,
            // 14-bit conversions: ~7 ms per averaged measurement of 16
            // samples (KIM16) -> 0.44 ms each -> 16384 counts / 0.44 ms.
            ramp_count_hz: 16384.0 / 0.44e-3,
            analog_pins: 24,
            digital_pins: 32,
            mcu_clock_hz: 20.0e6,
            mcu_cycles_per_io: 20,
            supply_v: 2.5,
            t0_k: 300.0,
            kappa: 0.7,
            kappa_sigma_global: 0.02,
            kappa_sigma_local: 0.01,
            i_min_a: 10.0e-12,
            i_max_a: 100.0e-9,
            prog_sigma: 0.005,
            cal_sigma: 0.003,
            cap_abs_sigma: 0.05,
            cap_local_sigma: 0.005,
            offset_trim_sigma_v: 0.5e-3,
            offset_cal_sigma_v: 0.1e-3,
            translinear_sigma: 0.01,
            flicker_sigma: 0.003,
            leak_a: 1.0e-15,
            leak_sigma_ln: 0.5,
            leak_doubling_k: 8.0,
            pad_leak_a: 1.0e-12,
            ext_cap_f: 100.0e-12,
            fc_drift_none_per_k: (2840.0f64 / 840.0).ln() / 60.0,
            fc_drift_global_per_k: 76.0 / 840.0 / 60.0,
            full_comp_sigma: 0.002,
            i_ref_a: 1.0e-9,
            ota_bias_a: 10.0e-9,
            adc_power_w: 10.0e-6,
            dac_power_w: 5.0e-6,
            mcu_power_w: 10.0e-3,
            fg_measure_s: 7.0e-3,
            fg_target_s: 0.5,
        }
    }
}

impl SubthresholdModel {
    /// Thermal voltage kT/q at a temperature offset from `t0_k` (V).
    pub fn ut(&self, delta_k: f64) -> f64 {
        K_OVER_Q * (self.t0_k + delta_k)
    }

    /// Largest time constant a section reaches on capacitance `c_f` at the
    /// lowest well-programmed current (s).
    pub fn tau_max_s(&self, c_f: f64) -> f64 {
        c_f * self.ut(0.0) / (self.kappa * self.i_min_a)
    }

    /// Current that sets time constant `tau_s` on `c_f` (A).
    pub fn i_for_tau(&self, c_f: f64, tau_s: f64) -> f64 {
        c_f * self.ut(0.0) / (self.kappa * tau_s)
    }

    /// FG programming error (1 sigma) for a current `i_a`.
    pub fn prog_sigma_at(&self, i_a: f64) -> f64 {
        self.prog_sigma * (self.i_min_a / i_a.max(1e-18)).max(1.0).sqrt()
    }

    /// Stationary relative (log-domain) noise of a log-domain state on
    /// `c_f`: sqrt(kappa q / (C U_T)).
    pub fn sigma_ln(&self, c_f: f64) -> f64 {
        (self.kappa * Q_E / (c_f * self.ut(0.0))).sqrt()
    }

    /// Conversion time of the compiled ramp ADC at `bits` (s).
    pub fn adc_conversion_s(&self, bits: u8) -> f64 {
        f64::from(1u32 << bits.min(20)) / self.ramp_count_hz
    }

    /// Time-to-digital resolution of a held input over one hardware step of
    /// `step_s` seconds, from the processor clock (levels).
    pub fn pwm_levels(&self, step_s: f64) -> f64 {
        (self.mcu_clock_hz * step_s).floor()
    }

    /// Time-constant drift per kelvin (d ln tau / dT) under a compensation
    /// mode, at the reference current.
    pub fn tau_drift_per_k(&self, global: bool) -> f64 {
        if global {
            -self.fc_drift_global_per_k
        } else {
            -self.fc_drift_none_per_k
        }
    }
}

/// The RASP 3.0 class device as an AMES [`FpaaDevice`]. The generic
/// [`DeviceModel`] carries the switched-capacitor fields of the AN231 family;
/// here they hold the nearest subthreshold equivalents (op-amps = OTAs,
/// SAR = compiled ramp ADCs, clocks = the processor clock) and the
/// subthreshold harness reads [`SubthresholdModel`] directly.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RaspSubthreshold {
    pub model: DeviceModel,
    pub sub: SubthresholdModel,
}

impl Default for RaspSubthreshold {
    fn default() -> Self {
        let s = SubthresholdModel::default();
        let model = DeviceModel {
            name: s.name.clone(),
            cabs: s.cabs,
            opamps: s.cabs * s.otas_per_cab,
            comparators: s.cabs,
            caps: s.cabs * s.caps_per_cab,
            cap_units_max: 1,
            sars: s.clbs / s.ramp_adc_clbs,
            sar_bits: s.ramp_adc_bits,
            sar_range_v: s.supply_v,
            luts: 0,
            lut_bits: 0,
            analog_io: s.analog_pins,
            digital_io: s.digital_pins,
            io_cells: s.analog_pins + s.digital_pins.div_ceil(2),
            clock_domains: 1,
            aclk_hz: s.mcu_clock_hz,
            div_max: 1,
            cab_clock_min_hz: 0.0,
            cab_clock_max_hz: 0.0,
            comparator_clock_max_hz: 0.0,
            rail_v: s.supply_v,
            opamp_offset_sigma_v: s.offset_trim_sigma_v,
            opamp_offset_max_v: 4.0 * s.offset_trim_sigma_v,
            noise_v_per_rthz: 0.0,
            cap_ratio_sigma: s.cap_local_sigma,
            comparator_offset_sigma_v: s.offset_trim_sigma_v,
            comparator_delay_extra_s: 0.0,
            supply_v: s.supply_v,
            idd_base_ma: 0.0,
            idd_per_opamp_ma: s.ota_bias_a * 1e3,
            idd_standby_ma: 0.0,
            idd_sleep_ma: 0.0,
            p_max_w: 0.1,
            reconfig_full_s: 0.0,
            reconfig_param_s: s.fg_target_s,
            autonull_s: 0.0,
            unit_cost_usd: 0.0,
            caps_integrator_base: 2,
            caps_multiplier: 0,
            caps_lut: 0,
            caps_pwl: 0,
            max_inputs_per_opamp: 16,
            integrator_leak_cout_hz: 0.0,
            integrator_leak_sigma_cout_hz: 0.0,
        };
        Self { model, sub: s }
    }
}

fn fact(name: &str, value: &str, status: FactStatus, source: &str) -> Fact {
    Fact {
        name: name.into(),
        value: value.into(),
        status,
        source: source.into(),
    }
}

impl FpaaDevice for RaspSubthreshold {
    fn model(&self) -> &DeviceModel {
        &self.model
    }

    /// Continuous-time blocks: an integrator is a DPI (transistors, a
    /// capacitor, an OTA buffer for readout), a sum is free (Kirchhoff), a
    /// sigmoid is a differential pair, a product a translinear loop, a
    /// comparator an open-loop OTA. Transistors are counted by the
    /// subthreshold harness ([`crate::circuit_ir::SubthresholdPrimitive`]);
    /// here they appear as OTA-equivalents so plans stay comparable.
    fn block_usage(&self, circuit: &Circuit, i: usize) -> Usage {
        let b = &circuit.blocks[i];
        if !b.domain.is_analogue() {
            return Usage {
                digital_blocks: 1,
                ..Default::default()
            };
        }
        match b.prim {
            Primitive::Integrator { .. } => Usage {
                opamps: 1,
                caps: 2,
                ..Default::default()
            },
            Primitive::Sum => Usage::default(),
            Primitive::Nonlinear { f, implementation } => match (f, implementation) {
                (NonlinearFn::Sigmoid { .. }, _) | (_, NonlinearImpl::Multiplier) => Usage {
                    opamps: 1,
                    ..Default::default()
                },
                _ => Usage {
                    opamps: 2,
                    ..Default::default()
                },
            },
            Primitive::Product => Usage {
                opamps: 1,
                ..Default::default()
            },
            Primitive::Comparator { .. } => Usage {
                comparators: 1,
                ..Default::default()
            },
        }
    }

    fn power_w(&self, active_opamps: u32) -> f64 {
        self.sub.supply_v * self.sub.ota_bias_a * f64::from(active_opamps)
    }

    fn facts(&self) -> Vec<Fact> {
        use FactStatus::*;
        let s = &self.sub;
        vec![
            fact(
                "process and die",
                "350 nm CMOS, 12 mm x 7 mm",
                Verified,
                "GEORGE16",
            ),
            fact("CABs and CLBs", "98 CABs, 98 CLBs", Verified, "GEORGE16"),
            fact(
                "CLB",
                "eight 4-input BLE look-up tables with a latch",
                Verified,
                "GEORGE16 Fig. 2",
            ),
            fact(
                "CAB element types",
                "transconductance amplifiers (OTAs, FG-input OTAs), nFET/pFET transistors, capacitors, switches",
                Verified,
                "GEORGE16 Fig. 2; NAT18",
            ),
            fact(
                "CAB element counts used by AMES",
                &format!(
                    "{} OTAs, {} transistors, {} capacitors of {:.0} fF per CAB",
                    s.otas_per_cab,
                    s.transistors_per_cab,
                    s.caps_per_cab,
                    s.cab_cap_f * 1e15
                ),
                Assumed,
                "no count found in GEORGE16, WOSET20 or CICC22; replace from the RASP 3.0 CAB schematic",
            ),
            fact(
                "routing",
                "single FG pFET switches over a 0-2.5 V swing; 16 input lines per CAB; ~600,000 FG parameters",
                Verified,
                "GEORGE16 Fig. 2; WOSET20",
            ),
            fact(
                "on-chip processor",
                "open-core MSP430, 16k x 16 program and 16k x 16 data SRAM; 20-25 MHz",
                Verified,
                "GEORGE16; KIM16",
            ),
            fact(
                "signal DACs",
                "16 memory-mapped 7-bit DACs",
                Verified,
                "GEORGE16",
            ),
            fact(
                "compiled ramp ADC",
                "1 CAB, 3 BLEs and 4 CLBs per channel, 12-bit counter, 45 mV offset",
                Verified,
                "GEORGE16",
            ),
            fact(
                "ramp ADC rate",
                &format!(
                    "{:.0} counts/s (14-bit in 0.44 ms; 12-bit {:.0} us)",
                    s.ramp_count_hz,
                    s.adc_conversion_s(12) * 1e6
                ),
                Derived,
                "KIM16: ~7 ms per averaged measurement of 16 samples",
            ),
            fact(
                "run-mode voltage measurement",
                "14-bit at ~200 samples/s",
                Secondary,
                "WOSET20",
            ),
            fact(
                "FG programming accuracy",
                "tighter than 1 % for subthreshold currents; routing switches as current sources 0.2-0.76 % uncorrected",
                Verified,
                "GEORGE16",
            ),
            fact(
                "FG programming error used",
                &format!(
                    "{:.1} % (1 sigma) at or above {:.0} pA, growing as sqrt(I_min / I) below",
                    s.prog_sigma * 100.0,
                    s.i_min_a * 1e12
                ),
                Derived,
                "from GEORGE16 (<1 %, 0.2-0.76 %) and KIM16 (targets 30 pA-1 nA, measurable 10-30 pA)",
            ),
            fact(
                "programming resolution",
                "14-bit ramp ADC; 61 uV of FG voltage per LSB (0.166 % current at kappa 0.7); 5-7 codes of noise, 16 samples averaged; 10 uV per electron at 16 fF",
                Verified,
                "KIM16",
            ),
            fact(
                "programming time",
                "~7 ms per measurement, ~0.5 s per targeted device",
                Verified,
                "KIM16",
            ),
            fact(
                "kernel-level calibration residual",
                &format!(
                    "{:.1} % per measured time constant or gain",
                    s.cal_sigma * 100.0
                ),
                Assumed,
                "from the 14-bit measurement with averaging (KIM16); not measured on a kernel",
            ),
            fact(
                "offset after FG trim",
                &format!(
                    "{:.1} mV (1 sigma); {:.1} mV after a transfer-curve calibration",
                    s.offset_trim_sigma_v * 1e3,
                    s.offset_cal_sigma_v * 1e3
                ),
                Derived,
                "5-7 codes x 61 uV with 16x averaging (KIM16)",
            ),
            fact(
                "kappa",
                &format!(
                    "{:.2}; spread {:.0} % between chips, {:.0} % between devices",
                    s.kappa,
                    s.kappa_sigma_global * 100.0,
                    s.kappa_sigma_local * 100.0
                ),
                Assumed,
                "0.7 as used in KIM16; spreads are placeholders",
            ),
            fact(
                "capacitors",
                &format!(
                    "absolute {:.0} % between chips, local ratio {:.1} %",
                    s.cap_abs_sigma * 100.0,
                    s.cap_local_sigma * 100.0
                ),
                Assumed,
                "GEORGE16 attributes BPF gain spread to capacitor mismatch without a figure",
            ),
            fact(
                "weak-inversion current range",
                &format!("{:.0} pA to {:.0} nA", s.i_min_a * 1e12, s.i_max_a * 1e9),
                Assumed,
                "lower end from KIM16 (programmed 30 pA-1 nA, measured to 10-30 pA); upper end a placeholder",
            ),
            fact(
                "time-constant range on one CAB capacitor",
                &format!(
                    "tau = C U_T / (kappa I); {:.2} ms at {:.1} pF and {:.0} pA, {:.1} ms at 2 pF",
                    s.tau_max_s(1e-12) * 1e3,
                    1.0,
                    s.i_min_a * 1e12,
                    s.tau_max_s(2e-12) * 1e3
                ),
                Derived,
                "CHICCA14 (DPI tau); weak-inversion range above",
            ),
            fact(
                "log-domain state noise",
                &format!(
                    "sqrt(kappa q / (C U_T)): {:.2} % at 1 pF, {:.2} % at 100 fF",
                    s.sigma_ln(1e-12) * 100.0,
                    s.sigma_ln(100e-15) * 100.0
                ),
                Derived,
                "shot noise on a log-domain node; independent of current and of the time scale",
            ),
            fact(
                "flicker (1/f) gain wander",
                &format!("{:.1} % (1 sigma) over a run", s.flicker_sigma * 100.0),
                Assumed,
                "no source",
            ),
            fact(
                "leakage",
                &format!(
                    "{:.0} fA per capacitor node at 300 K, doubling every {:.0} K; {:.0} pA per pad for an off-chip capacitor",
                    s.leak_a * 1e15,
                    s.leak_doubling_k,
                    s.pad_leak_a * 1e12
                ),
                Assumed,
                "junction and ESD leakage placeholders; KIM16 reports ~1 nA array leakage at Vg = 0 during programming",
            ),
            fact(
                "temperature, DAC or fixed-charge bias",
                &format!(
                    "Gm-C bandpass at 840 Hz moved 2 kHz over 60 C (read as 840 to 2840 Hz); used as d ln f / dT = {:.2} %/K",
                    s.fc_drift_none_per_k * 100.0
                ),
                Derived,
                "SHAH18 Fig. 4 (measured)",
            ),
            fact(
                "temperature, FG bootstrap (PTAT) reference",
                &format!(
                    "same filter moved 76 Hz over 60 C; used as {:.2} %/K",
                    s.fc_drift_global_per_k * 100.0
                ),
                Derived,
                "SHAH18 Fig. 4 (measured); DAC drift 189 ppm/C",
            ),
            fact(
                "temperature, current ratios",
                "FG mirror I_out = I_in A^(T0/T): a programmed ratio R drifts as R^(T0/T)",
                Verified,
                "SHAH18 (EKV-based model)",
            ),
            fact(
                "temperature, sigmoid slopes",
                "a differential pair's slope kappa / U_T falls as 1/T (-0.33 %/K at 300 K) unless its input scale is PTAT",
                Derived,
                "U_T = kT/q",
            ),
            fact(
                "full compensation residual",
                &format!(
                    "{:.1} % per bias per 10 K (temperature-indexed re-targeting)",
                    s.full_comp_sigma * 100.0
                ),
                Assumed,
                "no source; SHAH18 shows the bootstrap reference, not re-targeting",
            ),
            fact(
                "Hodgkin-Huxley neuron",
                "Na and K channels in one CAB (<1 % of the IC); time constants set by three biases; runs slower, faster or at real time by bias; needs per-chip tuning for mismatch",
                Verified,
                "NAT18",
            ),
            fact(
                "DPI synapse",
                "tau (1 + I_th / I_out) dI_out/dt + I_out = I_th I_in / I_tau - I_th, tau = C U_T / (kappa I_tau)",
                Verified,
                "CHICCA14; BI07",
            ),
            fact(
                "supply",
                "2.5 V fabric swing",
                Derived,
                "GEORGE16 (0-2.5 V)",
            ),
            fact(
                "power example",
                "command-word classifier 23 uW",
                Verified,
                "GEORGE16",
            ),
            fact(
                "OTA bias, ADC, DAC and processor power",
                &format!(
                    "OTA {:.0} nA; ADC {:.0} uW/channel; DAC {:.0} uW; processor {:.0} mW when it runs a step loop",
                    s.ota_bias_a * 1e9,
                    s.adc_power_w * 1e6,
                    s.dac_power_w * 1e6,
                    s.mcu_power_w * 1e3
                ),
                Assumed,
                "placeholders",
            ),
            fact(
                "pins",
                &format!("{} analogue, {} digital", s.analog_pins, s.digital_pins),
                Assumed,
                "package pin-out not found",
            ),
            fact(
                "availability",
                "not sold; remote access by e-mail for approved users; open board designs and Scilab/Xcos tools",
                Secondary,
                "GT-FPAA; WOSET20",
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derived_numbers_match_the_sources() {
        let s = SubthresholdModel::default();
        // 1 pF at 10 pA: ~3.7 ms.
        assert!((s.tau_max_s(1e-12) * 1e3 - 3.69).abs() < 0.05);
        // sqrt(kappa q / (C U_T)) at 1 pF ~ 0.21 %.
        assert!((s.sigma_ln(1e-12) - 0.0021).abs() < 1e-4);
        // Shah 2018: ~2 %/K with a DAC bias, ~0.15 %/K with the reference.
        assert!((s.fc_drift_none_per_k - 0.0203).abs() < 1e-3);
        assert!((s.fc_drift_global_per_k - 0.0015).abs() < 1e-4);
        // 12-bit ramp conversion ~110 us.
        assert!((s.adc_conversion_s(12) - 110e-6).abs() < 1e-6);
        let d = RaspSubthreshold::default();
        assert_eq!(d.model.cabs, 98);
        assert!(d.facts().iter().all(|f| !f.source.is_empty()));
    }
}
