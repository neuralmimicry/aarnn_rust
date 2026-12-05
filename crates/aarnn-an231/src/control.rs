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
    CLOCK0_BANK, CLOCK0_BYTE, CamError, Comparator, PIKA_ACLK_HZ, SYS_PRESCALER_BYTE,
    SineOscillator, cab_bank_a, cab_clock_hz, choose_clocks,
};
use crate::config::{ConfigError, ConfigStream, Control};
use crate::manager::{BoardState, UpdatePlan};
use crate::pika::{ClockSource, PikaBoard, PikaError, Status, pins};

#[derive(Debug, Error)]
pub enum ControlError {
    #[error(transparent)]
    Pika(#[from] PikaError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Cam(#[from] CamError),
    #[error("update rejected, state unchanged: {0:?}")]
    Rejected(Status),
    #[error("chip {chip} CAB{cab} does not look like a sine oscillator ({caps:02X?})")]
    NotOscillator {
        chip: usize,
        cab: u8,
        caps: Option<Vec<u8>>,
    },
    #[error("chip {0} is not on this board")]
    NoChip(usize),
    #[error("the board state has no primary stream to restore from")]
    NoPrimary,
    #[error(
        "the chips may not hold the recorded configuration (an update or heal failed); heal before updating"
    )]
    NeedsHeal,
    #[error("invalid request: {0}")]
    Invalid(String),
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
    let status = match board.write_stream(&plan.stream) {
        Ok(s) => s,
        Err(e) => {
            state.needs_heal = true;
            return Err(e.into());
        }
    };
    if !(status.err_b && status.activate) {
        state.needs_heal = true;
        return Err(ControlError::Rejected(status));
    }
    state.commit(plan)?;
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
}

/// Measured frequency of `chip`'s IO5P, with chunks sized to hold about
/// eight periods of `expected_hz`.
pub fn measure_chip(board: &PikaBoard, chip: usize, expected_hz: f64) -> Result<f64, ControlError> {
    let pin = pins::IO5.get(chip).ok_or(ControlError::NoChip(chip))?.0;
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
    let mut aim = freq;
    let mut out = Vec::new();
    for pass in 1..=passes.max(1) {
        let osc = SineOscillator::synthesize(aim, f_cab)?;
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
            apply(board, state, &plan)?;
            sent_bytes = plan.stream.len();
        }
        // A clock change re-settles the CAB before the output is stable.
        std::thread::sleep(Duration::from_millis(if clock_changes { 600 } else { 50 }));
        let measured_hz = measure_chip(board, chip, freq)?;
        let error = (measured_hz - freq) / freq;
        out.push(TunePass {
            pass,
            clock_hz: f_cab,
            aim_hz: aim,
            caps: osc.caps,
            sent_bytes,
            measured_hz,
            error,
        });
        if measured_hz <= 0.0 || error.abs() <= tolerance {
            break;
        }
        aim *= freq / measured_hz;
    }
    Ok(out)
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
    let pin = pins::IO5.get(chip).ok_or(ControlError::NoChip(chip))?.0;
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
            .find(|e| e.pin == pin)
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
pub struct HealReport {
    pub before: Status,
    pub after: Status,
    pub primary_bytes: usize,
    pub restore_frames: usize,
    pub restore_bytes: usize,
    pub elapsed_ms: u128,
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
    let stream = ConfigStream::parse(&state.primary_stream)?;
    board.program_primary(&stream.to_bytes()?, ClockSource::Local16MHz)?;
    let plans = state.restore_plans()?;
    let mut restore_bytes = 0;
    for plan in &plans {
        let status = board.write_stream(&plan.stream)?;
        if !(status.err_b && status.activate) {
            return Err(ControlError::Rejected(status));
        }
        restore_bytes += plan.stream.len();
    }
    let after = board.status();
    if !ready(&after) {
        return Err(ControlError::Rejected(after));
    }
    state.needs_heal = false;
    Ok(HealReport {
        before,
        after,
        primary_bytes: state.primary_stream.len(),
        restore_frames: plans.len(),
        restore_bytes,
        elapsed_ms: start.elapsed().as_millis(),
    })
}
