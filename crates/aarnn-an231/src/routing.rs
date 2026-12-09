// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Decoded AN231E04 resources beyond the sine oscillator: chip clocks and
//! power, the CAB switch layouts seen in public designs and the bytes that
//! select their inputs, the IO5 digital output selector, the look-up table,
//! and parameter models for the first-order bilinear filter, the inverting
//! gain stage and the band-pass biquad. The evidence and the confidence of
//! every item are in `docs/an231/routing.md`.
//!
//! Sources, all openly licensed: Okika's five Pi.Ka samples (pikapy, MIT-0)
//! and the five primary configurations of Okika's FPAASonar (MIT), whose
//! DynAMx-generated C code also names each CAM's capacitor addresses, its
//! clock and the algorithms that turn parameters into capacitor codes. No
//! vendor binary was decompiled.
//!
//! What this module does not know: the meaning of the switch bytes inside a
//! layout (they are reproduced as templates), and the IO-cell routing in
//! banks 01-02 beyond the IO5 output selector. So a configuration can only be
//! built from layouts and input codes that occur in a public design or were
//! identified on the Pi.Ka (crowpi2), and [`CabConfig::set_input`] refuses
//! any other source.

use crate::cam::{CamError, cab_bank_a};
use crate::config::BANK_BYTES;
use crate::image::ConfigImage;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// How well an item is established.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Measured on the Pi.Ka (crowpi2).
    Hardware,
    /// Stated by vendor-generated code or documentation for this chip, and
    /// consistent with every public design.
    Vendor,
    /// Consistent with every public design that varies it; not measured.
    Inferred,
    /// Fits the few designs that vary it, with alternatives left open.
    Hypothesis,
}

// ---------------------------------------------------------------------------
// Bank 00: clocks and power
// ---------------------------------------------------------------------------

/// Bank 00 bytes holding the Clock0..Clock5 divider codes. The order is the
/// DynAMx-generated `ot_FPAAn_Clocks` table (bytes 0-11: Clock5 delay,
/// Clock5, Clock4 delay, Clock4, Clock3, Clock2, Clock1, Clock0, power-ups,
/// SYS1, SYS2, SYS select), checked against the primary bytes of all ten
/// public designs.
pub const CLOCK_DIVIDER_BYTES: [u8; 6] = [7, 6, 5, 4, 3, 1];
/// Bank 00 bytes holding the Clock4 and Clock5 delay periods.
pub const CLOCK_DELAY_BYTES: [u8; 2] = [2, 0];
pub const CLOCK_POWER_BYTE: u8 = 8;
pub const SYS1_BYTE: u8 = 9;
pub const SYS2_BYTE: u8 = 10;
pub const SYS_SELECT_BYTE: u8 = 11;
/// Analogue power (generated `GetApexSleepData`): 0x80 always, 0x01 analogue
/// cells up, 0x70 VMR up, 0x02 watchdog.
pub const POWER_BYTE: u8 = 17;

/// The chip's clock tree and power bits (bank 00).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChipClocks {
    /// Divider codes of Clock0..Clock5; divisor = 2 x code, code 0 = 1.
    pub dividers: [u8; 6],
    /// Delay periods of Clock4 and Clock5.
    pub delays: [u8; 2],
    /// Bit 0 master enable, bits 2..5 Clock0..Clock3 power-up.
    pub power_ups: u8,
    /// SYS1 and SYS2 prescalers: ACLK / (2 x code), code 0 = none.
    pub sys1: u8,
    pub sys2: u8,
    /// Which clocks run from SYS2. 0x40 in every public design, all of which
    /// run every clock from SYS1 (the generated flag table says so); the
    /// encoding is not decoded.
    pub sys_select: u8,
    pub power: u8,
}

impl ChipClocks {
    /// Read bank 00 (undefined bytes are their reset value 0).
    pub fn decode(image: &ConfigImage) -> Self {
        let g = |b: u8| image.get(0x00, b).unwrap_or(0);
        Self {
            dividers: CLOCK_DIVIDER_BYTES.map(g),
            delays: CLOCK_DELAY_BYTES.map(g),
            power_ups: g(CLOCK_POWER_BYTE),
            sys1: g(SYS1_BYTE),
            sys2: g(SYS2_BYTE),
            sys_select: g(SYS_SELECT_BYTE),
            power: g(POWER_BYTE),
        }
    }

    /// (byte, value) for every field, in bank 00.
    pub fn bytes(&self) -> Vec<(u8, u8)> {
        let mut out: Vec<(u8, u8)> = CLOCK_DIVIDER_BYTES
            .iter()
            .copied()
            .zip(self.dividers)
            .chain(CLOCK_DELAY_BYTES.iter().copied().zip(self.delays))
            .collect();
        out.extend([
            (CLOCK_POWER_BYTE, self.power_ups),
            (SYS1_BYTE, self.sys1),
            (SYS2_BYTE, self.sys2),
            (SYS_SELECT_BYTE, self.sys_select),
            (POWER_BYTE, self.power),
        ]);
        out.sort_unstable();
        out
    }

    /// Write every field into `image` (bank 00 must then go out with
    /// WRITE_DATA_CLK).
    pub fn apply(&self, image: &mut ConfigImage) -> Result<(), CamError> {
        for (byte, value) in self.bytes() {
            image.set(0x00, byte, value)?;
        }
        Ok(())
    }

    pub fn divisor(code: u8) -> u32 {
        if code == 0 { 1 } else { 2 * u32::from(code) }
    }

    /// Frequency of Clock`n` (0..=5), assuming it runs from SYS1 as in every
    /// public design.
    pub fn clock_hz(&self, aclk_hz: f64, n: usize) -> Option<f64> {
        let code = *self.dividers.get(n)?;
        Some(
            aclk_hz / (f64::from(Self::divisor(self.sys1).max(1)) * f64::from(Self::divisor(code))),
        )
    }

    /// Power-up bit of Clock0..Clock3 (None for Clock4/5: their bits are
    /// not identified).
    pub fn clock_powered(&self, n: usize) -> Option<bool> {
        (n < 4).then_some(self.power_ups & 1 != 0 && self.power_ups & (1 << (2 + n.min(3))) != 0)
    }

    pub fn analog_powered(&self) -> bool {
        self.power & 0x01 != 0
    }

    pub fn vmr_powered(&self) -> bool {
        self.power & 0x70 == 0x70
    }
}

// ---------------------------------------------------------------------------
// One CAB
// ---------------------------------------------------------------------------

/// A CAB's two shadow banks (A = 03/05/07/09, B = the next bank). Bytes 0-7
/// of bank A are the eight capacitor arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CabImage {
    pub a: [Option<u8>; 32],
    pub b: [Option<u8>; 32],
}

impl CabImage {
    pub fn read(image: &ConfigImage, cab: u8) -> Result<Self, CamError> {
        let bank = cab_bank_a(cab)?;
        let mut out = Self {
            a: [None; 32],
            b: [None; 32],
        };
        for i in 0..BANK_BYTES {
            out.a[i] = image.get(bank, i as u8);
            out.b[i] = image.get(bank + 1, i as u8);
        }
        Ok(out)
    }

    /// Write every defined byte into CAB `cab` (any CAB: layouts relocate
    /// by bank offset).
    pub fn write(&self, image: &mut ConfigImage, cab: u8) -> Result<(), CamError> {
        let bank = cab_bank_a(cab)?;
        for i in 0..BANK_BYTES {
            if let Some(v) = self.a[i] {
                image.set(bank, i as u8, v)?;
            }
            if let Some(v) = self.b[i] {
                image.set(bank + 1, i as u8, v)?;
            }
        }
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.a.iter().chain(&self.b).all(Option::is_none)
    }

    fn get(&self, at: At) -> Option<u8> {
        match at {
            At::A(i) => self.a[usize::from(i)],
            At::B(i) => self.b[usize::from(i)],
        }
    }

    fn set(&mut self, at: At, v: Option<u8>) {
        match at {
            At::A(i) => self.a[usize::from(i)] = v,
            At::B(i) => self.b[usize::from(i)] = v,
        }
    }
}

/// A byte position inside a CAB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum At {
    A(u8),
    B(u8),
}

/// What a variable byte of a layout holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    /// Capacitor array `i` (bank A byte `i`), code = value in units.
    Capacitor(u8),
    /// Bank B byte 0. Bits 0-1 select the CAB clock (00 Clock0, 01 Clock1,
    /// 10 Clock2); the other bits are fixed per layout. 0C -> 0D measured on
    /// crowpi2 (5 Dec 2026): OscillatorTriSqr 80.4 -> 309.5 kHz, Clock1 being
    /// 4x Clock0.
    Clock,
    /// Selects the source of input `slot` (see [`SOURCE_CODES`]).
    Input(u8),
    /// Varies between public designs; not decoded.
    Unknown,
}

/// Where a layout's input comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    /// The output of the CAM in CAB `n`.
    Cab(u8),
    /// An external input through an IO cell. The CAB-side code does not
    /// identify the cell (IO1 and IO2 share one code): bank 02 completes the
    /// path, and is not decoded.
    IoLine,
}

/// A switch layout seen in a public design: every byte of the CAB except the
/// variable ones is fixed. Names give the CAMs the generated code places in
/// that CAB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CabLayout {
    /// OscillatorSine (Okika `4osc` CAB1, `4osc_comp` CAB4).
    OscillatorSine,
    /// Comparator slicing another CAB (Okika `4osc_comp` CAB1).
    Comparator,
    /// The comparator-type CAM of Okika `4osc_sawsq` CAB1 (options unknown).
    SawSqComparator,
    /// OscillatorSawSqr (Okika `4osc_sawsq` CAB4).
    OscillatorSawSqr,
    /// OscillatorTriSqr, square output (Okika `4osc_sq` CAB1).
    OscillatorTriSqr,
    /// FilterBiquad, band pass (FPAASonar CAB2 and CAB3).
    FilterBiquad,
    /// GainInv + FilterBilinear (low pass) + dual-input Comparator
    /// (FPAASonar FPAA1 CAB4, FPAA3 CAB1).
    GainBilinearComparator,
    /// GainInv + PeriodicWave (LUT) + Comparator (FPAASonar FPAA1 CAB1,
    /// FPAA3 CAB4).
    GainWaveComparator,
}

/// Templates as "hex hex .." strings (`..` = not written). Variable bytes
/// carry the value of the first design listed.
struct Template {
    layout: CabLayout,
    a: &'static str,
    b: &'static str,
    variable: &'static [(At, Role)],
}

const CAPS8: [(At, Role); 8] = [
    (At::A(0), Role::Capacitor(0)),
    (At::A(1), Role::Capacitor(1)),
    (At::A(2), Role::Capacitor(2)),
    (At::A(3), Role::Capacitor(3)),
    (At::A(4), Role::Capacitor(4)),
    (At::A(5), Role::Capacitor(5)),
    (At::A(6), Role::Capacitor(6)),
    (At::A(7), Role::Capacitor(7)),
];

macro_rules! vars {
    ($($extra:expr),* $(,)?) => {
        &[
            CAPS8[0], CAPS8[1], CAPS8[2], CAPS8[3], CAPS8[4], CAPS8[5], CAPS8[6], CAPS8[7],
            (At::B(0), Role::Clock),
            $($extra),*
        ]
    };
}

const TEMPLATES: [Template; 8] = [
    Template {
        layout: CabLayout::OscillatorSine,
        a: "EF EE 02 3C EA EA 3B 02 .. .. .. .. .. 84 00 00 00 20 00 20 01 12 01 82 00 30 00 10 01 12 01 81",
        b: "0C .. .. .. .. .. .. .. .. 03 01 00 00 20 00 20 01 31 01 82 00 05 00 30 00 10 00 05 05 15 01 81",
        variable: vars!(),
    },
    Template {
        layout: CabLayout::Comparator,
        a: "FC BD .. .. .. .. .. .. .. .. .. .. .. .. .. 08 01 1C 01 84 .. .. .. .. .. .. .. .. .. .. .. ..",
        b: "0C .. .. .. .. .. .. .. 01 07 01 02 01 51 01 84 .. .. .. .. .. .. .. .. .. .. .. .. .. .. .. ..",
        variable: vars!((At::A(17), Role::Input(0))),
    },
    Template {
        layout: CabLayout::SawSqComparator,
        a: "FC BD .. .. .. .. .. .. .. .. .. .. .. .. .. 08 01 10 01 84 .. .. .. .. .. .. .. .. .. .. .. ..",
        b: "0C 00 04 .. .. .. .. .. .. 03 01 02 01 51 01 84 .. .. .. .. .. .. .. .. .. .. .. .. .. .. .. ..",
        variable: vars!((At::A(17), Role::Input(0))),
    },
    Template {
        layout: CabLayout::OscillatorSawSqr,
        a: "A3 F2 00 00 00 F5 F5 0F .. .. .. .. .. .. .. 08 01 13 01 84 .. .. .. .. .. .. .. .. .. 30 00 10",
        b: "0C .. .. .. .. .. .. .. .. 03 01 02 01 51 01 84 .. .. .. .. .. .. .. 30 00 10 5D 05 01 51 01 81",
        variable: vars!((At::A(17), Role::Unknown)),
    },
    Template {
        layout: CabLayout::OscillatorTriSqr,
        a: "FF FC BD BD F8 F8 1F 1F .. .. .. .. .. 8C 00 00 00 20 01 28 2D 41 0D 82 00 30 00 10 2D 41 01 81",
        b: "0C 00 04 .. .. .. .. .. .. 3B 01 00 01 12 01 82 3D 51 1D 82 00 07 00 30 00 10 00 05 3D 51 01 81",
        variable: vars!(),
    },
    Template {
        layout: CabLayout::FilterBiquad,
        a: "46 46 0D 09 82 94 94 13 .. .. .. .. .. .. .. .. .. 20 00 20 01 12 01 82 01 1F 01 82 00 30 00 10",
        b: "0C .. .. .. .. .. .. .. .. .. .. .. .. 20 00 20 01 31 01 82 00 05 00 30 00 10 00 05 01 12 01 81",
        variable: vars!((At::A(25), Role::Input(0))),
    },
    Template {
        layout: CabLayout::GainBilinearComparator,
        a: "00 FF FF 99 99 B9 0C 0C .. .. .. .. .. 08 08 .. .. .. .. .. .. 20 00 20 00 40 00 20 01 13 01 81",
        b: "0C .. .. .. .. .. 08 00 01 27 01 00 01 12 01 82 01 14 01 82 00 05 00 30 00 10 00 05 01 1A 01 81",
        variable: vars!((At::B(6), Role::Input(0)), (At::B(29), Role::Input(1))),
    },
    Template {
        layout: CabLayout::GainWaveComparator,
        a: ".. 11 11 FF FF 55 FF 80 .. .. .. .. .. 84 .. .. .. .. .. .. .. 20 00 20 00 90 00 20 01 14 00 10",
        b: "CE .. .. .. .. .. .. .. .. 07 01 00 02 12 02 82 02 19 02 82 00 05 01 13 00 10 81 05 01 15 00 10",
        variable: vars!(
            (At::A(25), Role::Input(0)),
            (At::B(17), Role::Input(0)),
            (At::B(1), Role::Unknown),
            (At::B(2), Role::Unknown),
            (At::B(3), Role::Unknown),
            (At::B(4), Role::Unknown),
            (At::B(5), Role::Unknown),
            (At::B(6), Role::Unknown),
            (At::B(7), Role::Unknown),
            (At::B(8), Role::Unknown),
        ),
    },
];

fn parse_row(s: &str) -> [Option<u8>; 32] {
    let mut out = [None; 32];
    for (i, t) in s.split_whitespace().enumerate() {
        out[i] = u8::from_str_radix(t, 16).ok();
    }
    out
}

impl CabLayout {
    pub const ALL: [CabLayout; 8] = [
        Self::OscillatorSine,
        Self::Comparator,
        Self::SawSqComparator,
        Self::OscillatorSawSqr,
        Self::OscillatorTriSqr,
        Self::FilterBiquad,
        Self::GainBilinearComparator,
        Self::GainWaveComparator,
    ];

    fn template(self) -> &'static Template {
        TEMPLATES
            .iter()
            .find(|t| t.layout == self)
            .expect("every layout has a template")
    }

    /// The layout's bytes as first seen (variable bytes included).
    pub fn reference(self) -> CabImage {
        let t = self.template();
        CabImage {
            a: parse_row(t.a),
            b: parse_row(t.b),
        }
    }

    /// The bytes that vary between instances, with their role.
    pub fn variable(self) -> &'static [(At, Role)] {
        self.template().variable
    }

    /// Bits of bank B byte 0 that are fixed by the layout (the rest select
    /// the clock).
    fn clock_fixed_bits(self) -> u8 {
        self.reference().b[0].unwrap_or(0) & !0x03
    }

    /// The capacitor roles the generated code gives the CAMs of this layout
    /// (bank A byte index, name).
    pub fn capacitor_roles(self) -> &'static [(u8, &'static str)] {
        match self {
            Self::OscillatorSine => &[
                (0, "integrator 1a"),
                (1, "integrator 1b"),
                (2, "amplitude 1"),
                (3, "coupling 1"),
                (4, "integrator 2a"),
                (5, "integrator 2b"),
                (6, "coupling 2"),
                (7, "amplitude 2"),
            ],
            Self::Comparator | Self::SawSqComparator => {
                &[(0, "threshold reference C0"), (1, "threshold C1")]
            }
            Self::OscillatorSawSqr | Self::OscillatorTriSqr => &[],
            Self::FilterBiquad => &[
                (0, "CB2"),
                (1, "CB1"),
                (2, "C4"),
                (3, "C3"),
                (4, "Cp"),
                (5, "CA2"),
                (6, "CA1"),
                (7, "C2"),
            ],
            Self::GainBilinearComparator => &[
                (1, "GainInv Cout"),
                (2, "GainInv aCout"),
                (3, "GainInv Cin"),
                (4, "GainInv aCin"),
                (5, "FilterBilinear Cint"),
                (6, "FilterBilinear Cout"),
                (7, "FilterBilinear Cin"),
            ],
            Self::GainWaveComparator => &[
                (1, "GainInv Cout"),
                (2, "GainInv aCout"),
                (3, "GainInv Cin"),
                (4, "GainInv aCin"),
                (5, "PeriodicWave Cout"),
            ],
        }
    }
}

/// Input codes: (layout, input slot, destination CAB, code, source,
/// evidence). The code is the low nibble of the slot byte (high nibble of
/// bank A byte 25 in [`CabLayout::GainWaveComparator`]); the other nibble is
/// fixed by the layout. Rows whose evidence starts with "crowpi2" were
/// identified on the Pi.Ka on 9 Dec 2026 by the frequency that arrived (each
/// candidate source CAB ran an oscillator of its own frequency; data:
/// `tests/data/sweeps/mux_*`); the others are public designs' values. Where a
/// source has two codes (one per op-amp of the source CAB), the first listed
/// is the one used.
///
/// Slot 1 of [`CabLayout::GainBilinearComparator`] (bank B byte 29) is the
/// FilterBilinear's input; its comparator's input is bank B byte 6
/// ([`GBC_COMPARATOR_INPUT_CODES`]).
pub const SOURCE_CODES: &[(CabLayout, u8, u8, u8, Source, &str)] = &[
    (
        CabLayout::FilterBiquad,
        0,
        2,
        0xF,
        Source::Cab(4),
        "sonar FPAA1/2/4/5",
    ),
    (
        CabLayout::FilterBiquad,
        0,
        2,
        0xB,
        Source::Cab(1),
        "sonar FPAA3",
    ),
    (
        CabLayout::FilterBiquad,
        0,
        3,
        0x8,
        Source::Cab(2),
        "sonar FPAA1-5",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xC,
        Source::Cab(4),
        "okika 4osc_comp",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xD,
        Source::Cab(4),
        "crowpi2 9 Dec (CAB4's other op-amp)",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xE,
        Source::Cab(2),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xF,
        Source::Cab(2),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xA,
        Source::Cab(3),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::Comparator,
        0,
        1,
        0xB,
        Source::Cab(3),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::GainBilinearComparator,
        1,
        4,
        0xA,
        Source::Cab(1),
        "sonar FPAA1/2/4/5",
    ),
    (
        CabLayout::GainBilinearComparator,
        1,
        4,
        0x8,
        Source::Cab(2),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::GainBilinearComparator,
        1,
        4,
        0xC,
        Source::Cab(3),
        "crowpi2 9 Dec",
    ),
    (
        CabLayout::GainBilinearComparator,
        1,
        1,
        0xC,
        Source::Cab(4),
        "sonar FPAA3",
    ),
    (
        CabLayout::GainWaveComparator,
        0,
        1,
        0x9,
        Source::IoLine,
        "sonar FPAA1 (IO2), FPAA4 (IO1)",
    ),
    (
        CabLayout::GainWaveComparator,
        0,
        1,
        0x7,
        Source::IoLine,
        "sonar FPAA2 (IO3), FPAA5 (IO7)",
    ),
    (
        CabLayout::GainWaveComparator,
        0,
        4,
        0xF,
        Source::IoLine,
        "sonar FPAA3 (IO4)",
    ),
];

/// [`CabLayout::GainBilinearComparator`] bank B byte 6 (slot 0, whole
/// byte): the comparator's input, one bit per op-amp of each other CAB:
/// (destination CAB, code, source, evidence). Public values: 08 in CAB4
/// (FPAASonar FPAA1/2/4/5) and 20 in CAB1 (FPAA3), both the band pass in
/// CAB3, as the sonar's data flow (band pass, then comparator) has it. The
/// other codes were identified on crowpi2 on 9 Dec 2026 by frequency (each
/// other CAB ran an oscillator of its own frequency, or, for 10 in CAB4, the
/// LUT of CAB1 on 7 Dec); the remaining pair (40/80 in CAB1, 01/02 in CAB4)
/// gave a static output, as the layout's own op-amps would (Inferred).
/// Within a pair the first listed is the one used. Until 9 Dec this byte
/// was taken for the filter input and byte 29 for the comparator's: the
/// public designs could not tell them apart, and every probe built on them
/// is the same chain under either reading.
pub const GBC_COMPARATOR_INPUT_CODES: &[(u8, u8, Source, &str)] = &[
    (1, 0x20, Source::Cab(3), "sonar FPAA3"),
    (1, 0x10, Source::Cab(3), "crowpi2 9 Dec"),
    (1, 0x01, Source::Cab(2), "crowpi2 9 Dec"),
    (1, 0x02, Source::Cab(2), "crowpi2 9 Dec"),
    (1, 0x04, Source::Cab(4), "crowpi2 9 Dec"),
    (1, 0x08, Source::Cab(4), "crowpi2 9 Dec"),
    (4, 0x08, Source::Cab(3), "sonar FPAA1/2/4/5"),
    (4, 0x04, Source::Cab(3), "crowpi2 9 Dec"),
    (4, 0x40, Source::Cab(2), "crowpi2 9 Dec"),
    (4, 0x80, Source::Cab(2), "crowpi2 9 Dec"),
    (4, 0x10, Source::Cab(1), "crowpi2 7 and 9 Dec"),
    (4, 0x20, Source::Cab(1), "crowpi2 9 Dec"),
];

/// A CAB decoded against a layout: the layout plus its variable bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CabConfig {
    pub layout: CabLayout,
    /// Values of `layout.variable()`, in that order.
    pub values: Vec<Option<u8>>,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RoutingError {
    #[error("no public design connects {layout:?} input {slot} in CAB{dest} to {wanted:?}")]
    UnseenSource {
        layout: CabLayout,
        slot: u8,
        dest: u8,
        wanted: Source,
    },
    #[error("CAB clock select {0} is not 0..=2 (Clock3 as a CAB clock is not seen)")]
    BadClock(u8),
    #[error("{0:?} has no capacitor {1}")]
    NoCapacitor(CabLayout, u8),
    #[error("composition: {0:?}")]
    Composition(CompositionNote),
    #[error(transparent)]
    Cam(#[from] CamError),
}

impl CabConfig {
    /// The layout's reference instance.
    pub fn reference(layout: CabLayout) -> Self {
        let img = layout.reference();
        Self {
            layout,
            values: layout
                .variable()
                .iter()
                .map(|(at, _)| img.get(*at))
                .collect(),
        }
    }

    /// Match a CAB against every layout: all fixed bytes (and whether they
    /// were written) must agree, and the fixed bits of bank B byte 0.
    pub fn identify(cab: &CabImage) -> Option<Self> {
        CabLayout::ALL.iter().find_map(|&layout| {
            let reference = layout.reference();
            let variable = layout.variable();
            let fixed_ok = (0..32u8).flat_map(|i| [At::A(i), At::B(i)]).all(|at| {
                variable.iter().any(|(v, _)| *v == at) || reference.get(at) == cab.get(at)
            });
            let clock_ok = cab.b[0].is_some_and(|b0| b0 & !0x03 == layout.clock_fixed_bits());
            (fixed_ok && clock_ok).then(|| Self {
                layout,
                values: variable.iter().map(|(at, _)| cab.get(*at)).collect(),
            })
        })
    }

    /// The CAB's bytes.
    pub fn image(&self) -> CabImage {
        let mut img = self.layout.reference();
        for ((at, _), v) in self.layout.variable().iter().zip(&self.values) {
            img.set(*at, *v);
        }
        img
    }

    fn index(&self, role: Role) -> Option<usize> {
        self.layout.variable().iter().position(|(_, r)| *r == role)
    }

    pub fn caps(&self) -> [u8; 8] {
        std::array::from_fn(|i| {
            self.index(Role::Capacitor(i as u8))
                .and_then(|j| self.values[j])
                .unwrap_or(0)
        })
    }

    pub fn set_cap(&mut self, i: u8, code: u8) -> Result<(), RoutingError> {
        let j = self
            .index(Role::Capacitor(i))
            .ok_or(RoutingError::NoCapacitor(self.layout, i))?;
        self.values[j] = Some(code);
        Ok(())
    }

    /// CAB clock select (bank B byte 0 bits 0-1): 0 = Clock0, 1 = Clock1,
    /// 2 = Clock2.
    pub fn clock(&self) -> u8 {
        self.index(Role::Clock)
            .and_then(|j| self.values[j])
            .unwrap_or(0)
            & 0x03
    }

    pub fn set_clock(&mut self, clock: u8) -> Result<(), RoutingError> {
        if clock > 2 {
            return Err(RoutingError::BadClock(clock));
        }
        let j = self
            .index(Role::Clock)
            .expect("every layout has a clock byte");
        self.values[j] = Some(self.layout.clock_fixed_bits() | clock);
        Ok(())
    }

    /// The source code of input `slot`, if the layout has one.
    pub fn input_code(&self, slot: u8) -> Option<u8> {
        let j = self.index(Role::Input(slot))?;
        let v = self.values[j]?;
        Some(match (self.layout, self.layout.variable()[j].0) {
            (CabLayout::GainWaveComparator, At::A(25)) => v >> 4,
            (CabLayout::GainBilinearComparator, At::B(6)) => v,
            _ => v & 0x0F,
        })
    }

    /// The source of input `slot` with the layout placed in CAB `dest`, from
    /// the codes public designs used.
    pub fn input_source(&self, slot: u8, dest: u8) -> Option<Source> {
        let code = self.input_code(slot)?;
        if self.layout == CabLayout::GainBilinearComparator && slot == 0 {
            return GBC_COMPARATOR_INPUT_CODES
                .iter()
                .find(|(d, c, _, _)| *d == dest && *c == code)
                .map(|(_, _, s, _)| *s);
        }
        SOURCE_CODES
            .iter()
            .find(|(l, s, d, c, _, _)| *l == self.layout && *s == slot && *d == dest && *c == code)
            .map(|(_, _, _, _, src, _)| *src)
    }

    /// Point input `slot` at `source` for the layout placed in CAB `dest`.
    /// Only (destination, source) pairs of [`SOURCE_CODES`] and
    /// [`GBC_COMPARATOR_INPUT_CODES`] are accepted.
    pub fn set_input(&mut self, slot: u8, dest: u8, source: Source) -> Result<(), RoutingError> {
        let unseen = RoutingError::UnseenSource {
            layout: self.layout,
            slot,
            dest,
            wanted: source,
        };
        if self.layout == CabLayout::GainBilinearComparator && slot == 0 {
            let (_, code, _, _) = GBC_COMPARATOR_INPUT_CODES
                .iter()
                .find(|(d, _, s, _)| *d == dest && *s == source)
                .ok_or(unseen)?;
            let j = self.index(Role::Input(0)).expect("slot 0");
            self.values[j] = Some(*code);
            return Ok(());
        }
        let code = SOURCE_CODES
            .iter()
            .find(|(l, s, d, _, src, _)| {
                *l == self.layout && *s == slot && *d == dest && *src == source
            })
            .map(|(_, _, _, c, _, _)| *c)
            .ok_or(unseen)?;
        let layout = self.layout;
        for (j, (at, role)) in layout.variable().iter().enumerate() {
            if *role != Role::Input(slot) {
                continue;
            }
            let old = self.values[j].unwrap_or(0);
            self.values[j] = Some(match (layout, at) {
                (CabLayout::GainWaveComparator, At::A(25)) => (code << 4) | (old & 0x0F),
                _ => (old & 0xF0) | code,
            });
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// IO5 (the cell the Pi.Ka reads)
// ---------------------------------------------------------------------------

/// Bank 02 byte holding the IO5 cell mode: 08 analogue bypass out (Okika
/// `4osc`, `4osc_sq`, `4osc_sawsq`), 50 digital out (`4osc_dig`,
/// `4osc_comp`), A0 in the sonar (where IO5P is the trigger input).
pub const IO5_MODE: (u8, u8) = (0x02, 22);
pub const IO5_MODE_ANALOG_OUT: u8 = 0x08;
pub const IO5_MODE_DIGITAL_OUT: u8 = 0x50;
/// Bank 01 bytes whose low nibbles select the digital signals on IO5N (13)
/// and IO5P (14).
pub const IO5N_SELECT: (u8, u8) = (0x01, 13);
pub const IO5P_SELECT: (u8, u8) = (0x01, 14);

/// A digital signal an IO5 pin can carry, by its select code: 1..=4 the
/// comparator of CAB1..CAB4, 0xA..=0xF Clock0..Clock5 (the manual lists six
/// internal clocks, comparator/ADC outputs and a transfer-done flag). Seen:
/// 1 (`4osc_comp` IO5P), 0xA (`4osc_dig` IO5P; IO5N of chips 1-3), 0xD
/// (`4osc_dig` FPAA0 IO5N, measured at Clock3's 250 kHz).
///
/// Measured on crowpi2 (5 Dec 2026): FPAA1 bank 01 byte 13 EA -> ED moved
/// its IO5N from Clock0 (149 kHz) to Clock3 (244 kHz) with IO5P unchanged;
/// byte 14 AA -> A1 made IO5P static (no comparator in that design) with
/// IO5N unchanged; and the dual-input comparator of the
/// GainBilinearComparator layout reached IO5P through code 1 in CAB1 and
/// code 4 in CAB4, switched live (A1 <-> A4) while both CABs were
/// configured. On 9 Dec 2026 IO5N carried comparator 4 (bank 01 byte 13 =
/// A4) while IO5P carried comparator 1, each reading its own oscillator, both
/// measured at once. Codes 2, 3, B, C, E, F are inferred from the pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DigitalSignal {
    Comparator(u8),
    Clock(u8),
    Other(u8),
}

impl DigitalSignal {
    pub fn from_code(code: u8) -> Self {
        match code & 0x0F {
            c @ 1..=4 => Self::Comparator(c),
            c @ 0xA..=0xF => Self::Clock(c - 0xA),
            c => Self::Other(c),
        }
    }

    pub fn code(self) -> u8 {
        match self {
            Self::Comparator(c) => c & 0x0F,
            Self::Clock(n) => 0xA + (n & 0x07),
            Self::Other(c) => c & 0x0F,
        }
    }
}

/// The IO5 digital output selection of a chip, if the cell is a digital
/// output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Io5Output {
    pub p: DigitalSignal,
    pub n: DigitalSignal,
}

impl Io5Output {
    pub fn decode(image: &ConfigImage) -> Option<Self> {
        if image.get(IO5_MODE.0, IO5_MODE.1) != Some(IO5_MODE_DIGITAL_OUT) {
            return None;
        }
        let p = image.get(IO5P_SELECT.0, IO5P_SELECT.1)?;
        let n = image.get(IO5N_SELECT.0, IO5N_SELECT.1)?;
        Some(Self {
            p: DigitalSignal::from_code(p),
            n: DigitalSignal::from_code(n),
        })
    }

    /// Set the selections, keeping the high nibbles the image already has
    /// (their meaning is unknown; every public design has A or E there).
    pub fn apply(&self, image: &mut ConfigImage) -> Result<(), CamError> {
        for ((bank, byte), sig) in [(IO5P_SELECT, self.p), (IO5N_SELECT, self.n)] {
            let high = image.get(bank, byte).unwrap_or(0xA0) & 0xF0;
            image.set(bank, byte, high | sig.code())?;
        }
        image.set(IO5_MODE.0, IO5_MODE.1, IO5_MODE_DIGITAL_OUT)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// CAM parameter models (formulas from Okika's generated CAMCode.c)
// ---------------------------------------------------------------------------

/// `ot_AdjustCap`: round, clamp to 1..=255.
pub fn adjust_cap(v: f64) -> u8 {
    if v < 1.0 {
        1
    } else if v > 255.0 {
        255
    } else {
        (v + 0.5) as u8
    }
}

/// FilterBilinear, low pass: a switched-capacitor bilinear integrator with a
/// damping capacitor. `cin` samples the input, `cint` integrates, `cout`
/// discharges the integrator every clock (a resistor 1/(f_clk Cout)).
///
/// ```text
/// H(z) = (Cin/2) (1 + z^-1) / ((Cint + Cout) - Cint z^-1)
///      = bilinear transform of  G / (1 + s tau)
/// G = Cin / Cout,  tau = (2 Cint + Cout) / (2 Cout f_clk),
/// f_corner = f_clk / pi * atan(Cout / (2 Cint + Cout))
/// ```
///
/// The corner formula and the synthesis are the generated
/// `ot_setFilterLowPass`; with FPAASonar's 40 kHz / gain 1 request at 4 MHz
/// it reproduces the primary's codes (Cin, Cint, Cout) = (12, 185, 12).
/// Measured on crowpi2 through [`bilinear_probe`]: magnitude ratios over
/// Cint, Cin and Cout match this model (see there), at a 4 MHz CAB clock and
/// on prescaled clocks of 51.3 kHz-62.7 Hz with tau from 5 ms to 4.07 s.
/// The phase and gain at Cout 1-2 (CAB4, timed on 1 kHz-62.7 Hz) follow this
/// model with a leak across the integrator of G = 2 +- 2 Cout units x Hz
/// (the `*_leaky` methods take it as G / f_clk extra Cout): tau at Cint 255,
/// Cout 1 is within 3 +- 3 % of the model at 62.7 Hz (docs/an231/routing.md,
/// "The slow-clock leak, timed").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BilinearFilter {
    pub cin: u8,
    pub cint: u8,
    pub cout: u8,
}

impl BilinearFilter {
    /// Bank A bytes of the three arrays in [`CabLayout::GainBilinearComparator`]
    /// (generated table: Cin 7, Cint 5, Cout 6).
    pub const BYTES: [u8; 3] = [7, 5, 6];

    pub fn from_caps(caps: &[u8; 8]) -> Self {
        Self {
            cin: caps[7],
            cint: caps[5],
            cout: caps[6],
        }
    }

    pub fn gain(&self) -> f64 {
        f64::from(self.cin) / f64::from(self.cout.max(1))
    }

    /// Analogue prototype pole, rad/s: 2 f_clk Cout / (2 Cint + Cout).
    pub fn omega(&self, f_clk: f64) -> f64 {
        let (ci, co) = (f64::from(self.cint), f64::from(self.cout));
        2.0 * f_clk * co / (2.0 * ci + co)
    }

    pub fn tau_s(&self, f_clk: f64) -> f64 {
        1.0 / self.omega(f_clk)
    }

    pub fn corner_hz(&self, f_clk: f64) -> f64 {
        f_clk / PI * (0.5 * self.omega(f_clk) / f_clk).atan()
    }

    /// Discrete pole Cint / (Cint + Cout).
    pub fn pole(&self) -> f64 {
        let (ci, co) = (f64::from(self.cint), f64::from(self.cout));
        ci / (ci + co)
    }

    /// |H| at `f_hz` for a CAB clock `f_clk`.
    pub fn magnitude(&self, f_hz: f64, f_clk: f64) -> f64 {
        self.magnitude_leaky(f_hz, f_clk, 0.0)
    }

    /// Phase of H (radians, the sign inversion left out) at `f_hz` for a
    /// CAB clock `f_clk`: the lag of the output behind the input, negative
    /// (same H as [`Self::magnitude`]).
    pub fn phase(&self, f_hz: f64, f_clk: f64) -> f64 {
        self.phase_leaky(f_hz, f_clk, 0.0)
    }

    /// [`Self::magnitude`] with `leak` extra units of Cout. A leak across the
    /// integrator of G (Cout units x Hz) removes as much charge each clock
    /// as G / f_clk more units of Cout would, so pass `leak = G / f_clk`; it
    /// matters only for a small Cout on a slow clock.
    pub fn magnitude_leaky(&self, f_hz: f64, f_clk: f64, leak: f64) -> f64 {
        let w = 2.0 * PI * f_hz / f_clk;
        let (ci, co, cn) = (
            f64::from(self.cint),
            f64::from(self.cout) + leak,
            f64::from(self.cin),
        );
        // numerator (Cin/2)(1 + e^-jw), denominator (Cint+Cout) - Cint e^-jw
        let num = 0.5 * cn * ((1.0 + w.cos()).powi(2) + w.sin().powi(2)).sqrt();
        let den = ((ci + co - ci * w.cos()).powi(2) + (ci * w.sin()).powi(2)).sqrt();
        num / den
    }

    /// [`Self::phase`] with `leak` extra units of Cout (see
    /// [`Self::magnitude_leaky`]).
    pub fn phase_leaky(&self, f_hz: f64, f_clk: f64, leak: f64) -> f64 {
        let w = 2.0 * PI * f_hz / f_clk;
        let (ci, co) = (f64::from(self.cint), f64::from(self.cout) + leak);
        // numerator (1 + e^-jw): phase -w/2; denominator (Cint+Cout) - Cint e^-jw
        let den = (ci * w.sin()).atan2(ci + co - ci * w.cos());
        -0.5 * w - den
    }

    /// [`Self::tau_s`] with `leak` extra units of Cout:
    /// (2 Cint + Cout + leak) / (2 f_clk (Cout + leak)).
    pub fn tau_s_leaky(&self, f_clk: f64, leak: f64) -> f64 {
        let (ci, co) = (f64::from(self.cint), f64::from(self.cout) + leak);
        (2.0 * ci + co) / (2.0 * f_clk * co)
    }

    /// DC gain with `leak` extra units of Cout: Cin / (Cout + leak).
    pub fn gain_leaky(&self, leak: f64) -> f64 {
        f64::from(self.cin) / (f64::from(self.cout) + leak)
    }

    /// The continuous equivalent for a PCB/SPICE model: an inverting active
    /// low pass with R_in = 1/(f_clk Cin), R_f = 1/(f_clk Cout) and
    /// C_f = Cint (in the same capacitance unit as the codes), so
    /// tau = R_f C_f (+ half a clock period) and G = R_f / R_in.
    pub fn rc_equivalent(&self, f_clk: f64, unit_farad: f64) -> (f64, f64, f64) {
        let r = |c: u8| 1.0 / (f_clk * f64::from(c.max(1)) * unit_farad);
        (r(self.cin), r(self.cout), f64::from(self.cint) * unit_farad)
    }

    /// `ot_setFilterLowPass`: codes for a corner (Hz) and gain at `f_clk`.
    pub fn synthesize(corner_hz: f64, gain: f64, f_clk: f64) -> Result<Self, CamError> {
        let lo = f_clk / PI * (0.5f64 / 511.0).atan();
        let hi = f_clk / PI * (255.0f64 / 257.0).atan();
        if !(corner_hz > 0.0 && corner_hz < f_clk / 2.0 && gain > 0.0) {
            return Err(CamError::OutOfRange(corner_hz, lo, hi));
        }
        let omega = 2.0 * f_clk * (PI * corner_hz / f_clk).tan();
        let alpha = f_clk / omega - 0.5;
        let mut best: Option<(f64, Self)> = None;
        for cint in (1u8..=255).rev() {
            let cout = adjust_cap(f64::from(cint) / alpha);
            let cin = adjust_cap(gain * f64::from(cout));
            let f = Self { cin, cint, cout };
            let (ag, aw) = (f.gain(), f.omega(f_clk));
            let err = ag / gain + gain / ag + aw / omega + omega / aw;
            if best.as_ref().is_none_or(|(e, _)| err < *e) {
                best = Some((err, f));
            }
        }
        best.map(|(_, f)| f)
            .ok_or(CamError::OutOfRange(corner_hz, lo, hi))
    }
}

/// GainInv: G = Cin / Cout (Cin and aCin hold the same code, as do Cout and
/// aCout).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvertingGain {
    pub cin: u8,
    pub cout: u8,
}

impl InvertingGain {
    /// Bank A bytes (generated table): Cin 3, Cout 1, aCin 4, aCout 2.
    pub const BYTES: [u8; 4] = [3, 1, 4, 2];

    pub fn from_caps(caps: &[u8; 8]) -> Self {
        Self {
            cin: caps[3],
            cout: caps[1],
        }
    }

    pub fn gain(&self) -> f64 {
        f64::from(self.cin) / f64::from(self.cout.max(1))
    }

    /// `ot_ChooseCapRatio`: the most accurate ratio, scanning Cout from 255
    /// down (ties keep the larger codes).
    pub fn synthesize(gain: f64) -> Result<Self, CamError> {
        if !(1.0 / 255.0..=255.0).contains(&gain) {
            return Err(CamError::OutOfRange(gain, 1.0 / 255.0, 255.0));
        }
        let mut best = (f64::INFINITY, Self { cin: 1, cout: 1 });
        for cout in (1u8..=255).rev() {
            let cin = adjust_cap(gain * f64::from(cout));
            let err = (gain - f64::from(cin) / f64::from(cout)).abs() / gain;
            if err < best.0 {
                best = (err, Self { cin, cout });
            }
        }
        Ok(best.1)
    }

    /// (byte, code) pairs for bank A.
    pub fn writes(&self) -> [(u8, u8); 4] {
        [(3, self.cin), (1, self.cout), (4, self.cin), (2, self.cout)]
    }
}

/// FilterBiquad, band pass (generated `ot_SetBQBandPassFilterI`, type I):
/// CA = CA1 + CA2 and CB = CB1 + CB2 (each up to 510, split over two arrays).
///
/// ```text
/// w0 T = sqrt(C2 C3 / (CA CB)),  f0 = f_clk / pi * asin(w0 T / 2)
/// Q = CB w0 T / C4,  G = Cp / C4
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BandPassBiquad {
    pub c2: u8,
    pub c3: u8,
    pub c4: u8,
    pub ca: u16,
    pub cb: u16,
    pub cp: u8,
}

impl BandPassBiquad {
    /// Bank A byte order: CB2, CB1, C4, C3, Cp, CA2, CA1, C2.
    pub fn from_caps(c: &[u8; 8]) -> Self {
        Self {
            c2: c[7],
            c3: c[3],
            c4: c[2],
            ca: u16::from(c[5]) + u16::from(c[6]),
            cb: u16::from(c[0]) + u16::from(c[1]),
            cp: c[4],
        }
    }

    fn w0t(&self) -> f64 {
        (f64::from(self.c2) * f64::from(self.c3) / (f64::from(self.ca) * f64::from(self.cb))).sqrt()
    }

    pub fn center_hz(&self, f_clk: f64) -> f64 {
        f_clk / PI * (0.5 * self.w0t()).asin()
    }

    pub fn q(&self) -> f64 {
        f64::from(self.cb) * self.w0t() / f64::from(self.c4)
    }

    pub fn gain(&self) -> f64 {
        f64::from(self.cp) / f64::from(self.c4)
    }

    /// |H| at `f_hz` for a CAB clock `f_clk`: the band-pass prototype
    /// G / sqrt(1 + Q^2 (f/f0 - f0/f)^2) at the warped centre
    /// [`Self::center_hz`]. On crowpi2 (9 Dec 2026, 27 one-capacitor
    /// changes at 1 % of the clock) it matched the measured ratios with a
    /// mean error of 0.76 % (max 1.9 %); see [`Self::sampled_magnitude`].
    pub fn magnitude(&self, f_hz: f64, f_clk: f64) -> f64 {
        let f0 = self.center_hz(f_clk);
        let x = f_hz / f0 - f0 / f_hz;
        self.gain() / (1.0 + (self.q() * x).powi(2)).sqrt()
    }

    /// |H| of a sampled-data two-integrator loop with the damping
    /// capacitor switched without delay:
    ///
    /// ```text
    /// CA (V1[n+1] - V1[n]) = C2 V2[n]
    /// CB (V2[n+1] - V2[n]) = -C3 V1[n+1] - C4 V2[n+1] - Cp Vin[n+1]
    /// H(z) = -(Cp/CB) z (z - 1) / ((1 + d) z^2 - (2 + d - k) z + 1)
    /// d = C4/CB, k = C2 C3 / (CA CB)
    /// ```
    ///
    /// Exactly Cp/C4 at [`Self::center_hz`] (cos w0T = 1 - k/2), as the
    /// prototype; the shapes differ by a few per cent at 2-3 % of the
    /// clock. The topology is a Hypothesis chosen by fit: on
    /// crowpi2 (9 Dec 2026) it fitted the 27 capacitor ratios with a mean
    /// error of 0.38 % (max 0.97 %), against 0.76 % (1.9 %) for the
    /// prototype and 1.41 % (3.2 %) with the damping delayed by a clock.
    /// The vendor's generated code gives only the design equations.
    pub fn sampled_magnitude(&self, f_hz: f64, f_clk: f64) -> f64 {
        let w = 2.0 * PI * f_hz / f_clk;
        let (ca, cb) = (f64::from(self.ca), f64::from(self.cb));
        let d = f64::from(self.c4) / cb;
        let k = f64::from(self.c2) * f64::from(self.c3) / (ca * cb);
        let g = f64::from(self.cp) / cb;
        // |z (z - 1)| = 2 sin(w / 2); denominator at z = e^{jw}
        let num = g * 2.0 * (0.5 * w).sin();
        let (c1, s1, c2, s2) = (w.cos(), w.sin(), (2.0 * w).cos(), (2.0 * w).sin());
        let b = 2.0 + d - k;
        let re = (1.0 + d) * c2 - b * c1 + 1.0;
        let im = (1.0 + d) * s2 - b * s1;
        num / (re * re + im * im).sqrt()
    }
}

/// OscillatorTriSqr (Okika `4osc_sq`): an integrator ramps between two
/// comparator thresholds, up through capacitor A6 and down through A7, into
/// the integrating capacitor A4 + A5. Fitted on crowpi2 (5 Dec 2026, FPAA0,
/// 44 single-byte sweeps of A4-A7, `tests/data/sweeps/trisqr_*`):
///
/// ```text
/// T = K (C4 + C5) (1/C6 + 1/C7) / f_clk + L / f_clk     K = 1.50, L = 1.96
/// duty (IO5P high) = (1/C7) / (1/C6 + 1/C7)
/// ```
///
/// i.e. each ramp lasts K C_int / (C_in f_clk): the switched-capacitor
/// integrator law, with about two clock periods of comparator latency per
/// period. Sweeping C4/C5 the period fits within 0.33 % mean, 1.2 % max;
/// the duty within 0.003 at every point. Ramps of a few clocks (C6 or C7
/// large) are quantised by the clock and fit worse (up to 21 %).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriSqrOscillator {
    pub caps: [u8; 8],
}

impl TriSqrOscillator {
    pub const K: f64 = 1.50;
    pub const LATENCY_CLOCKS: f64 = 1.96;

    pub fn period_s(&self, f_clk: f64) -> Option<f64> {
        let c = self.caps.map(f64::from);
        if c[6] == 0.0 || c[7] == 0.0 {
            return None;
        }
        Some((Self::K * (c[4] + c[5]) * (1.0 / c[6] + 1.0 / c[7]) + Self::LATENCY_CLOCKS) / f_clk)
    }

    pub fn predict_hz(&self, f_clk: f64) -> Option<f64> {
        self.period_s(f_clk).map(|t| 1.0 / t)
    }

    /// Fraction of the period IO5P is high (the A7 ramp).
    pub fn duty(&self) -> Option<f64> {
        let (c6, c7) = (f64::from(self.caps[6]), f64::from(self.caps[7]));
        (c6 > 0.0 && c7 > 0.0).then(|| (1.0 / c7) / (1.0 / c6 + 1.0 / c7))
    }
}

/// PeriodicWave: the 256-byte LUT (banks 10-17) played by a counter, scaled
/// by one output capacitor. Generated `ot_setWaveformTable`:
/// `Cout = AdjustCap(254 / max|v|)`, `lut[i] = AdjustCap(128 + v[i] Cout / 2)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeriodicWave {
    pub lut: Vec<u8>,
    pub cout: u8,
}

/// LUT banks and the counter roll-over byte (generated `ot_LoadLUT`,
/// `ot_SetApexCounterRollOver`).
pub const LUT_FIRST_BANK: u8 = 0x10;
pub const COUNTER_ROLLOVER: (u8, u8) = (0x01, 20);

impl PeriodicWave {
    pub fn from_samples(values: &[f64]) -> Self {
        let values = &values[..values.len().min(256)];
        let max = values.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        let cout = if max > 0.0 {
            adjust_cap(127.0 * 2.0 / max)
        } else {
            128
        };
        let lut = values
            .iter()
            .map(|v| adjust_cap(128.0 + v * f64::from(cout) / 2.0))
            .collect();
        Self { lut, cout }
    }

    /// Sample `i` in volts (relative to VMR) as the CAM scales it.
    pub fn value(&self, i: usize) -> Option<f64> {
        let c = *self.lut.get(i)?;
        Some((f64::from(c) - 128.0) * 2.0 / f64::from(self.cout.max(1)))
    }

    /// Write the LUT from index 0 (the LUT is not cleared by reset).
    pub fn apply_lut(&self, image: &mut ConfigImage) -> Result<(), CamError> {
        for (i, v) in self.lut.iter().enumerate() {
            image.set(
                LUT_FIRST_BANK + (i / BANK_BYTES) as u8,
                (i % BANK_BYTES) as u8,
                *v,
            )?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Resources and composition: several circuits per chip
// ---------------------------------------------------------------------------

/// What a layout takes from its CAB (two op-amps, eight capacitor arrays,
/// one comparator) and from the chip (one LUT and counter, IO cells).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Resources {
    /// CAMs in the CAB, as the generated code or the sample names them.
    pub cams: &'static [&'static str],
    /// Op-amps used of the CAB's two.
    pub opamps: u8,
    /// Bit i set: capacitor array i (bank A byte i) holds a CAM value.
    pub capacitors: u8,
    pub comparator: bool,
    /// The chip's single LUT and counter (PeriodicWave).
    pub lut: bool,
    /// Reads an external input through an IO cell (bank 02 routing).
    pub io_input: bool,
    pub confidence: Confidence,
}

impl CabLayout {
    /// Resources of the CAMs in this layout. Sonar layouts: the generated
    /// code's CAM list and capacitor tables, with the datasheet's counts
    /// (GainInv, FilterBilinear, PeriodicWave one op-amp each, a biquad
    /// two, a comparator the CAB comparator). Okika's: their sample names.
    pub fn resources(self) -> Resources {
        let r = |cams, opamps, capacitors, comparator, lut, io_input, confidence| Resources {
            cams,
            opamps,
            capacitors,
            comparator,
            lut,
            io_input,
            confidence,
        };
        match self {
            Self::OscillatorSine => r(
                &["OscillatorSine"],
                2,
                0xFF,
                false,
                false,
                false,
                Confidence::Hardware,
            ),
            Self::Comparator => r(
                &["Comparator"],
                0,
                0x03,
                true,
                false,
                false,
                Confidence::Hardware,
            ),
            Self::SawSqComparator => r(
                &["Comparator (options unknown)"],
                0,
                0x03,
                true,
                false,
                false,
                Confidence::Inferred,
            ),
            Self::OscillatorSawSqr => r(
                &["OscillatorSawSqr"],
                2,
                0xE3,
                true,
                false,
                false,
                Confidence::Hypothesis,
            ),
            Self::OscillatorTriSqr => r(
                &["OscillatorTriSqr"],
                2,
                0xFF,
                true,
                false,
                false,
                Confidence::Inferred,
            ),
            Self::FilterBiquad => r(
                &["FilterBiquad"],
                2,
                0xFF,
                false,
                false,
                false,
                Confidence::Vendor,
            ),
            Self::GainBilinearComparator => r(
                &["GainInv", "FilterBilinear", "Comparator (dual input)"],
                2,
                0xFE,
                true,
                false,
                false,
                Confidence::Vendor,
            ),
            Self::GainWaveComparator => r(
                &["GainInv", "PeriodicWave", "Comparator"],
                2,
                0xFE,
                true,
                true,
                true,
                Confidence::Vendor,
            ),
        }
    }

    /// CABs in which a public design placed this layout.
    pub fn seen_in(self) -> &'static [u8] {
        match self {
            Self::OscillatorSine | Self::GainBilinearComparator | Self::GainWaveComparator => {
                &[1, 4]
            }
            Self::Comparator | Self::SawSqComparator | Self::OscillatorTriSqr => &[1],
            Self::OscillatorSawSqr => &[4],
            Self::FilterBiquad => &[2, 3],
        }
    }
}

impl CabLayout {
    /// CABs in which this layout was configured on the Pi.Ka and seen to
    /// work (crowpi2, 5 Dec 2026): the sine oscillator in all four (CAB2
    /// read through CAB3's band pass, CAB3 through the comparator of
    /// GainBilinearComparator in CAB1 or CAB4); GainBilinearComparator in
    /// CAB1 and CAB4; the band passes in CAB2-3.
    pub fn hardware_placements(self) -> &'static [u8] {
        match self {
            Self::OscillatorSine => &[1, 2, 3, 4],
            Self::GainBilinearComparator => &[1, 4],
            Self::FilterBiquad => &[2, 3],
            Self::Comparator | Self::OscillatorTriSqr => &[1],
            Self::SawSqComparator | Self::OscillatorSawSqr | Self::GainWaveComparator => &[],
        }
    }

    /// The input slot that feeds this layout's comparator, if it has one
    /// with a known input (GainBilinearComparator: bank B byte 6, decoded on
    /// crowpi2 on 9 Dec 2026).
    pub fn comparator_input(self) -> Option<u8> {
        match self {
            Self::Comparator | Self::GainBilinearComparator => Some(0),
            _ => None,
        }
    }
}

/// How one oscillator of a composition can be measured: the comparator in
/// `comparator_cab` reads it (directly, or through the band pass in
/// `relay_cab`), and selector code `selector` in bank 01 byte 14 (IO5P) or
/// byte 13 (IO5N) routes that comparator to that pin. Two paths with
/// different comparators can be measured at once, one per pin (crowpi2,
/// 9 Dec 2026: comparator 1 on IO5P and comparator 4 on IO5N, each retuned
/// with capacitor-only updates without moving the other); switching a pin
/// is a one-byte live update (measured: IO5P A1 <-> A4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasurePath {
    pub oscillator_cab: u8,
    pub comparator_cab: u8,
    pub relay_cab: Option<u8>,
    pub selector: u8,
}

/// The two IO5 pins of a chip (the Pi.Ka reads both). Serialised as `"P"` /
/// `"N"`; `"p"`, `"n"`, `"io5p"`, `"io5n"` (any case) are accepted.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Default,
)]
pub enum Io5Pin {
    #[default]
    #[serde(alias = "p", alias = "io5p", alias = "IO5P")]
    P,
    #[serde(alias = "n", alias = "io5n", alias = "IO5N")]
    N,
}

impl Io5Pin {
    pub const BOTH: [Io5Pin; 2] = [Io5Pin::P, Io5Pin::N];

    /// 0 for IO5P, 1 for IO5N: the position in a chip's (IO5P, IO5N) GPIO
    /// pair (`pika::pins::IO5`).
    pub fn index(self) -> usize {
        match self {
            Self::P => 0,
            Self::N => 1,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::P => "IO5P",
            Self::N => "IO5N",
        }
    }
}

impl std::fmt::Display for Io5Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl std::str::FromStr for Io5Pin {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "p" | "io5p" => Ok(Self::P),
            "n" | "io5n" => Ok(Self::N),
            other => Err(format!("IO5 pin: p or n, not {other:?}")),
        }
    }
}

/// One measured oscillator of a chip: the pin that carries it and the path
/// to that pin. `pika serve`'s record keeps these per chip
/// (`manager::ChipState::routes`), so a measurement of a CAB reads the pin
/// its oscillator is routed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinRoute {
    pub pin: Io5Pin,
    #[serde(flatten)]
    pub path: MeasurePath,
}

/// The measured paths a chip image routes to its IO5 pins
/// ([`ChipComposition::routed_paths`] of [`ChipComposition::from_image`]):
/// empty for a design whose IO5 is an analogue output (Okika `4osc`, where
/// both pins carry CAB1's sine) or whose comparators read no known
/// oscillator path.
pub fn pin_routes(image: &ConfigImage) -> Vec<PinRoute> {
    match ChipComposition::from_image(image) {
        Ok(chip) => chip
            .routed_paths()
            .into_iter()
            .map(|(pin, path)| PinRoute { pin, path })
            .collect(),
        Err(_) => Vec::new(),
    }
}

impl CabConfig {
    /// A sine oscillator with these capacitor codes (cam::SineOscillator).
    pub fn oscillator(caps: [u8; 8]) -> Self {
        let mut c = Self::reference(CabLayout::OscillatorSine);
        for (i, code) in caps.iter().enumerate() {
            c.set_cap(i as u8, *code).expect("eight capacitors");
        }
        c
    }
}

/// A finding about a composition. Errors make it unbuildable; warnings mark
/// what no public design has shown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompositionNote {
    /// Neither a public design nor a hardware check placed this layout in
    /// this CAB.
    UnseenPlacement { cab: u8, layout: CabLayout },
    /// An input reads a CAB that holds nothing.
    InputFromEmptyCab { cab: u8, slot: u8, source: u8 },
    /// An input code that no public design used at this placement.
    UnknownInput { cab: u8, slot: u8 },
    /// More than one layout wants the chip's single LUT.
    LutShared,
    /// The analogue output on IO5 (bank 02 byte 6) is CAB1's; CAB1 holds
    /// no layout whose output a public design sent there.
    Io5AnalogWithoutSource,
    /// IO5P carries comparator `n` and CAB `n` has no comparator.
    Io5ComparatorMissing(u8),
}

impl CompositionNote {
    pub fn is_error(&self) -> bool {
        matches!(self, Self::LutShared | Self::InputFromEmptyCab { .. })
    }
}

/// One chip: clocks, power and IO routing (banks 00-02) from a public
/// design, and a layout in each CAB.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipComposition {
    pub base: ConfigImage,
    pub cabs: [Option<CabConfig>; 4],
}

impl ChipComposition {
    /// Keep banks 00-02 and the LUT of `design`; empty every CAB.
    pub fn from_base(design: &ConfigImage) -> Result<Self, CamError> {
        let mut base = ConfigImage::default();
        for bank in (0x00..=0x02u8).chain(0x10..=0x17) {
            for byte in 0..BANK_BYTES as u8 {
                if let Some(v) = design.get(bank, byte) {
                    base.set(bank, byte, v)?;
                }
            }
        }
        Ok(Self {
            base,
            cabs: Default::default(),
        })
    }

    /// The composition a whole chip image holds: its banks 00-02 and LUT as
    /// the base, and each CAB that matches a known layout (a CAB matching
    /// none is left empty, so no path through it is reported).
    pub fn from_image(image: &ConfigImage) -> Result<Self, CamError> {
        let mut chip = Self::from_base(image)?;
        for cab in 1..=4u8 {
            let img = CabImage::read(image, cab)?;
            if !img.is_empty() {
                chip.cabs[usize::from(cab - 1)] = CabConfig::identify(&img);
            }
        }
        Ok(chip)
    }

    pub fn place(&mut self, cab: u8, cfg: CabConfig) -> Result<(), CamError> {
        cab_bank_a(cab)?;
        self.cabs[usize::from(cab - 1)] = Some(cfg);
        Ok(())
    }

    /// Resources per CAB (None where the CAB is free).
    pub fn resources(&self) -> [Option<Resources>; 4] {
        std::array::from_fn(|i| self.cabs[i].as_ref().map(|c| c.layout.resources()))
    }

    pub fn notes(&self) -> Vec<CompositionNote> {
        let mut notes = Vec::new();
        let mut luts = 0;
        for (i, cfg) in self.cabs.iter().enumerate() {
            let Some(cfg) = cfg else { continue };
            let cab = i as u8 + 1;
            if !cfg.layout.seen_in().contains(&cab)
                && !cfg.layout.hardware_placements().contains(&cab)
            {
                notes.push(CompositionNote::UnseenPlacement {
                    cab,
                    layout: cfg.layout,
                });
            }
            if cfg.layout.resources().lut {
                luts += 1;
            }
            let slots: Vec<u8> = cfg
                .layout
                .variable()
                .iter()
                .filter_map(|(_, r)| match r {
                    Role::Input(s) => Some(*s),
                    _ => None,
                })
                .collect();
            let mut slots = slots;
            slots.dedup();
            for slot in slots {
                match cfg.input_source(slot, cab) {
                    Some(Source::Cab(src)) if self.cabs[usize::from(src - 1)].is_none() => notes
                        .push(CompositionNote::InputFromEmptyCab {
                            cab,
                            slot,
                            source: src,
                        }),
                    Some(_) => {}
                    None => notes.push(CompositionNote::UnknownInput { cab, slot }),
                }
            }
        }
        if luts > 1 {
            notes.push(CompositionNote::LutShared);
        }
        if let Some(io) = Io5Output::decode(&self.base) {
            for sig in [io.p, io.n] {
                if let DigitalSignal::Comparator(n) = sig {
                    let has = self.cabs[usize::from(n.clamp(1, 4) - 1)]
                        .as_ref()
                        .is_some_and(|c| c.layout.resources().comparator);
                    if !has {
                        notes.push(CompositionNote::Io5ComparatorMissing(n));
                    }
                }
            }
        } else if self.base.get(0x02, 6).is_some() {
            let ok = self.cabs[0].as_ref().is_some_and(|c| {
                matches!(
                    c.layout,
                    CabLayout::OscillatorSine | CabLayout::OscillatorTriSqr
                )
            });
            if !ok {
                notes.push(CompositionNote::Io5AnalogWithoutSource);
            }
        }
        notes
    }

    /// Oscillators that can be measured on IO5P or IO5N, each through a
    /// comparator whose input path a public design or a hardware check
    /// established ([`Self::routed_paths`]: the ones the selectors route).
    pub fn measurable_oscillators(&self) -> Vec<MeasurePath> {
        let layout = |cab: u8| self.cabs[usize::from(cab - 1)].as_ref();
        let mut out = Vec::new();
        for comparator_cab in 1..=4u8 {
            let Some(cfg) = layout(comparator_cab) else {
                continue;
            };
            let Some(slot) = cfg.layout.comparator_input() else {
                continue;
            };
            let Some(Source::Cab(src)) = cfg.input_source(slot, comparator_cab) else {
                continue;
            };
            let Some(src_cfg) = layout(src) else { continue };
            let path = match src_cfg.layout {
                CabLayout::OscillatorSine => Some((src, None)),
                CabLayout::FilterBiquad => match src_cfg.input_source(0, src) {
                    Some(Source::Cab(osc))
                        if layout(osc).is_some_and(|c| c.layout == CabLayout::OscillatorSine) =>
                    {
                        Some((osc, Some(src)))
                    }
                    _ => None,
                },
                _ => None,
            };
            if let Some((oscillator_cab, relay_cab)) = path {
                out.push(MeasurePath {
                    oscillator_cab,
                    comparator_cab,
                    relay_cab,
                    selector: comparator_cab,
                });
            }
        }
        out
    }

    /// The paths the IO5 selectors measure now: for each pin carrying a
    /// comparator, the path through that comparator (at most one per pin,
    /// so up to two oscillators per chip at once).
    pub fn routed_paths(&self) -> Vec<(Io5Pin, MeasurePath)> {
        let Some(io) = Io5Output::decode(&self.base) else {
            return Vec::new();
        };
        let paths = self.measurable_oscillators();
        [(Io5Pin::P, io.p), (Io5Pin::N, io.n)]
            .into_iter()
            .filter_map(|(pin, sig)| match sig {
                DigitalSignal::Comparator(c) => paths
                    .iter()
                    .find(|p| p.comparator_cab == c)
                    .map(|p| (pin, *p)),
                _ => None,
            })
            .collect()
    }

    /// Point IO5P at comparator `cab` (bank 01 byte 14), keeping IO5N.
    /// The chip must already be in IO5 digital-output mode.
    pub fn select_io5p(&mut self, cab: u8) -> Result<(), RoutingError> {
        self.select_io5(Io5Pin::P, cab)
    }

    /// Point `pin` at comparator `cab` (bank 01 byte 14 for IO5P, 13 for
    /// IO5N), keeping the other pin. The chip must already be in IO5
    /// digital-output mode.
    pub fn select_io5(&mut self, pin: Io5Pin, cab: u8) -> Result<(), RoutingError> {
        let mut io = Io5Output::decode(&self.base).ok_or(RoutingError::Composition(
            CompositionNote::Io5AnalogWithoutSource,
        ))?;
        match pin {
            Io5Pin::P => io.p = DigitalSignal::Comparator(cab),
            Io5Pin::N => io.n = DigitalSignal::Comparator(cab),
        }
        io.apply(&mut self.base)?;
        Ok(())
    }

    /// The chip image; refused when a note is an error.
    pub fn image(&self) -> Result<ConfigImage, RoutingError> {
        if let Some(e) = self.notes().into_iter().find(CompositionNote::is_error) {
            return Err(RoutingError::Composition(e));
        }
        let mut out = self.base.clone();
        for (i, cfg) in self.cabs.iter().enumerate() {
            if let Some(cfg) = cfg {
                cfg.image().write(&mut out, i as u8 + 1)?;
            }
        }
        Ok(out)
    }
}

/// A primary configuration stream for a chain of chips (ADDR1 1..n), framed
/// as Okika's exports are: five nulls, CONTROL C1 (END_EXECUTE, PULLUPS,
/// WRITE_DATA_CLK), one null between and after frames.
pub fn primary_stream(chips: &[ConfigImage]) -> Result<crate::config::ConfigStream, RoutingError> {
    use crate::config::{AN231E04_ID, ConfigStream, Control, Frame, Header};
    let frames = chips
        .iter()
        .enumerate()
        .map(|(i, img)| Frame {
            header: Header::Primary {
                device_id: AN231E04_ID,
                addr1: i as u8 + 1,
            },
            control: Control(0xC1),
            blocks: img.to_blocks(),
        })
        .collect();
    Ok(ConfigStream {
        leading_nulls: 5,
        frames,
        frame_end_nulls: 1,
        trailing_nulls: 1,
    })
}

// ---------------------------------------------------------------------------
// A composed probe: oscillator -> bilinear low pass -> two band passes ->
// comparator -> IO5P
// ---------------------------------------------------------------------------

/// Build the bilinear-filter probe on one chip from public layouts only:
/// CAB1 = GainBilinearComparator (filter reads CAB4 through bank B byte 29 =
/// 1C, comparator reads CAB3 through bank B byte 6 = 20),
/// CAB2 = FilterBiquad reading CAB1, CAB3 = FilterBiquad reading CAB2,
/// i.e. FPAASonar FPAA3's CAB1-3, over `base`, which must hold the sine
/// oscillator in CAB4 and route comparator 1 to IO5P (Okika `4osc_comp`).
/// Banks 00-02 and CAB4 are left as they are. Bytes of CAB1-3 that `base`
/// wrote and the layouts do not are reset to 0.
///
/// The comparator then slices the oscillator after the filter chain, so its
/// duty measures the chain's output amplitude (`peak / threshold =
/// 1 / cos(pi duty)`); changing only the filter's capacitors changes that
/// amplitude by the filter's magnitude ratio.
///
/// On crowpi2 (5 Dec 2026), built live one byte at a time from `4osc_comp`
/// (114 accepted updates) the chain stayed silent, but programmed as a fresh
/// primary it carries the oscillator to IO5P. Its comparator duty then
/// measures the filter: peak ratios for Cint 46/92/255 against 185 at 40,
/// 80 and 120 kHz, and for Cin and Cout at 40 kHz, follow
/// [`BilinearFilter::magnitude`] (16 comparisons: mean 1.5 %, 8 of 9 Cint
/// ratios inside the comparator's clock quantisation, the worst 11.5 % at a
/// 50-clock period). Data: `tests/data/sweeps/bilinear_*`.
///
/// On 7 Dec 2026 the same probe ran with the whole chip on prescaled CAB
/// clocks (51.3 kHz, 10 kHz, 2.5 kHz, 1 kHz, 250 Hz; the oscillator and
/// comparator slow down with the filter): 35 ratios, including Cout 1-8 at
/// Cint 255, matched the model with a mean error of 0.32 % (max 2.1 %), and
/// those with tau 5-100 ms within 0.48 %
/// (`tests/data/sweeps/bilinear_slow_fpaa0.csv`, docs/an231/routing.md).
/// On 9 Dec it ran on 250 Hz, 125 Hz and 62.7 Hz clocks: 24 ratios, tau up
/// to 4.07 s, mean error 0.21 % (max 0.51 %)
/// (`tests/data/sweeps/bilinear_slower_fpaa0.csv`).
pub fn bilinear_probe(
    base: &ConfigImage,
    filter: BilinearFilter,
    band_pass_cp: Option<u8>,
) -> Result<ConfigImage, RoutingError> {
    let osc = CabConfig::identify(&CabImage::read(base, 4)?);
    if osc.map(|c| c.layout) != Some(CabLayout::OscillatorSine)
        || Io5Output::decode(base).map(|io| io.p) != Some(DigitalSignal::Comparator(1))
    {
        return Err(RoutingError::Cam(CamError::BadCab(4)));
    }
    let mut out = base.clone();
    for cab in 1..=3u8 {
        let bank = cab_bank_a(cab)?;
        for b in [bank, bank + 1] {
            for i in 0..BANK_BYTES as u8 {
                if out.get(b, i).is_some() {
                    out.set(b, i, 0).map_err(CamError::from)?;
                }
            }
        }
    }
    let mut lp = CabConfig::reference(CabLayout::GainBilinearComparator);
    lp.set_input(0, 1, Source::Cab(3))?;
    lp.set_input(1, 1, Source::Cab(4))?;
    for (byte, code) in BilinearFilter::BYTES
        .iter()
        .zip([filter.cin, filter.cint, filter.cout])
    {
        lp.set_cap(*byte, code)?;
    }
    lp.image().write(&mut out, 1)?;
    for (cab, src) in [(2u8, 1u8), (3, 2)] {
        let mut bq = CabConfig::reference(CabLayout::FilterBiquad);
        bq.set_input(0, cab, Source::Cab(src))?;
        if let Some(cp) = band_pass_cp {
            bq.set_cap(4, cp)?;
        }
        bq.image().write(&mut out, cab)?;
    }
    Ok(out)
}

/// CAB bank B byte that selects the comparator's input in
/// [`CabLayout::GainBilinearComparator`] ([`GBC_COMPARATOR_INPUT_CODES`]).
/// On crowpi2 (7 Dec 2026), in FPAA1's placement (CAB4) with CAB1 playing
/// the LUT, 08 (CAB3: the end of the filter and band-pass chain) carried
/// the LUT pattern, 10 (CAB1) carried the LUT without the filter, and 00,
/// 01, 02, 04, 20, 40 and 80 gave no output; the 9 Dec scans with
/// oscillators in the other CABs showed that the byte picks the
/// comparator's input (two codes per source CAB).
pub const COMPARATOR_INPUT_BYTE: u8 = 6;

/// CAB bank B byte whose low nibble selects the FilterBilinear's input in
/// [`CabLayout::GainBilinearComparator`] (slot 1 of [`SOURCE_CODES`]):
/// public 1A = CAB1 with the layout in CAB4, 1C = CAB4 with it in CAB1;
/// on crowpi2 (9 Dec 2026, layout in CAB4) 18 = CAB2, 1C = CAB3, and 1E
/// gave no signal (its own CAB, Inferred), read through a comparator on the
/// filter's output.
pub const FILTER_INPUT_BYTE: u8 = 29;

/// A probe for a LUT-driven input into the FilterBilinear, built from
/// FPAASonar FPAA1 over `base` (Okika `4osc_comp`, whose banks 00-02 keep
/// every IO cell unused and IO5 a digital output):
///
/// - CAB1-4 exactly as FPAA1: CAB1 = GainWaveComparator (GainInv,
///   PeriodicWave playing the LUT on Clock2, comparator), CAB2-3 = band
///   passes, CAB4 = GainBilinearComparator whose filter reads CAB1 (B29 =
///   1A) and whose comparator reads CAB3 (B6 = 08);
/// - FPAA1's LUT (banks 10-17: two 40 kHz periods at 2 MHz, then silence)
///   and its bank 01 bytes except the IO5 selectors (the LUT counter and
///   IO input select);
/// - bank 00 byte 8 (clock power-ups) from FPAA1 (1D), so Clock2 runs;
/// - IO5P = comparator 4 (hardware-verified selector), IO5N as `base`;
/// - CAB4's comparator-input byte (B6) set to `comparator_input`.
///
/// Bank 02 stays `base`'s, so no IO cell is an input or an output: the
/// GainInv in CAB1 has no signal, and anything the comparator sees must
/// come from the LUT. Every byte is a public design's value at that bank
/// and byte, except IO5P (A4, checked on hardware on 5 Dec) and
/// `comparator_input` when it is not 08.
///
/// On crowpi2 (7 Dec 2026) the LUT played without FPAA1's IO5 trigger, and
/// with 08 it reached the comparator through the filter and both band
/// passes once the GainInv threshold (the comparator's) was lowered: the pattern followed the
/// LUT data, and the filter's Cin scaled a LUT sine within 0.9 % of the
/// model (Cint/Cout ratios up to 6.9 % off at 4 MHz and 17 % on prescaled
/// clocks). Data: `tests/data/sweeps/lut_filter_*`, docs/an231/routing.md.
pub fn lut_filter_probe(
    base: &ConfigImage,
    sonar_fpaa1: &ConfigImage,
    comparator_input: u8,
) -> Result<ConfigImage, RoutingError> {
    if Io5Output::decode(base).is_none() {
        return Err(RoutingError::Cam(CamError::BadCab(1)));
    }
    let lut_cab = CabConfig::identify(&CabImage::read(sonar_fpaa1, 1)?);
    let lp_cab = CabConfig::identify(&CabImage::read(sonar_fpaa1, 4)?);
    if lut_cab.map(|c| c.layout) != Some(CabLayout::GainWaveComparator)
        || lp_cab.map(|c| c.layout) != Some(CabLayout::GainBilinearComparator)
    {
        return Err(RoutingError::Cam(CamError::BadCab(4)));
    }
    let mut out = base.clone();
    for bank in 0x03..=0x0Au8 {
        for i in 0..BANK_BYTES as u8 {
            match sonar_fpaa1.get(bank, i) {
                Some(v) => out.set(bank, i, v),
                None if out.get(bank, i).is_some() => out.set(bank, i, 0),
                None => Ok(()),
            }
            .map_err(CamError::from)?;
        }
    }
    for bank in LUT_FIRST_BANK..LUT_FIRST_BANK + 8 {
        for i in 0..BANK_BYTES as u8 {
            if let Some(v) = sonar_fpaa1.get(bank, i) {
                out.set(bank, i, v).map_err(CamError::from)?;
            }
        }
    }
    for i in 0..BANK_BYTES as u8 {
        if (0x01, i) == IO5P_SELECT || (0x01, i) == IO5N_SELECT {
            continue;
        }
        if let Some(v) = sonar_fpaa1.get(0x01, i) {
            out.set(0x01, i, v).map_err(CamError::from)?;
        }
    }
    if let Some(v) = sonar_fpaa1.get(0x00, CLOCK_POWER_BYTE) {
        out.set(0x00, CLOCK_POWER_BYTE, v).map_err(CamError::from)?;
    }
    let io = Io5Output::decode(base).expect("checked above");
    Io5Output {
        p: DigitalSignal::Comparator(4),
        n: io.n,
    }
    .apply(&mut out)?;
    out.set(cab_bank_a(4)? + 1, COMPARATOR_INPUT_BYTE, comparator_input)
        .map_err(CamError::from)?;
    Ok(out)
}

/// Two oscillators measured at once on one chip (crowpi2, 9 Dec 2026),
/// composed over `base` (Okika `4osc_comp`: banks 00-02 keep every IO cell
/// unused and IO5 a digital output):
///
/// - CAB1: a comparator reading CAB2, either FPAASonar FPAA3's
///   GainBilinearComparator (`first` = that layout; bank B byte 6 = 01) or
///   `base`'s own Comparator (`first` = [`CabLayout::Comparator`]; bank A
///   byte 17 = 1E), on IO5P;
/// - CAB2: a sine oscillator with codes `osc_p`;
/// - CAB3: a sine oscillator with codes `osc_n`;
/// - CAB4: FPAASonar FPAA1's GainBilinearComparator, whose comparator
///   reads CAB3 (bank B byte 6 = 08, FPAA1's own value), on IO5N.
///
/// Every byte is a public design's value or one of the input codes
/// identified on crowpi2 on 9 Dec 2026, plus IO5N = A4 (comparator 4).
/// Measured there (both layouts for CAB1): IO5P followed CAB2 at 150 kHz
/// and IO5N CAB3 at 80 kHz, read together by one chunked measurement; a
/// capacitor-only update of one oscillator (120/180 kHz in CAB2, 60/100 kHz
/// in CAB3) moved its own pin only (data:
/// `tests/data/sweeps/mux_two_slots_fpaa0.csv`).
pub fn two_oscillator_chip(
    base: &ConfigImage,
    sonar_fpaa1: &ConfigImage,
    sonar_fpaa3: &ConfigImage,
    first: CabLayout,
    osc_p: [u8; 8],
    osc_n: [u8; 8],
) -> Result<ChipComposition, RoutingError> {
    let pick = |img: &ConfigImage, cab: u8, want: CabLayout| {
        CabConfig::identify(&CabImage::read(img, cab)?)
            .filter(|c| c.layout == want)
            .ok_or(RoutingError::Cam(CamError::BadCab(cab)))
    };
    let mut cmp1 = match first {
        CabLayout::GainBilinearComparator => pick(sonar_fpaa3, 1, first)?,
        CabLayout::Comparator => pick(base, 1, first)?,
        _ => return Err(RoutingError::Cam(CamError::BadCab(1))),
    };
    cmp1.set_input(0, 1, Source::Cab(2))?;
    let mut cmp4 = pick(sonar_fpaa1, 4, CabLayout::GainBilinearComparator)?;
    cmp4.set_input(0, 4, Source::Cab(3))?;
    let mut chip = ChipComposition::from_base(base)?;
    chip.place(1, cmp1)?;
    chip.place(2, CabConfig::oscillator(osc_p))?;
    chip.place(3, CabConfig::oscillator(osc_n))?;
    chip.place(4, cmp4)?;
    chip.select_io5(Io5Pin::P, 1)?;
    chip.select_io5(Io5Pin::N, 4)?;
    Ok(chip)
}

/// A primary configuration for a whole Pi.Ka with two measured rhythm slots
/// per chip, so a board offers 8 instead of 4. Chip `i` is
/// [`two_oscillator_chip`] over `bases[i]` (Okika `4osc_comp` chip `i`, so
/// each chip keeps its own clock, power and IO bytes) with FPAASonar FPAA3's
/// GainBilinearComparator in CAB1: the oscillator `oscillators[i].0` in CAB2
/// on IO5P and `oscillators[i].1` in CAB3 on IO5N.
///
/// Okika's `4osc_comp` routes one comparator per chip; this is the design
/// the 9 Dec 2026 two-output measurements used. Chip 0 with Okika's 150 kHz
/// and 80 kHz codes is `muxG` of `examples/mux_probe.rs`, measured on
/// crowpi2 at 4 MHz, 1 kHz and 250 Hz CAB clocks
/// (`tests/data/sweeps/mux_two_slots_fpaa0.csv`, `prescaled_spaced_fpaa0.csv`).
/// Every chip is refused unless it composes without a note and routes
/// exactly CAB2 to IO5P and CAB3 to IO5N.
pub fn two_slot_primary(
    bases: &[ConfigImage],
    sonar_fpaa1: &ConfigImage,
    sonar_fpaa3: &ConfigImage,
    oscillators: &[([u8; 8], [u8; 8])],
) -> Result<crate::config::ConfigStream, RoutingError> {
    if bases.is_empty() || bases.len() != oscillators.len() {
        return Err(RoutingError::Cam(CamError::BadCab(0)));
    }
    let mut images = Vec::with_capacity(bases.len());
    for (base, (osc_p, osc_n)) in bases.iter().zip(oscillators) {
        let chip = two_oscillator_chip(
            base,
            sonar_fpaa1,
            sonar_fpaa3,
            CabLayout::GainBilinearComparator,
            *osc_p,
            *osc_n,
        )?;
        if let Some(note) = chip.notes().into_iter().next() {
            return Err(RoutingError::Composition(note));
        }
        let routed: Vec<(Io5Pin, u8)> = chip
            .routed_paths()
            .iter()
            .map(|(pin, path)| (*pin, path.oscillator_cab))
            .collect();
        if routed != [(Io5Pin::P, 2), (Io5Pin::N, 3)] {
            return Err(RoutingError::Cam(CamError::BadCab(1)));
        }
        images.push(chip.image()?);
    }
    primary_stream(&images)
}

/// The band-pass biquad probe (crowpi2, 9 Dec 2026), built over `base`
/// (Okika `4osc_comp`: banks 00-02 keep every IO cell unused and IO5 a
/// digital output) from public layouts:
///
/// - CAB2: a sine oscillator at `osc_hz` for a CAB clock `f_clk`;
/// - CAB3: FPAASonar's FilterBiquad (reading CAB2, as in every sonar
///   state) with Cp = C4 (gain 1, so the oscillator stays inside the
///   comparator's range);
/// - CAB1: FPAASonar FPAA3's GainBilinearComparator, whose comparator reads
///   CAB3 (bank B byte 6 = 20, FPAA3's): the band pass, on IO5P;
/// - CAB4: FPAASonar FPAA1's GainBilinearComparator with its comparator on
///   CAB2 (bank B byte 6 = 40, found on 9 Dec): the oscillator itself, on
///   IO5N, as the amplitude reference;
/// - IO5P = comparator 1, IO5N = comparator 4.
///
/// Each comparator's duty gives its input's peak over its threshold
/// (`1 / cos(pi duty)`); the ratio of the two cancels the oscillator's
/// amplitude, so a frequency sweep of the oscillator traces |H(f)| of the
/// band pass up to one constant (the two thresholds).
pub fn biquad_probe(
    base: &ConfigImage,
    sonar_fpaa1: &ConfigImage,
    sonar_fpaa3: &ConfigImage,
    osc_hz: f64,
    f_clk: f64,
) -> Result<ConfigImage, RoutingError> {
    let pick = |img: &ConfigImage, cab: u8, want: CabLayout| {
        CabConfig::identify(&CabImage::read(img, cab)?)
            .filter(|c| c.layout == want)
            .ok_or(RoutingError::Cam(CamError::BadCab(cab)))
    };
    let cmp1 = pick(sonar_fpaa3, 1, CabLayout::GainBilinearComparator)?;
    let mut bq = pick(sonar_fpaa3, 3, CabLayout::FilterBiquad)?;
    let cmp4 = pick(sonar_fpaa1, 4, CabLayout::GainBilinearComparator)?;
    let c4 = bq.caps()[2];
    bq.set_cap(4, c4)?;
    let osc = crate::cam::SineOscillator::synthesize(osc_hz, f_clk)?;
    let mut chip = ChipComposition::from_base(base)?;
    chip.place(1, cmp1)?;
    chip.place(2, CabConfig::oscillator(osc.caps))?;
    chip.place(3, bq)?;
    chip.place(4, cmp4)?;
    let io = Io5Output {
        p: DigitalSignal::Comparator(1),
        n: DigitalSignal::Comparator(4),
    };
    io.apply(&mut chip.base)?;
    let mut img = chip.image()?;
    img.set(cab_bank_a(4)? + 1, 6, 0x40)
        .map_err(CamError::from)?;
    Ok(img)
}

// ---------------------------------------------------------------------------
// A whole chip
// ---------------------------------------------------------------------------

/// A chip image split into decoded structures and the bytes that are still
/// opaque. `image()` rebuilds the original byte for byte (including which
/// bytes the stream wrote).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipDecode {
    /// Bank 00 clock and power fields, when the image writes any of them.
    pub clocks: Option<ChipClocks>,
    /// Which bank 00 field bytes the image wrote (the rest stay at reset 0).
    pub clock_written: Vec<u8>,
    /// CAB1..CAB4: a layout match, or the raw bytes when none matches.
    pub cabs: [Option<CabConfig>; 4],
    pub raw_cabs: [Option<CabImage>; 4],
    pub io5: Option<Io5Output>,
    /// High nibbles of the IO5P and IO5N selector bytes (not decoded).
    pub io5_high: [u8; 2],
    /// The LUT as written (banks 10-17), when any.
    pub lut: Vec<Option<u8>>,
    /// Everything else, (bank, byte, value): bank 00 bytes 12-16 and banks
    /// 01-02 except the IO5 selectors.
    pub opaque: Vec<(u8, u8, u8)>,
}

fn clock_field_bytes() -> Vec<u8> {
    let mut v: Vec<u8> = CLOCK_DIVIDER_BYTES
        .iter()
        .chain(&CLOCK_DELAY_BYTES)
        .copied()
        .chain([
            CLOCK_POWER_BYTE,
            SYS1_BYTE,
            SYS2_BYTE,
            SYS_SELECT_BYTE,
            POWER_BYTE,
        ])
        .collect();
    v.sort_unstable();
    v
}

impl ChipDecode {
    pub fn decode(image: &ConfigImage) -> Result<Self, CamError> {
        let fields = clock_field_bytes();
        let clock_written: Vec<u8> = fields
            .iter()
            .copied()
            .filter(|b| image.get(0x00, *b).is_some())
            .collect();
        let clocks = (!clock_written.is_empty()).then(|| ChipClocks::decode(image));
        let mut cabs: [Option<CabConfig>; 4] = Default::default();
        let mut raw_cabs: [Option<CabImage>; 4] = Default::default();
        for cab in 1..=4u8 {
            let img = CabImage::read(image, cab)?;
            if img.is_empty() {
                continue;
            }
            match CabConfig::identify(&img) {
                Some(c) => cabs[usize::from(cab - 1)] = Some(c),
                None => raw_cabs[usize::from(cab - 1)] = Some(img),
            }
        }
        let io5 = Io5Output::decode(image);
        let high = |(bank, byte): (u8, u8)| image.get(bank, byte).unwrap_or(0) & 0xF0;
        let io5_high = [high(IO5P_SELECT), high(IO5N_SELECT)];
        let io5_bytes: &[(u8, u8)] = if io5.is_some() {
            &[IO5P_SELECT, IO5N_SELECT, IO5_MODE]
        } else {
            &[]
        };
        let mut opaque = Vec::new();
        for bank in 0x00..=0x02u8 {
            for byte in 0..BANK_BYTES as u8 {
                let skip =
                    (bank == 0 && fields.contains(&byte)) || io5_bytes.contains(&(bank, byte));
                if let (false, Some(v)) = (skip, image.get(bank, byte)) {
                    opaque.push((bank, byte, v));
                }
            }
        }
        let lut: Vec<Option<u8>> = (0..256)
            .map(|i| {
                image.get(
                    LUT_FIRST_BANK + (i / BANK_BYTES) as u8,
                    (i % BANK_BYTES) as u8,
                )
            })
            .collect();
        let lut = if lut.iter().all(Option::is_none) {
            Vec::new()
        } else {
            lut
        };
        Ok(Self {
            clocks,
            clock_written,
            cabs,
            raw_cabs,
            io5,
            io5_high,
            lut,
            opaque,
        })
    }

    pub fn image(&self) -> Result<ConfigImage, CamError> {
        let mut out = ConfigImage::default();
        if let Some(clocks) = &self.clocks {
            for (byte, value) in clocks.bytes() {
                if self.clock_written.contains(&byte) {
                    out.set(0x00, byte, value)?;
                }
            }
        }
        for cab in 1..=4u8 {
            let i = usize::from(cab - 1);
            if let Some(c) = &self.cabs[i] {
                c.image().write(&mut out, cab)?;
            } else if let Some(raw) = &self.raw_cabs[i] {
                raw.write(&mut out, cab)?;
            }
        }
        for (bank, byte, v) in &self.opaque {
            out.set(*bank, *byte, *v)?;
        }
        if let Some(io5) = &self.io5 {
            for ((bank, byte), high, sig) in [
                (IO5P_SELECT, self.io5_high[0], io5.p),
                (IO5N_SELECT, self.io5_high[1], io5.n),
            ] {
                out.set(bank, byte, high | sig.code())?;
            }
            out.set(IO5_MODE.0, IO5_MODE.1, IO5_MODE_DIGITAL_OUT)?;
        }
        for (i, v) in self.lut.iter().enumerate() {
            if let Some(v) = v {
                out.set(
                    LUT_FIRST_BANK + (i / BANK_BYTES) as u8,
                    (i % BANK_BYTES) as u8,
                    *v,
                )?;
            }
        }
        Ok(out)
    }

    /// Bytes decoded into a structure (clock fields, layout bytes, IO5
    /// selectors, LUT) and bytes left opaque, counting written bytes only.
    pub fn coverage(&self) -> (usize, usize) {
        let cab_bytes: usize = self
            .cabs
            .iter()
            .flatten()
            .map(|c| {
                let img = c.image();
                img.a.iter().chain(&img.b).filter(|v| v.is_some()).count()
            })
            .sum();
        let raw: usize = self
            .raw_cabs
            .iter()
            .flatten()
            .map(|c| c.a.iter().chain(&c.b).filter(|v| v.is_some()).count())
            .sum();
        let decoded = self.clock_written.len()
            + cab_bytes
            + if self.io5.is_some() { 3 } else { 0 }
            + self.lut.iter().filter(|v| v.is_some()).count();
        (decoded, self.opaque.len() + raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bilinear_synthesis_matches_the_vendor_code() {
        let f = BilinearFilter::synthesize(40_000.0, 1.0, 4e6).unwrap();
        assert_eq!((f.cin, f.cint, f.cout), (12, 185, 12));
        assert!((f.corner_hz(4e6) - 39_984.0).abs() < 1.0);
        let g = BilinearFilter::synthesize(55_000.0, 5.0, 4e6).unwrap();
        assert_eq!((g.cin, g.cint, g.cout), (75, 166, 15));
    }

    #[test]
    fn bilinear_response_is_a_first_order_low_pass() {
        let f = BilinearFilter {
            cin: 12,
            cint: 185,
            cout: 12,
        };
        let fc = 4e6;
        assert!(
            (f.magnitude(0.0, fc) - 1.0).abs() < 1e-12,
            "DC gain Cin/Cout"
        );
        // -3 dB at the corner, by construction of the bilinear transform
        let m = f.magnitude(f.corner_hz(fc), fc);
        assert!((m - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-6, "{m}");
        // tau: continuous prototype vs RC equivalent within half a clock
        let (_, rf, cf) = f.rc_equivalent(fc, 1.0);
        assert!((f.tau_s(fc) - rf * cf).abs() <= 0.5 / fc + 1e-12);
        // discrete pole = exp(-T/tau) to first order
        assert!((f.pole() - (-1.0 / (fc * f.tau_s(fc))).exp()).abs() < 1e-3);
        // phase: none at DC, -45 degrees at the corner, -90 at Nyquist
        assert!(f.phase(0.0, fc).abs() < 1e-12);
        let p = f.phase(f.corner_hz(fc), fc);
        assert!((p + std::f64::consts::FRAC_PI_4).abs() < 1e-6, "{p}");
        let p = f.phase(0.5 * fc, fc);
        assert!((p + std::f64::consts::FRAC_PI_2).abs() < 1e-6, "{p}");
        // and it matches an analogue first-order lag at the warped frequency
        let x = 2_000.0;
        let warped = (PI * x / fc).tan() * 2.0 * fc;
        let lag = -(warped / f.omega(fc)).atan();
        assert!((f.phase(x, fc) - lag).abs() < 1e-9);
    }

    #[test]
    fn gain_ratios_match_the_vendor_code() {
        let g = InvertingGain::synthesize(15.0).unwrap();
        assert_eq!((g.cin, g.cout), (255, 17));
        let g = InvertingGain::synthesize(0.6).unwrap();
        assert_eq!((g.cin, g.cout), (153, 255));
        assert!(InvertingGain::synthesize(0.0).is_err());
    }

    #[test]
    fn digital_signal_codes_round_trip() {
        for code in 0..16u8 {
            assert_eq!(DigitalSignal::from_code(code).code(), code);
        }
        assert_eq!(DigitalSignal::from_code(0xD), DigitalSignal::Clock(3));
        assert_eq!(DigitalSignal::from_code(0x1), DigitalSignal::Comparator(1));
    }

    #[test]
    fn layouts_refuse_unseen_sources() {
        let mut biquad = CabConfig::reference(CabLayout::FilterBiquad);
        biquad.set_input(0, 2, Source::Cab(1)).unwrap();
        assert_eq!(biquad.input_code(0), Some(0xB));
        assert_eq!(biquad.input_source(0, 2), Some(Source::Cab(1)));
        assert!(matches!(
            biquad.set_input(0, 4, Source::Cab(1)),
            Err(RoutingError::UnseenSource { .. })
        ));
        // GainBilinearComparator in CAB1 as FPAASonar FPAA3: comparator on
        // CAB3 (B6 = 20), filter on CAB4 (B29 = 1C).
        let mut b = CabConfig::reference(CabLayout::GainBilinearComparator);
        b.set_input(0, 1, Source::Cab(3)).unwrap();
        b.set_input(1, 1, Source::Cab(4)).unwrap();
        assert_eq!(b.image().b[6], Some(0x20));
        assert_eq!(b.image().b[29], Some(0x1C));
        assert_eq!(b.layout.comparator_input(), Some(0));
        // Hardware-identified codes (9 Dec): the first of each pair.
        b.set_input(0, 1, Source::Cab(2)).unwrap();
        assert_eq!(b.image().b[6], Some(0x01));
        b.set_input(0, 4, Source::Cab(2)).unwrap();
        assert_eq!(b.input_source(0, 4), Some(Source::Cab(2)));
        assert_eq!(b.image().b[6], Some(0x40));
        // its own CAB is not a source; nor is an IO line
        assert!(b.set_input(0, 1, Source::Cab(1)).is_err());
        assert!(b.set_input(0, 4, Source::IoLine).is_err());
        assert!(b.set_input(1, 4, Source::Cab(4)).is_err());
        assert!(b.set_clock(3).is_err());
    }

    #[test]
    fn every_input_code_names_another_cab_once() {
        // A code means one source per placement, and no layout reads itself.
        for (layout, slot, dest, code, src, _) in SOURCE_CODES {
            if let Source::Cab(c) = src {
                assert_ne!(c, dest, "{layout:?} {code:X}");
            }
            let same: Vec<_> = SOURCE_CODES
                .iter()
                .filter(|r| r.0 == *layout && r.1 == *slot && r.2 == *dest && r.3 == *code)
                .collect();
            assert_eq!(same.len(), 1, "{layout:?} slot {slot} CAB{dest} {code:X}");
        }
        for (dest, code, src, _) in GBC_COMPARATOR_INPUT_CODES {
            assert_ne!(*src, Source::Cab(*dest));
            assert_eq!(code.count_ones(), 1, "one op-amp per code");
            let n = GBC_COMPARATOR_INPUT_CODES
                .iter()
                .filter(|r| r.0 == *dest && r.1 == *code)
                .count();
            assert_eq!(n, 1);
        }
    }

    #[test]
    fn io5_pins_parse_and_serialise() {
        for (text, pin) in [("p", Io5Pin::P), ("IO5N", Io5Pin::N), (" n ", Io5Pin::N)] {
            assert_eq!(text.parse::<Io5Pin>().unwrap(), pin);
        }
        assert!("x".parse::<Io5Pin>().is_err());
        assert_eq!(serde_json::to_string(&Io5Pin::N).unwrap(), "\"N\"");
        for text in ["\"n\"", "\"io5n\"", "\"IO5N\"", "\"N\""] {
            assert_eq!(serde_json::from_str::<Io5Pin>(text).unwrap(), Io5Pin::N);
        }
        assert_eq!(Io5Pin::default(), Io5Pin::P);
        assert_eq!((Io5Pin::P.index(), Io5Pin::N.index()), (0, 1));
        let route = PinRoute {
            pin: Io5Pin::N,
            path: MeasurePath {
                oscillator_cab: 3,
                comparator_cab: 4,
                relay_cab: None,
                selector: 4,
            },
        };
        let json = serde_json::to_value(route).unwrap();
        assert_eq!(json["pin"], "N");
        assert_eq!(json["oscillator_cab"], 3);
        assert_eq!(serde_json::from_value::<PinRoute>(json).unwrap(), route);
    }
}
