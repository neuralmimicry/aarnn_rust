// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Signals for interactive clamps: what a person picks or designs in the
//! clamp window, what the preview draws and what the engine injects.
//!
//! A [`Signal`] is a function of simulation time. [`SignalCursor`] turns it
//! into samples, one per simulation step: the value at the start of the step,
//! held for the whole step. The preview ([`Signal::render`]) runs the same
//! cursor, so at a constant step it shows exactly the samples the engine
//! injects, bit for bit. If the step changes on the way, the signal keeps to
//! simulation time and goes on with the new step;
//! [`SignalCursor::follows_preview`] then turns false.
//!
//! A signal has no unit of its own. The clamp that uses it says whether its
//! levels are currents or voltages, and sets the limits for them.

use crate::formula::{Formula, FormulaError};
use crate::limits::{
    MAX_EXPLICIT_TIMES, MAX_SIGNAL_CSV_BYTES, MAX_SIGNAL_LEVEL, MAX_SIGNAL_SAMPLES,
    MAX_SIGNAL_SWEEPS,
};
use crate::rng::Rng;
use crate::waveform::{At, Waveform};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Share of a step within which an edge counts as falling on a sample (see
/// `At::edge_ms`). Far above rounding, far below anything a step resolves.
const EDGE: f64 = 1.0e-6;
/// Smallest ratio of decay to rise time. Below it the two exponentials of a
/// synaptic course cancel almost completely.
const MIN_DECAY_TO_RISE: f64 = 1.01;

/// The course of a signal while it is on. Levels are absolute, not relative
/// to the baseline. Times count from the onset.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SignalShape {
    /// One level for the whole duration.
    Step { level: f64 },
    /// A straight line from one level to another.
    Ramp { from: f64, to: f64 },
    /// Equal steps up or down, one after the other.
    Staircase {
        first: f64,
        increment: f64,
        /// Length of each level.
        level_ms: f64,
    },
    /// Square pulses from the baseline to a level.
    PulseTrain {
        level: f64,
        width_ms: f64,
        frequency_hz: f64,
    },
    Sine {
        amplitude: f64,
        frequency_hz: f64,
        /// Centre of the oscillation; the baseline if not given.
        #[serde(default)]
        centre: Option<f64>,
        #[serde(default)]
        phase_deg: f64,
    },
    /// A sine whose frequency moves from one value to another.
    Chirp {
        amplitude: f64,
        start_hz: f64,
        end_hz: f64,
        /// Centre of the oscillation; the baseline if not given.
        #[serde(default)]
        centre: Option<f64>,
        #[serde(default)]
        sweep: FrequencySweep,
    },
    /// Gaussian noise; with `tau_ms` an Ornstein-Uhlenbeck process.
    Noise {
        mean: f64,
        sd: f64,
        /// Correlation time. Without it every step gets its own value.
        #[serde(default)]
        tau_ms: Option<f64>,
    },
    /// A synapse-like course (difference of two exponentials).
    Synapse {
        /// Level at the peak of a single event.
        peak: f64,
        rise_ms: f64,
        decay_ms: f64,
        /// Repeats the event; overlapping events add up.
        #[serde(default)]
        interval_ms: Option<f64>,
    },
    /// A formula in `t` (ms) or `t_s` (s); see [`crate::formula`].
    Formula {
        text: String,
        #[serde(default)]
        parameters: BTreeMap<String, f64>,
    },
    /// Drawn or typed points `[time_ms, level]` in order of time. Two points
    /// at the same time make a jump.
    Points {
        points: Vec<[f64; 2]>,
        #[serde(default)]
        between: BetweenPoints,
    },
    /// A recorded trace, each value held until the next one.
    Trace {
        /// Time between two recorded values.
        interval_ms: f64,
        values: Vec<f64>,
        /// Factor on every value.
        #[serde(default = "one")]
        gain: f64,
        /// Added after the factor.
        #[serde(default)]
        offset: f64,
    },
    /// Spikes at a fixed frequency, the first one at the onset.
    RegularSpikes { frequency_hz: f64 },
    /// Spikes at random times with a mean rate.
    PoissonSpikes { rate_hz: f64 },
    /// Spikes at given times, in order.
    SpikeTimes { times_ms: Vec<f64> },
}

fn one() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FrequencySweep {
    /// Equal changes of frequency in equal times.
    #[default]
    Linear,
    /// Equal ratios of frequency in equal times.
    Exponential,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BetweenPoints {
    /// Straight lines from point to point.
    #[default]
    Line,
    /// Each level holds until the next point.
    Hold,
}

/// A signal: baseline, then the shape, then the baseline again, as often as
/// `sweeps` says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Signal {
    pub shape: SignalShape,
    /// Level before and after the shape (0 for spike trains).
    #[serde(default)]
    pub baseline: f64,
    /// Baseline time before the shape.
    #[serde(default)]
    pub onset_ms: f64,
    /// Length of the shape.
    pub duration_ms: f64,
    /// Baseline time after the shape.
    #[serde(default)]
    pub tail_ms: f64,
    /// How often baseline, shape and baseline are played. Random shapes
    /// draw new values in every sweep.
    #[serde(default = "one_sweep")]
    pub sweeps: u32,
    /// Seed of the random shapes. The same seed gives the same samples.
    #[serde(default)]
    pub seed: u64,
}

fn one_sweep() -> u32 {
    1
}

/// Why a signal was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum SignalError {
    /// A field has a value that is not allowed.
    #[error("{field}: {message}")]
    Field { field: String, message: String },
    #[error("{error}")]
    Formula { error: FormulaError },
    #[error(
        "{field}: {frequency_hz} Hz needs a step shorter than {} ms; the step is {step_ms} ms",
        500.0 / .frequency_hz
    )]
    TooFast {
        field: String,
        frequency_hz: f64,
        step_ms: f64,
    },
    #[error("the signal has {samples} samples at this step; at most {max} are allowed")]
    TooLong { samples: u64, max: u64 },
    #[error("at {at_ms} ms the signal is not a number within +-{max:e}")]
    OutOfRange { at_ms: f64, max: f64 },
    #[error("the simulation step must be a positive number of ms")]
    BadStep,
    #[error("line {line}: {message}")]
    Csv { line: usize, message: String },
}

fn field(name: &str, message: impl Into<String>) -> SignalError {
    SignalError::Field {
        field: name.into(),
        message: message.into(),
    }
}

/// A level, or any other number that may have either sign.
fn level(name: &str, value: f64) -> Result<(), SignalError> {
    if value.is_finite() && value.abs() <= MAX_SIGNAL_LEVEL {
        Ok(())
    } else {
        let message = format!("must be a number within +-{MAX_SIGNAL_LEVEL:e}");
        Err(field(name, message))
    }
}

fn not_negative(name: &str, value: f64) -> Result<(), SignalError> {
    if value.is_finite() && value >= 0.0 {
        Ok(())
    } else {
        Err(field(name, "must be 0 or more"))
    }
}

/// A time that has to last at least one step.
fn lasts(name: &str, value: f64, step_ms: f64) -> Result<(), SignalError> {
    if value.is_finite() && value >= step_ms * (1.0 - EDGE) {
        Ok(())
    } else {
        let message = format!("must be at least one simulation step ({step_ms} ms)");
        Err(field(name, message))
    }
}

/// A frequency that samples `step_ms` apart can show.
fn below_nyquist(name: &str, frequency_hz: f64, step_ms: f64) -> Result<(), SignalError> {
    not_negative(name, frequency_hz)?;
    if frequency_hz * step_ms < 500.0 {
        return Ok(());
    }
    Err(SignalError::TooFast {
        field: name.into(),
        frequency_hz,
        step_ms,
    })
}

impl Signal {
    /// True if the samples are spikes (0 or 1) rather than levels.
    pub fn is_spike_train(&self) -> bool {
        matches!(
            self.shape,
            SignalShape::RegularSpikes { .. }
                | SignalShape::PoissonSpikes { .. }
                | SignalShape::SpikeTimes { .. }
        )
    }

    /// Length of all sweeps.
    pub fn total_ms(&self) -> f64 {
        self.sweep_ms() * f64::from(self.sweeps)
    }

    fn sweep_ms(&self) -> f64 {
        self.onset_ms + self.duration_ms + self.tail_ms
    }

    /// Checks everything that can be known before the first sample, for a
    /// simulation step of `step_ms`.
    pub fn check(&self, step_ms: f64) -> Result<(), SignalError> {
        self.compile(step_ms).map(drop)
    }

    fn compile(&self, step_ms: f64) -> Result<Waveform, SignalError> {
        if !(step_ms.is_finite() && step_ms > 0.0) {
            return Err(SignalError::BadStep);
        }
        level("baseline", self.baseline)?;
        not_negative("onset_ms", self.onset_ms)?;
        lasts("duration_ms", self.duration_ms, step_ms)?;
        not_negative("tail_ms", self.tail_ms)?;
        if self.sweeps == 0 || self.sweeps > MAX_SIGNAL_SWEEPS {
            let message = format!("must be between 1 and {MAX_SIGNAL_SWEEPS}");
            return Err(field("sweeps", message));
        }
        let samples = libm::round(self.sweep_ms() / step_ms) * f64::from(self.sweeps);
        if samples > MAX_SIGNAL_SAMPLES as f64 {
            return Err(SignalError::TooLong {
                samples: samples as u64,
                max: MAX_SIGNAL_SAMPLES,
            });
        }
        if self.is_spike_train() && self.baseline != 0.0 {
            return Err(field("baseline", "must be 0 for a spike train"));
        }
        self.compile_shape(step_ms)
    }

    fn compile_shape(&self, step_ms: f64) -> Result<Waveform, SignalError> {
        let baseline = self.baseline;
        Ok(match &self.shape {
            SignalShape::Step { level: value } => {
                level("level", *value)?;
                Waveform::Constant(*value)
            }
            SignalShape::Ramp { from, to } => {
                level("from", *from)?;
                level("to", *to)?;
                Waveform::Linear {
                    start: *from,
                    end: *to,
                }
            }
            SignalShape::Staircase {
                first,
                increment,
                level_ms,
            } => {
                level("first", *first)?;
                level("increment", *increment)?;
                lasts("level_ms", *level_ms, step_ms)?;
                Waveform::Staircase {
                    first: *first,
                    increment: *increment,
                    level_ms: *level_ms,
                }
            }
            SignalShape::PulseTrain {
                level: on,
                width_ms,
                frequency_hz,
            } => {
                level("level", *on)?;
                lasts("width_ms", *width_ms, step_ms)?;
                if !(frequency_hz.is_finite() && *frequency_hz > 0.0) {
                    return Err(field("frequency_hz", "must be more than 0"));
                }
                let period_ms = 1000.0 / frequency_hz;
                if period_ms - width_ms < step_ms * (1.0 - EDGE) {
                    let message = "the pulses leave no step between them: \
                                   lower the frequency or the width";
                    return Err(field("frequency_hz", message));
                }
                Waveform::Pulse {
                    on: *on,
                    off: baseline,
                    width_ms: *width_ms,
                    period_ms,
                }
            }
            SignalShape::Sine {
                amplitude,
                frequency_hz,
                centre,
                phase_deg,
            } => {
                level("amplitude", *amplitude)?;
                level("centre", centre.unwrap_or(baseline))?;
                level("phase_deg", *phase_deg)?;
                below_nyquist("frequency_hz", *frequency_hz, step_ms)?;
                Waveform::Sine {
                    amplitude: *amplitude,
                    frequency_hz: *frequency_hz,
                    offset: centre.unwrap_or(baseline),
                    phase_rad: phase_deg.to_radians(),
                }
            }
            SignalShape::Chirp {
                amplitude,
                start_hz,
                end_hz,
                centre,
                sweep,
            } => {
                level("amplitude", *amplitude)?;
                level("centre", centre.unwrap_or(baseline))?;
                let exponential = *sweep == FrequencySweep::Exponential;
                for (name, hz) in [("start_hz", *start_hz), ("end_hz", *end_hz)] {
                    below_nyquist(name, hz, step_ms)?;
                    if exponential && hz == 0.0 {
                        let message = "must be more than 0 for an exponential sweep";
                        return Err(field(name, message));
                    }
                }
                Waveform::Chirp {
                    amplitude: *amplitude,
                    start_hz: *start_hz,
                    end_hz: *end_hz,
                    offset: centre.unwrap_or(baseline),
                    exponential,
                }
            }
            SignalShape::Noise { mean, sd, tau_ms } => {
                level("mean", *mean)?;
                level("sd", *sd)?;
                not_negative("sd", *sd)?;
                if tau_ms.is_some_and(|tau| !(tau.is_finite() && tau > 0.0)) {
                    return Err(field("tau_ms", "must be more than 0"));
                }
                Waveform::Noise {
                    mean: *mean,
                    sd: *sd,
                    tau_ms: *tau_ms,
                }
            }
            SignalShape::Synapse {
                peak,
                rise_ms,
                decay_ms,
                interval_ms,
            } => {
                level("peak", *peak)?;
                if !(rise_ms.is_finite() && *rise_ms > 0.0) {
                    return Err(field("rise_ms", "must be more than 0"));
                }
                if !(decay_ms.is_finite() && *decay_ms >= rise_ms * MIN_DECAY_TO_RISE) {
                    let message = "must be at least 1 % longer than the rise time";
                    return Err(field("decay_ms", message));
                }
                if let Some(interval) = interval_ms {
                    lasts("interval_ms", *interval, step_ms)?;
                }
                Waveform::Synapse {
                    baseline,
                    peak: *peak,
                    rise_ms: *rise_ms,
                    decay_ms: *decay_ms,
                    interval_ms: *interval_ms,
                }
            }
            SignalShape::Formula { text, parameters } => {
                let bound = Formula::parse(text)
                    .and_then(|formula| formula.bind(parameters))
                    .map_err(|error| SignalError::Formula { error })?;
                Waveform::Formula(bound)
            }
            SignalShape::Points { points, between } => {
                if points.is_empty() || points.len() > MAX_EXPLICIT_TIMES {
                    let message = format!("needs 1 to {MAX_EXPLICIT_TIMES} points");
                    return Err(field("points", message));
                }
                for (i, [time, value]) in points.iter().enumerate() {
                    not_negative("points", *time)?;
                    level("points", *value)?;
                    if i > 0 && *time < points[i - 1][0] {
                        let message = format!("point {} is earlier than the one before", i + 1);
                        return Err(field("points", message));
                    }
                }
                Waveform::Points {
                    points: points.clone(),
                    hold: *between == BetweenPoints::Hold,
                }
            }
            SignalShape::Trace {
                interval_ms,
                values,
                gain,
                offset,
            } => {
                if !(interval_ms.is_finite() && *interval_ms > 0.0) {
                    return Err(field("interval_ms", "must be more than 0"));
                }
                if values.is_empty() || values.len() as u64 > MAX_SIGNAL_SAMPLES {
                    let message = format!("needs 1 to {MAX_SIGNAL_SAMPLES} values");
                    return Err(field("values", message));
                }
                for value in values {
                    level("values", *value)?;
                }
                level("gain", *gain)?;
                level("offset", *offset)?;
                if self.duration_ms > interval_ms * values.len() as f64 * (1.0 + EDGE) {
                    return Err(field("duration_ms", "is longer than the recorded trace"));
                }
                Waveform::Trace {
                    interval_ms: *interval_ms,
                    values: values.clone(),
                    gain: *gain,
                    offset: *offset,
                }
            }
            SignalShape::RegularSpikes { frequency_hz } => {
                if !(frequency_hz.is_finite() && *frequency_hz > 0.0) {
                    return Err(field("frequency_hz", "must be more than 0"));
                }
                one_spike_per_step("frequency_hz", *frequency_hz, step_ms)?;
                Waveform::RegularSpikes {
                    period_ms: 1000.0 / frequency_hz,
                }
            }
            SignalShape::PoissonSpikes { rate_hz } => {
                not_negative("rate_hz", *rate_hz)?;
                one_spike_per_step("rate_hz", *rate_hz, step_ms)?;
                Waveform::PoissonSpikes { rate_hz: *rate_hz }
            }
            SignalShape::SpikeTimes { times_ms } => {
                if times_ms.is_empty() || times_ms.len() > MAX_EXPLICIT_TIMES {
                    let message = format!("needs 1 to {MAX_EXPLICIT_TIMES} times");
                    return Err(field("times_ms", message));
                }
                for (i, time) in times_ms.iter().enumerate() {
                    not_negative("times_ms", *time)?;
                    if *time >= self.duration_ms {
                        let message = format!("spike {} lies after the end of the signal", i + 1);
                        return Err(field("times_ms", message));
                    }
                    if i > 0 && time - times_ms[i - 1] < step_ms * (1.0 - EDGE) {
                        let message = format!(
                            "spike {} comes less than one step ({step_ms} ms) after the one before",
                            i + 1
                        );
                        return Err(field("times_ms", message));
                    }
                }
                Waveform::SpikeTimes(times_ms.clone())
            }
        })
    }

    /// A cursor at the start of the signal, checked for steps of `step_ms`.
    /// `stream` separates sites that share a random signal: the same stream
    /// gives the same samples, another one independent samples.
    pub fn cursor(&self, step_ms: f64, stream: u64) -> Result<SignalCursor, SignalError> {
        Ok(SignalCursor {
            waveform: self.compile(step_ms)?,
            baseline: self.baseline,
            onset_ms: self.onset_ms,
            duration_ms: self.duration_ms,
            sweep_ms: self.sweep_ms(),
            sweeps: self.sweeps,
            sweep: 0,
            first_step_ms: step_ms,
            last_step_ms: step_ms,
            follows_preview: true,
            noise: f64::NAN,
            rng: Rng::new(self.seed, stream),
            segment: None,
        })
    }

    /// Every sample at a constant step: what the preview draws and the
    /// engine injects (stream 0).
    pub fn render(&self, step_ms: f64) -> Result<RenderedSignal, SignalError> {
        let mut cursor = self.cursor(step_ms, 0)?;
        let mut samples = Vec::new();
        while let Some(sample) = cursor.next(step_ms)? {
            samples.push(sample.value);
        }
        let sum: f64 = samples.iter().sum();
        Ok(RenderedSignal {
            step_ms,
            minimum: samples.iter().copied().fold(f64::INFINITY, f64::min),
            maximum: samples.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            area_ms: sum * step_ms,
            samples,
        })
    }
}

/// A spike train can carry at most one spike per step.
fn one_spike_per_step(name: &str, rate_hz: f64, step_ms: f64) -> Result<(), SignalError> {
    if rate_hz * step_ms <= 1000.0 * (1.0 + EDGE) {
        return Ok(());
    }
    let message = format!("is more than one spike per step ({} Hz)", 1000.0 / step_ms);
    Err(field(name, message))
}

/// The samples of a signal at a constant step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RenderedSignal {
    /// Time from one sample to the next. Every sample holds for this long.
    pub step_ms: f64,
    pub samples: Vec<f64>,
    pub minimum: f64,
    pub maximum: f64,
    /// Sum of level times ms: the charge, if the levels are currents.
    pub area_ms: f64,
}

impl RenderedSignal {
    /// Lowest and highest sample of each of at most `points` equal
    /// stretches, for a display that has fewer points than there are
    /// samples. The number of samples in a stretch comes first. If it is 1
    /// nothing was combined, and every pair is one sample twice.
    pub fn envelope(&self, points: usize) -> (usize, Vec<[f64; 2]>) {
        let length = self.samples.len().div_ceil(points.max(1)).max(1);
        let range = |stretch: &[f64]| {
            let values = || stretch.iter().copied();
            [
                values().fold(f64::INFINITY, f64::min),
                values().fold(f64::NEG_INFINITY, f64::max),
            ]
        };
        (length, self.samples.chunks(length).map(range).collect())
    }
}

/// One sample of a running signal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SignalSample {
    /// The level (or 0 / 1 for a spike train) for the coming step.
    pub value: f64,
    /// True while the shape is on, false on the baseline.
    pub on: bool,
    /// Sweep this sample belongs to, counted from 0.
    pub sweep: u32,
}

/// A stretch of one sweep with a constant step. Everything in it is counted
/// in whole steps, so nothing drifts.
#[derive(Clone, Copy, Debug)]
struct Segment {
    step_ms: f64,
    /// Place in the sweep where the segment starts.
    start_ms: f64,
    /// Time of the shape at step `on`.
    shape_ms: f64,
    /// Length of the whole shape, rounded to the steps it started with.
    length_ms: f64,
    /// Steps taken, and the steps at which the shape begins and ends and
    /// the sweep ends.
    taken: u64,
    on: u64,
    off: u64,
    end: u64,
}

impl Segment {
    fn place_ms(&self) -> f64 {
        self.start_ms + self.taken as f64 * self.step_ms
    }
}

/// Plays a [`Signal`] step by step.
#[derive(Clone, Debug)]
pub struct SignalCursor {
    waveform: Waveform,
    baseline: f64,
    onset_ms: f64,
    duration_ms: f64,
    sweep_ms: f64,
    sweeps: u32,
    sweep: u32,
    first_step_ms: f64,
    last_step_ms: f64,
    follows_preview: bool,
    noise: f64,
    rng: Rng,
    segment: Option<Segment>,
}

impl SignalCursor {
    /// True as long as every step had the length the signal was checked and
    /// previewed for.
    pub fn follows_preview(&self) -> bool {
        self.follows_preview
    }

    /// The sample for a step of `step_ms` that starts now, or `None` after
    /// the last sweep.
    pub fn next(&mut self, step_ms: f64) -> Result<Option<SignalSample>, SignalError> {
        if !(step_ms.is_finite() && step_ms > 0.0) {
            return Err(SignalError::BadStep);
        }
        let segment = loop {
            if self.sweep == self.sweeps {
                return Ok(None);
            }
            let segment = match self.segment {
                Some(segment) if segment.step_ms == step_ms => segment,
                old => self.begin(step_ms, old),
            };
            if segment.taken < segment.end {
                break segment;
            }
            self.sweep += 1;
            self.segment = None;
            self.noise = f64::NAN;
        };
        self.follows_preview &= step_ms == self.first_step_ms;
        let on = (segment.on..segment.off).contains(&segment.taken);
        let value = if on {
            let at = At {
                t_ms: segment.shape_ms + (segment.taken - segment.on) as f64 * step_ms,
                length_ms: segment.length_ms,
                since_ms: self.last_step_ms,
                step_ms,
                edge_ms: step_ms * EDGE,
            };
            self.waveform.sample(at, &mut self.noise, &mut self.rng)
        } else {
            self.baseline
        };
        if !(value.is_finite() && value.abs() <= MAX_SIGNAL_LEVEL) {
            return Err(SignalError::OutOfRange {
                at_ms: f64::from(self.sweep) * self.sweep_ms + segment.place_ms(),
                max: MAX_SIGNAL_LEVEL,
            });
        }
        self.last_step_ms = step_ms;
        self.segment = Some(Segment {
            taken: segment.taken + 1,
            ..segment
        });
        Ok(Some(SignalSample {
            value,
            on,
            sweep: self.sweep,
        }))
    }

    /// A segment with steps of `step_ms` from where `old` has come to, or
    /// from the start of a sweep.
    fn begin(&self, step_ms: f64, old: Option<Segment>) -> Segment {
        let steps = |ms: f64| libm::round(ms.max(0.0) / step_ms) as u64;
        let start_ms = old.map_or(0.0, |old| old.place_ms());
        let begun = old.filter(|old| old.taken > old.on);
        let (shape_ms, length_ms, on, off) = match begun {
            None => {
                let on = steps(self.onset_ms - start_ms);
                let off = steps(self.onset_ms + self.duration_ms - start_ms).max(on + 1);
                (0.0, (off - on) as f64 * step_ms, on, off)
            }
            Some(old) if old.taken >= old.off => (old.length_ms, old.length_ms, 0, 0),
            Some(old) => {
                let shape_ms = old.shape_ms + (old.taken - old.on) as f64 * old.step_ms;
                let off = steps(self.duration_ms - shape_ms);
                (shape_ms, old.length_ms, 0, off)
            }
        };
        Segment {
            step_ms,
            start_ms,
            shape_ms,
            length_ms,
            taken: 0,
            on,
            off,
            end: steps(self.sweep_ms - start_ms).max(off),
        }
    }
}

/// What a CSV text holds.
#[derive(Clone, Debug, PartialEq)]
pub enum CsvSignal {
    /// Two columns: time in ms and level.
    Points(Vec<[f64; 2]>),
    /// One column: levels at equal times.
    Values(Vec<f64>),
}

/// Reads one column (levels) or two (time in ms, level), separated by comma,
/// semicolon or tab. A first line without numbers is a heading; empty lines
/// and lines that start with `#` are skipped. Anything else that is not a
/// finite number is refused with its line.
pub fn read_csv(text: &str) -> Result<CsvSignal, SignalError> {
    let error = |line: usize, message: String| SignalError::Csv { line, message };
    if text.len() > MAX_SIGNAL_CSV_BYTES {
        let message = format!("the file is larger than {MAX_SIGNAL_CSV_BYTES} bytes");
        return Err(error(1, message));
    }
    let mut points = Vec::new();
    let mut values = Vec::new();
    let mut heading_allowed = true;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, row) in text.lines().enumerate() {
        let line = index + 1;
        let row = row.trim();
        if row.is_empty() || row.starts_with('#') {
            continue;
        }
        let separator = [';', '\t', ',']
            .into_iter()
            .find(|c| row.contains(*c))
            .unwrap_or(',');
        let cells: Vec<&str> = row
            .split(separator)
            .map(|cell| cell.trim().trim_matches('"').trim())
            .collect();
        let numbers: Vec<Option<f64>> = cells
            .iter()
            .map(|cell| cell.parse().ok().filter(|x: &f64| x.is_finite()))
            .collect();
        let first = std::mem::take(&mut heading_allowed);
        if first && cells.iter().all(|cell| cell.parse::<f64>().is_err()) {
            continue;
        }
        if let Some(bad) = numbers.iter().position(Option::is_none) {
            let message = format!("`{}` is not a finite number", shorten(cells[bad]));
            return Err(error(line, message));
        }
        match numbers[..] {
            [Some(value)] if points.is_empty() => values.push(value),
            [Some(time), Some(value)] if values.is_empty() => points.push([time, value]),
            [_] | [_, _] => {
                let message = "one column here, two in the lines before, or the other way round";
                return Err(error(line, message.into()));
            }
            _ => return Err(error(line, "needs one or two columns".into())),
        }
        if values.len() as u64 > MAX_SIGNAL_SAMPLES || points.len() > MAX_EXPLICIT_TIMES {
            let message = format!(
                "too many lines: at most {MAX_EXPLICIT_TIMES} points or {MAX_SIGNAL_SAMPLES} values"
            );
            return Err(error(line, message));
        }
    }
    if !points.is_empty() {
        Ok(CsvSignal::Points(points))
    } else if !values.is_empty() {
        Ok(CsvSignal::Values(values))
    } else {
        Err(error(1, "there are no numbers in the file".into()))
    }
}

/// The start of a cell, for an error message.
fn shorten(cell: &str) -> String {
    cell.chars().take(32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(shape: serde_json::Value, duration_ms: f64) -> Signal {
        serde_json::from_value(serde_json::json!({
            "shape": shape, "duration_ms": duration_ms
        }))
        .unwrap()
    }

    fn samples(signal: &Signal, step_ms: f64) -> Vec<f64> {
        signal.render(step_ms).unwrap().samples
    }

    /// Plays the given steps and returns (start of the step, length, sample).
    fn play(signal: &Signal, steps: &[f64]) -> Vec<(f64, f64, SignalSample)> {
        let mut cursor = signal.cursor(steps[0], 0).unwrap();
        let mut at = 0.0;
        let mut out = Vec::new();
        for &step in steps {
            let Some(sample) = cursor.next(step).unwrap() else {
                break;
            };
            out.push((at, step, sample));
            at += step;
        }
        out
    }

    fn assert_close(got: &[f64], expected: &[f64]) {
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for (i, (g, e)) in got.iter().zip(expected).enumerate() {
            assert!((g - e).abs() < 1e-9, "sample {i}: {g} instead of {e}");
        }
    }

    /// The envelope keeps every extreme, and every sample if there is room.
    #[test]
    fn an_envelope_keeps_the_extremes() {
        let signal = RenderedSignal {
            step_ms: 1.0,
            samples: vec![0.0, 3.0, 1.0, -2.0, 5.0],
            minimum: -2.0,
            maximum: 5.0,
            area_ms: 7.0,
        };
        let single: Vec<[f64; 2]> = signal.samples.iter().map(|&s| [s, s]).collect();
        let all = (1, single);
        assert_eq!(signal.envelope(5), all);
        assert_eq!(signal.envelope(99), all);
        assert_eq!(
            signal.envelope(4),
            (2, vec![[0.0, 3.0], [-2.0, 1.0], [5.0, 5.0]])
        );
        assert_eq!(signal.envelope(1), (5, vec![[-2.0, 5.0]]));
        assert_eq!(signal.envelope(0), (5, vec![[-2.0, 5.0]]));
    }

    #[test]
    fn simple_shapes_have_the_expected_samples() {
        use serde_json::json;
        for (shape, ms, expected) in [
            (json!({"type": "step", "level": 3}), 3.0, vec![3.0; 3]),
            (
                json!({"type": "ramp", "from": 1, "to": 5}),
                4.0,
                vec![1.0, 2.0, 3.0, 4.0],
            ),
            (
                json!({"type": "staircase", "first": -1, "increment": 2, "level_ms": 2}),
                5.0,
                vec![-1.0, -1.0, 1.0, 1.0, 3.0],
            ),
            (
                json!({"type": "pulse_train", "level": 2, "width_ms": 1, "frequency_hz": 250}),
                6.0,
                vec![2.0, 0.0, 0.0, 0.0, 2.0, 0.0],
            ),
            (
                json!({"type": "sine", "amplitude": 2, "frequency_hz": 250, "centre": 1}),
                5.0,
                vec![1.0, 3.0, 1.0, -1.0, 1.0],
            ),
            (
                json!({"type": "sine", "amplitude": 2, "frequency_hz": 250, "phase_deg": 90}),
                3.0,
                vec![2.0, 0.0, -2.0],
            ),
            (
                json!({"type": "points", "points": [[1, 0], [3, 4], [3, 10], [5, 10]]}),
                7.0,
                vec![0.0, 0.0, 2.0, 10.0, 10.0, 10.0, 10.0],
            ),
            (
                json!({"type": "points", "between": "hold", "points": [[0, 1], [2, 4]]}),
                4.0,
                vec![1.0, 1.0, 4.0, 4.0],
            ),
            (
                json!({"type": "trace", "interval_ms": 2, "values": [1, 2, 3], "gain": 10, "offset": 1}),
                6.0,
                vec![11.0, 11.0, 21.0, 21.0, 31.0, 31.0],
            ),
            (
                json!({"type": "formula", "text": "a*t + b", "parameters": {"a": 2, "b": -1}}),
                3.0,
                vec![-1.0, 1.0, 3.0],
            ),
            (
                json!({"type": "regular_spikes", "frequency_hz": 400}),
                8.0,
                vec![1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0],
            ),
            (
                json!({"type": "spike_times", "times_ms": [0.5, 2, 4.9]}),
                6.0,
                vec![1.0, 0.0, 1.0, 0.0, 1.0, 0.0],
            ),
        ] {
            println!("{shape}");
            assert_close(&samples(&signal(shape, ms), 1.0), &expected);
        }
    }

    #[test]
    fn baseline_onset_tail_and_sweeps_frame_the_shape() {
        let mut s = signal(serde_json::json!({"type": "ramp", "from": 0, "to": 2}), 2.0);
        (s.baseline, s.onset_ms, s.tail_ms, s.sweeps) = (-70.0, 2.0, 1.0, 2);
        let sweep = [-70.0, -70.0, 0.0, 1.0, -70.0];
        assert_close(&samples(&s, 1.0), &[sweep, sweep].concat());
        assert_eq!(s.total_ms(), 10.0);
        let played = play(&s, &[1.0; 12]);
        assert_eq!(played.len(), 10, "the signal ends by itself");
        let on: Vec<bool> = played.iter().map(|p| p.2.on).collect();
        assert_eq!(on[..5], [false, false, true, true, false]);
        assert_eq!(played[4].2.sweep, 0);
        assert_eq!(played[5].2.sweep, 1);
        // Shapes that swing or pulse do so around the baseline.
        s.shape = SignalShape::PulseTrain {
            level: -50.0,
            width_ms: 1.0,
            frequency_hz: 500.0,
        };
        assert_close(&samples(&s, 1.0)[..5], &[-70.0, -70.0, -50.0, -70.0, -70.0]);
    }

    /// The charge of a ramp is the sum of held samples, which is less than
    /// the area under the line by half a step of the full rise.
    #[test]
    fn the_area_of_a_ramp_is_the_sum_of_held_samples() {
        for (step, n) in [(1.0, 50u32), (0.5, 100), (0.1, 500)] {
            let s = signal(
                serde_json::json!({"type": "ramp", "from": 2, "to": 12}),
                50.0,
            );
            let rendered = s.render(step).unwrap();
            let held: f64 = (0..n)
                .map(|k| (2.0 + 10.0 * f64::from(k) / f64::from(n)) * step)
                .sum();
            assert!((rendered.area_ms - held).abs() < 1e-9);
            let line = 50.0 * (2.0 + 12.0) / 2.0;
            assert!((line - rendered.area_ms - 10.0 * step / 2.0).abs() < 1e-9);
            assert_eq!(
                (rendered.minimum, rendered.samples.len()),
                (2.0, n as usize)
            );
        }
    }

    /// Body frames of 17 ms at a network step of 5 ms: 5, 5, 5 and 2. Each
    /// sample is the line's value at the start of its step and counts for
    /// the length of that step.
    #[test]
    fn a_changing_step_keeps_the_signal_on_simulation_time() {
        let s = signal(
            serde_json::json!({"type": "ramp", "from": 0, "to": 40}),
            40.0,
        );
        let played = play(&s, &[5.0, 5.0, 5.0, 2.0].repeat(4));
        let starts = [0.0, 5.0, 10.0, 15.0, 17.0, 22.0, 27.0, 32.0, 34.0];
        let lengths = [5.0, 5.0, 5.0, 2.0, 5.0, 5.0, 5.0, 2.0, 5.0];
        let values: Vec<f64> = played.iter().map(|p| p.2.value).collect();
        assert_close(&values, &starts);
        let area: f64 = played.iter().map(|p| p.2.value * p.1).sum();
        let expected: f64 = starts.iter().zip(lengths).map(|(v, ms)| v * ms).sum();
        assert!((area - expected).abs() < 1e-9);

        // The preview is no longer what runs, and the cursor says so.
        let mut cursor = s.cursor(5.0, 0).unwrap();
        cursor.next(5.0).unwrap();
        assert!(cursor.follows_preview());
        cursor.next(2.0).unwrap();
        assert!(!cursor.follows_preview());
        cursor.next(5.0).unwrap();
        assert!(!cursor.follows_preview());
    }

    #[test]
    fn a_changing_step_moves_no_edge_by_more_than_a_step() {
        let mut rng = Rng::new(3, 0);
        let mut s = signal(serde_json::json!({"type": "step", "level": 1}), 30.0);
        (s.onset_ms, s.tail_ms, s.sweeps) = (20.0, 10.0, 3);
        for _ in 0..200 {
            let steps: Vec<f64> = (0..3000)
                .map(|_| [0.1, 0.5, 1.0][rng.below(3) as usize])
                .collect();
            let played = play(&s, &steps);
            let on: f64 = played.iter().filter(|p| p.2.on).map(|p| p.1).sum();
            assert!((on - 90.0).abs() <= 3.0, "{on}");
            let (start, _, _) = *played.iter().find(|p| p.2.on).unwrap();
            assert!((start - 20.0).abs() <= 1.0, "{start}");
            let (start, step, _) = *played.last().unwrap();
            assert!((start + step - 180.0).abs() <= 3.0, "{start}");
        }
    }

    /// The cursor at a constant step and the preview are the same samples,
    /// bit for bit, for every shape.
    #[test]
    fn the_preview_is_what_is_injected() {
        for s in every_shape() {
            for step in [1.0, 0.5, 0.1, 0.3] {
                let preview = samples(&s, step);
                let mut cursor = s.cursor(step, 0).unwrap();
                for (k, expected) in preview.iter().enumerate() {
                    let got = cursor.next(step).unwrap().unwrap().value;
                    assert_eq!(got.to_bits(), expected.to_bits(), "{s:?} sample {k}");
                }
                assert_eq!(cursor.next(step).unwrap(), None);
                assert!(cursor.follows_preview());
            }
        }
    }

    fn every_shape() -> Vec<Signal> {
        use serde_json::json;
        [
            json!({"type": "step", "level": 3}),
            json!({"type": "ramp", "from": 1, "to": 5}),
            json!({"type": "staircase", "first": 0, "increment": 2, "level_ms": 7}),
            json!({"type": "pulse_train", "level": 2, "width_ms": 2, "frequency_hz": 40}),
            json!({"type": "sine", "amplitude": 2, "frequency_hz": 33}),
            json!({"type": "chirp", "amplitude": 2, "start_hz": 1, "end_hz": 80}),
            json!({"type": "chirp", "amplitude": 2, "start_hz": 1, "end_hz": 80, "sweep": "exponential"}),
            json!({"type": "noise", "mean": 1, "sd": 2}),
            json!({"type": "noise", "mean": 1, "sd": 2, "tau_ms": 5}),
            json!({"type": "synapse", "peak": 4, "rise_ms": 1, "decay_ms": 8}),
            json!({"type": "synapse", "peak": 4, "rise_ms": 1, "decay_ms": 8, "interval_ms": 10}),
            json!({"type": "formula", "text": "sin(t)*exp(-t/20)"}),
            json!({"type": "points", "points": [[0, 0], [10, 4], [50, -4]]}),
            json!({"type": "trace", "interval_ms": 1, "values": vec![1.5; 100]}),
            json!({"type": "regular_spikes", "frequency_hz": 30}),
            json!({"type": "poisson_spikes", "rate_hz": 100}),
            json!({"type": "spike_times", "times_ms": [1, 20, 30.5]}),
        ]
        .into_iter()
        .map(|shape| {
            let mut s = signal(shape, 100.0);
            (s.onset_ms, s.tail_ms, s.sweeps, s.seed) = (5.0, 7.0, 2, 42);
            s
        })
        .collect()
    }

    /// Edges that fall on a sample stay there however long the signal runs.
    /// Without the tolerance, pulses at 0.2 ms slip by a step after some
    /// seconds.
    #[test]
    fn pulses_and_spikes_do_not_slip_over_a_long_signal() {
        for (step, per_ms) in [(0.2, 5u64), (0.1, 10), (0.05, 20), (1.0, 1)] {
            let ms = 20_000.0;
            let pulses = signal(
                serde_json::json!({"type": "pulse_train", "level": 1, "width_ms": 2, "frequency_hz": 50}),
                ms,
            );
            let spikes = signal(
                serde_json::json!({"type": "regular_spikes", "frequency_hz": 50}),
                ms,
            );
            let stairs = signal(
                serde_json::json!({"type": "staircase", "first": 0, "increment": 1, "level_ms": 20}),
                ms,
            );
            let period = 20 * per_ms;
            let (pulses, spikes) = (samples(&pulses, step), samples(&spikes, step));
            for (k, stair) in samples(&stairs, step).into_iter().enumerate() {
                let phase = k as u64 % period;
                assert_eq!(pulses[k], f64::from(phase < 2 * per_ms), "{step}: {k}");
                assert_eq!(spikes[k], f64::from(phase == 0), "{step}: {k}");
                assert_eq!(stair, (k as u64 / period) as f64, "{step}: {k}");
            }
        }
        // A period that is no whole number of steps keeps its mean rate.
        let s = signal(
            serde_json::json!({"type": "regular_spikes", "frequency_hz": 30}),
            10_000.0,
        );
        assert_eq!(samples(&s, 1.0).iter().sum::<f64>(), 300.0);
    }

    #[test]
    fn a_chirp_sweeps_between_its_frequencies() {
        for (sweep, middle_hz) in [("linear", 25.0), ("exponential", 20.0)] {
            let s = signal(
                serde_json::json!({"type": "chirp", "amplitude": 1, "start_hz": 10, "end_hz": 40, "sweep": sweep}),
                10_000.0,
            );
            let x = samples(&s, 0.1);
            // Rising zero crossings in one second around a place.
            let hz = |centre: usize| {
                let part = &x[centre - 5_000..centre + 5_000];
                part.windows(2)
                    .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
                    .count() as f64
            };
            assert!(
                (hz(50_000) - middle_hz).abs() <= 1.0,
                "{sweep}: {}",
                hz(50_000)
            );
            assert!(hz(5_000) < 13.0 && hz(95_000) > 36.0, "{sweep}");
        }
    }

    #[test]
    fn a_synaptic_course_peaks_where_and_as_high_as_it_should() {
        let mut s = signal(
            serde_json::json!({"type": "synapse", "peak": -50, "rise_ms": 2, "decay_ms": 10}),
            100.0,
        );
        s.baseline = -70.0;
        let x = samples(&s, 0.01);
        let (at, peak) = x
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .unwrap();
        // ln(decay/rise) * rise*decay/(decay-rise)
        let peak_ms = 2.5 * libm::log(5.0);
        assert!((at as f64 * 0.01 - peak_ms).abs() <= 0.01);
        assert!((peak + 50.0).abs() < 1e-4, "{peak}");
        assert_eq!(x[0], -70.0);

        // A train is the sum of single events.
        let single = |peak: f64| {
            signal(
                serde_json::json!({"type": "synapse", "peak": peak, "rise_ms": 1, "decay_ms": 30}),
                100.0,
            )
        };
        let mut train = single(3.0);
        let SignalShape::Synapse { interval_ms, .. } = &mut train.shape else {
            unreachable!()
        };
        *interval_ms = Some(12.5);
        let one = samples(&single(3.0), 0.5);
        let sum: Vec<f64> = (0..200)
            .map(|k| (0..=k / 25).map(|event| one[k - event * 25]).sum())
            .collect();
        assert_close(&samples(&train, 0.5), &sum);
    }

    #[test]
    fn noise_has_its_mean_spread_and_memory_at_any_step() {
        let moments = |x: &[f64]| {
            let n = x.len() as f64;
            let mean = x.iter().sum::<f64>() / n;
            let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
            (mean, var.sqrt())
        };
        let s = signal(
            serde_json::json!({"type": "noise", "mean": 5, "sd": 2, "tau_ms": 10}),
            200_000.0,
        );
        // Mixed steps: 1 ms and 3 ms in turn.
        let played = play(&s, &[1.0, 3.0].repeat(50_000));
        let x: Vec<f64> = played.iter().map(|p| p.2.value).collect();
        let (mean, sd) = moments(&x);
        assert!(
            (mean - 5.0).abs() < 0.15 && (sd - 2.0).abs() < 0.1,
            "{mean} {sd}"
        );
        // Neighbours are 1 ms apart from even samples and 3 ms from odd ones.
        for (first, gap_ms) in [(0, 1.0), (1, 3.0)] {
            let pairs: Vec<_> = (first..x.len() - 1).step_by(2).collect();
            let covariance = pairs
                .iter()
                .map(|&i| (x[i] - 5.0) * (x[i + 1] - 5.0))
                .sum::<f64>()
                / pairs.len() as f64;
            let expected = libm::exp(-gap_ms / 10.0);
            assert!((covariance / 4.0 - expected).abs() < 0.06, "{gap_ms}");
        }

        let white = signal(
            serde_json::json!({"type": "noise", "mean": -1, "sd": 0.5}),
            50_000.0,
        );
        let (mean, sd) = moments(&samples(&white, 1.0));
        assert!(
            (mean + 1.0).abs() < 0.02 && (sd - 0.5).abs() < 0.02,
            "{mean} {sd}"
        );

        let poisson = signal(
            serde_json::json!({"type": "poisson_spikes", "rate_hz": 40}),
            100_000.0,
        );
        let spikes: f64 = samples(&poisson, 1.0).iter().sum();
        assert!((3_700.0..4_200.0).contains(&spikes), "{spikes}");
    }

    #[test]
    fn random_signals_repeat_by_seed_and_differ_by_stream_and_sweep() {
        let mut s = signal(
            serde_json::json!({"type": "noise", "mean": 0, "sd": 1, "tau_ms": 5}),
            50.0,
        );
        s.sweeps = 2;
        let first = samples(&s, 1.0);
        assert_eq!(first, samples(&s, 1.0));
        assert_ne!(first[..50], first[50..], "a new sweep draws new noise");
        let mut other = s.cursor(1.0, 1).unwrap();
        assert_ne!(other.next(1.0).unwrap().unwrap().value, first[0]);
        s.seed = 1;
        assert_ne!(first, samples(&s, 1.0));

        // Noise this slow stands still within a sweep. Every sweep starts from
        // a value of its own, not from the last one of the sweep before.
        let mut slow = signal(
            serde_json::json!({"type": "noise", "mean": 0, "sd": 1, "tau_ms": 1e9}),
            5.0,
        );
        slow.sweeps = 20;
        for (i, pair) in samples(&slow, 1.0).windows(2).enumerate() {
            let jump = (pair[1] - pair[0]).abs();
            assert_eq!(jump > 0.001, (i + 1) % 5 == 0, "{i}: {jump}");
        }
    }

    #[test]
    fn what_cannot_be_played_is_refused_with_a_reason() {
        use serde_json::json;
        let refused = |shape: serde_json::Value, name: &str| {
            let text = shape.to_string();
            match signal(shape, 100.0).check(1.0) {
                Err(SignalError::Field { field, .. } | SignalError::TooFast { field, .. }) => {
                    assert_eq!(field, name, "{text}");
                }
                other => panic!("{text}: {other:?}"),
            }
        };
        refused(json!({"type": "step", "level": 1e10}), "level");
        refused(
            json!({"type": "staircase", "first": 0, "increment": 1, "level_ms": 0.5}),
            "level_ms",
        );
        for (width, hz, name) in [
            (0.5, 10.0, "width_ms"),
            (5.0, 0.0, "frequency_hz"),
            (5.0, 200.0, "frequency_hz"),
            (4.5, 200.0, "frequency_hz"),
        ] {
            refused(
                json!({"type": "pulse_train", "level": 1, "width_ms": width, "frequency_hz": hz}),
                name,
            );
        }
        for hz in [500.0, 2000.0, -1.0] {
            refused(
                json!({"type": "sine", "amplitude": 1, "frequency_hz": hz}),
                "frequency_hz",
            );
        }
        refused(
            json!({"type": "chirp", "amplitude": 1, "start_hz": 1, "end_hz": 900}),
            "end_hz",
        );
        refused(
            json!({"type": "chirp", "amplitude": 1, "start_hz": 0, "end_hz": 9, "sweep": "exponential"}),
            "start_hz",
        );
        refused(json!({"type": "noise", "mean": 0, "sd": -1}), "sd");
        refused(
            json!({"type": "noise", "mean": 0, "sd": 1, "tau_ms": 0}),
            "tau_ms",
        );
        refused(
            json!({"type": "synapse", "peak": 1, "rise_ms": 5, "decay_ms": 5}),
            "decay_ms",
        );
        refused(json!({"type": "points", "points": []}), "points");
        refused(
            json!({"type": "points", "points": [[2, 0], [1, 0]]}),
            "points",
        );
        refused(
            json!({"type": "trace", "interval_ms": 1, "values": [1, 2]}),
            "duration_ms",
        );
        refused(
            json!({"type": "regular_spikes", "frequency_hz": 1500}),
            "frequency_hz",
        );
        refused(
            json!({"type": "spike_times", "times_ms": [5, 5.5]}),
            "times_ms",
        );
        refused(
            json!({"type": "spike_times", "times_ms": [100]}),
            "times_ms",
        );

        let step = signal(json!({"type": "step", "level": 1}), 100.0);
        for (change, name) in [
            (
                Signal {
                    onset_ms: -1.0,
                    ..step.clone()
                },
                "onset_ms",
            ),
            (
                Signal {
                    tail_ms: f64::NAN,
                    ..step.clone()
                },
                "tail_ms",
            ),
            (
                Signal {
                    duration_ms: 0.5,
                    ..step.clone()
                },
                "duration_ms",
            ),
            (
                Signal {
                    baseline: f64::INFINITY,
                    ..step.clone()
                },
                "baseline",
            ),
            (
                Signal {
                    sweeps: 0,
                    ..step.clone()
                },
                "sweeps",
            ),
        ] {
            let error = change.check(1.0).unwrap_err();
            assert!(matches!(&error, SignalError::Field { field, .. } if field == name));
        }
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(step.check(bad), Err(SignalError::BadStep));
            assert_eq!(
                step.cursor(1.0, 0).unwrap().next(bad),
                Err(SignalError::BadStep)
            );
        }
        let long = Signal {
            sweeps: 20_000,
            ..step.clone()
        };
        assert_eq!(
            long.check(1.0),
            Err(SignalError::TooLong {
                samples: 2_000_000,
                max: MAX_SIGNAL_SAMPLES
            })
        );
        let text = SignalError::TooFast {
            field: "frequency_hz".into(),
            frequency_hz: 1000.0,
            step_ms: 1.0,
        };
        assert_eq!(
            text.to_string(),
            "frequency_hz: 1000 Hz needs a step shorter than 0.5 ms; the step is 1 ms"
        );
    }

    /// The check cannot foresee every value of a formula; the samples can.
    #[test]
    fn undefined_formula_values_are_refused_at_their_time() {
        for (text, at) in [("1/(t-3)", 3.0), ("sqrt(5-t)", 6.0), ("10^t", 10.0)] {
            let mut s = signal(serde_json::json!({"type": "formula", "text": text}), 20.0);
            s.onset_ms = 2.0;
            s.check(1.0).unwrap();
            let error = s.render(1.0).unwrap_err();
            let expected = SignalError::OutOfRange {
                at_ms: at + 2.0,
                max: MAX_SIGNAL_LEVEL,
            };
            assert_eq!(error, expected, "{text}");
        }
        let s = signal(serde_json::json!({"type": "formula", "text": "1+"}), 20.0);
        assert!(matches!(s.check(1.0), Err(SignalError::Formula { .. })));
    }

    #[test]
    fn signals_survive_json_and_refuse_unknown_fields() {
        for s in every_shape() {
            let text = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<Signal>(&text).unwrap(), s);
        }
        for text in [
            r#"{"shape": {"type": "step", "level": 1, "script": "x"}, "duration_ms": 1}"#,
            r#"{"shape": {"type": "step", "level": 1}, "duration_ms": 1, "forever": true}"#,
            r#"{"shape": {"type": "script", "text": "x"}, "duration_ms": 1}"#,
            r#"{"shape": {"type": "step", "level": null}, "duration_ms": 1}"#,
        ] {
            assert!(serde_json::from_str::<Signal>(text).is_err(), "{text}");
        }
    }

    #[test]
    fn csv_files_give_points_or_values() {
        let points = CsvSignal::Points(vec![[0.0, 1.0], [2.5, -3.0]]);
        for text in [
            "0,1\n2.5,-3\n",
            "time_ms,level\r\n0,1\r\n2.5,-3\r\n",
            "\u{feff}\"t\";\"I\"\n# comment\n\n\"0\" ; \"1\"\n2.5;-3",
            "0\t1\n2.5\t-3e0",
        ] {
            assert_eq!(read_csv(text).unwrap(), points, "{text:?}");
        }
        assert_eq!(
            read_csv("level\n1\n2\n").unwrap(),
            CsvSignal::Values(vec![1.0, 2.0])
        );
        for (text, line) in [
            ("", 1),
            ("only,text\n", 1),
            ("0,1\n1,x\n", 2),
            ("0,1\n1,nan\n", 2),
            ("0,inf\n", 1),
            ("0,1\n5\n", 2),
            ("5\n0,1\n", 2),
            ("1,2,3\n", 1),
            ("a,b\nc,d\n", 2),
            ("0;1,5\n", 1),
        ] {
            let error = read_csv(text).unwrap_err();
            assert!(
                matches!(error, SignalError::Csv { line: at, .. } if at == line),
                "{text:?}: {error}"
            );
        }
    }
}
