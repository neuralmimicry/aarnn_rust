// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Network loading and the shared execution recipe (feature `sim`).
//!
//! Every run goes through `aarnn_explorer::exec::run_with`, the explorer's own
//! worker recipe (phase-accumulator sensor encoding per 2 ms frame, two 1 ms
//! runner steps, graded output activation), so open-loop contracts and the
//! closed-loop body see the same network semantics.

use serde_json::Value;

use aarnn_explorer::exec::{self, RunOutput, RunSpec};
use aarnn_explorer::model;

/// A compiled native snapshot with its channel names.
pub struct Network {
    pub snapshot: Value,
    pub sensory: Vec<String>,
    pub hidden: Vec<String>,
    pub outputs: Vec<String>,
}

/// Load a sparse interchange document (compiled with its dynamics) or a
/// native AARNN snapshot (e.g. an explorer bundle's `candidate.network.json`).
pub fn load(path: &std::path::Path) -> Result<Network, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let v: Value = serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let snapshot = if v["schema"].as_str() == Some("aarnn-explorer-sparse-v1") {
        let (_, snap) = model::from_sparse(&raw, 1_000_000, 10_000_000)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        snap.ok_or_else(|| {
            format!(
                "{}: structural-only (no executable dynamics)",
                path.display()
            )
        })?
    } else {
        v
    };
    let labels = &snapshot["connectome_labels"];
    let names = |k: &str| -> Vec<String> {
        labels[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|x| x.as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (sensory, hidden, outputs) = (
        names("sensory_nodes"),
        names("hidden_nodes"),
        names("output_nodes"),
    );
    if sensory.is_empty() || outputs.is_empty() {
        return Err(format!(
            "{}: snapshot has no connectome_labels",
            path.display()
        ));
    }
    Ok(Network {
        snapshot,
        sensory,
        hidden,
        outputs,
    })
}

/// Run `frames` 2 ms frames, calling `input(frame, last_outputs)` for the
/// sensory values of each frame.
pub fn run(
    net: &Network,
    seed: u64,
    frames: usize,
    record_events: bool,
    input: &mut dyn FnMut(usize, &[f32]) -> Vec<f32>,
) -> Result<RunOutput, String> {
    let spec = RunSpec {
        seed,
        frames: Vec::new(),
        background_p: 0.0,
        noise_seed: seed ^ 0x9e37_79b9_7f4a_7c15,
        record_events,
        graded_events: record_events,
        plasticity_policy: "frozen".into(),
        silence: Vec::new(),
    };
    exec::run_with(&net.snapshot, &spec, frames, input).map_err(|e| e.to_string())
}

/// Left and right muscle drive per frame (sum of the left / right muscle
/// outputs `mul*` / `mur*`).
pub fn sides(net: &Network, series: &[Vec<f32>]) -> (Vec<f64>, Vec<f64>) {
    let l: Vec<usize> = (0..net.outputs.len())
        .filter(|&k| net.outputs[k].starts_with("mul"))
        .collect();
    let r: Vec<usize> = (0..net.outputs.len())
        .filter(|&k| net.outputs[k].starts_with("mur"))
        .collect();
    let sum = |row: &Vec<f32>, idx: &[usize]| idx.iter().map(|&k| f64::from(row[k])).sum::<f64>();
    (
        series.iter().map(|r0| sum(r0, &l)).collect(),
        series.iter().map(|r0| sum(r0, &r)).collect(),
    )
}

/// Tail-beat statistics of left/right drive sampled every `dt_ms`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Beats {
    pub mean_left: f64,
    pub mean_right: f64,
    /// -corr(L, R): +1 strict antiphase, -1 strict in-phase, 0 unrelated.
    pub antiphase: f64,
    /// Alternation frequency from sign changes of the smoothed L - R (Hz).
    pub beat_hz: f64,
    /// Fraction of samples in which either side drives above 0.05.
    pub active_fraction: f64,
}

pub fn beats(l: &[f64], r: &[f64], dt_ms: f64) -> Beats {
    let n = l.len().min(r.len());
    if n < 2 {
        return Beats {
            mean_left: 0.0,
            mean_right: 0.0,
            antiphase: 0.0,
            beat_hz: 0.0,
            active_fraction: 0.0,
        };
    }
    let ml = l[..n].iter().sum::<f64>() / n as f64;
    let mr = r[..n].iter().sum::<f64>() / n as f64;
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for i in 0..n {
        let (x, y) = (l[i] - ml, r[i] - mr);
        sxy += x * y;
        sxx += x * x;
        syy += y * y;
    }
    let corr = if sxx > 1e-12 && syy > 1e-12 {
        sxy / (sxx * syy).sqrt()
    } else {
        0.0
    };
    // Smooth L - R over 3 samples, count sign changes with hysteresis.
    let d: Vec<f64> = (0..n).map(|i| l[i] - r[i]).collect();
    let mut crossings = 0usize;
    let mut state = 0i8;
    for i in 0..n {
        let lo = i.saturating_sub(1);
        let hi = (i + 2).min(n);
        let s = d[lo..hi].iter().sum::<f64>() / (hi - lo) as f64;
        let next = if s > 0.05 {
            1
        } else if s < -0.05 {
            -1
        } else {
            state
        };
        if next != state && state != 0 {
            crossings += 1;
        }
        state = next;
    }
    let secs = n as f64 * dt_ms / 1000.0;
    let active = (0..n).filter(|&i| l[i] > 0.05 || r[i] > 0.05).count();
    Beats {
        mean_left: ml,
        mean_right: mr,
        antiphase: -corr,
        beat_hz: crossings as f64 / 2.0 / secs,
        active_fraction: active as f64 / n as f64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(hz: f64, phase: f64, n: usize) -> Vec<f64> {
        (0..n)
            .map(|i| 0.5 + 0.5 * (std::f64::consts::TAU * hz * i as f64 * 0.002 + phase).sin())
            .collect()
    }

    #[test]
    fn beats_measure_alternation_and_frequency() {
        let n = 1000; // 2 s of 2 ms frames
        let l = wave(10.0, 0.0, n);
        let anti = beats(&l, &wave(10.0, std::f64::consts::PI, n), 2.0);
        assert!(anti.antiphase > 0.99, "{anti:?}");
        assert!((anti.beat_hz - 10.0).abs() < 0.6, "{anti:?}");
        let sync = beats(&l, &l, 2.0);
        assert!(sync.antiphase < -0.99);
        assert_eq!(sync.beat_hz, 0.0, "identical sides never cross");
        let silent = beats(&vec![0.0; n], &vec![0.0; n], 2.0);
        assert_eq!(
            (silent.beat_hz, silent.active_fraction, silent.antiphase),
            (0.0, 0.0, 0.0)
        );
    }
}
