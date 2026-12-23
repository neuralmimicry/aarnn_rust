// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Plasticity-bound probe of an imported connectome network: run it open loop with
//! long-term plasticity on and report, at each checkpoint, how far its synapses moved
//! from the imported (connectome) efficacies, by matrix, plus firing rates by cell class
//! and the changes made at each dopamine-gated site.
//!
//! The D54 measurement behind the fly configs' `plasticity_enabled = false` is this probe
//! with `--mode global`: the runtime's global clamp ratcheted the BANC network's strong
//! recurrent connections down (84,767 -> 6,569 entries above 1.0 in 900 steps).
//! `--mode per_edge` bounds each synapse relative to its own imported efficacy.
//!
//! ```text
//! cargo run --release --features growth3d,morpho --example plasticity_bound_probe -- \
//!   --network network_drosophila_banc_bio.json --mode per_edge --steps 900,9000 \
//!   [--sensors female_sensors.jsonl] [--sites mb] [--sites-only] [--net field=value] \
//!   --out bound.json
//! ```
//!
//! Drive: as `fly_rate_probe`, 2 ms frames of two 1 ms steps, the recorded sensor trace
//! (if given) on the first step and the encoder's floor (8 % per channel when the trace
//! is silent, 1 % otherwise). `--rate-hz R` instead drives every sensory channel with
//! `runner_step_bench`'s deterministic Bernoulli input at R Hz (the D54 measurement
//! used 20 Hz).
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{DopamineGatedSite, LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{
    Runner, Snapshot, decode_snapshot_with_profile_backfill, resolve_dopamine_gated_sites,
};
use aarnn_rust::sim::{Learning, NeuronModel};
use ndarray::Array2;
use serde::Deserialize;

struct Args {
    network: PathBuf,
    sensors: Option<PathBuf>,
    mode: String,
    steps: Vec<usize>,
    sites: Option<String>,
    sites_only: bool,
    seed: u64,
    rate_hz: f64,
    out: PathBuf,
    net_set: Vec<(String, serde_json::Value)>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        network: PathBuf::new(),
        sensors: None,
        mode: "per_edge".into(),
        steps: vec![900, 9000],
        sites: None,
        sites_only: false,
        seed: 7,
        rate_hz: 0.0,
        out: PathBuf::from("plasticity_bound.json"),
        net_set: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--network" => a.network = v()?.into(),
            "--sensors" => a.sensors = Some(v()?.into()),
            "--mode" => a.mode = v()?,
            "--steps" => {
                a.steps = v()?
                    .split(',')
                    .map(|s| s.trim().parse::<usize>().map_err(|_| format!("steps {s}")))
                    .collect::<Result<_, _>>()?;
                a.steps.sort_unstable();
            }
            "--sites" => a.sites = Some(v()?),
            "--sites-only" => a.sites_only = true,
            "--seed" => a.seed = v()?.parse().map_err(|_| "seed")?,
            "--rate-hz" => a.rate_hz = v()?.parse().map_err(|_| "rate-hz")?,
            "--out" => a.out = v()?.into(),
            "--net" => {
                let kv = v()?;
                let (k, val) = kv
                    .split_once('=')
                    .ok_or(format!("--net {kv}: field=value"))?;
                let val = serde_json::from_str(val)
                    .unwrap_or_else(|_| serde_json::Value::String(val.to_string()));
                a.net_set.push((k.to_string(), val));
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
    hidden_layer_sizes: Vec<usize>,
}

/// A `drosophila_senses_v1` trace (`fly_pair_brains`' `<fly>_sensors.jsonl`), as
/// `fly_rate_probe` reads it.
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

/// `runner_step_bench`'s generator, so `--rate-hz` draws the same input.
struct SplitMix(u64);

impl SplitMix {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// The imported synapses of one serialised matrix: (row, col, w0).
fn sparse(m: &aarnn_rust::runner::Matrix2) -> Vec<(u32, u32, f64)> {
    let cols = m.cols.max(1);
    m.data
        .iter()
        .enumerate()
        .filter(|(_, w)| **w != 0.0)
        .map(|(i, w)| ((i / cols) as u32, (i % cols) as u32, *w))
        .collect()
}

fn quantiles(mut v: Vec<f64>) -> serde_json::Value {
    if v.is_empty() {
        return serde_json::Value::Null;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    serde_json::json!({"p01": q(0.01), "p10": q(0.10), "p50": q(0.5), "p90": q(0.9), "p99": q(0.99)})
}

/// How far a matrix moved from its imported synapses.
fn drift(name: &str, m: &Array2<f64>, w0: &[(u32, u32, f64)]) -> serde_json::Value {
    let (rows, cols) = m.dim();
    let mut ratio = Vec::with_capacity(w0.len());
    let mut strong_ratio = Vec::new();
    let (mut flips, mut silenced, mut strong, mut strong_still, mut sum0, mut sum) =
        (0usize, 0usize, 0usize, 0usize, 0.0, 0.0);
    for &(r, c, w) in w0 {
        let (r, c) = (r as usize, c as usize);
        if r >= rows || c >= cols {
            continue;
        }
        let now = m[(r, c)];
        sum0 += w.abs();
        sum += now.abs();
        if now == 0.0 {
            silenced += 1;
        } else if now.is_sign_negative() != w.is_sign_negative() {
            flips += 1;
        }
        let rr = now.abs() / w.abs();
        ratio.push(rr);
        if w.abs() > 1.0 {
            strong += 1;
            strong_still += usize::from(now.abs() > 1.0);
            strong_ratio.push(rr);
        }
    }
    let nonzero = m.iter().filter(|w| **w != 0.0).count();
    let above_1 = m.iter().filter(|w| w.abs() > 1.0).count();
    serde_json::json!({
        "matrix": name,
        "nonzero": nonzero,
        "above_1": above_1,
        "imported": w0.len(),
        "imported_above_1": strong,
        "imported_above_1_still_above_1": strong_still,
        "sign_flips": flips,
        "zeroed": silenced,
        "sum_abs_ratio": if sum0 > 0.0 { sum / sum0 } else { 0.0 },
        "ratio_to_imported": quantiles(ratio),
        "ratio_to_imported_strong": quantiles(strong_ratio),
    })
}

fn mushroom_body_site() -> DopamineGatedSite {
    DopamineGatedSite {
        name: "mushroom body KC->MBON".into(),
        pre_types: vec!["KC".into()],
        post_types: vec!["MBON".into()],
        modulator_types: vec!["PAM".into(), "PPL1".into(), "PPL2".into()],
        ..Default::default()
    }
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
    let mut snap: Snapshot =
        decode_snapshot_with_profile_backfill(&raw).map_err(|e| e.to_string())?;
    drop(raw);
    snap.net.aarnn_plasticity_enabled = true;
    snap.net.aarnn_plasticity_bound.mode = a.mode.clone();
    if let Some(s) = a.sites.as_deref() {
        match s {
            "mb" => snap.net.aarnn_dopamine_gated_sites = vec![mushroom_body_site()],
            "mbon-inputs" => {
                // Engineering check where the network has no Kenyon cells: every
                // input onto an MBON, gated by its dopaminergic inputs. Not a
                // biological claim (only KC->MBON synapses are known to be gated).
                let mut site = mushroom_body_site();
                site.name = "every input onto an MBON (engineering check)".into();
                site.pre_types = vec!["*".into()];
                snap.net.aarnn_dopamine_gated_sites = vec![site];
            }
            o => return Err(format!("unknown --sites {o} (mb, mbon-inputs)")),
        }
        snap.net.aarnn_plasticity_sites_only = a.sites_only;
    }
    if !a.net_set.is_empty() {
        let mut v = serde_json::to_value(&snap.net).map_err(|e| e.to_string())?;
        for (k, val) in &a.net_set {
            let obj = v.as_object_mut().ok_or("net is not an object")?;
            if !obj.contains_key(k) {
                return Err(format!("no network field {k}"));
            }
            obj.insert(k.clone(), val.clone());
        }
        snap.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    if !snap.net.aarnn_dopamine_gated_sites.is_empty() {
        let sizes = if labels.hidden_layer_sizes.is_empty() {
            vec![labels.hidden_nodes.len()]
        } else {
            labels.hidden_layer_sizes.clone()
        };
        let value = serde_json::json!({
            "hidden_nodes": labels.hidden_nodes,
            "hidden_layer_sizes": sizes,
        });
        let counts = resolve_dopamine_gated_sites(&mut snap.net, &value);
        eprintln!("[probe] sites {counts:?}");
    }
    let w0_in = sparse(&snap.w_in);
    let w0_rec: Vec<_> = snap.w_hh_rec.iter().map(sparse).collect();
    // The recurrent synapses of the first dopamine-gated site (pre -> post
    // cell types) and the rest, so a checkpoint shows where learning went.
    let (site_w0, rest_w0): (Vec<_>, Vec<_>) = match snap.net.aarnn_dopamine_gated_sites.first() {
        Some(site) => w0_rec
            .first()
            .map(|w0| {
                w0.iter().partition(|&&(r, c, _)| {
                    site.is_post(0, r as usize) && site.is_pre(0, c as usize)
                })
            })
            .unwrap_or_default(),
        None => (Vec::new(), Vec::new()),
    };
    let w0_out = sparse(&snap.w_out);
    let hidden_region: Vec<String> = labels
        .hidden_nodes
        .iter()
        .map(|l| l.split(':').next().unwrap_or("unlabelled").to_string())
        .collect();
    let hidden_type: Vec<String> = labels
        .hidden_nodes
        .iter()
        .map(|l| l.split(':').nth(1).unwrap_or("").to_string())
        .collect();

    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner.import_snapshot(snap).map_err(|e| e.to_string())?;
    runner.set_dt(1.0);
    fastrand::seed(a.seed);
    runner.rng = fastrand::Rng::with_seed(a.seed);
    let mut bernoulli = SplitMix(a.seed ^ 0xC0FFEE);
    let refs = runner
        .plastic_refs
        .as_ref()
        .map(|r| serde_json::json!({"entries": r.entries(), "heap_bytes": r.heap_bytes()}));
    eprintln!(
        "[probe] loaded {} in {:.1} s, mode {}, references {refs:?}",
        a.network.display(),
        t0.elapsed().as_secs_f64(),
        runner.net.aarnn_plasticity_bound.mode
    );
    let n_s = runner.net.num_sensory_neurons;
    let trace = match a.sensors.as_ref() {
        Some(p) => load_trace(p, n_s)?,
        None => Vec::new(),
    };
    let pass_through = matches!(
        runner.net.spike_io.input_strategy,
        aarnn_rust::spike_io::profiles::SpikeInputEncodingStrategy::Threshold
    );
    let mut rng = fastrand::Rng::with_seed(a.seed);
    let zero = vec![0i8; n_s];
    let mut phase = vec![0.0f64; n_s];
    let mut checkpoints = Vec::new();
    let initial = serde_json::json!({
        "step": 0,
        "w_in": drift("w_in", &runner.w_in, &w0_in),
        "w_hh_rec": runner.w_hh_rec.iter().zip(&w0_rec).enumerate()
            .map(|(l, (m, w0))| drift(&format!("w_hh_rec[{l}]"), m, w0)).collect::<Vec<_>>(),
        "w_out": drift("w_out", &runner.w_out, &w0_out),
    });
    eprintln!("[probe] step 0: {initial}");
    checkpoints.push(initial);
    let mut step = 0usize;
    let mut window_steps = 0usize;
    let n_h: usize = runner.v_h.iter().map(|v| v.len()).sum();
    let mut hid_counts = vec![0u64; n_h];
    let mut out_counts = vec![0u64; runner.net.num_output_neurons];
    let t1 = Instant::now();
    let last = *a.steps.last().unwrap_or(&0);
    let mut frame = 0usize;
    while step < last {
        let senses = trace.get(frame).map(|v| v.as_slice());
        frame += 1;
        let mut input = vec![0i8; n_s];
        for (i, x) in input.iter_mut().enumerate() {
            let v = senses.and_then(|s| s.get(i)).copied().unwrap_or(0);
            phase[i] += if v != 0 { 1.0 } else { 0.0 };
            if phase[i] >= 1.0 {
                phase[i] -= 1.0;
                *x = 1;
            }
        }
        if !pass_through {
            let silent = input.iter().all(|x| *x == 0);
            let floor = if silent { 0.08 } else { 0.01 };
            for x in input.iter_mut() {
                if *x == 0 && rng.f64() < floor {
                    *x = 1;
                }
            }
        }
        for sub in 0..2 {
            let drive: Vec<i8>;
            let s_in: &[i8] = if a.rate_hz > 0.0 {
                let p = (a.rate_hz * runner.lif.dt / 1000.0).clamp(0.0, 1.0);
                drive = (0..n_s)
                    .map(|_| i8::from(bernoulli.next_f64() < p))
                    .collect();
                &drive
            } else if sub == 0 {
                &input
            } else {
                &zero
            };
            let s = runner.step_sync(1.0, Some(s_in));
            step += 1;
            window_steps += 1;
            let mut base = 0;
            for layer in &s.spk_h {
                for (j, x) in layer.iter().enumerate() {
                    if *x != 0 && base + j < hid_counts.len() {
                        hid_counts[base + j] += 1;
                    }
                }
                base += layer.len();
            }
            for (o, x) in s.spk_o.iter().enumerate() {
                if *x != 0 && o < out_counts.len() {
                    out_counts[o] += 1;
                }
            }
            if a.steps.contains(&step) {
                let secs = window_steps as f64 / 1000.0;
                let mut by_region: BTreeMap<String, (u64, usize)> = BTreeMap::new();
                for (i, c) in hid_counts.iter().enumerate() {
                    let region = hidden_region
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| "newborn".into());
                    let e = by_region.entry(region).or_default();
                    e.0 += c;
                    e.1 += 1;
                }
                let mut mbon = (0u64, 0usize);
                for (i, c) in hid_counts.iter().enumerate() {
                    if hidden_type.get(i).is_some_and(|t| t.starts_with("MBON")) {
                        mbon.0 += c;
                        mbon.1 += 1;
                    }
                }
                let mut by_type: BTreeMap<&str, (u64, usize)> = BTreeMap::new();
                for (i, c) in hid_counts.iter().enumerate() {
                    let t = hidden_type.get(i).map(String::as_str).unwrap_or("");
                    for p in ["KC", "MBON", "PAM", "PPL1", "PPL2", "APL", "DPM"] {
                        if t.starts_with(p) {
                            let e = by_type.entry(p).or_default();
                            e.0 += c;
                            e.1 += 1;
                        }
                    }
                }
                let rates_mb: BTreeMap<&str, f64> = by_type
                    .iter()
                    .map(|(k, (c, n))| (*k, *c as f64 / (*n).max(1) as f64 / secs))
                    .collect();
                let rates: BTreeMap<String, f64> = by_region
                    .iter()
                    .map(|(k, (c, n))| (k.clone(), *c as f64 / (*n).max(1) as f64 / secs))
                    .collect();
                let out_rate =
                    out_counts.iter().sum::<u64>() as f64 / out_counts.len().max(1) as f64 / secs;
                let point = serde_json::json!({
                    "step": step,
                    "wall_s": t1.elapsed().as_secs_f64(),
                    "w_in": drift("w_in", &runner.w_in, &w0_in),
                    "w_hh_rec": runner.w_hh_rec.iter().zip(&w0_rec).enumerate()
                        .map(|(l, (m, w0))| drift(&format!("w_hh_rec[{l}]"), m, w0))
                        .collect::<Vec<_>>(),
                    "w_out": drift("w_out", &runner.w_out, &w0_out),
                    "site_synapses": runner.w_hh_rec.first().filter(|_| !site_w0.is_empty()).map(|m| {
                        let (below, above) = site_w0.iter().fold((0usize, 0usize), |(b, a), &(r, c, w)| {
                            let now = m[(r as usize, c as usize)].abs();
                            (b + usize::from(now < w.abs()), a + usize::from(now > w.abs()))
                        });
                        serde_json::json!({
                            "drift": drift("site", m, &site_w0),
                            "depressed": below,
                            "potentiated": above,
                            "rest_drift": drift("rest", m, &rest_w0),
                        })
                    }),
                    "rate_hz_by_region": rates,
                    "rate_hz_mushroom_body": rates_mb,
                    "rate_hz_mbon": if mbon.1 > 0 { mbon.0 as f64 / mbon.1 as f64 / secs } else { 0.0 },
                    "rate_hz_output": out_rate,
                    "dopamine_site_stats": runner.dopamine_site_stats.clone(),
                    "neurons": runner.total_neurons(),
                    "references": runner.plastic_refs.as_ref().map(|r| r.entries()),
                });
                eprintln!("[probe] step {step}: {point}");
                checkpoints.push(point);
                hid_counts.iter_mut().for_each(|c| *c = 0);
                hid_counts.resize(runner.v_h.iter().map(|v| v.len()).sum(), 0);
                out_counts.iter_mut().for_each(|c| *c = 0);
                window_steps = 0;
            }
        }
    }
    let report = serde_json::json!({
        "network": a.network.display().to_string(),
        "mode": a.mode,
        "sites": runner.net.aarnn_dopamine_gated_sites.iter().map(|s| &s.name).collect::<Vec<_>>(),
        "sites_only": runner.net.aarnn_plasticity_sites_only,
        "rate_hz_drive": a.rate_hz,
        "references": refs,
        "checkpoints": checkpoints,
    });
    std::fs::write(
        &a.out,
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    )
    .map_err(|e| format!("{}: {e}", a.out.display()))?;
    eprintln!("[probe] wrote {}", a.out.display());
    Ok(())
}
