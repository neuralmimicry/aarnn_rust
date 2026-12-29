// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Analyses over finished runs and a deterministic plain-English summary.
//!
//! The summary is computed here, from the data, never by a language model.
//! A chat model may rephrase it, but the numbers a customer sees come from
//! this module.

use crate::artefacts::{RunArtefacts, SpikeData};
use crate::campaign::ExpandedRun;
use crate::spec::{Analysis, CurveMeasure, ExperimentSpec, Window};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::borrow::Borrow;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunRates {
    pub run: u32,
    pub coordinates: BTreeMap<String, Value>,
    pub mean_hz: f64,
    /// Fraction of recorded neurons that fired at least once.
    pub active_fraction: f64,
    /// Per-neuron rates (first 4,096 neurons).
    pub per_neuron_hz: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunIsi {
    pub run: u32,
    pub intervals: u64,
    pub mean_isi_ms: Option<f64>,
    pub cv: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunPsth {
    pub run: u32,
    pub rate_hz: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct CurvePoint {
    pub run: u32,
    pub x: Value,
    pub y: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunResponse {
    pub run: u32,
    pub coordinates: BTreeMap<String, Value>,
    pub baseline_hz: f64,
    pub response_hz: f64,
    /// The response window's spike count exceeds the baseline expectation
    /// by more than three Poisson standard deviations (plus one spike).
    pub responded: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunModulators {
    pub run: u32,
    /// Dopamine, acetylcholine, serotonin, noradrenaline.
    pub mean: [f64; 4],
    pub peak: [f64; 4],
}

/// Result of one analysis.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnalysisResult {
    FiringRates {
        per_run: Vec<RunRates>,
    },
    IsiStatistics {
        per_run: Vec<RunIsi>,
    },
    Psth {
        bin_ms: f64,
        window: Window,
        per_run: Vec<RunPsth>,
    },
    ScanCurve {
        axis: String,
        measure: CurveMeasure,
        points: Vec<CurvePoint>,
    },
    ResponseComparison {
        per_run: Vec<RunResponse>,
    },
    NeuromodulatorSummary {
        per_run: Vec<RunModulators>,
    },
    /// The analysis could not be computed (missing data).
    Unavailable {
        reason: String,
    },
}

fn spikes_in(data: &SpikeData, window: Option<Window>) -> u64 {
    data.times_ms
        .iter()
        .flatten()
        .filter(|&&t| window.is_none_or(|w| (t as f64) >= w.start_ms && (t as f64) < w.end_ms))
        .count() as u64
}

fn mean(values: &[f32]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.iter().map(|&v| v as f64).sum::<f64>() / values.len() as f64
}

/// Computes every analysis of `spec` over the finished runs.
pub fn analyse<A: Borrow<RunArtefacts>>(
    spec: &ExperimentSpec,
    runs: &[ExpandedRun],
    artefacts: &[A],
) -> BTreeMap<String, AnalysisResult> {
    let artefacts: Vec<&RunArtefacts> = artefacts.iter().map(Borrow::borrow).collect();
    let duration = |index: u32| {
        runs.iter()
            .find(|r| r.index == index)
            .map(|r| r.spec.initialise.duration_ms.get())
            .unwrap_or(0.0)
    };
    let axes = crate::scan::axes(spec);
    let mut out = BTreeMap::new();
    for (name, analysis) in &spec.analyses {
        let recording = analysis.recording();
        let result = match analysis {
            Analysis::FiringRates(_) => AnalysisResult::FiringRates {
                per_run: artefacts
                    .iter()
                    .filter_map(|a| {
                        let data = a.spikes.get(recording)?;
                        let seconds = (duration(a.index) / 1000.0).max(1e-9);
                        let per_neuron: Vec<f32> = data
                            .times_ms
                            .iter()
                            .map(|t| (t.len() as f64 / seconds) as f32)
                            .collect();
                        let active = data.times_ms.iter().filter(|t| !t.is_empty()).count();
                        Some(RunRates {
                            run: a.index,
                            coordinates: a.coordinates.clone(),
                            mean_hz: mean(&per_neuron),
                            active_fraction: active as f64 / data.neurons.len().max(1) as f64,
                            per_neuron_hz: per_neuron.into_iter().take(4096).collect(),
                        })
                    })
                    .collect(),
            },
            Analysis::IsiStatistics(_) => AnalysisResult::IsiStatistics {
                per_run: artefacts
                    .iter()
                    .filter_map(|a| {
                        let data = a.spikes.get(recording)?;
                        let intervals: Vec<f64> = data
                            .times_ms
                            .iter()
                            .flat_map(|t| t.windows(2).map(|w| (w[1] - w[0]) as f64))
                            .collect();
                        let n = intervals.len();
                        let (mean_isi, cv) = if n >= 2 {
                            let m = intervals.iter().sum::<f64>() / n as f64;
                            let var = intervals.iter().map(|x| (x - m) * (x - m)).sum::<f64>()
                                / (n - 1) as f64;
                            (Some(m), Some(libm::sqrt(var) / m.max(1e-12)))
                        } else {
                            (None, None)
                        };
                        Some(RunIsi {
                            run: a.index,
                            intervals: n as u64,
                            mean_isi_ms: mean_isi,
                            cv,
                        })
                    })
                    .collect(),
            },
            Analysis::Psth(p) => {
                // Bounded on every path: validation refuses bad specs, and
                // this refuses again for analysis requests built elsewhere.
                let run_ms = runs
                    .iter()
                    .map(|r| r.spec.initialise.duration_ms.get())
                    .fold(0.0f64, f64::max);
                let (bin, window, bins) = match crate::validate::psth_bins(p, run_ms) {
                    Ok(found) => found,
                    Err(reason) => {
                        out.insert(name.clone(), AnalysisResult::Unavailable { reason });
                        continue;
                    }
                };
                let per_run = artefacts
                    .iter()
                    .filter_map(|a| {
                        let data = a.spikes.get(recording)?;
                        let run_spec = &runs.iter().find(|r| r.index == a.index)?.spec;
                        let times = run_spec
                            .timestamps
                            .get(&p.align_to)
                            .map(crate::program::timestamps_ms)
                            .unwrap_or_default();
                        let mut counts = vec![0u64; bins];
                        for &t0 in &times {
                            for &t in data.times_ms.iter().flatten() {
                                let rel = t as f64 - t0;
                                if rel >= window.start_ms && rel < window.end_ms {
                                    let bin_index = ((rel - window.start_ms) / bin) as usize;
                                    if let Some(c) = counts.get_mut(bin_index) {
                                        *c += 1;
                                    }
                                }
                            }
                        }
                        let norm =
                            (times.len().max(1) * data.neurons.len().max(1)) as f64 * bin / 1000.0;
                        Some(RunPsth {
                            run: a.index,
                            rate_hz: counts
                                .into_iter()
                                .map(|c| (c as f64 / norm) as f32)
                                .collect(),
                        })
                    })
                    .collect();
                AnalysisResult::Psth {
                    bin_ms: bin,
                    window,
                    per_run,
                }
            }
            Analysis::ScanCurve(c) => {
                let axis = c
                    .axis
                    .clone()
                    .or_else(|| (axes.len() == 1).then(|| axes[0].path.clone()));
                match axis {
                    None => AnalysisResult::Unavailable {
                        reason: "the campaign has no single scan axis to plot against".into(),
                    },
                    Some(axis) => {
                        let mut points: Vec<CurvePoint> = artefacts
                            .iter()
                            .filter_map(|a| {
                                let x = a.coordinates.get(&axis)?.clone();
                                let window = c.window;
                                let y = match c.measure {
                                    CurveMeasure::MeanRate | CurveMeasure::SpikeCount => {
                                        let data = a.spikes.get(recording)?;
                                        let count = spikes_in(data, window) as f64;
                                        if c.measure == CurveMeasure::SpikeCount {
                                            count / data.neurons.len().max(1) as f64
                                        } else {
                                            let span = window
                                                .map(|w| w.end_ms - w.start_ms)
                                                .unwrap_or_else(|| duration(a.index));
                                            count
                                                / data.neurons.len().max(1) as f64
                                                / (span / 1000.0).max(1e-9)
                                        }
                                    }
                                    CurveMeasure::SteadyStateVoltage => {
                                        let trace = a.traces.get(recording)?;
                                        let (from, to) = window
                                            .map(|w| {
                                                (
                                                    (w.start_ms / trace.dt_ms) as usize,
                                                    (w.end_ms / trace.dt_ms) as usize,
                                                )
                                            })
                                            .unwrap_or((0, usize::MAX));
                                        let values: Vec<f32> = trace
                                            .values
                                            .iter()
                                            .flat_map(|v| {
                                                v.iter().take(to.min(v.len())).skip(from).copied()
                                            })
                                            .collect();
                                        mean(&values)
                                    }
                                };
                                Some(CurvePoint { run: a.index, x, y })
                            })
                            .collect();
                        points.sort_by(|a, b| {
                            a.x.as_f64()
                                .unwrap_or(0.0)
                                .total_cmp(&b.x.as_f64().unwrap_or(0.0))
                                .then(a.run.cmp(&b.run))
                        });
                        AnalysisResult::ScanCurve {
                            axis,
                            measure: c.measure,
                            points,
                        }
                    }
                }
            }
            Analysis::ResponseComparison(r) => AnalysisResult::ResponseComparison {
                per_run: artefacts
                    .iter()
                    .filter_map(|a| {
                        let data = a.spikes.get(recording)?;
                        let neurons = data.neurons.len().max(1) as f64;
                        let base_s = ((r.baseline.end_ms - r.baseline.start_ms) / 1000.0).max(1e-9);
                        let resp_s = ((r.response.end_ms - r.response.start_ms) / 1000.0).max(1e-9);
                        let base = spikes_in(data, Some(r.baseline)) as f64;
                        let resp = spikes_in(data, Some(r.response)) as f64;
                        let expected = base / base_s * resp_s;
                        Some(RunResponse {
                            run: a.index,
                            coordinates: a.coordinates.clone(),
                            baseline_hz: base / neurons / base_s,
                            response_hz: resp / neurons / resp_s,
                            responded: resp > expected + 3.0 * libm::sqrt(expected) + 1.0,
                        })
                    })
                    .collect(),
            },
            Analysis::NeuromodulatorSummary(_) => AnalysisResult::NeuromodulatorSummary {
                per_run: artefacts
                    .iter()
                    .filter_map(|a| {
                        let trace = a.neuromodulators.get(recording)?;
                        let series = [
                            &trace.dopamine,
                            &trace.acetylcholine,
                            &trace.serotonin,
                            &trace.noradrenaline,
                        ];
                        let mut mean_out = [0.0; 4];
                        let mut peak = [0.0; 4];
                        for (i, s) in series.iter().enumerate() {
                            mean_out[i] = mean(s);
                            peak[i] = s.iter().map(|&v| v as f64).fold(0.0, f64::max);
                        }
                        Some(RunModulators {
                            run: a.index,
                            mean: mean_out,
                            peak,
                        })
                    })
                    .collect(),
            },
        };
        out.insert(name.clone(), result);
    }
    out
}

fn short_axis(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn coordinates_text(coordinates: &BTreeMap<String, Value>) -> String {
    if coordinates.is_empty() {
        return "the run".into();
    }
    coordinates
        .iter()
        .map(|(path, value)| format!("{} = {}", short_axis(path), value))
        .collect::<Vec<_>>()
        .join(", ")
}

/// A plain-English summary of the analyses.
pub fn summarise<A: Borrow<RunArtefacts>>(
    spec: &ExperimentSpec,
    results: &BTreeMap<String, AnalysisResult>,
    artefacts: &[A],
) -> String {
    let artefacts: Vec<&RunArtefacts> = artefacts.iter().map(Borrow::borrow).collect();
    let mut lines = vec![format!(
        "\"{}\": {} run{} finished.",
        spec.info.title,
        artefacts.len(),
        if artefacts.len() == 1 { "" } else { "s" }
    )];
    for (name, result) in results {
        match result {
            AnalysisResult::FiringRates { per_run } => {
                let parts: Vec<String> = per_run
                    .iter()
                    .map(|r| {
                        format!(
                            "{}: {:.2} Hz mean, {:.0} % of neurons active",
                            coordinates_text(&r.coordinates),
                            r.mean_hz,
                            100.0 * r.active_fraction
                        )
                    })
                    .collect();
                lines.push(format!("{name} (firing rates): {}.", parts.join("; ")));
            }
            AnalysisResult::IsiStatistics { per_run } => {
                let parts: Vec<String> = per_run
                    .iter()
                    .map(|r| match (r.mean_isi_ms, r.cv) {
                        (Some(m), Some(cv)) => {
                            format!("run {}: mean ISI {m:.1} ms, CV {cv:.2}", r.run)
                        }
                        _ => format!("run {}: too few spikes", r.run),
                    })
                    .collect();
                lines.push(format!(
                    "{name} (interspike intervals): {}.",
                    parts.join("; ")
                ));
            }
            AnalysisResult::Psth { per_run, .. } => {
                let parts: Vec<String> = per_run
                    .iter()
                    .map(|r| {
                        let peak = r.rate_hz.iter().copied().fold(0.0f32, f32::max);
                        format!("run {}: peak {:.1} Hz", r.run, peak)
                    })
                    .collect();
                lines.push(format!("{name} (PSTH): {}.", parts.join("; ")));
            }
            AnalysisResult::ScanCurve {
                axis,
                measure,
                points,
            } => {
                let unit = match measure {
                    CurveMeasure::MeanRate => "Hz",
                    CurveMeasure::SpikeCount => "spikes",
                    CurveMeasure::SteadyStateVoltage => "mV",
                };
                let parts: Vec<String> = points
                    .iter()
                    .map(|p| format!("{} -> {:.2} {unit}", p.x, p.y))
                    .collect();
                lines.push(format!(
                    "{name} ({} against {}): {}.",
                    match measure {
                        CurveMeasure::MeanRate => "rate",
                        CurveMeasure::SpikeCount => "spike count",
                        CurveMeasure::SteadyStateVoltage => "steady-state voltage",
                    },
                    short_axis(axis),
                    parts.join(", ")
                ));
            }
            AnalysisResult::ResponseComparison { per_run } => {
                let responded = per_run.iter().filter(|r| r.responded).count();
                let parts: Vec<String> = per_run
                    .iter()
                    .map(|r| {
                        format!(
                            "{}: {:.2} Hz in the response window against {:.2} Hz at baseline ({})",
                            coordinates_text(&r.coordinates),
                            r.response_hz,
                            r.baseline_hz,
                            if r.responded {
                                "responded"
                            } else {
                                "no clear response"
                            }
                        )
                    })
                    .collect();
                lines.push(format!(
                    "{name}: responded in {responded} of {} runs. {}.",
                    per_run.len(),
                    parts.join("; ")
                ));
            }
            AnalysisResult::NeuromodulatorSummary { per_run } => {
                let parts: Vec<String> = per_run
                    .iter()
                    .map(|r| {
                        format!(
                            "run {}: mean DA {:.2}, ACh {:.2}, 5-HT {:.2}, NA {:.2}",
                            r.run, r.mean[0], r.mean[1], r.mean[2], r.mean[3]
                        )
                    })
                    .collect();
                lines.push(format!("{name} (neuromodulators): {}.", parts.join("; ")));
            }
            AnalysisResult::Unavailable { reason } => {
                lines.push(format!("{name}: not computed ({reason})."));
            }
        }
    }
    let behaviour: Vec<String> = artefacts
        .iter()
        .filter(|a| !a.behaviour.is_empty())
        .map(|a| {
            format!(
                "run {}: {}",
                a.index,
                a.behaviour
                    .iter()
                    .map(|(k, v)| format!("{k} {v:.3}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
        .collect();
    if !behaviour.is_empty() {
        lines.push(format!("Behaviour: {}.", behaviour.join("; ")));
    }
    let warnings: Vec<&String> = artefacts.iter().flat_map(|a| a.warnings.iter()).collect();
    if !warnings.is_empty() {
        lines.push(format!(
            "Warnings: {}.",
            warnings
                .iter()
                .map(|w| w.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    lines.join("\n")
}
