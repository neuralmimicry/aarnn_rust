// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Firing-rate probe of an imported fly connectome network (biomimetic Drosophila plan,
//! M5 calibration): open loop, the network is driven by a recorded drosophila_senses_v1
//! trace (`fly_pair_brains`' `<fly>_sensors.jsonl`) or by the encoder's floor alone, and
//! the mean rate of every cell class is reported for one or more synaptic scales.
//!
//! A scale multiplies every imported chemical synapse (`w_in`, `w_hh_*`, `w_out`) and
//! every electrical one (`w_gap`): the same as importing with `[dynamics] scale` times
//! that factor. `--input-scale K` multiplies the sensory afferent synapses (`w_in`) by a
//! further K, to test how strong first-order sensory synapses must be. Nothing is removed;
//! the neuron, synapse and neuromodulator kernels run as the network sets them.
//!
//! ```text
//! cargo run --release --features growth3d,morpho --example fly_rate_probe -- \
//!   --network network_drosophila_banc_bio.json --sensors female_sensors.jsonl \
//!   --scales 1,0.5,0.25 --seconds 0.5 --out rates.json
//! ```
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{Runner, Snapshot, decode_snapshot_with_profile_backfill};
use aarnn_rust::sim::{Learning, NeuronModel};
use serde::Deserialize;

struct Args {
    network: PathBuf,
    sensors: Option<PathBuf>,
    scales: Vec<f64>,
    /// Extra factor on the sensory afferent synapses (`w_in`) only, on top of each scale.
    input_scale: f64,
    seconds: f64,
    skip_seconds: f64,
    seed: u64,
    out: PathBuf,
    floor: bool,
    /// `field=value` overrides of every neuron type's and the network's `aarnn_bio`.
    bio_set: Vec<(String, serde_json::Value)>,
    /// Print the imported synaptic totals and exit.
    stats_only: bool,
    /// `field=value` overrides of the network configuration.
    net_set: Vec<(String, serde_json::Value)>,
    /// Print each hidden bio-parameter set in use and the first steps' membrane state.
    diag: bool,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        network: PathBuf::new(),
        sensors: None,
        scales: vec![1.0],
        input_scale: 1.0,
        seconds: 0.5,
        skip_seconds: 0.0,
        seed: 7,
        out: PathBuf::from("rates.json"),
        floor: true,
        bio_set: Vec::new(),
        diag: false,
        net_set: Vec::new(),
        stats_only: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--network" => a.network = v()?.into(),
            "--sensors" => a.sensors = Some(v()?.into()),
            "--scales" => {
                a.scales = v()?
                    .split(',')
                    .map(|s| s.trim().parse::<f64>().map_err(|_| format!("scale {s}")))
                    .collect::<Result<_, _>>()?
            }
            "--input-scale" => a.input_scale = v()?.parse().map_err(|_| "input-scale")?,
            "--seconds" => a.seconds = v()?.parse().map_err(|_| "seconds")?,
            "--skip-seconds" => a.skip_seconds = v()?.parse().map_err(|_| "skip-seconds")?,
            "--seed" => a.seed = v()?.parse().map_err(|_| "seed")?,
            "--out" => a.out = v()?.into(),
            "--no-floor" => a.floor = false,
            "--diag" => a.diag = true,
            "--stats-only" => a.stats_only = true,
            "--net" => {
                let kv = v()?;
                let (k, val) = kv
                    .split_once('=')
                    .ok_or(format!("--net {kv}: field=value"))?;
                let val = serde_json::from_str(val)
                    .unwrap_or_else(|_| serde_json::Value::String(val.to_string()));
                a.net_set.push((k.to_string(), val));
            }
            "--bio" => {
                let kv = v()?;
                let (k, val) = kv
                    .split_once('=')
                    .ok_or(format!("--bio {kv}: field=value"))?;
                let val = serde_json::from_str(val)
                    .unwrap_or_else(|_| serde_json::Value::String(val.to_string()));
                a.bio_set.push((k.to_string(), val));
            }
            o => return Err(format!("unknown argument {o}")),
        }
    }
    if a.network.as_os_str().is_empty() {
        return Err("--network is required".into());
    }
    Ok(a)
}

#[derive(Deserialize, Default)]
struct LabelsOnly {
    #[serde(default)]
    connectome_labels: Option<Labels>,
}

#[derive(Deserialize, Default)]
struct Labels {
    #[serde(default)]
    hidden_nodes: Vec<String>,
    #[serde(default)]
    output_nodes: Vec<String>,
}

/// Hidden class from a bio label `class:type:side:id`.
fn hidden_class(label: &str) -> String {
    label.split(':').next().unwrap_or("unlabelled").to_string()
}

/// Motor group of an MN label `MN:type:side:id` (BANC and male CNS type names).
fn mn_group(label: &str) -> &'static str {
    let t = label.split(':').nth(1).unwrap_or("").to_ascii_lowercase();
    let has = |k: &str| t.contains(k);
    if has("dlm") || has("dvm") {
        "wing_power"
    } else if has("tergotr") || t == "ttmn" || t.starts_with("sttm") {
        "jump_ttm"
    } else if t.starts_with("b1")
        || t.starts_with("b2")
        || t.starts_with("b3")
        || t.starts_with("i1")
        || t.starts_with("i2")
        || t.starts_with("iii")
        || t.starts_with("hg")
        || t.starts_with("ps1")
        || t.starts_with("tp")
        || has("pleural_promotor")
        || has("pleural-promotor")
    {
        "wing_steering_tension"
    } else if has("effabg") || has("mnad") || has("abd") {
        "abdomen"
    } else if has("cvn") || has("neck") || has("cervical") {
        "neck"
    } else if has("pharyn")
        || has("rostr")
        || has("labell")
        || has("haust")
        || has("cibar")
        || t.starts_with("mn1")
        || t.starts_with("mn2")
        || t.starts_with("mn3")
        || t.starts_with("mn4")
        || t.starts_with("mn5")
        || t.starts_with("mn6")
        || t.starts_with("mn7")
        || t.starts_with("mn8")
        || t.starts_with("mn9")
        || t.starts_with("mn10")
        || t.starts_with("mn11")
        || t.starts_with("mn12")
        || t.starts_with("mn13")
    {
        "proboscis"
    } else if has("flexor")
        || has("extensor")
        || has("reductor")
        || has("depressor")
        || has("levator")
        || has("ltm")
        || has("tendon")
        || has("rotator")
        || has("promotor")
        || has("remotor")
        || has("sternotr")
        || has("adductor")
        || has("abductor")
    {
        "leg"
    } else {
        "other"
    }
}

fn load_trace(path: &PathBuf, n_s: usize) -> Result<Vec<Vec<u8>>, String> {
    // v1 rows are dense (`sensors`); v2 rows list the inputs that fired (`spikes`) and the
    // graded levels in the header's `graded_channels` order (`levels`)
    #[derive(Deserialize)]
    struct Row {
        sensors: Option<Vec<u8>>,
        spikes: Option<Vec<usize>>,
        levels: Option<Vec<u8>>,
        graded_channels: Option<Vec<usize>>,
    }
    let f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut frames = Vec::new();
    let mut graded: Vec<usize> = Vec::new();
    for line in BufReader::new(f).lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(row) = serde_json::from_str::<Row>(&line) else {
            continue;
        };
        if let Some(g) = row.graded_channels {
            graded = g;
        }
        if let Some(mut s) = row.sensors {
            s.resize(n_s, 0);
            frames.push(s);
        } else if let Some(spikes) = row.spikes {
            let mut s = vec![0u8; n_s];
            for i in spikes.into_iter().filter(|&i| i < n_s) {
                s[i] = 1;
            }
            for (&i, l) in graded.iter().zip(row.levels.unwrap_or_default()) {
                if i < n_s {
                    s[i] = l;
                }
            }
            frames.push(s);
        }
    }
    Ok(frames)
}

#[derive(Default)]
struct Tally {
    cells: usize,
    spikes: u64,
    silent: usize,
    above_50hz: usize,
}

fn rate_report(
    tally: &BTreeMap<String, Tally>,
    seconds: f64,
) -> serde_json::Map<String, serde_json::Value> {
    tally
        .iter()
        .map(|(k, t)| {
            let hz = if t.cells > 0 {
                t.spikes as f64 / t.cells as f64 / seconds
            } else {
                0.0
            };
            (
                k.clone(),
                serde_json::json!({
                    "cells": t.cells,
                    "mean_hz": (hz * 100.0).round() / 100.0,
                    "silent_fraction": if t.cells > 0 { t.silent as f64 / t.cells as f64 } else { 0.0 },
                    "above_50hz_fraction": if t.cells > 0 { t.above_50hz as f64 / t.cells as f64 } else { 0.0 },
                }),
            )
        })
        .collect()
}

fn scale_matrix(m: &mut aarnn_rust::runner::Matrix2, s: f64) {
    for w in m.data.iter_mut() {
        *w *= s;
    }
}

/// Applies `field=value` overrides to one bio parameter set.
fn set_bio(
    bio: &mut aarnn_rust::config::AarnnBioParams,
    set: &[(String, serde_json::Value)],
) -> Result<(), String> {
    if set.is_empty() {
        return Ok(());
    }
    let mut v = serde_json::to_value(&*bio).map_err(|e| e.to_string())?;
    for (k, val) in set {
        let obj = v.as_object_mut().ok_or("bio params are not an object")?;
        if !obj.contains_key(k) {
            return Err(format!("no bio field {k}"));
        }
        obj.insert(k.clone(), val.clone());
    }
    *bio = serde_json::from_value(v).map_err(|e| e.to_string())?;
    Ok(())
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let t0 = Instant::now();
    let raw =
        std::fs::read_to_string(&a.network).map_err(|e| format!("{}: {e}", a.network.display()))?;
    let labels: Labels = serde_json::from_str::<LabelsOnly>(&raw)
        .map_err(|e| format!("labels: {e}"))?
        .connectome_labels
        .unwrap_or_default();
    let mut base: Snapshot =
        decode_snapshot_with_profile_backfill(&raw).map_err(|e| e.to_string())?;
    drop(raw);
    if !a.net_set.is_empty() {
        let mut v = serde_json::to_value(&base.net).map_err(|e| e.to_string())?;
        for (k, val) in &a.net_set {
            let obj = v.as_object_mut().ok_or("net is not an object")?;
            if !obj.contains_key(k) {
                return Err(format!("no network field {k}"));
            }
            obj.insert(k.clone(), val.clone());
        }
        base.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    if a.diag {
        let v = serde_json::to_value(&base.net).map_err(|e| e.to_string())?;
        for k in [
            "aarnn_synaptic_energy_randomness",
            "aarnn_ambient_energy_level",
            "aarnn_resonance_gain",
            "perceptual_loop_enabled",
            "theta_rhythm_enabled",
            "p_release_default",
            "aarnn_neuromod_dopamine_signal",
        ] {
            eprintln!("[diag] net.{k} = {}", v.get(k).cloned().unwrap_or_default());
        }
    }
    set_bio(&mut base.net.aarnn_bio, &a.bio_set)?;
    for t in base.net.neuron_types.iter_mut() {
        set_bio(&mut t.bio_params, &a.bio_set)?;
    }
    eprintln!(
        "[probe] decoded {} in {:.1} s ({} hidden labels, {} output labels)",
        a.network.display(),
        t0.elapsed().as_secs_f64(),
        labels.hidden_nodes.len(),
        labels.output_nodes.len()
    );
    {
        // summed |w| per postsynaptic cell, by matrix (rows are postsynaptic)
        let row_stats = |m: &aarnn_rust::runner::Matrix2| {
            let (mut exc, mut inh) = (0.0f64, 0.0f64);
            for w in &m.data {
                if *w > 0.0 {
                    exc += *w;
                } else {
                    inh -= *w;
                }
            }
            let rows = m.rows.max(1) as f64;
            serde_json::json!({"rows": m.rows, "cols": m.cols,
                "exc_per_row": exc / rows, "inh_per_row": inh / rows,
                "nonzero": m.data.iter().filter(|w| **w != 0.0).count()})
        };
        let stats = serde_json::json!({
            "w_in": row_stats(&base.w_in),
            "w_hh_rec": base.w_hh_rec.iter().map(row_stats).collect::<Vec<_>>(),
            "w_out": row_stats(&base.w_out),
        });
        eprintln!("[probe] synaptic totals {stats}");
        if a.stats_only {
            return Ok(());
        }
    }
    let n_s = base.net.num_sensory_neurons;
    let trace = match a.sensors.as_ref() {
        Some(p) => load_trace(p, n_s)?,
        None => Vec::new(),
    };
    let frames = (a.seconds * 500.0).round() as usize;
    let skip = (a.skip_seconds * 500.0).round() as usize;
    let mut results = Vec::new();
    for &scale in &a.scales {
        let t1 = Instant::now();
        let mut snap = base.clone();
        scale_matrix(&mut snap.w_in, scale * a.input_scale);
        scale_matrix(&mut snap.w_out, scale);
        for m in snap
            .w_hh_rec
            .iter_mut()
            .chain(snap.w_hh_fwd.iter_mut())
            .chain(snap.w_hh_bwd.iter_mut())
            .chain(snap.w_gap.iter_mut())
        {
            scale_matrix(m, scale);
        }
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        runner.import_snapshot(snap).map_err(|e| e.to_string())?;
        runner.set_dt(1.0);
        let import_s = t1.elapsed().as_secs_f64();
        let n_o = runner.last_spk_o.len().max(runner.net.num_output_neurons);
        let n_h0: usize = runner.v_h.iter().map(|v| v.len()).sum();
        let pass_through = matches!(
            runner.net.spike_io.input_strategy,
            aarnn_rust::spike_io::profiles::SpikeInputEncodingStrategy::Threshold
        );
        if a.diag {
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for b in runner.bio_h.iter().flatten() {
                *kinds
                    .entry(serde_json::to_string(b).unwrap_or_default())
                    .or_default() += 1;
            }
            for (k, n) in &kinds {
                eprintln!("[diag] {n} hidden cells use bio {k}");
            }
            eprintln!(
                "[diag] net.aarnn_bio {}",
                serde_json::to_string(&runner.net.aarnn_bio).unwrap_or_default()
            );
            eprintln!(
                "[diag] depth {} neuron_model {:?} dt {}",
                runner.net.aarnn_layer_depth, runner.neuron_model, runner.lif.dt
            );
        }
        let mut rng = fastrand::Rng::with_seed(a.seed);
        let mut phase = vec![0.0f64; n_s];
        let mut hid_counts: Vec<u64> = vec![0; n_h0];
        let mut out_counts: Vec<u64> = vec![0; n_o];
        let mut in_total = 0u64;
        let mut levels = Vec::new();
        let zero = vec![0i8; n_s];
        let t2 = Instant::now();
        for k in 0..frames {
            let senses = trace.get(skip + k).map(|v| v.as_slice());
            let mut input = vec![0i8; n_s];
            for (i, x) in input.iter_mut().enumerate() {
                let v = senses.and_then(|s| s.get(i)).copied().unwrap_or(0);
                phase[i] += if v != 0 { 1.0 } else { 0.0 };
                if phase[i] >= 1.0 {
                    phase[i] -= 1.0;
                    *x = 1;
                }
            }
            if a.floor && !pass_through {
                let silent = input.iter().all(|x| *x == 0);
                let floor = if silent { 0.08 } else { 0.01 };
                for x in input.iter_mut() {
                    if *x == 0 && rng.f64() < floor {
                        *x = 1;
                    }
                }
            }
            in_total += input.iter().filter(|x| **x != 0).count() as u64;
            for sub in 0..2 {
                let s = runner.step_sync(1.0, Some(if sub == 0 { &input } else { &zero }));
                let mut base_index = 0;
                for layer in &s.spk_h {
                    for (j, x) in layer.iter().enumerate() {
                        if *x != 0 {
                            let idx = base_index + j;
                            if idx >= hid_counts.len() {
                                hid_counts.resize(idx + 1, 0);
                            }
                            hid_counts[idx] += 1;
                        }
                    }
                    base_index += layer.len();
                }
                for (o, x) in s.spk_o.iter().enumerate() {
                    if *x != 0 && o < out_counts.len() {
                        out_counts[o] += 1;
                    }
                }
            }
            if a.diag && k < 12 {
                let v = &runner.v_h[0];
                let n = v.len().max(1) as f64;
                let mean = |x: &ndarray::Array1<f64>| x.iter().sum::<f64>() / n;
                let i = runner
                    .last_i_h0
                    .as_ref()
                    .map(|x| (mean(x), x.iter().cloned().fold(f64::MIN, f64::max)))
                    .unwrap_or((0.0, 0.0));
                let u = runner.u_h.as_ref().map(|u| mean(&u[0])).unwrap_or(0.0);
                eprintln!(
                    "[diag] frame {k}: v mean {:.2} min {:.2} max {:.2} | u mean {:.2} | raw i_h0 mean {:.3} max {:.3} | thr_offset mean {:.3} | rate_ema mean {:.4} | spikes so far {}",
                    mean(v),
                    v.iter().cloned().fold(f64::MAX, f64::min),
                    v.iter().cloned().fold(f64::MIN, f64::max),
                    u,
                    i.0,
                    i.1,
                    mean(&runner.thr_offset_h[0]),
                    mean(&runner.rate_ema_h[0]),
                    hid_counts.iter().sum::<u64>()
                );
            }
            if k % 50 == 49 {
                let l = runner.neuromod_levels();
                levels.push(serde_json::json!({
                    "t_s": (k + 1) as f64 * 0.002,
                    "da": (l.dopamine * 1000.0).round() / 1000.0,
                    "5ht": (l.serotonin * 1000.0).round() / 1000.0,
                    "na": (l.noradrenaline * 1000.0).round() / 1000.0,
                }));
            }
        }
        let sim_s = frames as f64 * 0.002;
        let step_wall = t2.elapsed().as_secs_f64();
        let mut hidden: BTreeMap<String, Tally> = BTreeMap::new();
        for (j, &c) in hid_counts.iter().enumerate() {
            let class = labels
                .hidden_nodes
                .get(j)
                .map(|l| hidden_class(l))
                .unwrap_or_else(|| "grown_or_unlabelled".to_string());
            for key in [class, "all".to_string()] {
                let t = hidden.entry(key).or_default();
                t.cells += 1;
                t.spikes += c;
                if c == 0 {
                    t.silent += 1;
                }
                if c as f64 / sim_s > 50.0 {
                    t.above_50hz += 1;
                }
            }
        }
        let mut outputs: BTreeMap<String, Tally> = BTreeMap::new();
        for (o, &c) in out_counts.iter().enumerate() {
            let group = labels
                .output_nodes
                .get(o)
                .map(|l| mn_group(l))
                .unwrap_or("unlabelled");
            for key in [group.to_string(), "all".to_string()] {
                let t = outputs.entry(key).or_default();
                t.cells += 1;
                t.spikes += c;
                if c == 0 {
                    t.silent += 1;
                }
                if c as f64 / sim_s > 50.0 {
                    t.above_50hz += 1;
                }
            }
        }
        // per MN type: (group, cells, spikes)
        let mut by_type: BTreeMap<String, (&'static str, usize, u64)> = BTreeMap::new();
        for (o, &c) in out_counts.iter().enumerate() {
            let label = labels.output_nodes.get(o).map(String::as_str).unwrap_or("");
            let t = label.split(':').nth(1).unwrap_or("unlabelled").to_string();
            let e = by_type.entry(t).or_insert((mn_group(label), 0, 0));
            e.1 += 1;
            e.2 += c;
        }
        let mut types: Vec<(String, &'static str, usize, f64)> = by_type
            .into_iter()
            .map(|(t, (g, n, c))| (t, g, n, c as f64 / n.max(1) as f64 / sim_s))
            .collect();
        types.sort_by(|a, b| b.3.total_cmp(&a.3));
        let row = |(t, _, n, hz): &(String, &'static str, usize, f64)| {
            serde_json::json!([t, n, (hz * 100.0).round() / 100.0])
        };
        // the 25 fastest MN types, and every proboscis MN type (MN9 extends the proboscis)
        let mn_types: Vec<serde_json::Value> = types.iter().take(25).map(row).collect();
        let mn_types_proboscis: Vec<serde_json::Value> = types
            .iter()
            .filter(|(_, g, _, _)| *g == "proboscis")
            .map(row)
            .collect();
        let r = serde_json::json!({
            "mn_types_top": mn_types,
            "mn_types_proboscis": mn_types_proboscis,
            "scale": scale,
            "input_scale": a.input_scale,
            "effective_import_scale_if_0_05": 0.05 * scale,
            "sim_s": sim_s,
            "import_s": import_s,
            "step_wall_s": step_wall,
            "sensory_spikes_in_hz_per_input": in_total as f64 / n_s.max(1) as f64 / sim_s,
            "hidden_cells_end": runner.v_h.iter().map(|v| v.len()).sum::<usize>(),
            "hidden": rate_report(&hidden, sim_s),
            "outputs": rate_report(&outputs, sim_s),
            "neuromod": levels,
        });
        eprintln!("[probe] {r}");
        results.push(r);
        drop(runner);
        std::fs::write(
            &a.out,
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "aarnn-fly-rate-probe-v1",
                "network": a.network,
                "sensors": a.sensors,
                "skip_seconds": a.skip_seconds,
                "floor": a.floor,
                "net_set": a.net_set.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<serde_json::Map<_, _>>(),
                "bio_set": a.bio_set.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<serde_json::Map<_, _>>(),
                "results": results,
            }))
            .map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(())
}
