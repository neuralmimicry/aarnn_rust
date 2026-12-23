// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAA resource model (AMES module `fpaa-resource-model`).
//!
//! The FPAA is modelled as a pool of analogue resources (op-amps,
//! comparators, capacitor banks, SAR converters, a look-up table, I/O cells
//! and clock domains), not as a fixed number of neurons. [`FpaaDevice`] is
//! the device-family trait; [`An231e04`] is the first implementation.
//!
//! Every number carries a status: `verified` (read in the vendor datasheet
//! or user manual), `secondary` (vendor slides, distributor page or a paper),
//! `derived` (arithmetic on verified numbers) or `assumed` (no source found;
//! an engineering placeholder that hardware measurement must replace).
//! Sources (see docs/ames/gap-assessment.md for URLs):
//! - DS21: Okika AN231E04 Datasheet Rev 2.1 (2024); DS15: Anadigm Rev 1.5;
//! - UM: AnadigmApex AN13x/AN23x User Manual UM000231-U001d;
//! - TM2/TM4: Okika FlexAnalog training modules II and IV;
//! - AN309, AN307, AN302: Anadigm application notes;
//! - PIKA-QS: Okika Pi.Ka Python programming quick start.

use serde::{Deserialize, Serialize};

use crate::circuit_ir::{Circuit, ClockDomain, Domain, NonlinearImpl, Primitive};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FactStatus {
    Verified,
    Secondary,
    Derived,
    Assumed,
    /// Measured on the estate's own hardware (Pi.Ka on crowpi2), with the
    /// tool and date in the source.
    Measured,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub name: String,
    pub value: String,
    pub status: FactStatus,
    pub source: String,
}

/// Capacities and electrical parameters of one device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceModel {
    pub name: String,
    pub cabs: u32,
    /// General-purpose op-amps in the CABs (I/O-cell amplifiers excluded).
    pub opamps: u32,
    pub comparators: u32,
    pub caps: u32,
    pub cap_units_max: u32,
    pub sars: u32,
    pub sar_bits: u8,
    pub sar_range_v: f64,
    pub luts: u32,
    pub lut_bits: u8,
    /// Analogue signals in or out (Type 1/1a buffered + Type 2/2a bypass).
    pub analog_io: u32,
    /// Digital lines (Type-2 cells give two each).
    pub digital_io: u32,
    /// I/O cells in total; analogue signals take one cell each, digital
    /// lines one cell per two lines.
    pub io_cells: u32,
    pub clock_domains: u32,
    pub aclk_hz: f64,
    pub div_max: u32,
    pub cab_clock_min_hz: f64,
    pub cab_clock_max_hz: f64,
    pub comparator_clock_max_hz: f64,
    pub rail_v: f64,
    pub opamp_offset_sigma_v: f64,
    pub opamp_offset_max_v: f64,
    pub noise_v_per_rthz: f64,
    pub cap_ratio_sigma: f64,
    pub comparator_offset_sigma_v: f64,
    pub comparator_delay_extra_s: f64,
    pub supply_v: f64,
    pub idd_base_ma: f64,
    pub idd_per_opamp_ma: f64,
    pub idd_standby_ma: f64,
    pub idd_sleep_ma: f64,
    pub p_max_w: f64,
    pub reconfig_full_s: f64,
    pub reconfig_param_s: f64,
    pub autonull_s: f64,
    pub unit_cost_usd: f64,
    /// Per-CAM capacitor counts are not documented outside the vendor
    /// tool's help; these are assumed (see `facts`).
    pub caps_integrator_base: u32,
    pub caps_multiplier: u32,
    pub caps_lut: u32,
    pub caps_pwl: u32,
    pub max_inputs_per_opamp: u32,
    /// Leak across a switched-capacitor integrator, in Cout units x Hz: it
    /// acts as `G / f_clk` more units of Cout, so it matters only on slow
    /// CAB clocks. 0 in the datasheet model.
    #[serde(default)]
    pub integrator_leak_cout_hz: f64,
    /// 1-sigma spread of that leak between sections and boards.
    #[serde(default)]
    pub integrator_leak_sigma_cout_hz: f64,
}

/// Resources one block uses on a device.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Usage {
    pub opamps: u32,
    pub comparators: u32,
    pub caps: u32,
    pub sars: u32,
    pub luts: u32,
    pub analog_io: u32,
    pub digital_io: u32,
    pub digital_blocks: u32,
}

impl std::ops::AddAssign for Usage {
    fn add_assign(&mut self, o: Usage) {
        self.opamps += o.opamps;
        self.comparators += o.comparators;
        self.caps += o.caps;
        self.sars += o.sars;
        self.luts += o.luts;
        self.analog_io += o.analog_io;
        self.digital_io += o.digital_io;
        self.digital_blocks += o.digital_blocks;
    }
}

impl Usage {
    /// Largest fraction of any analogue resource class used (1.0 = full).
    pub fn max_fraction(&self, d: &DeviceModel) -> f64 {
        [
            f64::from(self.opamps) / f64::from(d.opamps),
            f64::from(self.comparators) / f64::from(d.comparators),
            f64::from(self.caps) / f64::from(d.caps),
            f64::from(self.sars) / f64::from(d.sars),
            f64::from(self.luts) / f64::from(d.luts.max(1)),
            f64::from(self.analog_io) / f64::from(d.analog_io),
            f64::from(self.digital_io) / f64::from(d.digital_io),
            f64::from(self.analog_io + self.digital_io.div_ceil(2)) / f64::from(d.io_cells),
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn violations(&self, d: &DeviceModel) -> Vec<String> {
        let mut v = Vec::new();
        let mut chk = |name: &str, used: u32, cap: u32| {
            if used > cap {
                v.push(format!("{name} {used}/{cap}"));
            }
        };
        chk("op-amps", self.opamps, d.opamps);
        chk("comparators", self.comparators, d.comparators);
        chk("capacitors", self.caps, d.caps);
        chk("SAR", self.sars, d.sars);
        chk("LUT", self.luts, d.luts);
        chk("analogue I/O", self.analog_io, d.analog_io);
        chk("digital I/O", self.digital_io, d.digital_io);
        chk(
            "I/O cells",
            self.analog_io + self.digital_io.div_ceil(2),
            d.io_cells,
        );
        v
    }
}

/// A device family. AMES asks the device what a block costs and whether a
/// plan fits; it never assumes neurons-per-device.
pub trait FpaaDevice: Send + Sync {
    fn model(&self) -> &DeviceModel;
    /// On-chip resources of one analogue block (I/O is accounted by the
    /// estimator, which knows the partition).
    fn block_usage(&self, circuit: &Circuit, block: usize) -> Usage;
    fn facts(&self) -> Vec<Fact>;
    /// Chip power at the given number of active op-amps (W).
    fn power_w(&self, active_opamps: u32) -> f64 {
        let m = self.model();
        (m.supply_v * (m.idd_base_ma + m.idd_per_opamp_ma * f64::from(active_opamps)) / 1000.0)
            .min(m.p_max_w)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct An231e04 {
    pub model: DeviceModel,
    /// The profile carries measurements from the Okika Pi.Ka host path
    /// (see `pika_measured`).
    #[serde(default)]
    pub pika_measured: bool,
}

impl Default for An231e04 {
    fn default() -> Self {
        Self {
            model: DeviceModel {
                name: "Anadigm/Okika AN231E04".into(),
                cabs: 4,
                opamps: 8,
                comparators: 4,
                caps: 32,
                cap_units_max: 255,
                sars: 4,
                sar_bits: 8,
                sar_range_v: 3.0,
                luts: 1,
                lut_bits: 8,
                analog_io: 7,
                digital_io: 6,
                io_cells: 7,
                clock_domains: 6,
                aclk_hz: 16.0e6,
                div_max: 510,
                cab_clock_min_hz: 1.0e3,
                cab_clock_max_hz: 4.0e6,
                comparator_clock_max_hz: 8.0e6,
                rail_v: 2.9,
                opamp_offset_sigma_v: 3.0e-3,
                opamp_offset_max_v: 18.0e-3,
                noise_v_per_rthz: 300.0e-9,
                cap_ratio_sigma: 1.0e-3,
                comparator_offset_sigma_v: 0.78e-3,
                comparator_delay_extra_s: 25.0e-9,
                supply_v: 3.3,
                idd_base_ma: 4.6,
                idd_per_opamp_ma: 5.2,
                idd_standby_ma: 0.3,
                idd_sleep_ma: 0.004,
                p_max_w: 0.25,
                reconfig_full_s: 100.0e-6,
                reconfig_param_s: 5.0e-6,
                autonull_s: 60.0e-3,
                unit_cost_usd: 39.0,
                caps_integrator_base: 2,
                caps_multiplier: 3,
                caps_lut: 2,
                caps_pwl: 2,
                max_inputs_per_opamp: 4,
                integrator_leak_cout_hz: 0.0,
                integrator_leak_sigma_cout_hz: 0.0,
            },
            pika_measured: false,
        }
    }
}

/// Slowest CAB clock at which the switched-capacitor model was measured to
/// hold on the Pi.Ka: 62.7 Hz, ACLK 16 MHz through the SYS1 prescaler (code
/// 250, /500) and the Clock0 divider (code 255, /510), on crowpi2 on 9 Dec
/// 2026 (7 Dec reached 250 Hz). The divider codes go no lower than 61.5 Hz.
/// The FilterBilinear peak ratios held there (tau up to 4.07 s), and its
/// phase at Cout 1-2 bounds a leak across the integrator to 2 +- 2 Cout units
/// x Hz (see [`An231e04::pika_measured`]).
pub const PIKA_MEASURED_CAB_CLOCK_MIN_HZ: f64 = 16.0e6 / (500.0 * 510.0);

/// Leak across a FilterBilinear integrator on the Pi.Ka: G = 2 +- 2 Cout
/// units x Hz, timed from the filter's phase at Cout 1-2 on 1 kHz-62.7 Hz
/// CAB clocks (crowpi2, 9 Dec 2026; docs/an231/routing.md, "The slow-clock
/// leak, timed").
pub const PIKA_MEASURED_LEAK_COUT_HZ: f64 = 2.0;

impl An231e04 {
    /// The AN231E04 as reached from a Raspberry Pi through an Okika Pi.Ka,
    /// with the reconfiguration costs measured on crowpi2 on 5 Dec 2026
    /// (`crates/aarnn-an231`, `pika latency` / `pika program`):
    ///
    /// - parameter update: a 16-byte update frame changes a running CAM in
    ///   about 25 us host-to-effect at 32 MHz SPI (75 us at 4 MHz); the
    ///   chip applies it within one output period and nothing resets. The
    ///   datasheet's few microseconds is the chip side; the rest is the
    ///   host's spidev call.
    /// - full reconfiguration: a primary configuration resets all four
    ///   chips on the board (shared RESET_B and ACTIVATE): at least 1 ms of
    ///   reset, the stream (445 bytes for four chips: 0.94 ms at 4 MHz),
    ///   and ACTIVATE within 10 ms. 12 ms is used as the measured bound.
    /// - slowest CAB clock: the datasheet's 1 kHz minimum is a guarantee at
    ///   25 C, not a limit of the switched-capacitor law. On crowpi2 on
    ///   7 Dec 2026 a FilterBilinear section followed its model on
    ///   prescaled CAB clocks of 51.3 kHz down to 250 Hz (35 comparisons,
    ///   mean 0.32 %, tau 5 ms-1.02 s; docs/an231/routing.md, "Slow CAB
    ///   clocks"), and on 9 Dec at 125 Hz and 62.7 Hz (24 comparisons from
    ///   250 Hz down, mean 0.21 %, max 0.51 %, tau up to 4.07 s; "Slower CAB
    ///   clocks"). So 62.7 Hz is the measured floor. The chain's level fell
    ///   0.68 % at 62.7 Hz, which a leak of 13 Cout units x Hz would have
    ///   explained, but timing the filter's phase at Cout 1-2 on 1 kHz-62.7 Hz
    ///   gave G = 2 +- 2 ("The slow-clock leak, timed"): tau at Cint 255,
    ///   Cout 1 within 3 +- 3 % of the model on 62.7 Hz, about 0.8 % per
    ///   second of tau. The kernel simulators take G = 2 with a 1-sigma
    ///   spread of 2 per section, truncated to 0-4 (the measured bound), and
    ///   the kernel synthesis sizes the poles for the nominal 2.
    pub fn pika_measured() -> Self {
        let mut d = Self::default();
        d.model.name = "Anadigm/Okika AN231E04 on an Okika Pi.Ka (measured host path)".into();
        d.model.reconfig_param_s = 25.0e-6;
        d.model.reconfig_full_s = 12.0e-3;
        d.model.cab_clock_min_hz = PIKA_MEASURED_CAB_CLOCK_MIN_HZ;
        d.model.integrator_leak_cout_hz = PIKA_MEASURED_LEAK_COUT_HZ;
        d.model.integrator_leak_sigma_cout_hz = PIKA_MEASURED_LEAK_COUT_HZ;
        d.pika_measured = true;
        d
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

impl FpaaDevice for An231e04 {
    fn model(&self) -> &DeviceModel {
        &self.model
    }

    fn block_usage(&self, circuit: &Circuit, i: usize) -> Usage {
        let m = &self.model;
        let b = &circuit.blocks[i];
        if !b.domain.is_analogue() {
            return Usage {
                digital_blocks: 1,
                ..Default::default()
            };
        }
        let event_line = u32::from(circuit.events.iter().any(|e| e.block == i));
        // Gated events (NMDA) modulate the event pulse by the gate signal:
        // one multiplier per gated trace.
        let gated = circuit
            .events
            .iter()
            .any(|e| e.block == i && e.gate.is_some());
        let gate_mult = if gated {
            Usage {
                opamps: 1,
                comparators: 1,
                sars: 1,
                caps: m.caps_multiplier,
                ..Default::default()
            }
        } else {
            Usage::default()
        };
        let n_in = b.inputs.len() as u32 + event_line + u32::from(b.constant != 0.0);
        // Inputs beyond one op-amp's summing capacity need pre-sum stages.
        let extra = |n: u32| -> u32 {
            if n > m.max_inputs_per_opamp {
                (n - m.max_inputs_per_opamp).div_ceil(m.max_inputs_per_opamp - 1)
            } else {
                0
            }
        };
        match b.prim {
            Primitive::Integrator { leak_per_ms, .. } => {
                let x = extra(n_in);
                let mut u = Usage {
                    opamps: 1 + x,
                    caps: m.caps_integrator_base - u32::from(leak_per_ms <= 0.0)
                        + n_in
                        + x * m.max_inputs_per_opamp,
                    ..Default::default()
                };
                u += gate_mult;
                u
            }
            Primitive::Sum => {
                let x = extra(n_in);
                Usage {
                    opamps: 1 + x,
                    caps: 1 + n_in + x * m.max_inputs_per_opamp,
                    ..Default::default()
                }
            }
            Primitive::Nonlinear { implementation, .. } => match implementation {
                NonlinearImpl::Lut => Usage {
                    opamps: 1,
                    caps: m.caps_lut,
                    sars: 1,
                    luts: 1,
                    ..Default::default()
                },
                NonlinearImpl::PiecewiseLinear => Usage {
                    opamps: 1,
                    caps: m.caps_pwl,
                    ..Default::default()
                },
                NonlinearImpl::Multiplier | NonlinearImpl::Ideal => Usage {
                    opamps: 1,
                    comparators: 1,
                    sars: 1,
                    caps: m.caps_multiplier,
                    ..Default::default()
                },
            },
            Primitive::Product => Usage {
                opamps: 1,
                comparators: 1,
                sars: 1,
                caps: m.caps_multiplier,
                ..Default::default()
            },
            Primitive::Comparator { .. } => Usage {
                comparators: 1,
                caps: 1,
                ..Default::default()
            },
        }
    }

    fn facts(&self) -> Vec<Fact> {
        use FactStatus::*;
        let mut facts = vec![
            fact("CABs", "4 (2x2 matrix)", Verified, "DS21 p3; UM s1"),
            fact(
                "op-amps per CAB",
                "2 (15 per chip incl. 7 in I/O cells)",
                Verified,
                "UM s3.3 p9; DS21 p4",
            ),
            fact("comparators", "1 per CAB, 4 per chip", Verified, "DS21 p4"),
            fact(
                "capacitor banks",
                "8 per CAB, 32 per chip, 8-bit",
                Verified,
                "DS21 p4; TM2 slide 12 (8-bit)",
            ),
            fact(
                "cap ratio matching",
                "+-0.1 %; circuit accuracy ~1 %",
                Secondary,
                "TM2 slide 7",
            ),
            fact("SAR", "1 per CAB, 8-bit", Verified, "DS21 p4; AN317 p1"),
            fact(
                "LUT",
                "1 per chip, 256 x 8 bit",
                Verified,
                "DS21 p3; UM s4.3.1",
            ),
            fact(
                "I/O cells",
                "7: 2 Type 1, 2 Type 1a (4 pins), 2 Type 2, 1 Type 2a (2 pins)",
                Verified,
                "UM s3.1-3.2; DS21 p20",
            ),
            fact(
                "I/O budget used by AMES",
                "7 cells: one analogue signal per cell (Type 1/1a buffered, Type 2/2a in bypass) or two digital lines per Type 2/2a cell",
                Derived,
                "from the I/O cell list",
            ),
            fact(
                "analogue bypass through Type 2 cells",
                "unbuffered; suitability for inter-chip links unknown",
                Assumed,
                "no source",
            ),
            fact("ACLK", "16 MHz typ, 40 MHz max", Verified, "DS21 s1.3 p5"),
            fact(
                "clock tree",
                "SYS1/SYS2 = ACLK/(1..510); 6 clocks = SYSx/(1..510)",
                Verified,
                "UM s4.2.4; DS21 s1.5.6",
            ),
            fact(
                "CAB clock",
                "1 kHz min (25 C) .. 8 MHz max (CAM dependent; most CAMs <= 4 MHz)",
                Verified,
                "DS21 s1.5.6; MDPI 2024 s3 (secondary for 4 MHz)",
            ),
            fact(
                "op-amp offset",
                "3 mV typ / 18 mV max; 250 uV with auto-null",
                Verified,
                "DS21 s1.5.9 p16",
            ),
            fact(
                "op-amp noise",
                "300 nV/rtHz input-referred",
                Verified,
                "DS21 s1.5.9",
            ),
            fact(
                "output swing",
                "+-2.9 V differential",
                Verified,
                "DS21 s1.5.9",
            ),
            fact(
                "comparator",
                "offset 0.78/1.22 mV; hysteresis 0 or 10 mV; delay 1/2..3/2 Td + 25 ns",
                Verified,
                "DS21 s1.5.10 p18",
            ),
            fact(
                "supply current",
                "0.3 mA standby; 15 mA small; 42 mA nominal; 67/75 mA high",
                Verified,
                "DS21 s1.5.12 p19",
            ),
            fact(
                "power model",
                "Idd = 4.6 mA + 5.2 mA per active op-amp (fit of the three DS21 operating points)",
                Derived,
                "DS21 s1.5.12",
            ),
            fact("max dissipation", "0.25 W", Verified, "DS21 s1.5.12"),
            fact("full reconfiguration", "< 100 us", Verified, "AN309 p4"),
            fact(
                "parameter update",
                "a few us",
                Verified,
                "AN309 p4 (5 us used)",
            ),
            fact("auto-null settle", "~60 ms", Verified, "AN302"),
            fact(
                "configuration interface",
                "SPI slave (MODE=0) or SPI PROM master; primary + update configs; shadow SRAM",
                Verified,
                "UM s2, s4.1, s4.3, s5",
            ),
            fact(
                "bitstream format",
                "framing/ID/bank map public; CAB bank bit layout NOT public",
                Verified,
                "UM s5; no source for bank bits",
            ),
            fact(
                "vendor tool",
                "AnadigmDesigner2 (now distributed by Okika) generates .ahf and C reconfiguration code",
                Verified,
                "AD2 s7; HELP; okikadevices.com",
            ),
            fact(
                "multiplier CAM",
                "1 op-amp + 1 comparator + 1 SAR",
                Verified,
                "DS21 p19 note 1d",
            ),
            fact(
                "caps per CAM",
                "integrator 2+inputs, multiplier 3, LUT 2, PWL 2",
                Assumed,
                "not documented outside AD2 help",
            ),
            fact(
                "inputs per op-amp",
                "4 (SumDiff up to 4 inputs)",
                Secondary,
                "TM4 slides 18-26",
            ),
            fact(
                "unit cost",
                "~US$39 per chip (Pi.Ka: 4 chips for US$156)",
                Secondary,
                "okikadevices.com product page",
            ),
            fact(
                "unit capacitance",
                "unknown",
                Assumed,
                "not published; kT/C noise not modelled",
            ),
        ];
        if self.pika_measured {
            const SRC: &str = "measured on crowpi2 5 Dec 2026, crates/aarnn-an231 (pika latency/program/osc); docs/an231";
            const ROUTING_SRC: &str = "measured on crowpi2 5, 7 and 9 Dec 2026 through the routing probes (crates/aarnn-an231 routing::bilinear_probe, lut_filter_probe, examples/leak_probe; tests/data/sweeps); docs/an231/routing.md";
            const RHYTHM_SRC: &str = "measured on crowpi2 5 Dec 2026, `ames experiment rhythm` through pika serve (band/rhythm/calibrate); docs/ames/gap-assessment.md";
            facts.extend([
                fact(
                    "parameter update (Pi.Ka host)",
                    "16-byte update frame: ~25 us host-to-effect at 32 MHz SPI, ~75 us at 4 MHz; applied within one output period, no reset",
                    Measured,
                    SRC,
                ),
                fact(
                    "full reconfiguration (Pi.Ka host)",
                    "resets all four chips; >= 1 ms reset + 445-byte stream (0.94 ms at 4 MHz) + ACTIVATE within 10 ms; 12 ms bound used",
                    Measured,
                    SRC,
                ),
                fact(
                    "sine oscillator CAM",
                    "f = f_cab/2pi * sqrt(C3*C6/((C0+C1)(C4+C5))) in CAB bank A bytes 0-7; tuned live 500 Hz-300 kHz within 0.3 %",
                    Measured,
                    SRC,
                ),
                fact("Clock0 divider", "bank 00 byte 7 = divisor / 2 (written with WRITE_DATA_CLK)", Measured, SRC),
                fact(
                    "host readback",
                    "none: MISO not connected on the Pi.Ka; the host keeps the configuration record",
                    Verified,
                    "Pi.Ka Quick Start schematic p19",
                ),
                fact(
                    "output observation",
                    "IO5P/IO5N of each chip as Pi GPIO levels, ~14 MS/s sampling (frequency/duty only, no amplitude)",
                    Measured,
                    SRC,
                ),
                fact(
                    "rhythm generator (open loop)",
                    "one sine oscillator per chip (Okika routing); one CAB clock per chip covers a band of up to ~200:1; capacitor-only updates; EEG bands 1-80 Hz, 20 held-out targets: mean |error| 0.33 %, max 0.79-0.99 % with per-code capacitor calibration over two runs (0.50 % / 2.30 % without)",
                    Measured,
                    RHYTHM_SRC,
                ),
                fact(
                    "rhythm update rate",
                    "bus write + status check 53-107 us median; 885 updates/s sustained by a local client (synthesis 0.4 us memoised, 29 us first visit)",
                    Measured,
                    RHYTHM_SRC,
                ),
                fact(
                    "capacitor array mismatch (chip 0, CAB1)",
                    "codes >= 128 within ~0.5 % of nominal except binary-weighted steps (coupling arrays' upper half -2.2 %); small integrator codes carry ~+7 units of parasitic; sweep of 1525 codes in 143 s",
                    Measured,
                    RHYTHM_SRC,
                ),
                fact(
                    "frequency measurement precision at 5-12 Hz",
                    "0.14-0.21 % s.d. per ~6-period GPIO measurement (0.4 % range); closed-loop targets tighter than this cannot be verified",
                    Measured,
                    RHYTHM_SRC,
                ),
                fact(
                    "CAB clock (measured floor)",
                    "62.7 Hz: the FilterBilinear peak ratios held on prescaled CAB clocks of 51.3 kHz, 10 kHz, 2.5 kHz, 1 kHz and 250 Hz (7 Dec: 35 comparisons, mean 0.32 %, max 2.09 %) and 250 Hz, 125 Hz and 62.7 Hz (9 Dec: 24 comparisons, mean 0.21 %, max 0.51 %, tau up to 4.07 s); SYS1 prescaler 250 with Clock0 255; below 62.7 Hz untested (the codes reach 61.5 Hz)",
                    Measured,
                    ROUTING_SRC,
                ),
                fact(
                    "slow-clock leak (FilterBilinear)",
                    "G = 2 +- 2 Cout units x Hz across the integrator (CAB4, chip 0, SoC 53-56 C): the filter's phase at Cout 1-2 against the design on 1 kHz, 250 Hz, 125 Hz and 62.7 Hz CAB clocks (fit 2.0 +- 0.7 over 20 comparisons; the 13 derived from the 0.68 % level fall at 62.7 Hz is excluded); tau and DC gain scale by Cout / (Cout + G / f_clk): at Cint 255, Cout 1 within 3 +- 3 % of the model on 62.7 Hz (tau 4.07 s), about 0.8 % per second of tau; gain at Cout 1-12 within 0.7 % of the model on 125 Hz-1 kHz; temperature dependence not resolved",
                    Measured,
                    ROUTING_SRC,
                ),
                fact(
                    "switched-capacitor low pass (FilterBilinear CAM)",
                    "gain Cin/Cout, tau = (2 Cint + Cout) / (2 Cout f_clk): at 4 MHz 16 ratios mean 1.5 % (40 and 120 kHz within 1.1 %); on slow clocks tau 5-100 ms within 0.48 % (14 comparisons), peak ratios up to tau 1.02 s at 250 Hz and 4.07 s at 62.7 Hz (within 0.51 %); phase at Cout 1-2 and Cint 255 against the design within 0.6 deg of the model on 125 Hz-1 kHz with a CAB2 input (1.2 deg on 62.7 Hz)",
                    Measured,
                    ROUTING_SRC,
                ),
                fact(
                    "switched-capacitor integrator (OscillatorTriSqr CAM)",
                    "period 1.50 (C4 + C5)(1/C6 + 1/C7) / f_clk + 1.96 / f_clk, duty (1/C7)/(1/C6 + 1/C7): 44 sweep points, period mean 0.33 %, max 1.2 %, duty within 0.003",
                    Measured,
                    ROUTING_SRC,
                ),
                fact(
                    "host-written input (PeriodicWave LUT into FilterBilinear)",
                    "a 256-sample LUT written as configuration data reaches the filter (FPAASonar FPAA1, B6 = 08): gain within 0.9 % at 4 MHz; Cint/Cout ratios deviate up to 6.9 % at 4 MHz and 17 % on slow clocks; the filter output itself is read only through band passes or a comparator",
                    Measured,
                    ROUTING_SRC,
                ),
                fact(
                    "update stall (open issue)",
                    "on a prescaled clock some full oscillator code sets leave the chips mid-frame (ACTIVATE and CFGFLG_B low, ERR_B high), repeatably for that code set; recovered by a heal (~130 ms) and avoiding the code set; root cause unknown",
                    Measured,
                    RHYTHM_SRC,
                ),
            ]);
        }
        facts
    }
}

/// Nearest ratio p/q with 1 <= p, q <= max_units (capacitor-ratio
/// quantisation). Returns (realised, clamped).
pub fn best_ratio(c: f64, max_units: u32) -> (f64, bool) {
    let mx = f64::from(max_units);
    if !c.is_finite() || c <= 0.0 {
        return (0.0, false);
    }
    if c < 1.0 / mx {
        return (1.0 / mx, true);
    }
    if c > mx {
        return (mx, true);
    }
    let mut best = (f64::INFINITY, c);
    for q in 1..=max_units {
        let p = (c * f64::from(q)).round();
        if p >= 1.0 && p <= mx {
            let r = p / f64::from(q);
            let e = (r - c).abs();
            if e < best.0 {
                best = (e, r);
                if e == 0.0 {
                    break;
                }
            }
        }
    }
    (best.1, false)
}

/// Per-block switched-capacitor coefficient rates in biological 1/ms:
/// integrator input gains (scaled between signal ranges) and leak.
pub fn block_rates(circuit: &Circuit, i: usize) -> Vec<f64> {
    let b = &circuit.blocks[i];
    let mut r = Vec::new();
    if let Primitive::Integrator { leak_per_ms, .. } = b.prim {
        if leak_per_ms > 0.0 {
            r.push(leak_per_ms);
        }
        for t in &b.inputs {
            let s = circuit.blocks[t.from].scale.units_per_volt / b.scale.units_per_volt;
            let x = (t.gain * s).abs();
            if x > 0.0 && t.from != i {
                r.push(x);
            }
        }
    }
    r
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ClockReport {
    pub violations: Vec<String>,
    /// Coefficients that had to be clamped to the capacitor-ratio range.
    pub clamped_coefficients: usize,
}

/// Assign analogue blocks to at most `clock_domains` clocks derived from
/// ACLK by two divider stages, so every integrator coefficient (rate / f)
/// lies in [1/255, 1/oversampling]. Combinational blocks and comparators get the fastest
/// clock (comparator timing resolution). Writes `circuit.clocks` and block
/// domains; returns violations instead of failing.
pub fn plan_clocks(circuit: &mut Circuit, dev: &DeviceModel, oversampling: f64) -> ClockReport {
    let mut rep = ClockReport::default();
    let k = 1000.0 / circuit.time_scale; // bio 1/ms -> hardware Hz
    let units = f64::from(dev.cap_units_max);
    // Required [f_lo, f_hi] per integrator.
    let mut need: Vec<(usize, f64, f64)> = Vec::new();
    for i in 0..circuit.blocks.len() {
        if !circuit.blocks[i].domain.is_analogue() || !circuit.blocks[i].prim.is_integrator() {
            continue;
        }
        let r = block_rates(circuit, i);
        if r.is_empty() {
            continue;
        }
        let rmax = r.iter().cloned().fold(0.0, f64::max) * k;
        let rmin = r.iter().cloned().fold(f64::INFINITY, f64::min) * k;
        let lo = (oversampling.max(1.0) * rmax).max(dev.cab_clock_min_hz);
        let hi = (units * rmin).min(dev.cab_clock_max_hz);
        need.push((i, lo, hi));
    }
    // Candidate frequencies from one SYS divider per pass; try the two SYS
    // dividers that cover the requirement span best.
    let lattice = |s: u32| -> Vec<f64> {
        (1..=dev.div_max)
            .map(|d| dev.aclk_hz / f64::from(s * d))
            .collect()
    };
    let sys_options = [1u32, 2, 4, 8, 16, 32, 64, 128, 255, 510];
    // (unassigned count, domains (sys, div, f), assignment per need).
    type Plan = (usize, Vec<(u32, u32, f64)>, Vec<usize>);
    let mut best_plan: Option<Plan> = None;
    for &s1 in &sys_options {
        for &s2 in &sys_options {
            if s2 < s1 {
                continue;
            }
            let mut freqs: Vec<(f64, u32, u32)> = Vec::new();
            for &s in &[s1, s2] {
                for (d, f) in lattice(s).into_iter().enumerate() {
                    freqs.push((f, s, d as u32 + 1));
                }
            }
            freqs.sort_by(|a, b| b.0.total_cmp(&a.0));
            // Greedy domain opening, fastest requirements first.
            let mut order: Vec<usize> = (0..need.len()).collect();
            order.sort_by(|&a, &b| need[b].1.total_cmp(&need[a].1));
            let mut domains: Vec<(u32, u32, f64)> = Vec::new();
            let mut assign = vec![usize::MAX; need.len()];
            let mut bad = 0usize;
            for &j in &order {
                let (_, lo, hi) = need[j];
                if let Some(di) = domains
                    .iter()
                    .position(|&(_, _, f)| f >= lo * 0.999 && f <= hi * 1.001)
                {
                    assign[j] = di;
                    continue;
                }
                if domains.len() < dev.clock_domains as usize - 1
                    && let Some(&(f, s, d)) = freqs
                        .iter()
                        .filter(|x| x.0 >= lo * 0.999 && x.0 <= hi * 1.001)
                        .min_by(|a, b| a.0.total_cmp(&b.0))
                {
                    domains.push((s, d, f));
                    assign[j] = domains.len() - 1;
                    continue;
                }
                bad += 1;
            }
            if best_plan
                .as_ref()
                .is_none_or(|(b, d, _)| bad < *b || (bad == *b && domains.len() < d.len()))
            {
                best_plan = Some((bad, domains, assign));
            }
            if best_plan.as_ref().is_some_and(|(b, _, _)| *b == 0) {
                break;
            }
        }
        if best_plan.as_ref().is_some_and(|(b, _, _)| *b == 0) {
            break;
        }
    }
    let (_, mut domains, mut assign) = best_plan.unwrap_or((0, Vec::new(), Vec::new()));
    // Unassigned integrators: nearest existing domain (recorded) or a new one.
    for (j, a) in assign.iter_mut().enumerate() {
        if *a != usize::MAX {
            continue;
        }
        let (i, lo, hi) = need[j];
        rep.violations.push(format!(
            "{}: needs a clock in [{:.0}, {:.0}] Hz (coefficients span more than the 8-bit capacitor ratio range or the CAB clock limits)",
            circuit.blocks[i].id, lo, hi
        ));
        let target = if hi >= lo {
            lo
        } else {
            hi.max(dev.cab_clock_min_hz)
        };
        if domains.is_empty() || domains.len() < dev.clock_domains as usize - 1 {
            let d = (dev.aclk_hz / target)
                .round()
                .clamp(1.0, f64::from(dev.div_max)) as u32;
            domains.push((1, d, dev.aclk_hz / f64::from(d)));
            *a = domains.len() - 1;
        } else {
            *a = domains
                .iter()
                .enumerate()
                .min_by(|x, y| {
                    (x.1.2.ln() - target.ln())
                        .abs()
                        .total_cmp(&(y.1.2.ln() - target.ln()).abs())
                })
                .map(|(k, _)| k)
                .unwrap_or(0);
        }
    }
    // The comparator / combinational clock: fastest allowed.
    let fast_div = (dev.aclk_hz / dev.comparator_clock_max_hz).ceil().max(1.0) as u32;
    domains.push((1, fast_div, dev.aclk_hz / f64::from(fast_div)));
    let fast = (domains.len() - 1) as u8;
    circuit.clocks = domains
        .iter()
        .enumerate()
        .map(|(id, &(s, d, f))| ClockDomain {
            id: id as u8,
            f_hw_hz: f,
            sys_div: s,
            clk_div: d,
        })
        .collect();
    for b in circuit.blocks.iter_mut() {
        if b.domain.is_analogue() {
            b.domain = Domain::Analogue { clock: fast };
        }
    }
    for (j, &(i, _, _)) in need.iter().enumerate() {
        circuit.blocks[i].domain = Domain::Analogue {
            clock: assign[j] as u8,
        };
    }
    // Count coefficients that cannot be realised at the chosen clock.
    for i in 0..circuit.blocks.len() {
        if let Domain::Analogue { clock } = circuit.blocks[i].domain {
            let f = circuit.clocks[usize::from(clock)].f_hw_hz;
            for r in block_rates(circuit, i) {
                let (_, clamped) = best_ratio(r * k / f, dev.cap_units_max);
                if clamped {
                    rep.clamped_coefficients += 1;
                }
            }
        }
    }
    if rep.clamped_coefficients > 0 {
        rep.violations.push(format!(
            "{} coefficient(s) outside the 8-bit capacitor ratio range at their clock",
            rep.clamped_coefficients
        ));
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ratio_quantisation() {
        let (r, c) = best_ratio(0.1234, 255);
        assert!(!c);
        assert!((r - 0.1234).abs() < 1e-4);
        assert_eq!(best_ratio(1e-4, 255), (1.0 / 255.0, true));
        assert_eq!(best_ratio(1000.0, 255), (255.0, true));
    }

    #[test]
    fn power_model_matches_datasheet_points() {
        let d = An231e04::default();
        // DS21: 15 mA with 2 op-amps active; 67 mA with 12.
        assert!((d.power_w(2) / 3.3 * 1000.0 - 15.0).abs() < 0.5);
        assert!((d.power_w(12) / 3.3 * 1000.0 - 67.0).abs() < 0.5);
        assert!(d.power_w(100) <= 0.25);
        assert!(d.facts().iter().any(|f| f.status == FactStatus::Assumed));
    }

    #[test]
    fn pika_measured_profile_carries_measured_costs_and_facts() {
        let d = An231e04::pika_measured();
        assert_eq!(d.model.reconfig_param_s, 25.0e-6);
        assert_eq!(d.model.reconfig_full_s, 12.0e-3);
        let measured = d
            .facts()
            .iter()
            .filter(|f| f.status == FactStatus::Measured)
            .count();
        assert!(measured >= 4, "{measured} measured facts");
        assert_eq!(d.model.cab_clock_min_hz, PIKA_MEASURED_CAB_CLOCK_MIN_HZ);
        assert_eq!(An231e04::default().model.cab_clock_min_hz, 1.0e3);
        assert!(
            An231e04::default()
                .facts()
                .iter()
                .all(|f| f.status != FactStatus::Measured)
        );
    }
}
