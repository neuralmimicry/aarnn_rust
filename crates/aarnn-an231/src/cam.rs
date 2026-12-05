// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Parameter models for configurable analogue modules (CAMs), mapped from
//! hardware measurements.
//!
//! ## Sine oscillator (CAB bank A, bytes 0-7)
//!
//! Derived on 5 Dec 2026 by sweeping each byte of Okika's 80 kHz oscillator
//! on a Pi.Ka (crowpi2) with live update frames and measuring the output
//! frequency (`tests/data/sweeps`). The CAM is a two-integrator switched-
//! capacitor loop clocked at the CAB clock (`f_cab`, 4 MHz = 16 MHz ACLK / 4):
//!
//! ```text
//! f = f_cab / (2 pi) * sqrt( C3 * C6 / ((C0 + C1) * (C4 + C5)) )
//! ```
//!
//! - bytes 0+1 and 4+5: the two integrator capacitors, each split over two
//!   8-bit arrays (frequency falls as 1/sqrt(C0 + C1));
//! - bytes 3 and 6: the two coupling capacitors (frequency rises as sqrt(C));
//! - bytes 2 and 7: amplitude-control capacitors scaled with the coupling
//!   capacitors (about C3/30 and C6/29.4 in every Okika design); raising them
//!   well past that stops the oscillation.
//!
//! The model predicts Okika's four oscillators (80, 150, 277 and 493 kHz
//! designs) within 1.6 % of the measured frequencies.

use crate::config::{Block, ConfigError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// CAB clock of Okika's designs on a Pi.Ka (16 MHz ACLK divided by 4).
pub const DEFAULT_CAB_CLOCK_HZ: f64 = 4_000_000.0;
/// The Pi.Ka's on-board ACLK.
pub const PIKA_ACLK_HZ: f64 = 16_000_000.0;

/// Clock0 divider: bank 00 byte 7 holds the divisor / 2 (02 -> ACLK / 4).
/// Mapped on hardware 5 Dec 2026: 01/02/04/08 gave 158.5/80.2/39.7/20.1 kHz
/// from Okika's 80 kHz oscillator. Writes must use WRITE_DATA_CLK.
pub const CLOCK0_BANK: u8 = 0x00;
pub const CLOCK0_BYTE: u8 = 7;

/// System prescaler ahead of Clock0: bank 00 byte 9 divides ACLK by 2 x its
/// value (0 = no division). Mapped on hardware 5 Dec 2026: 01/02/03/04/07/
/// 0F/1F/FF gave 40.0k/19.97k/13.36k/10.02k/5.73k/2.67k/1.29k/156.6 Hz from
/// Okika's 80.18 kHz oscillator. Writes must use WRITE_DATA_CLK, and every
/// clock derived from this prescaler on the chip moves with it.
pub const SYS_PRESCALER_BYTE: u8 = 9;

pub fn sys_divisor(code: u8) -> f64 {
    if code == 0 {
        1.0
    } else {
        2.0 * f64::from(code)
    }
}

/// CAB clock from the system prescaler and Clock0 codes.
pub fn cab_clock_hz(aclk_hz: f64, sys_code: u8, clock0_code: u8) -> f64 {
    aclk_hz / (sys_divisor(sys_code) * 2.0 * f64::from(clock0_code.max(1)))
}

/// (prescaler code, Clock0 code) putting `target_hz` near the oscillator's
/// accurate ratio (2 pi f / f_cab about 0.12). The prescaler stays off
/// whenever Clock0 alone can reach the clock, as in Okika's designs.
pub fn choose_clocks(target_hz: f64, aclk_hz: f64) -> (u8, u8) {
    let want = std::f64::consts::TAU * target_hz / 0.12;
    let mut best = (0u8, 1u8);
    let mut best_err = f64::INFINITY;
    for sys in 0u8..=255 {
        for c0 in 1u8..=255 {
            let err = (cab_clock_hz(aclk_hz, sys, c0) / want).ln().abs();
            // Prefer no prescaler, then the smaller prescaler, on near-ties.
            if err + 1e-3 < best_err || (err < best_err && sys <= best.0) {
                best = (sys, c0);
                best_err = err;
            }
        }
        if sys == 0 && best_err < 0.02 {
            break;
        }
    }
    best
}

/// One clock setting under which a sine oscillator can reach every
/// frequency in `lo_hz..=hi_hz`, so a rhythm can move anywhere in that band
/// with capacitor-only updates (no clock change, no re-settling). Among the
/// settings that cover the band, picks the one whose band centre (geometric
/// mean) sits nearest the accurate ratio 2 pi f / f_cab = 0.12. Returns
/// (prescaler code, Clock0 code, f_cab), or None when no single clock covers
/// the band (one clock spans about 200:1).
pub fn band_clocks(lo_hz: f64, hi_hz: f64, aclk_hz: f64) -> Option<(u8, u8, f64)> {
    if !(lo_hz > 0.0 && hi_hz >= lo_hz && hi_hz.is_finite()) {
        return None;
    }
    let want = std::f64::consts::TAU * (lo_hz * hi_hz).sqrt() / 0.12;
    let mut best: Option<(f64, (u8, u8, f64))> = None;
    for sys in 0u8..=255 {
        for c0 in 1u8..=255 {
            let f_cab = cab_clock_hz(aclk_hz, sys, c0);
            let (lo, hi) = SineOscillator::range_hz(f_cab);
            if lo > lo_hz || hi < hi_hz {
                continue;
            }
            // Distance from the ideal clock; prefer no or a smaller
            // prescaler on ties (the prescaler moves every clock on the chip).
            let cost = (f_cab / want).ln().abs() + f64::from(sys) * 1e-9;
            if best.as_ref().is_none_or(|(c, _)| cost < *c) {
                best = Some((cost, (sys, c0, f_cab)));
            }
        }
    }
    best.map(|(_, b)| b)
}

/// CAB clock produced by a Clock0 code.
pub fn clock0_hz(aclk_hz: f64, code: u8) -> f64 {
    aclk_hz / (2.0 * f64::from(code.max(1)))
}

/// Clock0 code that puts `target_hz` near the oscillator's accurate ratio
/// (2 pi f / f_cab about 0.12, as in Okika's 80 kHz design): large enough
/// codes for resolution, small enough sampled-data error.
pub fn choose_clock0_code(target_hz: f64, aclk_hz: f64) -> u8 {
    let ideal = aclk_hz * 0.12 / (2.0 * std::f64::consts::TAU * target_hz);
    ideal.round().clamp(1.0, 255.0) as u8
}

#[derive(Debug, Error, PartialEq)]
pub enum CamError {
    #[error("{0} Hz is outside the oscillator's range {1:.0}..{2:.0} Hz at this CAB clock")]
    OutOfRange(f64, f64, f64),
    #[error("CAB must be 1..=4, got {0}")]
    BadCab(u8),
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Bank A of CAB `cab` (1..=4): 03, 05, 07, 09.
pub fn cab_bank_a(cab: u8) -> Result<u8, CamError> {
    if !(1..=4).contains(&cab) {
        return Err(CamError::BadCab(cab));
    }
    Ok(0x03 + 2 * (cab - 1))
}

/// Effective capacitance of every code of a sine oscillator's capacitor
/// arrays on one chip, in nominal code units, measured by sweeping each
/// byte (`control::calibrate_caps`). The nominal model assumes code = value;
/// real arrays deviate by up to a few per cent per code (differential
/// non-linearity), which is what limits open-loop accuracy. Bytes 2 and 7
/// (amplitude control) are not in the frequency formula and stay nominal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapTable {
    pub chip: usize,
    pub cab: u8,
    /// `effective[byte][code]`, 8 x 256; nominal where not measured.
    pub effective: Vec<Vec<f64>>,
    /// The oscillator codes the sweep started from (the reference: these
    /// codes are nominal by construction).
    pub base_caps: [u8; 8],
    pub clock_hz: f64,
    /// Codes measured (others interpolated).
    pub measured_points: usize,
    /// Unix time of the sweep; also keys synthesis memos.
    pub revision: u64,
}

impl CapTable {
    pub fn nominal(chip: usize, cab: u8) -> Self {
        Self {
            chip,
            cab,
            effective: (0..8).map(|_| (0..256).map(f64::from).collect()).collect(),
            base_caps: [0; 8],
            clock_hz: 0.0,
            measured_points: 0,
            revision: 0,
        }
    }

    pub fn cap(&self, byte: usize, code: u8) -> f64 {
        self.effective
            .get(byte)
            .and_then(|t| t.get(usize::from(code)))
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(f64::from(code))
    }

    /// Largest relative deviation from nominal in each byte's table (codes
    /// 8-255, where a deviation means something).
    pub fn max_deviation(&self) -> [f64; 8] {
        let mut out = [0.0; 8];
        for (b, slot) in out.iter_mut().enumerate() {
            *slot = (8u8..=255)
                .map(|c| (self.cap(b, c) / f64::from(c) - 1.0).abs())
                .fold(0.0, f64::max);
        }
        out
    }
}

/// The eight capacitor codes of a sine oscillator (CAB bank A bytes 0-7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SineOscillator {
    pub caps: [u8; 8],
}

impl SineOscillator {
    pub fn integrators(&self) -> (u32, u32) {
        let c = self.caps.map(u32::from);
        (c[0] + c[1], c[4] + c[5])
    }

    pub fn coupling(&self) -> (u32, u32) {
        (u32::from(self.caps[3]), u32::from(self.caps[6]))
    }

    /// Predicted output frequency with a chip's measured capacitances.
    pub fn predict_hz_cal(&self, f_cab: f64, table: Option<&CapTable>) -> f64 {
        let Some(t) = table else {
            return self.predict_hz(f_cab);
        };
        let c = |b: usize| t.cap(b, self.caps[b]);
        let (s1, s2) = (c(0) + c(1), c(4) + c(5));
        if s1 <= 0.0 || s2 <= 0.0 || self.caps[3] == 0 || self.caps[6] == 0 {
            return 0.0;
        }
        f_cab / std::f64::consts::TAU * (c(3) * c(6) / (s1 * s2)).sqrt()
    }

    /// Predicted output frequency.
    pub fn predict_hz(&self, f_cab: f64) -> f64 {
        let (s1, s2) = self.integrators();
        let (c3, c6) = self.coupling();
        if s1 == 0 || s2 == 0 {
            return 0.0;
        }
        f_cab / std::f64::consts::TAU * ((c3 * c6) as f64 / (s1 * s2) as f64).sqrt()
    }

    /// Whether the codes look like this CAM (all integrators and couplings
    /// set, amplitude-control bytes near their usual ratio). Used to refuse
    /// retuning a CAB that holds something else.
    pub fn looks_like(caps: [u8; 8]) -> bool {
        let osc = Self { caps };
        let (c3, c6) = osc.coupling();
        let (s1, s2) = osc.integrators();
        let near = |actual: u8, expected: f64| {
            (f64::from(actual) - expected).abs() <= 2.0 + expected * 0.25
        };
        s1 >= 2
            && s2 >= 2
            && c3 >= 1
            && c6 >= 1
            && near(caps[2], c3 as f64 / 30.0)
            && near(caps[7], c6 as f64 / 29.4)
    }

    /// Codes for `target_hz`: integrators large and nearly equal, couplings
    /// balanced, amplitude bytes at their usual ratio; minimal frequency error
    /// first, then the larger coupling capacitors (finer amplitude control).
    pub fn synthesize(target_hz: f64, f_cab: f64) -> Result<Self, CamError> {
        Self::search(target_hz, f_cab, None, false, None, &[])
    }

    /// As `synthesize`, scoring candidates with a chip's measured
    /// capacitances (and trying neighbouring coupling codes, since the
    /// nominal pick is not always the closest real one).
    pub fn synthesize_cal(
        target_hz: f64,
        f_cab: f64,
        table: Option<&CapTable>,
    ) -> Result<Self, CamError> {
        Self::search(target_hz, f_cab, None, false, table, &[])
    }

    /// `synthesize_cal`, never choosing a coupling code (byte 3 or 6) used
    /// by a code set in `avoid` (sets the chips rejected).
    pub fn synthesize_avoiding(
        target_hz: f64,
        f_cab: f64,
        table: Option<&CapTable>,
        avoid: &[[u8; 8]],
    ) -> Result<Self, CamError> {
        Self::search(target_hz, f_cab, None, false, table, avoid)
    }

    /// As `synthesize`, but only trying coupling codes within 6 of the
    /// balanced value sqrt(product): about 20x fewer candidates, for live
    /// updates where the full search would take milliseconds. Same scoring,
    /// so the result is as accurate whenever a balanced solution exists
    /// (always, below f_cab / 8).
    ///
    /// It also stops after the first integrator row (scanning from the
    /// largest integrators) that holds a solution within 0.01 %, and
    /// remembers recent results per thread, so a rhythm moving between
    /// setpoints costs microseconds after the first visit. The pick can
    /// differ from the full search's (which prefers larger coupling codes
    /// first); across 1604 targets on four clocks the extra error was at
    /// most 0.005 %.
    pub fn synthesize_fast(target_hz: f64, f_cab: f64) -> Result<Self, CamError> {
        Self::synthesize_fast_cal(target_hz, f_cab, None, &[])
    }

    /// `synthesize_fast` scored with a chip's measured capacitances.
    pub fn synthesize_fast_cal(
        target_hz: f64,
        f_cab: f64,
        table: Option<&CapTable>,
        avoid: &[[u8; 8]],
    ) -> Result<Self, CamError> {
        type Memo = std::collections::HashMap<(u64, u64, usize, u8, u64, u64), SineOscillator>;
        thread_local! {
            static MEMO: std::cell::RefCell<Memo> = std::cell::RefCell::new(Memo::new());
        }
        let key = (
            target_hz.to_bits(),
            f_cab.to_bits(),
            table.map(|t| t.chip).unwrap_or(usize::MAX),
            table.map(|t| t.cab).unwrap_or(0),
            table.map(|t| t.revision).unwrap_or(0),
            avoid
                .iter()
                .flatten()
                .fold(0xCBF2_9CE4_8422_2325u64, |h, b| {
                    (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01B3)
                }),
        );
        if let Some(hit) = MEMO.with(|m| m.borrow().get(&key).copied()) {
            return Ok(hit);
        }
        let osc = Self::search(target_hz, f_cab, Some(6), true, table, avoid)?;
        MEMO.with(|m| {
            let mut m = m.borrow_mut();
            if m.len() >= 4096 {
                m.clear();
            }
            m.insert(key, osc);
        });
        Ok(osc)
    }

    fn search(
        target_hz: f64,
        f_cab: f64,
        window: Option<u32>,
        early_exit: bool,
        table: Option<&CapTable>,
        avoid: &[[u8; 8]],
    ) -> Result<Self, CamError> {
        // With measured capacitances the nominal coupling pick can miss the
        // closest real value: also try its neighbours.
        let spread: i64 = if table.is_some() { 2 } else { 0 };
        let (lo, hi) = Self::range_hz(f_cab);
        if !(lo..=hi).contains(&target_hz) {
            return Err(CamError::OutOfRange(target_hz, lo, hi));
        }
        let x2 = (std::f64::consts::TAU * target_hz / f_cab).powi(2);
        let mut best: Option<((i64, i64, i64, i64), Self)> = None;
        for s1 in (270u32..=510).rev() {
            for s2 in s1.saturating_sub(12).max(2)..=s1 {
                let product = x2 * f64::from(s1 * s2);
                let (c3_lo, c3_hi) = match window {
                    Some(w) => {
                        let root = product.sqrt().round() as u32;
                        (root.saturating_sub(w).max(1), (root + w).min(255))
                    }
                    None => (1, 255),
                };
                for c3 in c3_lo..=c3_hi {
                    let nominal_c6 = (product / f64::from(c3)).round() as i64;
                    for c6 in nominal_c6 - spread..=nominal_c6 + spread {
                        if !(1..=255).contains(&c6) {
                            continue;
                        }
                        let c6 = c6 as u32;
                        let caps = [
                            s1.div_ceil(2) as u8,
                            (s1 / 2) as u8,
                            amplitude_code(c3, 30.0),
                            c3 as u8,
                            s2.div_ceil(2) as u8,
                            (s2 / 2) as u8,
                            c6 as u8,
                            amplitude_code(c6, 29.4),
                        ];
                        // Rejected code sets seen on the Pi.Ka shared their
                        // coupling codes (all three at one clock had C3 = 87),
                        // so avoid those codes, not only the exact set.
                        if avoid.iter().any(|a| a[3] == caps[3] || a[6] == caps[6]) {
                            continue;
                        }
                        let osc = Self { caps };
                        let err = (osc.predict_hz_cal(f_cab, table) - target_hz).abs() / target_hz;
                        let score = (
                            (err * 1e4).round() as i64, // 0.01 % buckets
                            -(c3.min(c6) as i64),
                            (c3 as i64 - c6 as i64).abs(),
                            -((s1 + s2) as i64),
                        );
                        if best.as_ref().is_none_or(|(b, _)| score < *b) {
                            best = Some((score, osc));
                        }
                    }
                }
            }
            if early_exit && best.as_ref().is_some_and(|(score, _)| score.0 == 0) {
                break;
            }
        }
        best.map(|(_, osc)| osc)
            .ok_or(CamError::OutOfRange(target_hz, lo, hi))
    }

    /// Frequencies the model can reach with large integrators: at least a
    /// coupling product of 4 (so the codes still resolve the target), and at
    /// most f_cab / 8, where sampled-data error grows.
    pub fn range_hz(f_cab: f64) -> (f64, f64) {
        let k = f_cab / std::f64::consts::TAU;
        (k * 2.0 / 510.0, f_cab / 8.0)
    }

    /// The update block that writes these codes into CAB `cab`.
    pub fn block(&self, cab: u8) -> Result<Block, CamError> {
        Ok(Block::new(cab_bank_a(cab)?, 0, self.caps.to_vec())?)
    }
}

/// Comparator threshold (CAB bank A bytes 0-1), as placed in Okika's
/// `4osc_comp` design, where it slices the chip's sine oscillator.
///
/// Decoded on 5 Dec 2026 by sweeping both bytes live and measuring the IO5P
/// duty (`tests/data/sweeps/comp_*`): the threshold is the capacitor ratio
/// C1/C0 times a reference, and the oscillator's peak is about 1.472 of that
/// reference, so
///
/// ```text
/// duty = acos((C1 / C0) / 1.472) / pi        (0 once C1/C0 >= 1.472)
/// ```
///
/// The frequency is unchanged; only the pulse width moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comparator {
    pub c0: u8,
    pub c1: u8,
}

/// Oscillator peak relative to the comparator reference in `4osc_comp`.
pub const COMPARATOR_PEAK_RATIO: f64 = 1.472;

impl Comparator {
    pub fn predict_duty(&self) -> f64 {
        if self.c0 == 0 {
            return 0.0;
        }
        let r = f64::from(self.c1) / f64::from(self.c0) / COMPARATOR_PEAK_RATIO;
        if r >= 1.0 {
            0.0
        } else {
            r.max(-1.0).acos() / std::f64::consts::PI
        }
    }

    /// Codes for a duty in (0, 0.5]: C0 kept large (fine ratio steps), C1
    /// chosen for the closest duty.
    pub fn synthesize(duty: f64) -> Result<Self, CamError> {
        if !(0.01..=0.5).contains(&duty) {
            return Err(CamError::OutOfRange(duty, 0.01, 0.5));
        }
        let ratio = (std::f64::consts::PI * duty).cos() * COMPARATOR_PEAK_RATIO;
        let mut best: Option<(f64, Self)> = None;
        for c0 in (128u16..=255).rev() {
            let c1 = (ratio * f64::from(c0)).round().clamp(1.0, 255.0) as u8;
            let cmp = Self { c0: c0 as u8, c1 };
            let err = (cmp.predict_duty() - duty).abs();
            if best.as_ref().is_none_or(|(e, _)| err < *e - 1e-12) {
                best = Some((err, cmp));
            }
        }
        best.map(|(_, c)| c)
            .ok_or(CamError::OutOfRange(duty, 0.01, 0.5))
    }

    /// The update block for CAB `cab` (bank A bytes 0-1).
    pub fn block(&self, cab: u8) -> Result<Block, CamError> {
        Ok(Block::new(cab_bank_a(cab)?, 0, vec![self.c0, self.c1])?)
    }

    /// The comparator as a slow ADC: the peak of a sine input, in units of
    /// the comparator reference, from the measured duty at this threshold
    /// (peak = (C1/C0) / cos(pi * duty)). None when the duty carries no
    /// amplitude information (no crossings, or the threshold at zero).
    ///
    /// On crowpi2 this read Okika's oscillator at 1.505 x ref (1.472 from the
    /// threshold sweeps), and showed its amplitude bytes: byte 2 damps
    /// (1.785 / 1.505 / 0.927 at codes 1 / 2 / 3, stops at 4), byte 7
    /// regenerates (1.514 at 2 rising to 1.902 at 12, stops at 1).
    pub fn sine_peak_from_duty(&self, duty: f64) -> Option<f64> {
        if self.c0 == 0 || self.c1 == 0 || !(0.0..0.5).contains(&duty) || duty == 0.0 {
            return None;
        }
        Some(f64::from(self.c1) / f64::from(self.c0) / (std::f64::consts::PI * duty).cos())
    }
}

fn amplitude_code(coupling: u32, ratio: f64) -> u8 {
    ((f64::from(coupling) / ratio).round() as u32).clamp(1, 255) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    const OKIKA: [([u8; 8], f64); 4] = [
        ([0xEF, 0xEE, 0x02, 0x3C, 0xEA, 0xEA, 0x3B, 0x02], 80_180.0),
        ([0xFE, 0xFE, 0x04, 0x78, 0xBB, 0xBA, 0x58, 0x03], 148_500.0),
        ([0xF1, 0xF1, 0x07, 0xD2, 0xA9, 0xA9, 0x93, 0x05], 272_590.0),
        ([0x89, 0x89, 0x07, 0xD2, 0x9A, 0x99, 0xEB, 0x08], 489_000.0),
    ];

    #[test]
    fn model_predicts_okikas_oscillators_as_measured() {
        for (caps, measured) in OKIKA {
            let predicted = SineOscillator { caps }.predict_hz(DEFAULT_CAB_CLOCK_HZ);
            let err = (predicted - measured).abs() / measured;
            assert!(
                err < 0.02,
                "{caps:02X?}: predicted {predicted:.0}, measured {measured:.0}"
            );
            assert!(SineOscillator::looks_like(caps), "{caps:02X?}");
        }
    }

    #[test]
    fn synthesis_reproduces_okikas_choices_closely() {
        // Okika's 80 kHz design: integrators 477/468, couplings 60/59.
        let osc = SineOscillator::synthesize(80_000.0, DEFAULT_CAB_CLOCK_HZ).unwrap();
        let err = (osc.predict_hz(DEFAULT_CAB_CLOCK_HZ) - 80_000.0).abs() / 80_000.0;
        assert!(err < 0.0005, "{osc:?}");
        let (c3, c6) = osc.coupling();
        assert!(
            (50..=75).contains(&c3) && (50..=75).contains(&c6),
            "{osc:?}"
        );
        assert!(SineOscillator::looks_like(osc.caps));
    }

    #[test]
    fn synthesis_covers_the_range_accurately() {
        for target in [3_000.0, 10_000.0, 33_000.0, 100_000.0, 250_000.0, 480_000.0] {
            let osc = SineOscillator::synthesize(target, DEFAULT_CAB_CLOCK_HZ).unwrap();
            let err = (osc.predict_hz(DEFAULT_CAB_CLOCK_HZ) - target).abs() / target;
            assert!(err < 0.005, "{target}: {osc:?} err {err}");
            assert!(osc.caps.iter().all(|c| *c >= 1));
        }
        assert!(SineOscillator::synthesize(900_000.0, DEFAULT_CAB_CLOCK_HZ).is_err());
        assert!(SineOscillator::synthesize(100.0, DEFAULT_CAB_CLOCK_HZ).is_err());
    }

    #[test]
    fn model_matches_the_single_byte_sweeps() {
        let base = OKIKA[0].0;
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sweeps");
        // Integrator and coupling bytes; the amplitude bytes (2, 7) are not
        // frequency-setting and stop the oscillation when raised.
        for byte in [0usize, 1, 3, 4, 5, 6] {
            let text = std::fs::read_to_string(format!("{dir}/fpaa0_b03_byte{byte}.csv")).unwrap();
            let mut errors = Vec::new();
            for line in text.lines().skip(1) {
                let mut cols = line.split(',');
                let code: u8 = cols.next().unwrap().parse().unwrap();
                let measured: f64 = cols.next().unwrap().parse().unwrap();
                if measured <= 0.0 || code < 9 {
                    continue; // stopped, or below the smallest stable coupling
                }
                let mut caps = base;
                caps[byte] = code;
                let predicted = SineOscillator { caps }.predict_hz(DEFAULT_CAB_CLOCK_HZ);
                errors.push((predicted - measured).abs() / measured);
            }
            errors.sort_by(|a, b| a.total_cmp(b));
            let within = errors.iter().filter(|e| **e < 0.05).count();
            assert!(errors.len() >= 20, "byte {byte}: {} points", errors.len());
            assert!(
                errors[errors.len() / 2] < 0.02,
                "byte {byte}: median error {}",
                errors[errors.len() / 2]
            );
            assert!(
                within * 10 >= errors.len() * 9,
                "byte {byte}: {within}/{} within 5 %",
                errors.len()
            );
        }
    }

    #[test]
    fn clock0_choice_matches_okika_and_scales_down() {
        assert_eq!(
            choose_clock0_code(80_000.0, PIKA_ACLK_HZ),
            2,
            "Okika's 80 kHz design runs Clock0 at ACLK/4"
        );
        assert_eq!(clock0_hz(PIKA_ACLK_HZ, 2), DEFAULT_CAB_CLOCK_HZ);
        for target in [500.0, 5_000.0, 50_000.0, 300_000.0] {
            let code = choose_clock0_code(target, PIKA_ACLK_HZ);
            let f_cab = clock0_hz(PIKA_ACLK_HZ, code);
            let osc = SineOscillator::synthesize(target, f_cab).unwrap();
            let err = (osc.predict_hz(f_cab) - target).abs() / target;
            assert!(err < 0.002, "{target}: clock code {code}, {osc:?}");
            let (c3, c6) = osc.coupling();
            assert!(
                c3.min(c6) >= 20 || code == 1,
                "{target}: couplings {c3}/{c6} stay well resolved"
            );
        }
    }

    #[test]
    fn comparator_model_matches_the_duty_sweeps() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data/sweeps");
        for (byte, base) in [
            (0usize, Comparator { c0: 0xFC, c1: 0xBD }),
            (1, Comparator { c0: 0xFC, c1: 0xBD }),
        ] {
            let text =
                std::fs::read_to_string(format!("{dir}/comp_fpaa0_b03_byte{byte}.csv")).unwrap();
            for line in text.lines().skip(1) {
                let cols: Vec<&str> = line.split(',').collect();
                let code: u8 = cols[0].parse().unwrap();
                let duty: f64 = cols[2].parse().unwrap();
                let mut c = base;
                if byte == 0 {
                    c.c0 = code
                } else {
                    c.c1 = code
                }
                let predicted = c.predict_duty();
                assert!(
                    (predicted - duty).abs() < 0.06,
                    "byte {byte} code {code}: predicted {predicted:.3}, measured {duty:.3}"
                );
            }
        }
        // Okika's own setting gives about a third.
        assert!((Comparator { c0: 0xFC, c1: 0xBD }.predict_duty() - 0.33).abs() < 0.01);
    }

    #[test]
    fn comparator_reads_sine_amplitude_from_duty() {
        let c = Comparator { c0: 0xFC, c1: 0xBD };
        // Round trip with the duty model at the calibrated peak.
        let peak = c.sine_peak_from_duty(c.predict_duty()).unwrap();
        assert!((peak - COMPARATOR_PEAK_RATIO).abs() < 1e-9);
        // Okika's oscillator as read on hardware: duty 0.334.
        assert!((c.sine_peak_from_duty(0.334).unwrap() - 1.505).abs() < 0.01);
        assert!(c.sine_peak_from_duty(0.0).is_none());
        assert!(c.sine_peak_from_duty(0.6).is_none());
    }

    #[test]
    fn comparator_synthesis_hits_the_requested_duty() {
        for duty in [0.05, 0.1, 0.25, 0.33, 0.45, 0.5] {
            let c = Comparator::synthesize(duty).unwrap();
            assert!(
                (c.predict_duty() - duty).abs() < 0.01,
                "{duty}: {c:?} -> {}",
                c.predict_duty()
            );
            assert!(c.c0 >= 128);
        }
        assert!(Comparator::synthesize(0.7).is_err());
        assert_eq!(
            Comparator { c0: 0xFC, c1: 0xBD }.block(1).unwrap().bank,
            0x03
        );
    }

    #[test]
    fn prescaler_reaches_biological_rhythms() {
        assert_eq!(
            choose_clocks(80_000.0, PIKA_ACLK_HZ),
            (0, 2),
            "Okika's 80 kHz: no prescaler, ACLK/4"
        );
        assert_eq!(cab_clock_hz(PIKA_ACLK_HZ, 0, 2), DEFAULT_CAB_CLOCK_HZ);
        assert_eq!(cab_clock_hz(PIKA_ACLK_HZ, 1, 2), DEFAULT_CAB_CLOCK_HZ / 2.0);
        for target in [1.0, 6.0, 10.0, 40.0, 100.0, 1_000.0] {
            let (sys, c0) = choose_clocks(target, PIKA_ACLK_HZ);
            let f_cab = cab_clock_hz(PIKA_ACLK_HZ, sys, c0);
            let osc = SineOscillator::synthesize(target, f_cab).unwrap();
            let err = (osc.predict_hz(f_cab) - target).abs() / target;
            assert!(
                err < 0.005,
                "{target} Hz: clocks ({sys},{c0}) f_cab {f_cab:.1}, {osc:?}"
            );
        }
    }

    #[test]
    fn fast_synthesis_is_as_accurate_and_much_cheaper() {
        let mut full_time = std::time::Duration::ZERO;
        let mut fast_time = std::time::Duration::ZERO;
        for (target, f_cab) in [
            (80_000.0, DEFAULT_CAB_CLOCK_HZ),
            (123_456.0, DEFAULT_CAB_CLOCK_HZ),
            (480_000.0, DEFAULT_CAB_CLOCK_HZ),
            (8.0, 800.0),
            (1.05, 800.0),
            (97.0, 800.0),
        ] {
            let t = std::time::Instant::now();
            let full = SineOscillator::synthesize(target, f_cab).unwrap();
            full_time += t.elapsed();
            let t = std::time::Instant::now();
            let fast = SineOscillator::synthesize_fast(target, f_cab).unwrap();
            fast_time += t.elapsed();
            let err = |o: SineOscillator| (o.predict_hz(f_cab) - target).abs() / target;
            assert!(
                err(fast) <= err(full) + 1e-4,
                "{target} Hz at {f_cab}: fast {fast:?} {:.5} vs full {full:?} {:.5}",
                err(fast),
                err(full)
            );
            assert!(SineOscillator::looks_like(fast.caps), "{fast:?}");
        }
        assert!(
            fast_time * 5 < full_time,
            "fast {fast_time:?} full {full_time:?}"
        );
    }

    #[test]
    fn band_clocks_cover_biological_rhythm_bands() {
        for (lo, hi) in [(1.0, 100.0), (4.0, 12.0), (0.2, 20.0), (100.0, 10_000.0)] {
            let (sys, c0, f_cab) = band_clocks(lo, hi, PIKA_ACLK_HZ).unwrap();
            assert_eq!(cab_clock_hz(PIKA_ACLK_HZ, sys, c0), f_cab);
            let (r_lo, r_hi) = SineOscillator::range_hz(f_cab);
            assert!(
                r_lo <= lo && r_hi >= hi,
                "{lo}-{hi}: {f_cab} gives {r_lo}-{r_hi}"
            );
            for f in [lo, (lo * hi).sqrt(), hi] {
                let osc = SineOscillator::synthesize_fast(f, f_cab).unwrap();
                let err = (osc.predict_hz(f_cab) - f).abs() / f;
                assert!(err < 0.003, "{f} Hz in {lo}-{hi} at {f_cab}: {osc:?}");
            }
        }
        // Okika's 80 kHz oscillator's band keeps its 4 MHz clock.
        assert_eq!(
            band_clocks(40_000.0, 160_000.0, PIKA_ACLK_HZ).unwrap().2,
            4.0e6
        );
        // Wider than one clock can span.
        assert!(band_clocks(0.1, 1_000.0, PIKA_ACLK_HZ).is_none());
        assert!(band_clocks(10.0, 5.0, PIKA_ACLK_HZ).is_none());
    }

    #[test]
    fn calibrated_synthesis_corrects_for_a_chips_capacitors() {
        // A chip whose coupling arrays run 2.5 % low on even codes.
        let mut chip = CapTable::nominal(0, 1);
        for b in [3usize, 6] {
            for c in (2..256).step_by(2) {
                chip.effective[b][c] = c as f64 * 0.975;
            }
        }
        chip.revision = 7;
        // A nominal table predicts exactly what the plain model does.
        let nominal = CapTable::nominal(0, 1);
        let osc = SineOscillator { caps: OKIKA[0].0 };
        assert_eq!(
            osc.predict_hz_cal(DEFAULT_CAB_CLOCK_HZ, Some(&nominal)),
            osc.predict_hz(DEFAULT_CAB_CLOCK_HZ)
        );
        let f_cab = 800.0;
        let mut worst_plain = 0.0f64;
        for target in [1.3, 2.7, 8.0, 31.0, 77.0] {
            let plain = SineOscillator::synthesize_fast(target, f_cab).unwrap();
            let cal = SineOscillator::synthesize_fast_cal(target, f_cab, Some(&chip), &[]).unwrap();
            // What the chip would really do with each choice.
            let real =
                |o: SineOscillator| (o.predict_hz_cal(f_cab, Some(&chip)) - target).abs() / target;
            worst_plain = worst_plain.max(real(plain));
            assert!(
                real(cal) < 0.0005,
                "{target}: calibrated pick off by {}",
                real(cal)
            );
        }
        assert!(
            worst_plain > 0.005,
            "the synthetic error should matter: {worst_plain}"
        );
        let dev = chip.max_deviation();
        assert!((dev[3] - 0.025).abs() < 1e-9 && dev[0] == 0.0);
    }

    #[test]
    fn avoided_code_sets_are_never_chosen() {
        let f_cab = 2564.1;
        let best = SineOscillator::synthesize_cal(69.0, f_cab, None).unwrap();
        let other = SineOscillator::synthesize_avoiding(69.0, f_cab, None, &[best.caps]).unwrap();
        assert_ne!(other.caps, best.caps);
        assert!(other.caps[3] != best.caps[3] && other.caps[6] != best.caps[6]);
        assert!(
            (other.predict_hz(f_cab) - 69.0).abs() / 69.0 < 0.0005,
            "{other:?}"
        );
        let fast = SineOscillator::synthesize_fast_cal(69.0, f_cab, None, &[best.caps]).unwrap();
        assert_ne!(fast.caps, best.caps);
    }

    #[test]
    fn blocks_target_the_right_cab_bank() {
        let osc = SineOscillator { caps: OKIKA[0].0 };
        assert_eq!(osc.block(1).unwrap().bank, 0x03);
        assert_eq!(osc.block(4).unwrap().bank, 0x09);
        assert!(osc.block(5).is_err());
    }
}
