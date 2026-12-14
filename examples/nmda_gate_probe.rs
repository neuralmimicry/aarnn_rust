// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Open-loop probe of the NMDA voltage gate (`aarnn_nmda_gate_model`).
//!
//! Loads a network snapshot (`--network`) or a bare `NetworkConfig`
//! (`--config`), selects the gate with `--gate` (`mg_block`,
//! `legacy_input_sigmoid` or `ungated`), drives the sensory layer with
//! seeded Poisson spikes in one or more phases, and reports per layer and
//! phase:
//!
//! - mean firing rate (graded cells count their spike-equivalent rate);
//! - the fraction of silent cells (no activity) and saturated cells
//!   (at least `--saturated-hz`);
//! - the mean membrane potential;
//! - the NMDA share of the excitatory synaptic drive. At depth >= 1 this is
//!   `sum(NMDA current) / sum(AMPA + NMDA current)` over cells and steps,
//!   with the NMDA current taken from the filter state and the membrane
//!   potential the filter used. At depth 0 (no temporal kernel) it is the
//!   NMDA share of the charge of one excitatory event at the cell's
//!   potential, averaged over cells and steps;
//! - the mean NMDA gate factor at the potentials the cells had.
//!
//! The probe is a measurement instrument; it touches no production path.
//!
//! cargo run --release --features growth3d,morpho --example nmda_gate_probe -- \
//!   --network network_celegans_frozen.json --gate mg_block --out probe.json
use std::path::PathBuf;

use aarnn_rust::aarnn::dynamics::{NmdaGate, SynapticDriveParams, precalculate_decays};
use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    network: Option<PathBuf>,
    config: Option<PathBuf>,
    gate: Option<String>,
    set: Vec<(String, String)>,
    /// (input rate per sensory cell in Hz, duration in ms) per phase.
    phases: Vec<(f64, usize)>,
    warmup_ms: usize,
    seed: u64,
    saturated_hz: f64,
    out: Option<PathBuf>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        network: None,
        config: None,
        gate: None,
        set: Vec::new(),
        phases: vec![(10.0, 2000), (40.0, 2000)],
        warmup_ms: 200,
        seed: 7,
        saturated_hz: 200.0,
        out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--network" => a.network = Some(PathBuf::from(v()?)),
            "--config" => a.config = Some(PathBuf::from(v()?)),
            "--gate" => a.gate = Some(v()?),
            "--warmup-ms" => a.warmup_ms = v()?.parse().map_err(|_| "warmup-ms")?,
            "--seed" => a.seed = v()?.parse().map_err(|_| "seed")?,
            "--saturated-hz" => a.saturated_hz = v()?.parse().map_err(|_| "saturated-hz")?,
            "--out" => a.out = Some(PathBuf::from(v()?)),
            // --phases 10:2000,40:2000  (input Hz : duration ms)
            "--phases" => {
                a.phases = v()?
                    .split(',')
                    .map(|p| {
                        let (hz, ms) = p.split_once(':').ok_or("phase hz:ms")?;
                        Ok((
                            hz.parse().map_err(|_| "phase hz")?,
                            ms.parse().map_err(|_| "phase ms")?,
                        ))
                    })
                    .collect::<Result<_, &str>>()?;
            }
            // --set net.field=json
            "--set" => {
                let kv = v()?;
                let (key, value) = kv.split_once('=').ok_or("--set key=value")?;
                a.set.push((key.to_string(), value.to_string()));
            }
            _ => return Err(format!("unknown argument {k}")),
        }
    }
    if a.network.is_none() == a.config.is_none() {
        return Err("give exactly one of --network or --config".into());
    }
    if let Some(g) = &a.gate {
        a.set.push((
            "net.aarnn_nmda_gate_model".into(),
            serde_json::to_string(g).map_err(|e| e.to_string())?,
        ));
    }
    Ok(a)
}

fn apply_sets(net: &mut serde_json::Value, set: &[(String, String)]) -> Result<(), String> {
    for (k, v) in set {
        let key = k.strip_prefix("net.").unwrap_or(k);
        let parts: Vec<&str> = key.split('.').collect();
        let mut node = &mut *net;
        for p in &parts[..parts.len() - 1] {
            node = node.get_mut(*p).ok_or(format!("no field {p}"))?;
        }
        let leaf = parts[parts.len() - 1];
        if node.get(leaf).is_none() {
            return Err(format!("no field {key}"));
        }
        node[leaf] = serde_json::from_str(v).map_err(|e| format!("{key}: {e}"))?;
    }
    Ok(())
}

fn build(a: &Args) -> Result<Runner, String> {
    let fresh = |net: NetworkConfig| {
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        )
    };
    if let Some(path) = &a.config {
        let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let cfg: NetworkConfig = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
        let mut value = serde_json::to_value(&cfg).map_err(|e| e.to_string())?;
        apply_sets(&mut value, &a.set)?;
        let cfg: NetworkConfig = serde_json::from_value(value).map_err(|e| e.to_string())?;
        fastrand::seed(a.seed);
        return Ok(fresh(cfg));
    }
    let raw = std::fs::read_to_string(a.network.as_ref().unwrap()).map_err(|e| e.to_string())?;
    let mut runner = fresh(NetworkConfig::default());
    runner
        .import_network_json(&raw)
        .map_err(|e| e.to_string())?;
    if !a.set.is_empty() {
        let mut value = serde_json::to_value(&runner.net).map_err(|e| e.to_string())?;
        apply_sets(&mut value, &a.set)?;
        runner.net = serde_json::from_value(value).map_err(|e| e.to_string())?;
    }
    Ok(runner)
}

#[derive(Default, Clone)]
struct LayerStats {
    spikes: Vec<u64>,
    graded_hz_sum: Vec<f64>,
    v_sum: f64,
    v_n: u64,
    ampa_sum: f64,
    nmda_sum: f64,
    share_sum: f64,
    share_n: u64,
    gate_sum: f64,
    gate_n: u64,
    /// Cell-steps with the potential above 0 mV (NMDA reversal region).
    above_zero: u64,
}

impl LayerStats {
    fn fit(&mut self, n: usize) {
        if self.spikes.len() < n {
            self.spikes.resize(n, 0);
            self.graded_hz_sum.resize(n, 0.0);
        }
    }

    fn report(&self, steps: usize, dt_ms: f64, saturated_hz: f64) -> serde_json::Value {
        let secs = (steps as f64 * dt_ms / 1000.0).max(1e-9);
        let rates: Vec<f64> = self
            .spikes
            .iter()
            .zip(&self.graded_hz_sum)
            .map(|(s, g)| *s as f64 / secs + g / steps.max(1) as f64)
            .collect();
        let n = rates.len().max(1) as f64;
        let mean = rates.iter().sum::<f64>() / n;
        let silent = rates.iter().filter(|r| **r <= 0.0).count() as f64 / n;
        let saturated = rates.iter().filter(|r| **r >= saturated_hz).count() as f64 / n;
        let max = rates.iter().cloned().fold(0.0, f64::max);
        let share = if self.ampa_sum + self.nmda_sum > 0.0 {
            Some(self.nmda_sum / (self.ampa_sum + self.nmda_sum))
        } else if self.share_n > 0 {
            Some(self.share_sum / self.share_n as f64)
        } else {
            None
        };
        serde_json::json!({
            "cells": rates.len(),
            "mean_rate_hz": mean,
            "max_rate_hz": max,
            "silent_fraction": silent,
            "saturated_fraction": saturated,
            "mean_v_mv": if self.v_n > 0 { self.v_sum / self.v_n as f64 } else { f64::NAN },
            "nmda_share": share,
            "mean_nmda_gate": if self.gate_n > 0 { Some(self.gate_sum / self.gate_n as f64) } else { None },
            "above_0mv_fraction": if self.gate_n > 0 { Some(self.above_zero as f64 / self.gate_n as f64) } else { None },
        })
    }
}

/// Accumulate the NMDA share of one layer after a step. `v_pre` is the
/// potential the synaptic stage saw; `filtered` says whether the layer ran
/// the temporal filter (depth >= 1). `cell_params` are the cells' own
/// synaptic parameters (designed circuits mix NMDA-free and NMDA cell types);
/// cells past its end use `default_params`.
#[allow(clippy::too_many_arguments)]
fn accumulate_drive(
    st: &mut LayerStats,
    gate: NmdaGate,
    filtered: bool,
    v_pre: &[f64],
    ampa: &[f64],
    nmda: &[f64],
    cell_params: &[SynapticDriveParams],
    default_params: SynapticDriveParams,
) {
    for (j, v) in v_pre.iter().enumerate() {
        let factor = gate.charge_factor(Some(*v));
        st.gate_sum += factor;
        st.gate_n += 1;
        if *v > 0.0 {
            st.above_zero += 1;
        }
        if filtered {
            let (Some(a), Some(n)) = (ampa.get(j), nmda.get(j)) else {
                continue;
            };
            // Mg block: the state is ungated and the gate scales the
            // current. Input sigmoid: the deposit was gated, the current is
            // the state.
            let current = match gate {
                NmdaGate::MgBlock { .. } => n * factor,
                NmdaGate::InputSigmoid { .. } => *n,
            };
            st.ampa_sum += a.max(0.0);
            st.nmda_sum += current;
        } else {
            let params = cell_params.get(j).copied().unwrap_or(default_params);
            let sum = |d: f64| 1.0 / (1.0 - d.clamp(0.0, 1.0 - 1.0e-9));
            let a = (1.0 - params.nmda_ratio) * sum(params.decay_ampa);
            let n = params.nmda_ratio * factor * sum(params.decay_nmda);
            if a + n != 0.0 {
                st.share_sum += n / (a + n);
                st.share_n += 1;
            }
        }
    }
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let mut runner = build(&a)?;
    fastrand::seed(a.seed);
    runner.set_dt(1.0);
    let dt = 1.0;
    let gate = NmdaGate::from_network(&runner.net);
    let filtered =
        matches!(runner.neuron_model, NeuronModel::Aarnn) && runner.net.aarnn_layer_depth >= 1;
    let params = SynapticDriveParams::from_bio(
        &runner.net.aarnn_bio,
        precalculate_decays(dt, &runner.net.aarnn_bio),
    );
    // Per-cell parameters (only needed for the depth-0 estimate).
    let per_cell = |bio: &[aarnn_rust::config::AarnnBioParams]| -> Vec<SynapticDriveParams> {
        if filtered {
            return Vec::new();
        }
        bio.iter()
            .map(|b| SynapticDriveParams::from_bio(b, precalculate_decays(dt, b)))
            .collect()
    };
    #[cfg(feature = "growth3d")]
    let (cell_params_h, cell_params_o): (
        Vec<Vec<SynapticDriveParams>>,
        Vec<SynapticDriveParams>,
    ) = (
        runner.bio_h.iter().map(|b| per_cell(b)).collect(),
        per_cell(&runner.bio_o),
    );
    #[cfg(not(feature = "growth3d"))]
    let (cell_params_h, cell_params_o): (
        Vec<Vec<SynapticDriveParams>>,
        Vec<SynapticDriveParams>,
    ) = {
        let _ = per_cell;
        (Vec::new(), Vec::new())
    };
    let s_count = runner.net.num_sensory_neurons;
    let layers = runner.v_h.len();
    let started = std::time::Instant::now();
    let mut nonfinite = 0u64;
    let mut phases_out = Vec::new();
    for (pi, (hz, ms)) in a.phases.iter().enumerate() {
        let mut hidden = vec![LayerStats::default(); layers];
        let mut output = LayerStats::default();
        let warm = if pi == 0 { a.warmup_ms.min(*ms) } else { 0 };
        let p = (hz * dt / 1000.0).clamp(0.0, 1.0);
        let mut steps = 0usize;
        for t in 0..*ms {
            let input: Vec<i8> = (0..s_count)
                .map(|_| i8::from(fastrand::f64() < p))
                .collect();
            let v_pre_h: Vec<Vec<f64>> = runner.v_h.iter().map(|v| v.to_vec()).collect();
            let v_pre_o = runner.v_o.to_vec();
            let _ = runner.step_sync(dt, Some(&input));
            if t < warm {
                continue;
            }
            steps += 1;
            for (l, st) in hidden.iter_mut().enumerate() {
                let Some(v_now) = runner.v_h.get(l) else {
                    continue;
                };
                st.fit(v_now.len());
                for (j, s) in runner.last_spk_h[l].iter().enumerate() {
                    if *s != 0 {
                        st.spikes[j] += 1;
                    }
                }
                for (j, hz) in runner.graded_equivalent_rate_h(l).into_iter().enumerate() {
                    if let Some(hz) = hz {
                        st.graded_hz_sum[j] += hz;
                    }
                }
                for v in v_now.iter() {
                    if v.is_finite() {
                        st.v_sum += v;
                        st.v_n += 1;
                    } else {
                        nonfinite += 1;
                    }
                }
                let n = v_pre_h[l].len().min(v_now.len());
                accumulate_drive(
                    st,
                    gate,
                    filtered,
                    &v_pre_h[l][..n],
                    runner
                        .syn_ampa_h
                        .get(l)
                        .and_then(|x| x.as_slice())
                        .unwrap_or(&[]),
                    runner
                        .syn_nmda_h
                        .get(l)
                        .and_then(|x| x.as_slice())
                        .unwrap_or(&[]),
                    cell_params_h.get(l).map_or(&[], |c| c.as_slice()),
                    params,
                );
            }
            output.fit(runner.v_o.len());
            for (k, s) in runner.last_spk_o.iter().enumerate() {
                if *s != 0 {
                    output.spikes[k] += 1;
                }
            }
            for v in runner.v_o.iter() {
                if v.is_finite() {
                    output.v_sum += v;
                    output.v_n += 1;
                } else {
                    nonfinite += 1;
                }
            }
            let n = v_pre_o.len().min(runner.v_o.len());
            accumulate_drive(
                &mut output,
                gate,
                filtered,
                &v_pre_o[..n],
                runner.syn_ampa_o.as_slice().unwrap_or(&[]),
                runner.syn_nmda_o.as_slice().unwrap_or(&[]),
                &cell_params_o,
                params,
            );
        }
        let hidden_reports: Vec<serde_json::Value> = hidden
            .iter()
            .map(|s| s.report(steps, dt, a.saturated_hz))
            .collect();
        let all_hidden = hidden.iter().fold(LayerStats::default(), |mut acc, s| {
            acc.spikes.extend(&s.spikes);
            acc.graded_hz_sum.extend(&s.graded_hz_sum);
            acc.v_sum += s.v_sum;
            acc.v_n += s.v_n;
            acc.ampa_sum += s.ampa_sum;
            acc.nmda_sum += s.nmda_sum;
            acc.share_sum += s.share_sum;
            acc.share_n += s.share_n;
            acc.gate_sum += s.gate_sum;
            acc.gate_n += s.gate_n;
            acc.above_zero += s.above_zero;
            acc
        });
        phases_out.push(serde_json::json!({
            "input_hz": hz,
            "ms": ms,
            "measured_steps": steps,
            "hidden_all": all_hidden.report(steps, dt, a.saturated_hz),
            "hidden_layers": hidden_reports,
            "output": output.report(steps, dt, a.saturated_hz),
        }));
    }
    let gate_label = match gate {
        NmdaGate::MgBlock { block, v_rest_mv } => serde_json::json!({
            "model": "mg_block", "mg_mm": block.mg_mm, "slope_per_mv": block.slope_per_mv,
            "e_rev_mv": block.e_rev_mv, "v_rest_mv": v_rest_mv,
        }),
        NmdaGate::InputSigmoid { sensitivity } => serde_json::json!({
            "model": "input_sigmoid", "sensitivity": sensitivity,
        }),
    };
    let report = serde_json::json!({
        "source": a.network.as_ref().or(a.config.as_ref()).map(|p| p.display().to_string()),
        "gate": gate_label,
        "depth": runner.net.aarnn_layer_depth,
        "filtered": filtered,
        "nmda_ratio": params.nmda_ratio,
        "sensory": s_count,
        "hidden_layer_sizes": runner.v_h.iter().map(|v| v.len()).collect::<Vec<_>>(),
        "output": runner.v_o.len(),
        "seed": a.seed,
        "nonfinite_values": nonfinite,
        "wall_s": started.elapsed().as_secs_f64(),
        "phases": phases_out,
    });
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    match &a.out {
        Some(path) => std::fs::write(path, &text).map_err(|e| e.to_string())?,
        None => println!("{text}"),
    }
    for ph in report["phases"].as_array().into_iter().flatten() {
        let h = &ph["hidden_all"];
        let o = &ph["output"];
        println!(
            "{:>6} Hz in | hidden {:.2} Hz silent {:.2} sat {:.2} v {:.1} nmda {} | output {:.2} Hz silent {:.2} sat {:.2}",
            ph["input_hz"],
            h["mean_rate_hz"].as_f64().unwrap_or(f64::NAN),
            h["silent_fraction"].as_f64().unwrap_or(f64::NAN),
            h["saturated_fraction"].as_f64().unwrap_or(f64::NAN),
            h["mean_v_mv"].as_f64().unwrap_or(f64::NAN),
            h["nmda_share"]
                .as_f64()
                .map_or("-".to_string(), |s| format!("{s:.3}")),
            o["mean_rate_hz"].as_f64().unwrap_or(f64::NAN),
            o["silent_fraction"].as_f64().unwrap_or(f64::NAN),
            o["saturated_fraction"].as_f64().unwrap_or(f64::NAN),
        );
    }
    Ok(())
}
