// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! What the Runner reports each tick, and what the orchestrator reads from
//! it: per-layer firing rate, the dominant rhythm, how much of the layer's
//! activity sits in that rhythm (spectral concentration), growth and
//! activity health over a rolling window of logical time.

use std::collections::VecDeque;
use std::f64::consts::TAU;

use serde::{Deserialize, Serialize};

/// One logical tick (or a decimated aggregate of ticks) of a running
/// network. `t_ms` and `dt_ms` are logical time, never wall-clock time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActivityFrame {
    pub tick: u64,
    pub t_ms: f64,
    pub dt_ms: f64,
    /// Wall time the Runner spent on this step, when it measures it.
    #[serde(default)]
    pub step_ns: Option<u64>,
    /// A task/learning signal (reward, negative error), when the
    /// experiment defines one. Its slope over a window is the fitness.
    #[serde(default)]
    pub task_score: Option<f64>,
    pub layers: Vec<LayerFrame>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerFrame {
    pub layer: u32,
    pub cells: u32,
    pub spikes: u32,
}

/// Activity band of a layer over a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Silent,
    Healthy,
    Saturated,
}

impl Health {
    pub fn ok(self) -> bool {
        self == Self::Healthy
    }
}

/// Thresholds and analysis range for [`LayerTelemetry::stats`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TelemetryConfig {
    pub window_ms: f64,
    pub f_min_hz: f64,
    pub f_max_hz: f64,
    /// Mean per-cell rate below which a layer is silent.
    pub silent_hz: f64,
    /// Mean per-cell rate above which a layer is saturated.
    pub saturated_hz: f64,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            window_ms: 2000.0,
            f_min_hz: 1.0,
            f_max_hz: 100.0,
            silent_hz: 0.5,
            saturated_hz: 150.0,
        }
    }
}

/// Summary of one layer over the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerStats {
    pub layer: u32,
    pub span_ms: f64,
    pub cells: u32,
    /// Cells gained (negative: lost) over the window.
    pub growth: i64,
    /// Mean spikes per cell per second.
    pub rate_hz: f64,
    pub dominant_hz: f64,
    /// Fraction of the activity's variance in the dominant rhythm: about 1
    /// for a pure oscillation, about 3/N for noise (N samples).
    pub concentration: f64,
    pub health: Health,
    /// Least-squares slope of the task score (per second), when reported.
    pub task_slope: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    t_ms: f64,
    spikes: u32,
    cells: u32,
    task: Option<f64>,
}

/// Rolling window of one layer's activity.
#[derive(Debug, Clone)]
pub struct LayerTelemetry {
    layer: u32,
    dt_ms: f64,
    samples: VecDeque<Sample>,
}

impl LayerTelemetry {
    pub fn new(layer: u32) -> Self {
        Self {
            layer,
            dt_ms: 0.0,
            samples: VecDeque::new(),
        }
    }

    pub fn layer(&self) -> u32 {
        self.layer
    }

    pub fn latest_cells(&self) -> Option<u32> {
        self.samples.back().map(|s| s.cells)
    }

    /// Add one frame's sample and drop what falls out of the window. A
    /// change of sampling interval restarts the window (the spectrum
    /// assumes uniform sampling).
    pub fn push(
        &mut self,
        t_ms: f64,
        dt_ms: f64,
        frame: &LayerFrame,
        task: Option<f64>,
        window_ms: f64,
    ) {
        if !(dt_ms > 0.0 && dt_ms.is_finite() && t_ms.is_finite()) {
            return;
        }
        if self.dt_ms > 0.0 && ((dt_ms - self.dt_ms).abs() > 1e-9 * self.dt_ms.max(1.0)) {
            self.samples.clear();
        }
        if let Some(last) = self.samples.back()
            && t_ms <= last.t_ms
        {
            // Logical time never goes backwards; a replayed or duplicated
            // frame is ignored rather than corrupting the series.
            return;
        }
        self.dt_ms = dt_ms;
        self.samples.push_back(Sample {
            t_ms,
            spikes: frame.spikes,
            cells: frame.cells,
            task,
        });
        while let Some(front) = self.samples.front() {
            if front.t_ms <= t_ms - window_ms {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Logical time the window covers.
    pub fn span_ms(&self) -> f64 {
        self.samples.len() as f64 * self.dt_ms
    }

    fn series(&self) -> Vec<f64> {
        let x: Vec<f64> = self
            .samples
            .iter()
            .map(|s| f64::from(s.spikes) / f64::from(s.cells.max(1)))
            .collect();
        let mean = x.iter().sum::<f64>() / x.len().max(1) as f64;
        x.into_iter().map(|v| v - mean).collect()
    }

    /// Fraction of the window's activity variance at `freq_hz` (see
    /// [`concentration_at`]).
    pub fn concentration_at(&self, freq_hz: f64) -> f64 {
        concentration_at(&self.series(), self.dt_ms, freq_hz)
    }

    /// Summary over the window, once it covers at least 90 % of
    /// `cfg.window_ms`.
    pub fn stats(&self, cfg: &TelemetryConfig) -> Option<LayerStats> {
        let n = self.samples.len();
        if n < 8 || self.span_ms() < 0.9 * cfg.window_ms {
            return None;
        }
        let span_s = self.span_ms() / 1000.0;
        let total_spikes: f64 = self.samples.iter().map(|s| f64::from(s.spikes)).sum();
        let mean_cells: f64 =
            self.samples.iter().map(|s| f64::from(s.cells)).sum::<f64>() / n as f64;
        let rate_hz = total_spikes / (mean_cells.max(1.0) * span_s);
        let health = if rate_hz < cfg.silent_hz {
            Health::Silent
        } else if rate_hz > cfg.saturated_hz {
            Health::Saturated
        } else {
            Health::Healthy
        };
        let series = self.series();
        let (dominant_hz, concentration) = dominant(&series, self.dt_ms, cfg, span_s);
        let first = self
            .samples
            .front()
            .map(|s| i64::from(s.cells))
            .unwrap_or(0);
        let last = self.samples.back().map(|s| i64::from(s.cells)).unwrap_or(0);
        Some(LayerStats {
            layer: self.layer,
            span_ms: self.span_ms(),
            cells: last.max(0) as u32,
            growth: last - first,
            rate_hz,
            dominant_hz,
            concentration,
            health,
            task_slope: task_slope(
                self.samples
                    .iter()
                    .filter_map(|s| s.task.map(|v| (s.t_ms, v))),
            ),
        })
    }
}

/// Goertzel power of `x` at angular step `omega` (radians per sample),
/// with a Hann window: returns (|X|^2, sum of window weights).
fn goertzel_hann(x: &[f64], omega: f64) -> (f64, f64) {
    let n = x.len();
    if n < 2 {
        return (0.0, 0.0);
    }
    let coeff = 2.0 * omega.cos();
    let (mut s1, mut s2) = (0.0, 0.0);
    let mut wsum = 0.0;
    let denom = (n - 1) as f64;
    for (i, &v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (TAU * i as f64 / denom).cos();
        wsum += w;
        let s0 = w * v + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    (power.max(0.0), wsum)
}

/// Fraction of the variance of the mean-removed series `x` (sampled every
/// `dt_ms`) that sits at `freq_hz`: 2|X(f)|^2 / ((sum w)^2 var), which is
/// 1 for a pure sinusoid at `freq_hz` and about 3/N for white noise.
pub fn concentration_at(x: &[f64], dt_ms: f64, freq_hz: f64) -> f64 {
    if x.len() < 8 || dt_ms.is_nan() || dt_ms <= 0.0 || freq_hz.is_nan() || freq_hz <= 0.0 {
        return 0.0;
    }
    let var = x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64;
    if var <= 1e-300 {
        return 0.0;
    }
    let omega = TAU * freq_hz * dt_ms / 1000.0;
    let (power, wsum) = goertzel_hann(x, omega);
    (2.0 * power / (wsum * wsum * var)).clamp(0.0, 1.0)
}

/// Dominant frequency and its concentration: a linear grid at half the
/// window's resolution between the analysis limits, then parabolic
/// refinement around the peak.
fn dominant(x: &[f64], dt_ms: f64, cfg: &TelemetryConfig, span_s: f64) -> (f64, f64) {
    let nyquist = 0.45 * 1000.0 / dt_ms;
    let lo = cfg.f_min_hz.max(2.0 / span_s);
    let hi = cfg.f_max_hz.min(nyquist);
    if hi.is_nan() || lo.is_nan() || hi <= lo {
        return (0.0, 0.0);
    }
    let step = 0.5 / span_s;
    let bins = ((hi - lo) / step).floor() as usize + 1;
    let mut best = (0usize, -1.0f64);
    let mut powers = Vec::with_capacity(bins);
    for k in 0..bins {
        let p = concentration_at(x, dt_ms, lo + k as f64 * step);
        if p > best.1 {
            best = (k, p);
        }
        powers.push(p);
    }
    let (k, pk) = best;
    let mut f = lo + k as f64 * step;
    let mut c = pk.max(0.0);
    if k > 0 && k + 1 < bins {
        let (a, b, d) = (powers[k - 1], pk, powers[k + 1]);
        let curvature = a - 2.0 * b + d;
        if curvature < 0.0 {
            let delta = (0.5 * (a - d) / curvature).clamp(-0.5, 0.5);
            let fr = f + delta * step;
            let cr = concentration_at(x, dt_ms, fr);
            if cr > c {
                f = fr;
                c = cr;
            }
        }
    }
    (f, c)
}

fn task_slope(points: impl Iterator<Item = (f64, f64)>) -> Option<f64> {
    let pts: Vec<(f64, f64)> = points
        .filter(|(t, v)| t.is_finite() && v.is_finite())
        .collect();
    if pts.len() < 3 {
        return None;
    }
    let n = pts.len() as f64;
    let mt = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let mv = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx: f64 = pts.iter().map(|p| (p.0 - mt).powi(2)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let sxy: f64 = pts.iter().map(|p| (p.0 - mt) * (p.1 - mv)).sum();
    // Per second (t is in ms).
    Some(sxy / sxx * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rng::Rng;

    fn feed(
        tel: &mut LayerTelemetry,
        cfg: &TelemetryConfig,
        f_hz: f64,
        rate: f64,
        mod_depth: f64,
        seed: u64,
    ) {
        let mut rng = Rng::new(seed);
        let dt = 1.0;
        for i in 0..(cfg.window_ms as usize + 50) {
            let t = i as f64 * dt;
            let r = (rate * (1.0 + mod_depth * (TAU * f_hz * t / 1000.0).sin())).max(0.0);
            let spikes = rng.poisson(200.0 * r * dt / 1000.0);
            tel.push(
                t,
                dt,
                &LayerFrame {
                    layer: 3,
                    cells: 200,
                    spikes,
                },
                Some(t * 0.01),
                cfg.window_ms,
            );
        }
    }

    #[test]
    fn recovers_rhythm_frequency_from_spikes() {
        let cfg = TelemetryConfig::default();
        for f in [3.0, 7.3, 12.0, 41.5, 88.0] {
            let mut tel = LayerTelemetry::new(3);
            feed(&mut tel, &cfg, f, 20.0, 0.8, 11);
            let s = tel.stats(&cfg).expect("full window");
            assert!((s.dominant_hz - f).abs() < 0.3, "{f}: {}", s.dominant_hz);
            assert!(s.concentration > 0.2, "{f}: {}", s.concentration);
            assert_eq!(s.health, Health::Healthy);
            assert!((s.rate_hz - 20.0).abs() < 1.5, "{}", s.rate_hz);
            let slope = s.task_slope.unwrap();
            assert!((slope - 10.0).abs() < 1e-6, "{slope}");
        }
    }

    #[test]
    fn noise_has_low_concentration_and_health_bands() {
        let cfg = TelemetryConfig::default();
        let mut tel = LayerTelemetry::new(1);
        feed(&mut tel, &cfg, 10.0, 20.0, 0.0, 5);
        let s = tel.stats(&cfg).unwrap();
        assert!(s.concentration < 0.05, "{}", s.concentration);

        let mut silent = LayerTelemetry::new(2);
        feed(&mut silent, &cfg, 10.0, 0.1, 0.0, 6);
        assert_eq!(silent.stats(&cfg).unwrap().health, Health::Silent);

        let mut hot = LayerTelemetry::new(4);
        feed(&mut hot, &cfg, 10.0, 400.0, 0.0, 7);
        assert_eq!(hot.stats(&cfg).unwrap().health, Health::Saturated);
    }

    #[test]
    fn pure_sine_concentration_is_one() {
        let x: Vec<f64> = (0..2000)
            .map(|i| (TAU * 10.0 * i as f64 / 1000.0).sin())
            .collect();
        let c = concentration_at(&x, 1.0, 10.0);
        assert!((c - 1.0).abs() < 0.02, "{c}");
        assert!(concentration_at(&x, 1.0, 30.0) < 0.01);
    }

    #[test]
    fn window_growth_and_reset_rules() {
        let cfg = TelemetryConfig::default();
        let mut tel = LayerTelemetry::new(0);
        assert!(tel.stats(&cfg).is_none());
        for i in 0..2100u32 {
            let cells = 100 + i / 100;
            tel.push(
                f64::from(i),
                1.0,
                &LayerFrame {
                    layer: 0,
                    cells,
                    spikes: 1,
                },
                None,
                cfg.window_ms,
            );
        }
        let s = tel.stats(&cfg).unwrap();
        // The window keeps t in (99, 2099]: 101 cells at its start, 120 now.
        assert_eq!(s.growth, 19);
        assert!(s.task_slope.is_none());
        // Duplicate/backwards frames are ignored.
        tel.push(
            5.0,
            1.0,
            &LayerFrame {
                layer: 0,
                cells: 1,
                spikes: 99,
            },
            None,
            2000.0,
        );
        assert_eq!(tel.latest_cells(), Some(120));
        // A new sampling interval restarts the window.
        tel.push(
            3000.0,
            2.0,
            &LayerFrame {
                layer: 0,
                cells: 1,
                spikes: 0,
            },
            None,
            2000.0,
        );
        assert!(tel.stats(&cfg).is_none());
    }
}
