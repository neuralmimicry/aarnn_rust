// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Offline probe for a silent AARNN output stage.
//!
//! Loads a persisted network snapshot (for example a copy of the shared
//! brain's `latest.snapshot.json`), drives the sensory channels with
//! deterministic Bernoulli spike trains for several input patterns and
//! reports, per pattern:
//!
//! - hidden-layer and output firing rates (Hz),
//! - the output input current and membrane potential,
//! - the input current of the layer the output stage reads from,
//! - output-projection (`w_out`) row sums before and after the run,
//! - output adaptive-threshold state and the global release factor.
//!
//! Every pattern starts from a fresh import of the same snapshot, so the
//! patterns are independent. Different patterns that give different output
//! rate vectors show that the readout is input-responsive.
//!
//! Usage:
//!   cargo run --release --features growth3d,morpho --example output_silence_probe -- \
//!     --snapshot latest.snapshot.json --steps 1000 --rate-hz 20 --json out.json

use std::path::PathBuf;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    snapshot: PathBuf,
    steps: usize,
    warmup: usize,
    rate_hz: f64,
    seed: u64,
    patterns: Vec<String>,
    json: Option<PathBuf>,
    freeze_plasticity: bool,
    /// `key=json` overrides applied to the imported `NetworkConfig`.
    overrides: Vec<(String, serde_json::Value)>,
    /// Per-type NMDA ratios (`{"<type>": r, "<default>": r}`) applied after
    /// the overrides.
    nmda_ratios: Option<PathBuf>,
    /// Steps of mixed input run once, before the probe patterns, from which
    /// every pattern then starts (lets homeostasis act first).
    adapt_steps: usize,
    report_every: usize,
    /// Repeats of every pattern with different input spike trains, from
    /// the same starting state (gives the trial-to-trial noise baseline).
    trials: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut snapshot = None;
    let mut steps = 1000usize;
    let mut warmup = 0usize;
    let mut rate_hz = 20.0f64;
    let mut seed = 0x5eed_u64;
    let mut patterns: Vec<String> = ["silence", "uniform", "low_half", "high_half", "sparse_a"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let mut json = None;
    let mut freeze_plasticity = false;
    let mut overrides = Vec::new();
    let mut nmda_ratios = None;
    let mut adapt_steps = 0usize;
    let mut report_every = 1000usize;
    let mut trials = 1u64;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} requires a value"));
        match arg.as_str() {
            "--snapshot" => snapshot = Some(PathBuf::from(value("--snapshot")?)),
            "--steps" => steps = value("--steps")?.parse().map_err(|e| format!("{e}"))?,
            "--warmup" => warmup = value("--warmup")?.parse().map_err(|e| format!("{e}"))?,
            "--rate-hz" => rate_hz = value("--rate-hz")?.parse().map_err(|e| format!("{e}"))?,
            "--seed" => seed = value("--seed")?.parse().map_err(|e| format!("{e}"))?,
            "--patterns" => {
                patterns = value("--patterns")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            "--json" => json = Some(PathBuf::from(value("--json")?)),
            "--freeze-plasticity" => freeze_plasticity = true,
            "--adapt-steps" => {
                adapt_steps = value("--adapt-steps")?
                    .parse()
                    .map_err(|e| format!("{e}"))?
            }
            "--trials" => trials = value("--trials")?.parse().map_err(|e| format!("{e}"))?,
            "--report-every" => {
                report_every = value("--report-every")?
                    .parse()
                    .map_err(|e| format!("{e}"))?
            }
            "--set" => {
                let kv = value("--set")?;
                let (k, v) = kv.split_once('=').ok_or("--set expects key=json")?;
                let v: serde_json::Value = serde_json::from_str(v)
                    .unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
                overrides.push((k.to_string(), v));
            }
            // Load a network written before the NMDA gate was selectable with
            // its stored (legacy-tuned) NMDA ratios instead of converting them
            // for the Mg2+ block: the reference arm of a legacy comparison.
            "--no-nmda-migration" => {
                aarnn_rust::aarnn::nmda_retune::set_legacy_nmda_migration_enabled(false)
            }
            "--nmda-ratios" => nmda_ratios = Some(PathBuf::from(value("--nmda-ratios")?)),
            "--help" | "-h" => {
                return Err(
                    "usage: --snapshot <path> [--steps N] [--warmup N] [--rate-hz R] \
                     [--seed S] [--patterns a,b] [--json out] [--freeze-plasticity]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Args {
        snapshot: snapshot.ok_or("--snapshot is required")?,
        steps,
        warmup,
        rate_hz,
        seed,
        patterns,
        json,
        freeze_plasticity,
        overrides,
        nmda_ratios,
        adapt_steps,
        report_every: report_every.max(1),
        trials: trials.max(1),
    })
}

/// SplitMix64: a small deterministic generator for the input spike trains.
struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Per-channel spike rate (Hz) of a named input pattern.
fn pattern_rates(name: &str, channels: usize, rate_hz: f64, seed: u64) -> Result<Vec<f64>, String> {
    let half = channels / 2;
    let rates = match name {
        "silence" => vec![0.0; channels],
        "uniform" => vec![rate_hz; channels],
        "low_half" => (0..channels)
            .map(|i| if i < half { 2.0 * rate_hz } else { 0.0 })
            .collect(),
        "high_half" => (0..channels)
            .map(|i| if i >= half { 2.0 * rate_hz } else { 0.0 })
            .collect(),
        "ramp" => (0..channels)
            .map(|i| 2.0 * rate_hz * (i as f64 + 0.5) / channels as f64)
            .collect(),
        "strong" => vec![4.0 * rate_hz; channels],
        n if n.starts_with("sparse_") => {
            // A fixed random quarter of the channels at four times the rate.
            let tag = n.trim_start_matches("sparse_");
            let mut rng = SplitMix(seed ^ tag.bytes().fold(0xA5A5u64, |a, b| a * 131 + b as u64));
            let mut idx: Vec<usize> = (0..channels).collect();
            for i in (1..idx.len()).rev() {
                let j = (rng.next_u64() % (i as u64 + 1)) as usize;
                idx.swap(i, j);
            }
            let mut r = vec![0.0; channels];
            for &i in idx.iter().take((channels / 4).max(1)) {
                r[i] = 4.0 * rate_hz;
            }
            r
        }
        other => return Err(format!("unknown pattern {other}")),
    };
    Ok(rates)
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn w_out_row_sums(r: &Runner) -> Vec<f64> {
    r.w_out
        .rows()
        .into_iter()
        .map(|row| row.iter().map(|w| w.abs()).sum::<f64>())
        .collect()
}

/// Where every pattern's fresh network comes from: the snapshot file, read
/// again for each pattern (keeps a multi-GB JSON out of memory between
/// imports), or the in-memory state left by the adaptation phase.
enum Source {
    File(PathBuf),
    Raw(String),
}

fn load(
    src: &Source,
    freeze: bool,
    overrides: &[(String, serde_json::Value)],
    nmda_ratios: Option<&std::path::Path>,
) -> Result<Runner, String> {
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    match src {
        Source::Raw(raw) => runner.import_network_json(raw),
        Source::File(path) => {
            let file = std::fs::File::open(path).map_err(|e| format!("open snapshot: {e}"))?;
            let mut reader = std::io::BufReader::with_capacity(1 << 22, file);
            runner.import_network_reader(&mut reader)
        }
    }
    .map_err(|e| format!("import failed: {e}"))?;
    if freeze {
        runner.net.aarnn_plasticity_enabled = false;
    }
    if !overrides.is_empty() {
        let mut v = serde_json::to_value(&runner.net).map_err(|e| e.to_string())?;
        for (k, val) in overrides {
            let obj = v.as_object_mut().ok_or("net is not an object")?;
            if !obj.contains_key(k) {
                return Err(format!("unknown net field {k}"));
            }
            obj.insert(k.clone(), val.clone());
        }
        runner.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    if let Some(path) = nmda_ratios {
        let text = std::fs::read_to_string(path).map_err(|e| format!("nmda ratios: {e}"))?;
        let map: std::collections::HashMap<String, f64> =
            serde_json::from_str(&text).map_err(|e| format!("nmda ratios: {e}"))?;
        if let Some(r) = map.get("<default>") {
            runner.net.aarnn_bio.nmda_ratio = *r;
        }
        for t in &mut runner.net.neuron_types {
            if let Some(r) = map.get(&t.name) {
                t.bio_params.nmda_ratio = *r;
            }
        }
    }
    if !overrides.is_empty() || nmda_ratios.is_some() {
        // Per-cell biology is resolved from the cell types at import; resolve
        // it again so overrides of `neuron_types` or `aarnn_bio` (e.g. NMDA
        // ratios) reach the cells. Without such overrides this rebuilds the
        // same values.
        #[cfg(feature = "growth3d")]
        runner.sync_bio_from_topo();
    }
    Ok(runner)
}

/// Bins of the membrane-potential histograms (1 mV wide, from -200 mV).
const V_HIST_LO_MV: f64 = -200.0;
const V_HIST_BINS: usize = 280;
/// Time constants (ms) of the spike-triggered windows: each felt step's
/// replayed currents enter a per-cell trace that decays with this time
/// constant, and every spike adds the trace to its type's pre-spike sums. A
/// step therefore counts with weight `sum over later spikes of
/// exp(-(t_spike - t) / tau)`: the charge that led up to the cell's spikes.
const PRE_SPIKE_TAU_MS: [f64; 5] = [2.0, 5.0, 10.0, 20.0, 50.0];

/// NMDA operating point of one cell type in one population, accumulated
/// over the measured window.
///
/// Besides the time-sampled membrane-potential distribution, it rebuilds the
/// run's own ungated NMDA input from the state the filter leaves each step
/// (`S_t - d S_(t-1)`, divided by the legacy gate when the run used it) and
/// replays it through both gates on the same voltage trajectory. The ratio of
/// the two currents is the NMDA scale that makes the Mg2+ block carry the
/// legacy current on this trajectory.
#[derive(Default)]
struct TypeStats {
    cells: u64,
    spikes: u64,
    v_hist: Vec<u64>,
    v_sum: f64,
    ampa_sum: f64,
    nmda_sum: f64,
    gaba_sum: f64,
    /// Time-sampled mean of each gate's factor.
    g_legacy_sum: f64,
    g_mg_sum: f64,
    /// Replayed NMDA currents per unit `nmda_ratio`, and the ungated input.
    i_legacy_sum: f64,
    i_mg_sum: f64,
    u_sum: f64,
    /// Ungated input weighted by the legacy gate at its arrival potential:
    /// `ul_sum / u_sum` is the legacy gate per deposit.
    ul_sum: f64,
    /// Replayed AMPA current per unit `1 - nmda_ratio`, all steps.
    a_all_sum: f64,
    /// The replayed AMPA, legacy-NMDA and Mg2+-block NMDA currents on the
    /// steps whose current reaches the membrane: every step except those
    /// that start on a spike upstroke (at or above the NMDA reversal
    /// potential) and cross the spike peak, where the cell crosses within
    /// the first sub-step and is reset, so the step's current is discarded.
    a_felt_sum: f64,
    l_felt_sum: f64,
    m_felt_sum: f64,
    /// Steps that start at or above the NMDA reversal potential, those of
    /// them that fire, those that cross the spike peak (fire or are reset by
    /// a refractory-blocked crossing), and those that do not fire (with the
    /// potential they end at).
    up_n: u64,
    up_fired: u64,
    up_crossed: u64,
    up_not_fired: u64,
    up_not_fired_v_after_sum: f64,
    up_not_fired_v_after_min: f64,
    /// Potential the filter saw on the steps that fired, in bins
    /// `< -60, -60..-40, -40..-20, -20..0, >= 0` mV.
    spike_from_hist: [u64; 5],
    /// Steps that start below -90 mV, by steps since the cell last fired:
    /// `0-1, 2-3, 4-7, 8-15, 16-63, >= 64` (never fired counts as >= 64).
    deep_n: u64,
    deep_since_spike_hist: [u64; 6],
    /// Spike-triggered sums of the replayed AMPA, legacy-NMDA and
    /// Mg2+-block NMDA currents, one triple per [`PRE_SPIKE_TAU_MS`] entry.
    pre_spike_sums: [[f64; 3]; PRE_SPIKE_TAU_MS.len()],
}

/// Per-cell replay state for [`TypeStats`].
#[derive(Clone, Copy, Default)]
struct CellTrace {
    v_prev: f64,
    s_prev: f64,
    shadow_legacy: f64,
    shadow_mg: f64,
    shadow_ampa: f64,
    since_spike: u32,
    /// Exponentially weighted felt currents (AMPA, legacy NMDA, Mg2+-block
    /// NMDA) per [`PRE_SPIKE_TAU_MS`] entry.
    pre: [[f64; 3]; PRE_SPIKE_TAU_MS.len()],
}

struct NmdaProbe {
    sensitivity: f64,
    block: aarnn_rust::aarnn::dynamics::MgBlock,
    run_gate: &'static str,
    dt: f64,
    hidden: Vec<Vec<CellTrace>>,
    output: Vec<CellTrace>,
    stats: std::collections::BTreeMap<(String, String), TypeStats>,
}

/// Synaptic state of one cell after a step: AMPA, NMDA, GABA.
type SynState = (f64, f64, f64);

impl NmdaProbe {
    fn new(r: &Runner) -> Self {
        use aarnn_rust::config::NmdaGateModel;
        let net = &r.net;
        let s = f64::from(net.aarnn_nmda_voltage_sensitivity.max(0.0));
        let run_gate = match net.aarnn_nmda_gate_model {
            NmdaGateModel::MgBlock => "mg_block",
            NmdaGateModel::LegacyInputSigmoid if s > 0.0 => "legacy_input_sigmoid",
            _ => "ungated",
        };
        Self {
            sensitivity: s,
            block: aarnn_rust::aarnn::dynamics::MgBlock::bounded(
                net.aarnn_nmda_mg_mm,
                net.aarnn_nmda_mg_slope_per_mv,
                net.aarnn_nmda_e_rev_mv,
            ),
            run_gate,
            dt: r.lif.dt.max(1.0e-6),
            hidden: Vec::new(),
            output: Vec::new(),
            stats: Default::default(),
        }
    }

    fn g_legacy(&self, v: f64) -> f64 {
        aarnn_rust::aarnn::dynamics::legacy_nmda_input_gate(self.sensitivity, v)
    }

    /// The block's factor as the filter applies it over a step
    /// ([`aarnn_rust::aarnn::dynamics::MgBlock::step_gate`]).
    fn g_mg(&self, v: f64) -> f64 {
        self.block.step_gate(v)
    }

    /// One cell after a step: `v` and `syn` are the values the step left;
    /// the filter of this step saw `trace.v_prev`.
    fn cell(
        &mut self,
        key: (String, String),
        trace: &mut CellTrace,
        v: f64,
        syn: SynState,
        bio: Option<&aarnn_rust::config::AarnnBioParams>,
        spiked: bool,
        measure: bool,
    ) {
        let (ampa, nmda, gaba) = syn;
        let tau = bio.map(|b| b.nmda_tau_ms).unwrap_or(100.0).max(1.0e-6);
        let tau_a = bio.map(|b| b.ampa_tau_ms).unwrap_or(5.0).max(1.0e-6);
        let ratio = bio.map(|b| b.nmda_ratio).unwrap_or(0.25);
        let d = (-self.dt / tau).exp();
        let d_a = (-self.dt / tau_a).exp();
        let v_used = trace.v_prev;
        let (gl, gm) = (self.g_legacy(v_used), self.g_mg(v_used));
        let deposit = (nmda - d * trace.s_prev).max(0.0);
        // Ungated NMDA input per unit nmda_ratio.
        let u = if ratio > 0.0 {
            let ungated = if self.run_gate == "legacy_input_sigmoid" {
                if gl > 1.0e-12 { deposit / gl } else { 0.0 }
            } else {
                deposit
            };
            ungated / ratio
        } else {
            0.0
        };
        trace.shadow_legacy = d * trace.shadow_legacy + u * gl;
        trace.shadow_mg = d * trace.shadow_mg + u;
        trace.shadow_ampa = d_a * trace.shadow_ampa + u;
        // A step that crosses the spike peak ends at the reset potential,
        // whether it fires or is blocked by the refractory period.
        let v_reset = bio
            .filter(|b| !b.graded_enabled)
            .map(|b| {
                aarnn_rust::config::IzhikevichParams::from_preset(&b.izh_preset, self.dt)
                    .membrane_reset_potential_c
            })
            .unwrap_or(-65.0);
        let crossed = spiked || (v - v_reset).abs() < 1.0e-9;
        let upstroke = v_used >= self.block.e_rev_mv;
        let felt = !(upstroke && crossed);
        let step_currents = if felt {
            [trace.shadow_ampa, trace.shadow_legacy, trace.shadow_mg * gm]
        } else {
            [0.0; 3]
        };
        for (w, tau_w) in trace.pre.iter_mut().zip(PRE_SPIKE_TAU_MS) {
            let dw = (-self.dt / tau_w).exp();
            for (acc, c) in w.iter_mut().zip(step_currents) {
                *acc = dw * *acc + c;
            }
        }
        if measure && v_used.is_finite() {
            let st = self.stats.entry(key).or_default();
            if st.v_hist.is_empty() {
                st.v_hist = vec![0; V_HIST_BINS];
            }
            st.cells += 1;
            st.spikes += u64::from(spiked);
            let bin = ((v_used - V_HIST_LO_MV).floor().max(0.0) as usize).min(V_HIST_BINS - 1);
            st.v_hist[bin] += 1;
            st.v_sum += v_used;
            st.ampa_sum += ampa;
            st.nmda_sum += nmda;
            st.gaba_sum += gaba;
            st.g_legacy_sum += gl;
            st.g_mg_sum += gm;
            st.i_legacy_sum += trace.shadow_legacy;
            st.i_mg_sum += trace.shadow_mg * gm;
            st.u_sum += u;
            st.ul_sum += u * gl;
            st.a_all_sum += trace.shadow_ampa;
            if felt {
                st.a_felt_sum += trace.shadow_ampa;
                st.l_felt_sum += trace.shadow_legacy;
                st.m_felt_sum += trace.shadow_mg * gm;
            }
            if upstroke {
                st.up_n += 1;
                st.up_crossed += u64::from(crossed);
                if spiked {
                    st.up_fired += 1;
                } else {
                    if st.up_not_fired == 0 {
                        st.up_not_fired_v_after_min = f64::INFINITY;
                    }
                    st.up_not_fired += 1;
                    st.up_not_fired_v_after_sum += v;
                    st.up_not_fired_v_after_min = st.up_not_fired_v_after_min.min(v);
                }
            }
            if spiked {
                for (sum, w) in st.pre_spike_sums.iter_mut().zip(trace.pre.iter()) {
                    for (acc, c) in sum.iter_mut().zip(w) {
                        *acc += c;
                    }
                }
                let bin = match v_used {
                    x if x < -60.0 => 0,
                    x if x < -40.0 => 1,
                    x if x < -20.0 => 2,
                    x if x < 0.0 => 3,
                    _ => 4,
                };
                st.spike_from_hist[bin] += 1;
            }
            if v_used < -90.0 {
                st.deep_n += 1;
                let bin = match trace.since_spike {
                    0..=1 => 0,
                    2..=3 => 1,
                    4..=7 => 2,
                    8..=15 => 3,
                    16..=63 => 4,
                    _ => 5,
                };
                st.deep_since_spike_hist[bin] += 1;
            }
        }
        trace.since_spike = if spiked {
            0
        } else {
            trace.since_spike.saturating_add(1)
        };
        trace.v_prev = v;
        trace.s_prev = nmda;
    }

    fn observe(&mut self, r: &Runner, measure: bool) {
        let fresh = CellTrace {
            v_prev: -70.0,
            since_spike: u32::MAX,
            ..Default::default()
        };
        let n_layers = r.v_h.len();
        if self.hidden.len() < n_layers {
            self.hidden.resize(n_layers, Vec::new());
        }
        for l in 0..n_layers {
            let n = r.v_h[l].len();
            if self.hidden[l].len() != n {
                self.hidden[l].resize(n, fresh);
            }
            for j in 0..n {
                let ty = r
                    .topo
                    .layers
                    .get(l)
                    .and_then(|nodes| nodes.get(j))
                    .and_then(|node| node.type_name.clone())
                    .unwrap_or_else(|| "<untyped>".to_string());
                let at = |a: &[ndarray::Array1<f64>]| {
                    a.get(l).and_then(|x| x.get(j)).copied().unwrap_or(0.0)
                };
                let syn = (at(&r.syn_ampa_h), at(&r.syn_nmda_h), at(&r.syn_gaba_h));
                let spiked = r
                    .last_spk_h
                    .get(l)
                    .and_then(|a| a.get(j))
                    .is_some_and(|s| *s != 0);
                let mut trace = self.hidden[l][j];
                let bio = r.bio_h.get(l).and_then(|b| b.get(j));
                let key = (format!("L{l}"), ty);
                self.cell(key, &mut trace, r.v_h[l][j], syn, bio, spiked, measure);
                self.hidden[l][j] = trace;
            }
        }
        let n_out = r.v_o.len();
        if self.output.len() != n_out {
            self.output.resize(n_out, fresh);
        }
        for k in 0..n_out {
            let ty = r
                .topo
                .output_nodes
                .get(k)
                .and_then(|node| node.type_name.clone())
                .unwrap_or_else(|| "<untyped>".to_string());
            let syn = (
                r.syn_ampa_o.get(k).copied().unwrap_or(0.0),
                r.syn_nmda_o.get(k).copied().unwrap_or(0.0),
                r.syn_gaba_o.get(k).copied().unwrap_or(0.0),
            );
            let spiked = r.last_spk_o.get(k).is_some_and(|s| *s != 0);
            let mut trace = self.output[k];
            let key = ("out".to_string(), ty);
            self.cell(
                key,
                &mut trace,
                r.v_o[k],
                syn,
                r.bio_o.get(k),
                spiked,
                measure,
            );
            self.output[k] = trace;
        }
    }

    fn report(&self, steps: usize) -> serde_json::Value {
        let secs = steps as f64 * self.dt / 1000.0;
        let rows: Vec<serde_json::Value> = self
            .stats
            .iter()
            .map(|((pop, ty), st)| {
                let n = st.cells.max(1) as f64;
                let cells = st.cells as f64 / steps.max(1) as f64;
                let ratio = if st.i_mg_sum.abs() > 0.0 {
                    st.i_legacy_sum / st.i_mg_sum
                } else {
                    f64::NAN
                };
                serde_json::json!({
                    "population": pop,
                    "type": ty,
                    "cells": cells,
                    "rate_hz": if cells > 0.0 { st.spikes as f64 / (cells * secs) } else { 0.0 },
                    "v_mean": st.v_sum / n,
                    "v_hist_lo_mv": V_HIST_LO_MV,
                    "v_hist": st.v_hist,
                    "ampa_state_mean": st.ampa_sum / n,
                    "nmda_state_mean": st.nmda_sum / n,
                    "gaba_state_mean": st.gaba_sum / n,
                    "g_legacy_time_mean": st.g_legacy_sum / n,
                    "g_mg_time_mean": st.g_mg_sum / n,
                    "replay_i_legacy_mean": st.i_legacy_sum / n,
                    "replay_i_mg_mean": st.i_mg_sum / n,
                    "replay_u_mean": st.u_sum / n,
                    "replay_legacy_over_mg": ratio,
                    "samples": st.cells,
                    "spikes": st.spikes,
                    "fit_sums": {
                        "u": st.u_sum,
                        "u_g_legacy": st.ul_sum,
                        "ampa_all": st.a_all_sum,
                        "legacy_all": st.i_legacy_sum,
                        "mg_all": st.i_mg_sum,
                        "ampa_felt": st.a_felt_sum,
                        "legacy_felt": st.l_felt_sum,
                        "mg_felt": st.m_felt_sum,
                    },
                    "upstroke": {
                        "steps": st.up_n,
                        "fired": st.up_fired,
                        "crossed": st.up_crossed,
                        "not_fired": st.up_not_fired,
                        "not_fired_v_after_mean": if st.up_not_fired > 0 {
                            st.up_not_fired_v_after_sum / st.up_not_fired as f64
                        } else {
                            f64::NAN
                        },
                        "not_fired_v_after_min": if st.up_not_fired > 0 {
                            st.up_not_fired_v_after_min
                        } else {
                            f64::NAN
                        },
                    },
                    "spike_from_v_hist": st.spike_from_hist,
                    "deep_below_90": {
                        "steps": st.deep_n,
                        "since_spike_hist": st.deep_since_spike_hist,
                    },
                    "pre_spike": {
                        "tau_ms": PRE_SPIKE_TAU_MS,
                        "ampa": st.pre_spike_sums.iter().map(|w| w[0]).collect::<Vec<_>>(),
                        "legacy": st.pre_spike_sums.iter().map(|w| w[1]).collect::<Vec<_>>(),
                        "mg": st.pre_spike_sums.iter().map(|w| w[2]).collect::<Vec<_>>(),
                    },
                })
            })
            .collect();
        serde_json::json!({
            "sensitivity": self.sensitivity,
            "run_gate": self.run_gate,
            "types": rows,
        })
    }
}

fn run_pattern(
    src: &Source,
    args: &Args,
    name: &str,
    trial: u64,
) -> Result<serde_json::Value, String> {
    let t_load = std::time::Instant::now();
    let mut r = load(
        src,
        args.freeze_plasticity,
        &args.overrides,
        args.nmda_ratios.as_deref(),
    )?;
    let load_s = t_load.elapsed().as_secs_f64();
    let channels = r.net.num_sensory_neurons;
    let n_out = r.net.num_output_neurons;
    let n_layers = r.net.num_hidden_layers;
    let (in_l, out_l) = r.get_io_layers();
    let dt = r.lif.dt.max(1.0e-6);
    let rates = pattern_rates(name, channels, args.rate_hz, args.seed)?;
    let p_spike: Vec<f64> = rates
        .iter()
        .map(|hz| (hz * dt / 1000.0).clamp(0.0, 1.0))
        .collect();
    let mut rng = SplitMix(args.seed ^ 0xC0FFEE ^ trial.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let w_out_before = w_out_row_sums(&r);
    let initial_sizes: Vec<usize> = (0..n_layers).map(|l| r.layer_size(l)).collect();

    // Warm-up uses the same pattern but is not measured.
    let total = args.warmup + args.steps;
    let mut spikes_h = vec![0u64; n_layers];
    let mut spikes_o = vec![0u64; n_out];
    let mut spikes_s = 0u64;
    let mut io_mean_acc = 0.0f64;
    let mut io_max = f64::MIN;
    let mut isrc_mean_acc = 0.0f64;
    let mut isrc_max = f64::MIN;
    let mut vo_max = f64::MIN;
    let mut vo_mean_acc = 0.0f64;
    let mut rel_acc = 0.0f64;
    let mut ih_mean_acc = vec![0.0f64; n_layers];
    let mut ih_max = vec![f64::MIN; n_layers];
    let mut active_h_cells: Vec<Vec<bool>> = (0..n_layers)
        .map(|l| vec![false; r.layer_size(l)])
        .collect();
    // Numerical health over the whole run (warm-up included): steps with a
    // non-finite membrane potential, and the largest |V| seen.
    let mut nonfinite_steps = 0u64;
    let mut v_abs_max = 0.0f64;
    let (mut v_min, mut v_max) = (f64::INFINITY, f64::NEG_INFINITY);
    // Cell-steps above 0 mV (the NMDA reversal potential) in the measured
    // window, per hidden layer and for the output stage.
    let mut above0_h = vec![0u64; n_layers];
    let mut cells_h = vec![0u64; n_layers];
    let (mut above0_o, mut cells_o) = (0u64, 0u64);
    // Per-cell spike counts in the measured window (grown cells included).
    let mut cell_spikes_h: Vec<Vec<u32>> = vec![Vec::new(); n_layers];
    let mut nmda_probe = NmdaProbe::new(&r);
    let t_run = std::time::Instant::now();
    for step in 0..total {
        let s: Vec<i8> = p_spike
            .iter()
            .map(|p| i8::from(*p > 0.0 && rng.next_f64() < *p))
            .collect();
        r.step(Some(&s));
        nmda_probe.observe(&r, step >= args.warmup);
        let mut finite = true;
        for v in r.v_h.iter().flatten().chain(r.v_o.iter()) {
            if v.is_finite() {
                v_abs_max = v_abs_max.max(v.abs());
                v_min = v_min.min(*v);
                v_max = v_max.max(*v);
            } else {
                finite = false;
            }
        }
        if !finite {
            nonfinite_steps += 1;
        }
        if (step + 1) % args.report_every == 0 {
            eprintln!(
                "{name} trial {trial}: step {} of {total}, {:.0} s wall, layers {:?}",
                step + 1,
                t_run.elapsed().as_secs_f64(),
                (0..n_layers).map(|l| r.layer_size(l)).collect::<Vec<_>>()
            );
        }
        if step < args.warmup {
            continue;
        }
        for (l, v) in r.v_h.iter().enumerate().take(n_layers) {
            above0_h[l] += v.iter().filter(|x| **x > 0.0).count() as u64;
            cells_h[l] += v.len() as u64;
        }
        above0_o += r.v_o.iter().filter(|x| **x > 0.0).count() as u64;
        cells_o += r.v_o.len() as u64;
        for (l, spk) in r.last_spk_h.iter().enumerate().take(n_layers) {
            let counts = &mut cell_spikes_h[l];
            if counts.len() < spk.len() {
                counts.resize(spk.len(), 0);
            }
            for (j, v) in spk.iter().enumerate() {
                if *v != 0 {
                    counts[j] += 1;
                }
            }
        }
        spikes_s += s.iter().filter(|&&v| v != 0).count() as u64;
        for l in 0..n_layers.min(r.last_spk_h.len()) {
            for (j, v) in r.last_spk_h[l].iter().enumerate() {
                if *v != 0 {
                    spikes_h[l] += 1;
                    if let Some(a) = active_h_cells.get_mut(l).and_then(|x| x.get_mut(j)) {
                        *a = true;
                    }
                }
            }
        }
        for (k, v) in r.last_spk_o.iter().enumerate() {
            if *v != 0 && k < n_out {
                spikes_o[k] += 1;
            }
        }
        if let Some(io) = r.last_i_o.as_ref() {
            let v: Vec<f64> = io.iter().copied().collect();
            io_mean_acc += mean(&v);
            io_max = io_max.max(v.iter().copied().fold(f64::MIN, f64::max));
        }
        let src: Option<Vec<f64>> = if out_l == 0 {
            r.last_i_h0.as_ref().map(|a| a.iter().copied().collect())
        } else {
            r.last_i_f.get(out_l).map(|a| a.iter().copied().collect())
        };
        if let Some(v) = src {
            if !v.is_empty() {
                isrc_mean_acc += mean(&v);
                isrc_max = isrc_max.max(v.iter().copied().fold(f64::MIN, f64::max));
            }
        }
        for l in 0..n_layers {
            let cur: Option<Vec<f64>> = if l == 0 {
                r.last_i_h0.as_ref().map(|a| a.iter().copied().collect())
            } else {
                r.last_i_f.get(l).map(|a| a.iter().copied().collect())
            };
            if let Some(v) = cur {
                if !v.is_empty() {
                    ih_mean_acc[l] += mean(&v);
                    ih_max[l] = ih_max[l].max(v.iter().copied().fold(f64::MIN, f64::max));
                }
            }
        }
        let vo: Vec<f64> = r.v_o.iter().copied().collect();
        vo_mean_acc += mean(&vo);
        vo_max = vo_max.max(vo.iter().copied().fold(f64::MIN, f64::max));
        rel_acc += r.neuromod_release_factor;
    }
    let run_s = t_run.elapsed().as_secs_f64();
    let secs = args.steps as f64 * dt / 1000.0;
    let n = args.steps.max(1) as f64;
    let layer_rates: Vec<f64> = (0..n_layers)
        .map(|l| spikes_h[l] as f64 / (r.layer_size(l).max(1) as f64 * secs))
        .collect();
    let layer_active_frac: Vec<f64> = active_h_cells
        .iter()
        .map(|c| c.iter().filter(|&&a| a).count() as f64 / c.len().max(1) as f64)
        .collect();
    let out_rates: Vec<f64> = spikes_o.iter().map(|&c| c as f64 / secs).collect();
    // A cell is silent with no spike in the measured window and saturated at
    // or above 200 Hz.
    let frac = |counts: &[u32], pred: &dyn Fn(f64) -> bool| -> f64 {
        let n = counts
            .iter()
            .filter(|&&c| pred(f64::from(c) / secs))
            .count();
        n as f64 / counts.len().max(1) as f64
    };
    let hidden_silent_fraction: Vec<f64> = cell_spikes_h
        .iter()
        .map(|c| frac(c, &|hz| hz == 0.0))
        .collect();
    let hidden_saturated_fraction: Vec<f64> = cell_spikes_h
        .iter()
        .map(|c| frac(c, &|hz| hz >= 200.0))
        .collect();
    let output_saturated = out_rates.iter().filter(|&&hz| hz >= 200.0).count();
    let w_out_after = w_out_row_sums(&r);
    let thr_o: Vec<f64> = r.thr_offset_o.iter().copied().collect();
    let mut out = serde_json::json!({
        "pattern": name,
        "trial": trial,
        "sensory_rate_hz_mean": mean(&rates),
        "sensory_spikes": spikes_s,
        "io_layers": [in_l, out_l],
        "layer_sizes": (0..n_layers).map(|l| r.layer_size(l)).collect::<Vec<_>>(),
        "hidden_rate_hz": layer_rates,
        "hidden_active_fraction": layer_active_frac,
        "hidden_silent_fraction": hidden_silent_fraction,
        "hidden_saturated_fraction": hidden_saturated_fraction,
        "output_saturated": output_saturated,
        "nonfinite_steps": nonfinite_steps,
        "v_abs_max": v_abs_max,
        "v_min": v_min,
        "v_max": v_max,
        "hidden_v_above_0_fraction": above0_h.iter().zip(&cells_h).map(|(a, c)| *a as f64 / (*c).max(1) as f64).collect::<Vec<_>>(),
        "output_v_above_0_fraction": above0_o as f64 / cells_o.max(1) as f64,
        "initial_layer_sizes": initial_sizes,
        "newborns": newborns(&r, &initial_sizes),
        "output_rate_hz": out_rates,
        "output_rate_hz_mean": mean(&out_rates),
        "output_active": spikes_o.iter().filter(|&&c| c > 0).count(),
        "i_out_mean": io_mean_acc / n,
        "i_out_max": io_max,
        "i_source_layer_mean": isrc_mean_acc / n,
        "i_source_layer_max": isrc_max,
        "i_hidden_mean": ih_mean_acc.iter().map(|x| x / n).collect::<Vec<_>>(),
        "i_hidden_max": ih_max,
        "thr_offset_hidden_mean": r.thr_offset_h.iter().map(|a| mean(&a.to_vec())).collect::<Vec<_>>(),
        "w_in_row_sum_mean": mean(&r.w_in.rows().into_iter().map(|row| row.iter().map(|w| w.abs()).sum::<f64>()).filter(|s| *s > 0.0).collect::<Vec<_>>()),
        "w_fwd_row_sum_mean": r.w_hh_fwd.iter().map(|m| mean(&m.rows().into_iter().map(|row| row.iter().map(|w| w.abs()).sum::<f64>()).collect::<Vec<_>>())).collect::<Vec<_>>(),
        "v_out_mean": vo_mean_acc / n,
        "v_out_max": vo_max,
        "thr_offset_out_mean": mean(&thr_o),
        "release_factor_mean": rel_acc / n,
        "neuromod": {
            "dopamine": r.neuromod_dopamine,
            "serotonin": r.neuromod_serotonin,
            "noradrenaline": r.neuromod_noradrenaline,
            "acetylcholine": r.neuromod_ach,
        },
        "w_out_row_sum_before": mean(&w_out_before),
        "w_out_row_sum_after": mean(&w_out_after),
        "load_s": load_s,
        "run_s": run_s,
    });
    out["nmda_gate"] = serde_json::json!(format!("{:?}", r.net.aarnn_nmda_gate_model));
    out["nmda_operating_point"] = nmda_probe.report(args.steps);
    Ok(out)
}

/// Mixed input for the adaptation phase: the named patterns in turn, 250 ms
/// each, so homeostasis sees a varied input history rather than one pattern.
const MIXED: [&str; 6] = [
    "uniform",
    "low_half",
    "silence",
    "high_half",
    "sparse_a",
    "sparse_b",
];

fn adapt(src: &Source, args: &Args) -> Result<(String, Vec<serde_json::Value>), String> {
    let mut r = load(
        src,
        args.freeze_plasticity,
        &args.overrides,
        args.nmda_ratios.as_deref(),
    )?;
    let channels = r.net.num_sensory_neurons;
    let dt = r.lif.dt.max(1.0e-6);
    let mut rng = SplitMix(args.seed ^ 0xADA7);
    let block = (250.0 / dt).round().max(1.0) as usize;
    let schedules: Vec<Vec<f64>> = MIXED
        .iter()
        .map(|n| pattern_rates(n, channels, args.rate_hz, args.seed))
        .collect::<Result<_, _>>()?;
    let mut trace = Vec::new();
    let mut win_h: Vec<u64> = Vec::new();
    let mut win_o = 0u64;
    let t0 = std::time::Instant::now();
    for step in 0..args.adapt_steps {
        let rates = &schedules[(step / block) % schedules.len()];
        let s: Vec<i8> = rates
            .iter()
            .map(|hz| {
                let p = (hz * dt / 1000.0).clamp(0.0, 1.0);
                i8::from(p > 0.0 && rng.next_f64() < p)
            })
            .collect();
        r.step(Some(&s));
        if win_h.len() != r.last_spk_h.len() {
            win_h = vec![0; r.last_spk_h.len()];
        }
        for (l, spk) in r.last_spk_h.iter().enumerate() {
            win_h[l] += spk.iter().filter(|&&v| v != 0).count() as u64;
        }
        win_o += r.last_spk_o.iter().filter(|&&v| v != 0).count() as u64;
        if (step + 1) % args.report_every == 0 || step + 1 == args.adapt_steps {
            let secs = args.report_every as f64 * dt / 1000.0;
            let row = serde_json::json!({
                "adapt_step": step + 1,
                "t_ms": r.t_ms,
                "layer_sizes": (0..r.last_spk_h.len()).map(|l| r.layer_size(l)).collect::<Vec<_>>(),
                "hidden_rate_hz": win_h.iter().enumerate().map(|(l, c)| *c as f64 / (r.layer_size(l).max(1) as f64 * secs)).collect::<Vec<_>>(),
                "output_rate_hz_mean": win_o as f64 / (r.net.num_output_neurons.max(1) as f64 * secs),
                "w_out_row_sum": mean(&w_out_row_sums(&r)),
                "w_fwd_row_sum_mean": r.w_hh_fwd.iter().map(|m| mean(&m.rows().into_iter().map(|row| row.iter().map(|w| w.abs()).sum::<f64>()).collect::<Vec<_>>())).collect::<Vec<_>>(),
                "thr_offset_out_mean": mean(&r.thr_offset_o.to_vec()),
                "wall_s": t0.elapsed().as_secs_f64(),
            });
            eprintln!("{}", serde_json::to_string(&row).unwrap_or_default());
            trace.push(row);
            win_h.iter_mut().for_each(|c| *c = 0);
            win_o = 0;
        }
    }
    let snap = serde_json::to_string(&r.snapshot()).map_err(|e| e.to_string())?;
    Ok((snap, trace))
}

/// Cells grown since the import, per hidden layer and per hemisphere
/// (soma x < 0 is the left hemisphere), as in `growth_balance_probe`.
#[cfg(feature = "growth3d")]
fn newborns(r: &Runner, initial: &[usize]) -> serde_json::Value {
    let mut per_layer = Vec::new();
    let (mut left, mut right) = (0usize, 0usize);
    for (layer, nodes) in r.topo.layers.iter().enumerate() {
        let first_new = initial.get(layer).copied().unwrap_or(0);
        let mut n = 0usize;
        for node in nodes.iter().skip(first_new) {
            n += 1;
            if node.x < 0.0 {
                left += 1;
            } else {
                right += 1;
            }
        }
        per_layer.push(n);
    }
    serde_json::json!({ "per_layer": per_layer, "left": left, "right": right })
}

#[cfg(not(feature = "growth3d"))]
fn newborns(_r: &Runner, _initial: &[usize]) -> serde_json::Value {
    serde_json::Value::Null
}

fn l1_distance(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (x - y).abs()).sum::<f64>()
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let mut adapt_trace = Vec::new();
    let file = Source::File(args.snapshot.clone());
    let src = if args.adapt_steps > 0 {
        match adapt(&file, &args) {
            Ok((snap, trace)) => {
                adapt_trace = trace;
                Source::Raw(snap)
            }
            Err(e) => {
                eprintln!("adaptation: {e}");
                std::process::exit(2);
            }
        }
    } else {
        file
    };
    let mut results = Vec::new();
    for name in &args.patterns {
        for trial in 0..args.trials {
            match run_pattern(&src, &args, name, trial) {
                Ok(v) => {
                    println!("{}", serde_json::to_string(&v).unwrap_or_default());
                    results.push(v);
                }
                Err(e) => {
                    eprintln!("pattern {name}: {e}");
                    std::process::exit(2);
                }
            }
        }
    }
    let rate_vec = |v: &serde_json::Value| -> Vec<f64> {
        v["output_rate_hz"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default()
    };
    // Per pattern: trial-mean output rate vector, and the mean L1 distance
    // between its trials (the noise baseline for the distances below).
    let mut vecs: Vec<(String, Vec<f64>)> = Vec::new();
    let mut noise = Vec::new();
    for name in &args.patterns {
        let trials: Vec<Vec<f64>> = results
            .iter()
            .filter(|v| v["pattern"] == name.as_str())
            .map(rate_vec)
            .collect();
        let n = trials.first().map(Vec::len).unwrap_or(0);
        let mean_vec: Vec<f64> = (0..n)
            .map(|k| trials.iter().map(|t| t[k]).sum::<f64>() / trials.len() as f64)
            .collect();
        let mut within = Vec::new();
        for i in 0..trials.len() {
            for j in (i + 1)..trials.len() {
                within.push(l1_distance(&trials[i], &trials[j]));
            }
        }
        noise.push(serde_json::json!({
            "pattern": name,
            "output_rate_hz_mean": mean(&mean_vec),
            "trial_l1_hz_mean": mean(&within),
        }));
        if name != "silence" {
            vecs.push((name.clone(), mean_vec));
        }
    }
    // Responsiveness: pairwise L1 distance between the trial-mean output
    // rate vectors of the driven patterns, relative to their mean rate.
    let mut pairs = Vec::new();
    for i in 0..vecs.len() {
        for j in (i + 1)..vecs.len() {
            let d = l1_distance(&vecs[i].1, &vecs[j].1);
            let scale = (vecs[i].1.iter().sum::<f64>() + vecs[j].1.iter().sum::<f64>()) / 2.0;
            pairs.push(serde_json::json!({
                "a": vecs[i].0, "b": vecs[j].0,
                "l1_hz": d,
                "relative": if scale > 0.0 { d / scale } else { 0.0 },
            }));
        }
    }
    let summary = serde_json::json!({
        "snapshot": args.snapshot.display().to_string(),
        "steps": args.steps,
        "warmup": args.warmup,
        "rate_hz": args.rate_hz,
        "seed": args.seed,
        "freeze_plasticity": args.freeze_plasticity,
        "overrides": args.overrides.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
        "nmda_migration": aarnn_rust::aarnn::nmda_retune::legacy_nmda_migration_enabled(),
        "nmda_ratios_file": args.nmda_ratios.as_ref().map(|p| p.display().to_string()),
        "adapt_steps": args.adapt_steps,
        "adapt_trace": adapt_trace,
        "patterns": results,
        "responsiveness": pairs,
        "per_pattern": noise,
    });
    println!(
        "{}",
        serde_json::to_string(&serde_json::json!({
            "responsiveness": summary["responsiveness"],
            "per_pattern": summary["per_pattern"],
        }))
        .unwrap_or_default()
    );
    if let Some(path) = &args.json {
        if let Err(e) = std::fs::write(
            path,
            serde_json::to_string_pretty(&summary).unwrap_or_default(),
        ) {
            eprintln!("failed to write {}: {e}", path.display());
            std::process::exit(2);
        }
    }
}
