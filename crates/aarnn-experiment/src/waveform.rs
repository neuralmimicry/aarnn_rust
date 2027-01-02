// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The one evaluator of time courses: experiment stimuli
//! ([`crate::program`]) and interactive signals ([`crate::signal`]) both take
//! their samples from [`Waveform::sample`].

use crate::formula::BoundFormula;
use crate::rng::Rng;
use std::f64::consts::TAU;

/// Where one sample lies in the time window of its waveform.
#[derive(Clone, Copy, Debug)]
pub(crate) struct At {
    /// Time since the start of the window.
    pub t_ms: f64,
    /// Length of the window.
    pub length_ms: f64,
    /// Time since the previous sample (correlated noise decays over it).
    pub since_ms: f64,
    /// How long this sample is held.
    pub step_ms: f64,
    /// Tolerance for edges that fall on a sample: times are sums or products
    /// of the step, so an edge at 60 ms can meet a sample at 59.99999999999.
    /// Experiments use 0, which keeps their published results unchanged.
    pub edge_ms: f64,
}

#[derive(Clone, Debug)]
pub(crate) enum Waveform {
    Constant(f64),
    Linear {
        start: f64,
        end: f64,
    },
    Pulse {
        on: f64,
        off: f64,
        width_ms: f64,
        period_ms: f64,
    },
    Sine {
        amplitude: f64,
        frequency_hz: f64,
        offset: f64,
        phase_rad: f64,
    },
    Noise {
        mean: f64,
        sd: f64,
        tau_ms: Option<f64>,
    },
    Staircase {
        first: f64,
        increment: f64,
        level_ms: f64,
    },
    Chirp {
        amplitude: f64,
        start_hz: f64,
        end_hz: f64,
        offset: f64,
        exponential: bool,
    },
    /// Difference of two exponentials, scaled so that one event peaks at
    /// `peak`. Events of a train add up.
    Synapse {
        baseline: f64,
        peak: f64,
        rise_ms: f64,
        decay_ms: f64,
        interval_ms: Option<f64>,
    },
    Formula(BoundFormula),
    Points {
        points: Vec<[f64; 2]>,
        hold: bool,
    },
    Trace {
        interval_ms: f64,
        values: Vec<f64>,
        gain: f64,
        offset: f64,
    },
    /// 1 in every step that contains a multiple of the period, else 0.
    RegularSpikes {
        period_ms: f64,
    },
    /// 1 with the probability of a Poisson event in the step, else 0.
    PoissonSpikes {
        rate_hz: f64,
    },
    /// 1 in every step that contains one of the (sorted) times, else 0.
    SpikeTimes(Vec<f64>),
}

/// Probability of at least one Poisson event within `step_ms`.
pub(crate) fn spike_probability(rate_hz: f64, step_ms: f64) -> f64 {
    1.0 - libm::exp(-rate_hz.max(0.0) * step_ms / 1000.0)
}

/// Sum over `events` equal exponentials, the latest `since_ms` old and each
/// `interval_ms` older than the next, in closed form.
fn exponential_train(since_ms: f64, tau_ms: f64, interval_ms: f64, events: f64) -> f64 {
    libm::exp(-since_ms / tau_ms) * libm::expm1(-events * interval_ms / tau_ms)
        / libm::expm1(-interval_ms / tau_ms)
}

impl Waveform {
    /// The value at `at`. `noise` is the state of a noise process (not a
    /// number before its first sample); `rng` is drawn from only by the
    /// random waveforms, once (or one normal) per sample.
    pub fn sample(&self, at: At, noise: &mut f64, rng: &mut Rng) -> f64 {
        let t_ms = at.t_ms;
        match self {
            Self::Constant(value) => *value,
            Self::Linear { start, end } => {
                start + (end - start) * (t_ms / at.length_ms.max(at.step_ms))
            }
            Self::Pulse {
                on,
                off,
                width_ms,
                period_ms,
            } => {
                if (t_ms + at.edge_ms) % period_ms < *width_ms {
                    *on
                } else {
                    *off
                }
            }
            Self::Sine {
                amplitude,
                frequency_hz,
                offset,
                phase_rad,
            } => offset + amplitude * libm::sin(TAU * frequency_hz * t_ms / 1000.0 + phase_rad),
            Self::Noise { mean, sd, tau_ms } => {
                let z = rng.normal();
                *noise = match tau_ms {
                    // The exact update of an Ornstein-Uhlenbeck process over
                    // the time since the last sample, whatever its length.
                    Some(tau) if noise.is_finite() => {
                        let decay = libm::exp(-at.since_ms / tau);
                        mean + (*noise - mean) * decay + sd * libm::sqrt(1.0 - decay * decay) * z
                    }
                    _ => mean + sd * z,
                };
                *noise
            }
            Self::Staircase {
                first,
                increment,
                level_ms,
            } => first + increment * libm::floor((t_ms + at.edge_ms) / level_ms),
            Self::Chirp {
                amplitude,
                start_hz,
                end_hz,
                offset,
                exponential,
            } => {
                let (t_s, length_s) = (t_ms / 1000.0, at.length_ms.max(at.step_ms) / 1000.0);
                // Cycles completed since the start: the integral of the
                // frequency over time.
                let cycles = if *exponential && start_hz != end_hz {
                    let rate = libm::log(end_hz / start_hz) / length_s;
                    start_hz * libm::expm1(rate * t_s) / rate
                } else {
                    start_hz * t_s + (end_hz - start_hz) * t_s * t_s / (2.0 * length_s)
                };
                offset + amplitude * libm::sin(TAU * cycles)
            }
            Self::Synapse {
                baseline,
                peak,
                rise_ms,
                decay_ms,
                interval_ms,
            } => {
                let peak_ms =
                    rise_ms * decay_ms / (decay_ms - rise_ms) * libm::log(decay_ms / rise_ms);
                let scale = libm::exp(-peak_ms / decay_ms) - libm::exp(-peak_ms / rise_ms);
                let course = match interval_ms {
                    None => libm::exp(-t_ms / decay_ms) - libm::exp(-t_ms / rise_ms),
                    Some(interval) => {
                        let past = libm::floor((t_ms + at.edge_ms) / interval);
                        let since = (t_ms - past * interval).max(0.0);
                        exponential_train(since, *decay_ms, *interval, past + 1.0)
                            - exponential_train(since, *rise_ms, *interval, past + 1.0)
                    }
                };
                baseline + (peak - baseline) * course / scale
            }
            Self::Formula(formula) => formula.evaluate(t_ms),
            Self::Points { points, hold } => {
                let next = points.partition_point(|p| p[0] <= t_ms + at.edge_ms);
                let Some(previous) = next.checked_sub(1) else {
                    return points.first().map_or(0.0, |p| p[1]);
                };
                let [t0, v0] = points[previous];
                match points.get(next) {
                    Some([t1, v1]) if !hold => {
                        v0 + (v1 - v0) * ((t_ms - t0) / (t1 - t0)).clamp(0.0, 1.0)
                    }
                    _ => v0,
                }
            }
            Self::Trace {
                interval_ms,
                values,
                gain,
                offset,
            } => {
                let index = libm::floor((t_ms + at.edge_ms) / interval_ms) as usize;
                let value = values.get(index).or(values.last()).copied();
                offset + gain * value.unwrap_or(0.0)
            }
            Self::RegularSpikes { period_ms } => {
                let next = libm::ceil((t_ms - at.edge_ms) / period_ms) * period_ms;
                f64::from(next < t_ms + at.step_ms - at.edge_ms)
            }
            Self::PoissonSpikes { rate_hz } => {
                f64::from(rng.f64() < spike_probability(*rate_hz, at.step_ms))
            }
            Self::SpikeTimes(times) => {
                let next = times.partition_point(|time| *time < t_ms - at.edge_ms);
                let end = t_ms + at.step_ms - at.edge_ms;
                f64::from(times.get(next).is_some_and(|time| *time < end))
            }
        }
    }
}
