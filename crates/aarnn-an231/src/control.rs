// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Real-time management of a configured Pi.Ka: checked live updates,
//! closed-loop CAM tuning, and recovery of a board that lost its
//! configuration. Shared by the `pika` CLI and `pika serve`.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::cam::{
    CLOCK0_BANK, CLOCK0_BYTE, CamError, CapTable, Comparator, PIKA_ACLK_HZ, SYS_PRESCALER_BYTE,
    SineOscillator, band_clocks, cab_bank_a, cab_clock_hz, choose_clocks,
};
use crate::config::{ConfigError, ConfigStream, Control};
use crate::image::ConfigImage;
use crate::manager::{BoardState, UpdatePlan};
use crate::pika::{ClockSource, PikaBoard, PikaError, Status, pins};
use crate::routing::Io5Pin;

#[derive(Debug, Error)]
pub enum ControlError {
    #[error(transparent)]
    Pika(#[from] PikaError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Cam(#[from] CamError),
    #[error("update rejected: {0:?}; the record is marked needs_heal until a heal")]
    Rejected(Status),
    #[error("chip {chip} CAB{cab} does not look like a sine oscillator ({caps:02X?})")]
    NotOscillator {
        chip: usize,
        cab: u8,
        caps: Option<Vec<u8>>,
    },
    #[error("chip {0} is not on this board")]
    NoChip(usize),
    #[error(
        "chip {chip} CAB{cab} reaches no IO5 pin in this design (its measured slots: {routes}), so it cannot be measured"
    )]
    Unmeasured {
        chip: usize,
        cab: u8,
        routes: String,
    },
    #[error("the board state has no primary stream to restore from")]
    NoPrimary,
    #[error(
        "the chips may not hold the recorded configuration (an update or heal failed); heal before updating"
    )]
    NeedsHeal,
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("no single CAB clock covers {0} Hz to {1} Hz (one clock spans about 200:1)")]
    BandTooWide(f64, f64),
    #[error(
        "{freq} Hz is outside chip {chip}'s current band {lo:.3}..{hi:.3} Hz; set a band that includes it first"
    )]
    OutOfBand {
        chip: usize,
        freq: f64,
        lo: f64,
        hi: f64,
    },
}

/// Most measure-and-correct passes a tuning request may ask for.
pub const MAX_PASSES: usize = 10;

fn check_passes(passes: usize) -> Result<usize, ControlError> {
    if (1..=MAX_PASSES).contains(&passes) {
        Ok(passes)
    } else {
        Err(ControlError::Invalid(format!(
            "passes must be 1..={MAX_PASSES}, got {passes}"
        )))
    }
}

/// Chips out of reset, clocked (ERR_B high) and configured (ACTIVATE high).
pub fn ready(s: &Status) -> bool {
    s.reset_b && s.err_b && s.activate
}

/// Send a planned update, check the status pins, and record it. A write
/// that fails or is rejected may have changed the chips part way, so it
/// marks the state `needs_heal` (the caller persists it) instead of
/// pretending nothing happened.
pub fn apply(
    board: &PikaBoard,
    state: &mut BoardState,
    plan: &UpdatePlan,
) -> Result<Status, ControlError> {
    if state.needs_heal {
        return Err(ControlError::NeedsHeal);
    }
    // Never send into chips that are not ready (for example stuck mid-frame
    // after an earlier update whose stall a status read missed).
    let before = board.status();
    if !ready(&before) {
        state.needs_heal = true;
        return Err(ControlError::Rejected(before));
    }
    let status = match board.write_stream(&plan.stream) {
        Ok(s) => s,
        Err(e) => {
            state.needs_heal = true;
            return Err(e.into());
        }
    };
    if !(status.err_b && status.activate) {
        state.needs_heal = true;
        eprintln!(
            "pika: chip {} rejected update {:02X?} ({status:?})",
            plan.chip, plan.stream
        );
        return Err(ControlError::Rejected(status));
    }
    if let Err(e) = state.commit(plan) {
        // The chips took it but the record cannot say so.
        state.needs_heal = true;
        return Err(e.into());
    }
    Ok(status)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunePass {
    pub pass: usize,
    pub clock_hz: f64,
    pub aim_hz: f64,
    pub caps: [u8; 8],
    pub sent_bytes: usize,
    pub measured_hz: f64,
    pub error: f64,
    /// The IO5 pin measured (the one the CAB's oscillator is routed to).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

/// Measured frequency of `chip`'s IO5P, with chunks sized to hold about
/// eight periods of `expected_hz`.
pub fn measure_chip(board: &PikaBoard, chip: usize, expected_hz: f64) -> Result<f64, ControlError> {
    measure_pin(board, chip, Io5Pin::P, expected_hz)
}

/// The GPIO line of `pin` of `chip`.
pub fn io5_line(chip: usize, pin: Io5Pin) -> Result<u8, ControlError> {
    let (p, n) = *pins::IO5.get(chip).ok_or(ControlError::NoChip(chip))?;
    Ok(match pin {
        Io5Pin::P => p,
        Io5Pin::N => n,
    })
}

/// The pin that shows `cab`'s oscillator on `chip` (`BoardState::pin_for_oscillator`).
pub fn oscillator_pin(state: &BoardState, chip: usize, cab: u8) -> Result<Io5Pin, ControlError> {
    if chip >= state.chips.len() {
        return Err(ControlError::NoChip(chip));
    }
    state
        .pin_for_oscillator(chip, cab)
        .ok_or_else(|| ControlError::Unmeasured {
            chip,
            cab,
            routes: describe_routes(state, chip),
        })
}

fn describe_routes(state: &BoardState, chip: usize) -> String {
    let routes: Vec<String> = state
        .routes(chip)
        .iter()
        .map(|r| format!("{} = CAB{}", r.pin, r.path.oscillator_cab))
        .collect();
    if routes.is_empty() {
        "none".into()
    } else {
        routes.join(", ")
    }
}

/// Measured frequency of `pin` of `chip`, with chunks sized to hold about
/// eight periods of `expected_hz` (a spaced, sleeping burst below 2 kHz).
pub fn measure_pin(
    board: &PikaBoard,
    chip: usize,
    pin: Io5Pin,
    expected_hz: f64,
) -> Result<f64, ControlError> {
    let pin = io5_line(chip, pin)?;
    if expected_hz < 2_000.0 {
        // Slow signals: ~2000 evenly spaced samples per period over about six
        // periods (bounded memory, any frequency down to a fraction of a Hz).
        let interval = Duration::from_secs_f64(1.0 / (expected_hz.max(0.1) * 2_000.0));
        let (words, elapsed) = board.gpio.sample_spaced(12_000, interval);
        let est = crate::measure::estimate(&words, elapsed.as_secs_f64(), &[pin], 3);
        return Ok(est[0].freq_hz);
    }
    let chunk = ((14.0e6 * 8.0 / expected_hz.max(1.0)) as usize).clamp(20_000, 2_000_000);
    let chunks = if chunk > 200_000 { 8 } else { 40 };
    Ok(board
        .measure_io5(chunks, chunk, 3)
        .iter()
        .find(|e| e.pin == pin)
        .map(|e| e.freq_hz)
        .unwrap_or(0.0))
}

/// Retune the sine oscillator in CAB `cab` of `chip` to `freq` Hz: synthesise
/// codes (and Clock0 when `allow_clock`), send them live, measure, and move
/// the aim point by the observed ratio until within `tolerance`.
#[allow(clippy::too_many_arguments)]
pub fn tune_oscillator(
    board: &PikaBoard,
    state: &mut BoardState,
    chip: usize,
    freq: f64,
    cab: u8,
    allow_clock: bool,
    passes: usize,
    tolerance: f64,
    table: Option<&CapTable>,
) -> Result<Vec<TunePass>, ControlError> {
    if chip >= state.chips.len() {
        return Err(ControlError::NoChip(chip));
    }
    let passes = check_passes(passes)?;
    if !(freq.is_finite() && freq > 0.0) {
        return Err(ControlError::Invalid(format!("frequency {freq} Hz")));
    }
    if !(tolerance.is_finite() && tolerance > 0.0 && tolerance < 1.0) {
        return Err(ControlError::Invalid(format!(
            "tolerance must be in (0, 1), got {tolerance}"
        )));
    }
    let bank = cab_bank_a(cab)?;
    let current = state.image(chip)?;
    let caps: Option<Vec<u8>> = (0..8).map(|b| current.get(bank, b)).collect();
    let looks = caps
        .as_ref()
        .map(|c| SineOscillator::looks_like(c.as_slice().try_into().unwrap()))
        .unwrap_or(false);
    if !looks {
        return Err(ControlError::NotOscillator { chip, cab, caps });
    }
    let pin = oscillator_pin(state, chip, cab)?;
    // (prescaler, Clock0) codes: chosen for the target when allowed,
    // otherwise whatever the chip runs now (absent bytes are reset zeros,
    // which for Clock0 Okika's designs never leave unset).
    let clocks = allow_clock.then(|| choose_clocks(freq, PIKA_ACLK_HZ));
    let current_clocks = (
        current.get(CLOCK0_BANK, SYS_PRESCALER_BYTE).unwrap_or(0),
        current.get(CLOCK0_BANK, CLOCK0_BYTE).unwrap_or(2),
    );
    let (sys_code, clock0_code) = clocks.unwrap_or(current_clocks);
    let f_cab = cab_clock_hz(PIKA_ACLK_HZ, sys_code, clock0_code);
    // Start from the learned correction, so a familiar oscillator usually
    // lands within tolerance on the first pass.
    let (lo, hi) = SineOscillator::range_hz(f_cab);
    let learned = freq / state.osc_gain(chip, cab);
    // Out of range: let the synthesis report the requested frequency.
    let mut aim = if (lo..=hi).contains(&learned) {
        learned
    } else {
        freq
    };
    let mut out = Vec::new();
    for pass in 1..=passes.max(1) {
        let avoid = state.avoided_caps(chip, cab, (sys_code, clock0_code));
        let osc = SineOscillator::synthesize_avoiding(aim, f_cab, table, &avoid)?;
        let mut target = state.image(chip)?;
        let clock_changes = match clocks {
            Some((sys, c0)) => {
                let changes = target.get(CLOCK0_BANK, CLOCK0_BYTE) != Some(c0)
                    || target.get(CLOCK0_BANK, SYS_PRESCALER_BYTE).unwrap_or(0) != sys;
                target.set(CLOCK0_BANK, CLOCK0_BYTE, c0)?;
                target.set(CLOCK0_BANK, SYS_PRESCALER_BYTE, sys)?;
                changes
            }
            None => false,
        };
        target.apply_blocks(&[osc.block(cab)?])?;
        let control = Control(
            Control::END_EXECUTE
                | if clock_changes {
                    Control::WRITE_DATA_CLK
                } else {
                    Control::WRITE_DATA
                },
        );
        let mut sent_bytes = 0;
        if let Some(plan) = state.plan_with(chip, &target, control)? {
            if let Err(e) = apply(board, state, &plan) {
                if matches!(e, ControlError::Rejected(_)) {
                    state.avoid(chip, cab, (sys_code, clock0_code), osc.caps);
                }
                return Err(e);
            }
            sent_bytes = plan.stream.len();
        }
        // A clock change re-settles the CAB before the output is stable.
        std::thread::sleep(Duration::from_millis(if clock_changes { 600 } else { 50 }));
        let measured_hz = measure_pin(board, chip, pin, freq)?;
        let error = (measured_hz - freq) / freq;
        if measured_hz > 0.0 {
            state.observe_osc(chip, cab, measured_hz / osc.predict_hz_cal(f_cab, table));
        }
        out.push(TunePass {
            pass,
            clock_hz: f_cab,
            aim_hz: aim,
            caps: osc.caps,
            sent_bytes,
            measured_hz,
            error,
            pin: Some(pin),
        });
        if measured_hz <= 0.0 || error.abs() <= tolerance {
            break;
        }
        aim = (aim * freq / measured_hz).clamp(lo, hi);
    }
    Ok(out)
}

/// The oscillator codes and CAB clock `chip` holds for `cab`, refusing a CAB
/// that does not hold the modelled sine oscillator.
fn current_oscillator(
    state: &BoardState,
    chip: usize,
    cab: u8,
) -> Result<(crate::image::ConfigImage, f64), ControlError> {
    if chip >= state.chips.len() {
        return Err(ControlError::NoChip(chip));
    }
    let bank = cab_bank_a(cab)?;
    let image = state.image(chip)?;
    let caps: Option<Vec<u8>> = (0..8).map(|b| image.get(bank, b)).collect();
    let looks = caps
        .as_ref()
        .map(|c| SineOscillator::looks_like(c.as_slice().try_into().unwrap()))
        .unwrap_or(false);
    if !looks {
        return Err(ControlError::NotOscillator { chip, cab, caps });
    }
    let f_cab = cab_clock_hz(
        PIKA_ACLK_HZ,
        image.get(CLOCK0_BANK, SYS_PRESCALER_BYTE).unwrap_or(0),
        image.get(CLOCK0_BANK, CLOCK0_BYTE).unwrap_or(2),
    );
    Ok((image, f_cab))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BandReport {
    pub chip: usize,
    pub cab: u8,
    pub lo_hz: f64,
    pub hi_hz: f64,
    pub sys_code: u8,
    pub clock0_code: u8,
    pub clock_hz: f64,
    /// Frequency range the chip's oscillators can now reach with
    /// capacitor-only updates.
    pub reach_hz: (f64, f64),
    pub clock_changed: bool,
    pub sent_bytes: usize,
    /// Where the oscillator was parked (the band's geometric centre).
    pub parked_hz: f64,
    /// The IO5 pin that shows this CAB's oscillator, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

/// Prepare `chip` for fast rhythm updates anywhere in `lo_hz..=hi_hz`: set
/// one CAB clock that covers the band and park the oscillator in `cab` at
/// the band's geometric centre, in a single WRITE_DATA_CLK frame, then wait
/// for the clock to settle. The clock is chip-wide, so every CAM on the chip
/// moves with it. Slow (about 0.6 s when the clock changes); do it once per
/// band, then use `set_rhythm`.
pub fn set_band(
    board: &PikaBoard,
    state: &mut BoardState,
    chip: usize,
    cab: u8,
    lo_hz: f64,
    hi_hz: f64,
    table: Option<&CapTable>,
) -> Result<BandReport, ControlError> {
    let (current, _) = current_oscillator(state, chip, cab)?;
    if !(lo_hz.is_finite() && hi_hz.is_finite() && lo_hz > 0.0 && hi_hz >= lo_hz) {
        return Err(ControlError::Invalid(format!(
            "band {lo_hz}..{hi_hz} Hz: need 0 < lo <= hi"
        )));
    }
    // Leave room for the learned correction (up to 5 % either way), so a
    // rhythm at the band's edge is not refused once a gain is learned;
    // fall back to the exact band when the wider one needs two clocks.
    let margin = 1.0 + f64::from(crate::manager::OSC_CORRECTION_LIMIT_PPM) * 1e-6;
    let (sys, c0, f_cab) = band_clocks(lo_hz / margin, hi_hz * margin, PIKA_ACLK_HZ)
        .or_else(|| band_clocks(lo_hz, hi_hz, PIKA_ACLK_HZ))
        .ok_or(ControlError::BandTooWide(lo_hz, hi_hz))?;
    let clock_changed = current.get(CLOCK0_BANK, CLOCK0_BYTE) != Some(c0)
        || current.get(CLOCK0_BANK, SYS_PRESCALER_BYTE).unwrap_or(0) != sys;
    let centre = (lo_hz * hi_hz).sqrt();
    let avoid = state.avoided_caps(chip, cab, (sys, c0));
    let osc = SineOscillator::synthesize_avoiding(
        (centre / state.osc_gain(chip, cab)).clamp(
            SineOscillator::range_hz(f_cab).0,
            SineOscillator::range_hz(f_cab).1,
        ),
        f_cab,
        table,
        &avoid,
    )?;
    let mut target = current.clone();
    target.set(CLOCK0_BANK, CLOCK0_BYTE, c0)?;
    target.set(CLOCK0_BANK, SYS_PRESCALER_BYTE, sys)?;
    target.apply_blocks(&[osc.block(cab)?])?;
    let control = Control(
        Control::END_EXECUTE
            | if clock_changed {
                Control::WRITE_DATA_CLK
            } else {
                Control::WRITE_DATA
            },
    );
    let mut sent_bytes = 0;
    if let Some(plan) = state.plan_with(chip, &target, control)? {
        if let Err(e) = apply(board, state, &plan) {
            if matches!(e, ControlError::Rejected(_)) {
                state.avoid(chip, cab, (sys, c0), osc.caps);
            }
            return Err(e);
        }
        sent_bytes = plan.stream.len();
    }
    if clock_changed {
        std::thread::sleep(Duration::from_millis(600));
    }
    Ok(BandReport {
        chip,
        cab,
        lo_hz,
        hi_hz,
        sys_code: sys,
        clock0_code: c0,
        clock_hz: f_cab,
        reach_hz: SineOscillator::range_hz(f_cab),
        clock_changed,
        sent_bytes,
        parked_hz: osc.predict_hz_cal(f_cab, table) * state.osc_gain(chip, cab),
        pin: state.pin_for_oscillator(chip, cab),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RhythmReport {
    pub chip: usize,
    pub cab: u8,
    pub target_hz: f64,
    /// Model prediction scaled by the learned correction.
    pub expected_hz: f64,
    pub gain: f64,
    pub caps: [u8; 8],
    /// The chip's clock codes (system prescaler, Clock0 divisor) and the
    /// resulting CAB clock: with `caps` they fully specify the oscillator.
    #[serde(default)]
    pub clocks: (u8, u8),
    #[serde(default)]
    pub f_cab_hz: f64,
    /// 0 when the codes already held were the best for this target.
    pub sent_bytes: usize,
    pub synth_us: f64,
    pub write_us: f64,
    /// The IO5 pin that shows this CAB's oscillator (where a measurement of
    /// this slot reads), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

/// Move the oscillator in `cab` of `chip` to `freq_hz` open loop, with a
/// capacitor-only update frame (no clock change, no measurement): the fast
/// path for live rhythms (tens of microseconds on the bus). The target must
/// be inside the band the chip's clock covers (`set_band`). Accuracy is the
/// model's, with the chip's measured capacitances when `table` is given
/// (`calibrate_caps`), after the learned correction; use `tune_oscillator`
/// when a closed-loop result is needed.
pub fn set_rhythm(
    board: &PikaBoard,
    state: &mut BoardState,
    chip: usize,
    cab: u8,
    freq_hz: f64,
    table: Option<&CapTable>,
) -> Result<RhythmReport, ControlError> {
    if state.needs_heal {
        return Err(ControlError::NeedsHeal);
    }
    let (current, f_cab) = current_oscillator(state, chip, cab)?;
    let clocks = (
        current.get(CLOCK0_BANK, SYS_PRESCALER_BYTE).unwrap_or(0),
        current.get(CLOCK0_BANK, CLOCK0_BYTE).unwrap_or(2),
    );
    let gain = state.osc_gain(chip, cab);
    let (lo, hi) = SineOscillator::range_hz(f_cab);
    // A target the clock reaches is never refused: if only the corrected
    // aim falls outside, aim at the edge (off by at most the correction).
    if !(freq_hz.is_finite() && (lo..=hi).contains(&freq_hz)) {
        return Err(ControlError::OutOfBand {
            chip,
            freq: freq_hz,
            lo,
            hi,
        });
    }
    let aim = (freq_hz / gain).clamp(lo, hi);
    let t = Instant::now();
    let avoid = state.avoided_caps(chip, cab, clocks);
    let osc = SineOscillator::synthesize_fast_cal(aim, f_cab, table, &avoid)?;
    let synth_us = t.elapsed().as_secs_f64() * 1e6;
    let mut target = current;
    target.apply_blocks(&[osc.block(cab)?])?;
    let mut sent_bytes = 0;
    let mut write_us = 0.0;
    if let Some(plan) = state.plan(chip, &target)? {
        let before = board.status();
        if !ready(&before) {
            state.needs_heal = true;
            return Err(ControlError::Rejected(before));
        }
        // Read the pins after several periods of the chip's (possibly
        // prescaled) system clock, at least 20 us.
        let sys_period_s = crate::cam::sys_divisor(clocks.0) / PIKA_ACLK_HZ;
        let settle = Duration::from_secs_f64((4.0 * sys_period_s).max(20e-6));
        let t = Instant::now();
        let status = match board.write_stream_settle(&plan.stream, settle) {
            Ok(s) => s,
            Err(e) => {
                state.needs_heal = true;
                return Err(e.into());
            }
        };
        write_us = t.elapsed().as_secs_f64() * 1e6;
        if !(status.err_b && status.activate) {
            state.needs_heal = true;
            state.avoid(chip, cab, clocks, osc.caps);
            eprintln!(
                "pika: chip {chip} rejected rhythm update {:02X?} ({status:?})",
                plan.stream
            );
            return Err(ControlError::Rejected(status));
        }
        if let Err(e) = state.commit(&plan) {
            state.needs_heal = true;
            return Err(e.into());
        }
        sent_bytes = plan.stream.len();
    }
    Ok(RhythmReport {
        chip,
        cab,
        target_hz: freq_hz,
        expected_hz: osc.predict_hz_cal(f_cab, table) * gain,
        gain,
        caps: osc.caps,
        clocks,
        f_cab_hz: f_cab,
        sent_bytes,
        synth_us,
        write_us,
        pin: state.pin_for_oscillator(chip, cab),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DutyPass {
    pub pass: usize,
    pub aim: f64,
    pub c0: u8,
    pub c1: u8,
    pub sent_bytes: usize,
    pub measured_duty: f64,
    pub measured_hz: f64,
}

/// Set the pulse width of a comparator that slices a sine (CAB bank A bytes
/// 0-1, as in Okika's `4osc_comp`), closed loop on the measured IO5P duty.
/// The caller asserts the CAB holds that comparator: the bytes are
/// capacitor codes either way, so a wrong CAB is mistuned, not damaged.
pub fn tune_comparator(
    board: &PikaBoard,
    state: &mut BoardState,
    chip: usize,
    duty: f64,
    cab: u8,
    passes: usize,
) -> Result<Vec<DutyPass>, ControlError> {
    if chip >= state.chips.len() {
        return Err(ControlError::NoChip(chip));
    }
    let passes = check_passes(passes)?;
    if !(duty.is_finite() && (0.01..=0.5).contains(&duty)) {
        return Err(ControlError::Invalid(format!(
            "duty must be in 0.01..=0.5, got {duty}"
        )));
    }
    let line = io5_line(
        chip,
        state
            .pin_for_comparator(chip, cab)?
            .ok_or_else(|| ControlError::Unmeasured {
                chip,
                cab,
                routes: describe_routes(state, chip),
            })?,
    )?;
    let mut aim = duty;
    let mut out = Vec::new();
    for pass in 1..=passes.max(1) {
        let cmp = Comparator::synthesize(aim.clamp(0.01, 0.5))?;
        let mut target = state.image(chip)?;
        target.apply_blocks(&[cmp.block(cab)?])?;
        let mut sent_bytes = 0;
        if let Some(plan) = state.plan(chip, &target)? {
            apply(board, state, &plan)?;
            sent_bytes = plan.stream.len();
        }
        std::thread::sleep(Duration::from_millis(50));
        let est = board.measure_io5(40, 20_000, 3);
        let e = est
            .iter()
            .find(|e| e.pin == line)
            .ok_or(ControlError::NoChip(chip))?;
        out.push(DutyPass {
            pass,
            aim,
            c0: cmp.c0,
            c1: cmp.c1,
            sent_bytes,
            measured_duty: e.high_fraction,
            measured_hz: e.freq_hz,
        });
        if (e.high_fraction - duty).abs() <= 0.005 {
            break;
        }
        aim += duty - e.high_fraction;
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationReport {
    pub chip: usize,
    pub cab: u8,
    pub clock_hz: f64,
    pub base_hz: f64,
    pub measured_points: usize,
    pub failed_points: usize,
    /// Largest |measured/nominal - 1| per byte (codes 8-255).
    pub max_deviation: [f64; 8],
    /// Largest change of the base frequency across one byte's sweep.
    pub max_drift: f64,
    pub elapsed_s: f64,
    /// The IO5 pin the oscillator was measured on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<Io5Pin>,
}

/// Bytes of the oscillator's capacitor arrays that set its frequency.
pub const CALIBRATED_BYTES: [u8; 6] = [0, 1, 3, 4, 5, 6];

/// Measure the effective capacitance of every code of the oscillator's six
/// frequency-setting capacitor arrays on `chip`/`cab`: each byte is stepped
/// through 1..=255 (every `step`-th code) with live updates while the others
/// hold their current values, and the output frequency is measured. With
/// f proportional to sqrt(C3 C6 / (S1 S2)), a coupling code's capacitance is
/// base x (f / f_base)^2 and an integrator code's is
/// S_base x (f_base / f)^2 - (its partner's code). The base frequency is
/// measured before and after each byte and interpolated, to cancel drift.
/// Every byte is restored, also on failure. Run it on a fast clock (the
/// design's own, above 2 kHz output) so each point takes ~60 ms; the
/// capacitances are a property of the silicon and hold at any clock.
/// `pause` sleeps after every measurement: the GPIO sampler spins a core
/// while it measures, and a sweep without pauses warms the SoC of a small
/// host by several degrees.
pub fn calibrate_caps(
    board: &PikaBoard,
    state: &mut BoardState,
    chip: usize,
    cab: u8,
    step: u8,
    pause: Duration,
    mut progress: impl FnMut(&str),
) -> Result<(CapTable, CalibrationReport), ControlError> {
    if state.needs_heal {
        return Err(ControlError::NeedsHeal);
    }
    let step = usize::from(step.max(1));
    let (image, f_cab) = current_oscillator(state, chip, cab)?;
    let pin = oscillator_pin(state, chip, cab)?;
    let bank = cab_bank_a(cab)?;
    let mut base = [0u8; 8];
    for (b, slot) in base.iter_mut().enumerate() {
        *slot = image.get(bank, b as u8).unwrap_or(0);
    }
    let nominal_hz = SineOscillator { caps: base }.predict_hz(f_cab);
    if nominal_hz < 2_000.0 {
        return Err(ControlError::Invalid(format!(
            "the oscillator runs at about {nominal_hz:.1} Hz on this clock; calibrate on a clock where it runs above 2 kHz (the design's own)"
        )));
    }
    let start = Instant::now();
    let set = |state: &mut BoardState, byte: u8, value: u8| -> Result<(), ControlError> {
        let mut target = state.image(chip)?;
        target.set(bank, byte, value)?;
        if let Some(plan) = state.plan(chip, &target)? {
            apply(board, state, &plan)?;
        }
        std::thread::sleep(Duration::from_millis(3));
        Ok(())
    };
    let mut table = CapTable::nominal(chip, cab);
    table.base_caps = base;
    table.clock_hz = f_cab;
    let (mut points, mut failed, mut max_drift) = (0usize, 0usize, 0.0f64);
    let mut base_hz = 0.0;
    for &b in &CALIBRATED_BYTES {
        let bi = usize::from(b);
        let f0 = measure_pin(board, chip, pin, nominal_hz)?;
        if base_hz == 0.0 {
            base_hz = f0;
        }
        let mut raw: Vec<Option<f64>> = vec![None; 256];
        let swept = (|| -> Result<(), ControlError> {
            for code in (1..=255u8).step_by(step) {
                let mut caps = base;
                caps[bi] = code;
                let expect = SineOscillator { caps }.predict_hz(f_cab);
                if !(500.0..=f_cab / 8.0).contains(&expect) {
                    continue;
                }
                set(state, b, code)?;
                let f = measure_pin(board, chip, pin, expect)?;
                if !pause.is_zero() {
                    std::thread::sleep(pause);
                }
                if f > 0.0 && (f / expect - 1.0).abs() < 0.25 {
                    raw[usize::from(code)] = Some(f);
                    points += 1;
                } else {
                    failed += 1;
                }
            }
            Ok(())
        })();
        // Always put the byte back before anything else. If the chips
        // rejected a write, the record is needs_heal and no write is
        // possible: put the base code back into the record instead, so the
        // heal restores it rather than the last swept code.
        let restored = set(state, b, base[bi]);
        if state.needs_heal {
            state.set_recorded(chip, bank, b, base[bi])?;
        }
        swept?;
        restored?;
        let f1 = measure_pin(board, chip, pin, nominal_hz)?;
        if f0 <= 0.0 || f1 <= 0.0 {
            return Err(ControlError::Invalid(
                "the oscillator stopped during calibration".into(),
            ));
        }
        max_drift = max_drift.max((f1 / f0 - 1.0).abs());
        let pair = match b {
            0 => Some(1),
            1 => Some(0),
            4 => Some(5),
            5 => Some(4),
            _ => None,
        };
        let mut ratio: Vec<Option<f64>> = vec![None; 256];
        for code in 1..=255usize {
            let Some(f) = raw[code] else { continue };
            // Base frequency at this point of the sweep (linear drift).
            let fb = f0 + (f1 - f0) * code as f64 / 255.0;
            let r2 = (f / fb).powi(2);
            let eff = match pair {
                None => f64::from(base[bi]) * r2,
                Some(p) => {
                    let s_base = f64::from(base[bi]) + f64::from(base[p]);
                    s_base / r2 - f64::from(base[p])
                }
            };
            if eff > 0.0 {
                ratio[code] = Some(eff / code as f64);
            }
        }
        // Codes not measured: the measured/nominal ratio of the nearest
        // measured codes, interpolated.
        let known: Vec<(usize, f64)> = (1..=255).filter_map(|c| ratio[c].map(|r| (c, r))).collect();
        for (code, measured) in ratio.iter().enumerate().skip(1) {
            let r = match *measured {
                Some(r) => r,
                None => {
                    let below = known.iter().rev().find(|(c, _)| *c < code);
                    let above = known.iter().find(|(c, _)| *c > code);
                    match (below, above) {
                        (Some(&(c0, r0)), Some(&(c1, r1))) => {
                            r0 + (r1 - r0) * (code - c0) as f64 / (c1 - c0) as f64
                        }
                        (Some(&(_, r)), None) | (None, Some(&(_, r))) => r,
                        (None, None) => 1.0,
                    }
                }
            };
            table.effective[bi][code] = r * code as f64;
        }
        progress(&format!(
            "byte {b}: {} codes measured, base {f0:.1} -> {f1:.1} Hz",
            raw.iter().filter(|x| x.is_some()).count()
        ));
    }
    table.measured_points = points;
    // Identity of the contents (keys the synthesis memo): a hash of every
    // value, so two different tables never share a revision.
    table.revision = table
        .effective
        .iter()
        .flatten()
        .fold(0xCBF2_9CE4_8422_2325u64, |h, v| {
            (h ^ v.to_bits()).wrapping_mul(0x0100_0000_01B3)
        })
        .max(1);
    let report = CalibrationReport {
        chip,
        cab,
        clock_hz: f_cab,
        base_hz,
        measured_points: points,
        failed_points: failed,
        max_deviation: table.max_deviation(),
        max_drift,
        elapsed_s: start.elapsed().as_secs_f64(),
        pin: Some(pin),
    };
    Ok((table, report))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealReport {
    pub before: Status,
    pub after: Status,
    pub primary_bytes: usize,
    pub restore_frames: usize,
    pub restore_bytes: usize,
    pub elapsed_ms: u128,
    /// Chips whose recorded live changes the chips refused to take back;
    /// their record was reset to the primary configuration.
    #[serde(default)]
    pub reverted_chips: Vec<usize>,
}

/// Re-program the primary stream recorded in `state`, then replay every live
/// change made since, so the chips hold exactly what the record says. The
/// state stays `needs_heal` unless every step succeeds (the caller persists
/// it either way), so a heal that stops part way is retried rather than
/// leaving the bare primary on the chips behind a record that says more.
pub fn heal(board: &PikaBoard, state: &mut BoardState) -> Result<HealReport, ControlError> {
    if state.primary_stream.is_empty() {
        return Err(ControlError::NoPrimary);
    }
    state.needs_heal = true;
    let start = Instant::now();
    let before = board.status();
    let primary = ConfigStream::parse(&state.primary_stream)?;
    let primary_bytes = primary.to_bytes()?;
    let mut reverted_chips: Vec<usize> = Vec::new();
    loop {
        board.program_primary(&primary_bytes, ClockSource::Local16MHz)?;
        let plans = state.restore_plans()?;
        let mut restore_bytes = 0;
        let mut rejected = None;
        for plan in &plans {
            let status = board.write_stream(&plan.stream)?;
            if !(status.err_b && status.activate) {
                rejected = Some((plan.chip, status));
                break;
            }
            restore_bytes += plan.stream.len();
        }
        match rejected {
            // The chips will not take this chip's recorded live changes (see
            // the update-stall issue in docs/an231): give them up so the
            // record stays true (the chip keeps its primary configuration),
            // and heal again.
            Some((chip, status)) if !reverted_chips.contains(&chip) => {
                eprintln!(
                    "pika: heal: chip {chip} rejected its replay ({status:?}); reverting it to its primary configuration"
                );
                let frame = primary.frames.get(chip).ok_or(ControlError::NoChip(chip))?;
                state.set_chip_blocks(chip, ConfigImage::from_frame(frame)?.to_blocks())?;
                reverted_chips.push(chip);
            }
            Some((_, status)) => return Err(ControlError::Rejected(status)),
            None => {
                let after = board.status();
                if !ready(&after) {
                    return Err(ControlError::Rejected(after));
                }
                state.needs_heal = false;
                return Ok(HealReport {
                    before,
                    after,
                    primary_bytes: state.primary_stream.len(),
                    restore_frames: plans.len(),
                    restore_bytes,
                    elapsed_ms: start.elapsed().as_millis(),
                    reverted_chips,
                });
            }
        }
    }
}
