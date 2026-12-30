// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Virtual patch clamp: current-clamp protocols on isolated model cells.
//!
//! A measurement instrument for realism checks. It reads a network
//! configuration (the `net` object of a snapshot or checkpoint, as the
//! runtime holds it), builds a small runner whose hidden cells are copies
//! of the named neuron types with every synaptic weight at zero, and
//! injects step currents through each cell type's `tonic_current` (the
//! Izhikevich current unit, mV/ms). Every cell is advanced by the
//! production runner (`Runner::step_sync`), so the membrane kernel, the
//! adaptive threshold, homeostasis, refractoriness and any per-type
//! neurite stage are the ones the networks run. Nothing is fitted and no
//! parameter is written back: the output is a JSON report.
//!
//! Per type it reports:
//! - resting potential after a quiet warm-up;
//! - the steady response to small hyperpolarising and depolarising steps:
//!   input resistance (mV per mV/ms, i.e. ms) and the 63 % rise time;
//! - rheobase (the smallest step that fires within the step);
//! - the f-I curve: rates in the first `--early-real-ms` and the last
//!   `--late-real-ms` of each step, and the mean threshold offset at the
//!   end of the step.
//!
//! Times and rates are given in model units and converted to real units
//! with `--time-scale` (model ms per real ms; the scaled fly bodies run
//! model time sqrt(8) slower than real time).
//!
//! cargo run --release --features growth3d,morpho --example virtual_patch_clamp -- \
//!   --net ckpt_net.json --types Motor,MN:tibia_flexor_fast --out pc.json
use std::path::PathBuf;

use aarnn_rust::aarnn::dynamics::izh_params_for;
use aarnn_rust::config::{LIFParams, NetworkConfig, NeuronTypeConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    net: PathBuf,
    types: Vec<String>,
    out: PathBuf,
    time_scale: f64,
    warmup_real_ms: f64,
    step_real_ms: f64,
    early_real_ms: f64,
    late_real_ms: f64,
    i_max: f64,
    i_step: f64,
    small_steps: Vec<f64>,
    /// Per-type key overrides, `TYPE.key=json` (bio_params fields).
    set: Vec<(String, String, String)>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        net: PathBuf::new(),
        types: Vec::new(),
        out: PathBuf::from("virtual_patch_clamp.json"),
        time_scale: 8f64.sqrt(),
        warmup_real_ms: 2000.0,
        step_real_ms: 1000.0,
        early_real_ms: 100.0,
        late_real_ms: 500.0,
        i_max: 40.0,
        i_step: 0.25,
        small_steps: vec![-1.0, -0.5, 0.5],
        set: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--net" => a.net = PathBuf::from(v()?),
            "--types" => a.types = v()?.split(',').map(str::to_string).collect(),
            "--out" => a.out = PathBuf::from(v()?),
            "--time-scale" => a.time_scale = v()?.parse().map_err(|e| format!("{e}"))?,
            "--warmup-real-ms" => a.warmup_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--step-real-ms" => a.step_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--early-real-ms" => a.early_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--late-real-ms" => a.late_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--i-max" => a.i_max = v()?.parse().map_err(|e| format!("{e}"))?,
            "--i-step" => a.i_step = v()?.parse().map_err(|e| format!("{e}"))?,
            "--small-steps" => {
                a.small_steps = v()?
                    .split(',')
                    .map(|s| s.parse().map_err(|e| format!("{e}")))
                    .collect::<Result<_, _>>()?
            }
            "--set" => {
                let s = v()?;
                let (lhs, json) = s.split_once('=').ok_or("--set TYPE.key=json")?;
                let (ty, key) = lhs.rsplit_once('.').ok_or("--set TYPE.key=json")?;
                a.set
                    .push((ty.to_string(), key.to_string(), json.to_string()));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.net.as_os_str().is_empty() || a.types.is_empty() {
        return Err("--net and --types are required".into());
    }
    Ok(a)
}

/// One patched cell: a type and the step current it receives.
struct Cell {
    ty: String,
    i_step: f64,
    name: String,
}

#[derive(Default, Clone)]
struct Trace {
    v_rest_sum: f64,
    v_rest_n: u64,
    /// Membrane potential at every step of the current step (no reset filtering).
    v_step: Vec<f64>,
    spikes_step: Vec<usize>,
    spikes_warm_tail: u64,
    thr_end: f64,
    thr_rest: f64,
}

fn load_net(a: &Args) -> Result<(NetworkConfig, Vec<NeuronTypeConfig>), String> {
    let raw = std::fs::read_to_string(&a.net).map_err(|e| e.to_string())?;
    let mut v: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    if let Some(inner) = v.get("net").cloned() {
        v = inner;
    }
    let net: NetworkConfig = serde_json::from_value(v).map_err(|e| e.to_string())?;
    let mut types = Vec::new();
    for name in &a.types {
        let t = net
            .neuron_types
            .iter()
            .find(|t| &t.name == name)
            .ok_or(format!("type {name} not in the net"))?;
        let mut t = t.clone();
        let mut bio = serde_json::to_value(&t.bio_params).map_err(|e| e.to_string())?;
        for (ty, key, json) in &a.set {
            if ty == name {
                if bio.get(key).is_none() && key != "neurite_filter_tau_ms" {
                    return Err(format!("{name}: no bio field {key}"));
                }
                bio[key] = serde_json::from_str(json).map_err(|e| format!("{key}: {e}"))?;
            }
        }
        t.bio_params = serde_json::from_value(bio).map_err(|e| e.to_string())?;
        types.push(t);
    }
    Ok((net, types))
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let (src, types) = load_net(&a)?;
    let mut cells = Vec::new();
    let n_amp = (a.i_max / a.i_step).round() as usize;
    for t in &types {
        let mut amps: Vec<f64> = a.small_steps.clone();
        amps.extend((0..=n_amp).map(|k| k as f64 * a.i_step));
        for (k, i) in amps.into_iter().enumerate() {
            cells.push(Cell {
                ty: t.name.clone(),
                i_step: i,
                name: format!("pc:{}:{k}", t.name),
            });
        }
    }
    // The source network's runtime configuration, sized to the patched
    // cells: no growth, no plasticity, no spontaneous drives, one sensory
    // and one output cell that nothing connects to.
    let mut net = src.clone();
    net.clumping_design = aarnn_rust::config::ClumpingDesign::None;
    net.brain_regions = Vec::new();
    net.num_sensory_neurons = 1;
    net.num_hidden_layers = 1;
    net.max_layers = 1;
    net.num_hidden_per_layer_initial = cells.len();
    net.max_total_neurons = (cells.len() + 2) as u64;
    net.num_output_neurons = 1;
    net.aarnn_sensory_modalities = Vec::new();
    net.growth_enabled = false;
    net.morpho_growth_enabled = false;
    net.aarnn_plasticity_enabled = false;
    net.perceptual_loop_enabled = false;
    net.theta_rhythm_enabled = false;
    net.thalamic_gating_enabled = false;
    net.sleep_enabled = false;
    net.aarnn_synaptic_energy_randomness = 0.0;
    net.aarnn_ambient_energy_level = 0.0;
    net.aarnn_resonance_gain = 0.0;
    net.neuron_types = cells
        .iter()
        .map(|c| {
            let t = types.iter().find(|t| t.name == c.ty).unwrap();
            NeuronTypeConfig {
                name: c.name.clone(),
                bio_params: t.bio_params.clone(),
            }
        })
        .collect();
    fastrand::seed(7);
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.stdp.eta = 0.0;
    r.w_in.fill(0.0);
    for w in r.w_hh_rec.iter_mut() {
        w.fill(0.0);
    }
    r.w_out.fill(0.0);
    if r.v_h[0].len() != cells.len() {
        return Err(format!(
            "runner has {} hidden cells, expected {}",
            r.v_h[0].len(),
            cells.len()
        ));
    }
    for (j, node) in r.topo.layers[0].iter_mut().enumerate() {
        node.type_name = Some(cells[j].name.clone());
    }
    for node in r.topo.output_nodes.iter_mut() {
        node.type_name = None;
    }
    r.sync_bio_from_topo();
    // Start each membrane at the kernel's rest for no offset; the warm-up
    // lets the adaptive-threshold clamp move it to the type's own rest.
    for (j, c) in cells.iter().enumerate() {
        let bio = &r
            .net
            .neuron_types
            .iter()
            .find(|t| t.name == c.name)
            .unwrap()
            .bio_params;
        let p = izh_params_for(bio, 1.0);
        let shift = if p.v_shift_mv.is_finite() {
            p.v_shift_mv
        } else {
            0.0
        };
        // A measured rest (izh_rest_mv) shifts the intrinsic frame: v is
        // absolute, u is in the intrinsic frame.
        let w = match p.rest_mv.filter(|r| r.is_finite()) {
            Some(rest) => rest - shift,
            None => {
                let k = 5.0 - p.recovery_sensitivity_b;
                let disc = (k * k - 4.0 * 0.04 * 140.0).max(0.0);
                (-k - disc.sqrt()) / 0.08
            }
        };
        r.v_h[0][j] = w + shift;
        if let Some(u) = r.u_h.as_mut() {
            u[0][j] = p.recovery_sensitivity_b * w;
        }
    }
    let quiet = vec![0i8; 1];
    let ms = |real: f64| (real * a.time_scale).round() as usize;
    let warm = ms(a.warmup_real_ms);
    let dur = ms(a.step_real_ms);
    let tail = (warm / 5).max(1);
    let mut tr = vec![Trace::default(); cells.len()];
    let set_currents = |r: &mut Runner, on: bool| {
        for (t, c) in r.net.neuron_types.iter_mut().zip(cells.iter()) {
            t.bio_params.tonic_current = if on { c.i_step } else { 0.0 };
        }
        r.sync_bio_from_topo();
    };
    set_currents(&mut r, false);
    for s in 0..warm {
        let out = r.step_sync(1.0, Some(&quiet));
        if s + tail >= warm {
            for j in 0..cells.len() {
                tr[j].v_rest_sum += r.v_h[0][j];
                tr[j].v_rest_n += 1;
                tr[j].spikes_warm_tail += u64::from(out.spk_h[0][j] != 0);
            }
        }
    }
    for j in 0..cells.len() {
        tr[j].thr_rest = r.thr_offset_h[0][j];
    }
    set_currents(&mut r, true);
    for s in 0..dur {
        let out = r.step_sync(1.0, Some(&quiet));
        for j in 0..cells.len() {
            tr[j].v_step.push(r.v_h[0][j]);
            if out.spk_h[0][j] != 0 {
                tr[j].spikes_step.push(s);
            }
        }
    }
    for j in 0..cells.len() {
        tr[j].thr_end = r.thr_offset_h[0][j];
    }
    // Per type summary.
    let early = ms(a.early_real_ms).min(dur);
    let late = ms(a.late_real_ms).min(dur);
    let to_real_hz = |count: usize, model_ms: usize| {
        if model_ms == 0 {
            0.0
        } else {
            count as f64 / (model_ms as f64 / a.time_scale) * 1000.0
        }
    };
    let mut report = serde_json::Map::new();
    for t in &types {
        let idx: Vec<usize> = (0..cells.len())
            .filter(|&j| cells[j].ty == t.name)
            .collect();
        let rest = {
            let j = idx[0];
            tr[j].v_rest_sum / tr[j].v_rest_n.max(1) as f64
        };
        let mut small = Vec::new();
        let mut fi = Vec::new();
        let mut rheobase: Option<f64> = None;
        for &j in &idx {
            let c = &cells[j];
            let tj = &tr[j];
            let n = tj.spikes_step.len();
            let early_n = tj.spikes_step.iter().filter(|&&s| s < early).count();
            let late_n = tj.spikes_step.iter().filter(|&&s| s >= dur - late).count();
            let first = tj.spikes_step.first().map(|&s| s as f64 / a.time_scale);
            if n > 0 && c.i_step > 0.0 && rheobase.is_none_or(|r0| c.i_step < r0) {
                rheobase = Some(c.i_step);
            }
            let v_rest_j = tj.v_rest_sum / tj.v_rest_n.max(1) as f64;
            if n == 0 && c.i_step != 0.0 {
                // Steady response: mean of the last fifth of the step.
                let k0 = dur - dur / 5;
                let vss = tj.v_step[k0..].iter().sum::<f64>() / (dur - k0) as f64;
                let dv = vss - v_rest_j;
                let target = v_rest_j + 0.632 * dv;
                let t63 = tj
                    .v_step
                    .iter()
                    .position(|&v| if dv < 0.0 { v <= target } else { v >= target })
                    .map(|k| (k + 1) as f64);
                small.push(serde_json::json!({
                    "i_step": c.i_step,
                    "v_rest": v_rest_j,
                    "v_ss": vss,
                    "dv_mv": dv,
                    "r_in_ms": dv / c.i_step,
                    "t63_model_ms": t63,
                    "t63_real_ms": t63.map(|x| x / a.time_scale),
                }));
            }
            fi.push(serde_json::json!({
                "i_step": c.i_step,
                "spikes": n,
                "rate_mean_real_hz": to_real_hz(n, dur),
                "rate_early_real_hz": to_real_hz(early_n, early),
                "rate_late_real_hz": to_real_hz(late_n, late),
                "first_spike_real_ms": first,
                "thr_rest": tj.thr_rest,
                "thr_end": tj.thr_end,
                "rest_spikes_warm_tail": tj.spikes_warm_tail,
            }));
        }
        let p = izh_params_for(&t.bio_params, 1.0);
        let shift = if p.v_shift_mv.is_finite() {
            p.v_shift_mv
        } else {
            0.0
        };
        // Analytic rest and saddle (absolute mV) at the threshold offset the
        // cell actually held at the end of the quiet warm-up.
        let x_held = tr[idx[0]].thr_rest;
        let k = 5.0 - p.recovery_sensitivity_b;
        let disc = k * k - 4.0 * 0.04 * (140.0 - x_held);
        let (rest_analytic, saddle_analytic) = if disc >= 0.0 {
            (
                Some((-k - disc.sqrt()) / 0.08 + shift),
                Some((-k + disc.sqrt()) / 0.08 + shift),
            )
        } else {
            (None, None)
        };
        report.insert(
            t.name.clone(),
            serde_json::json!({
                "izh": {
                    "a": p.recovery_time_constant_a,
                    "b": p.recovery_sensitivity_b,
                    "c": p.membrane_reset_potential_c,
                    "d": p.recovery_increment_d,
                    "v_peak": p.v_th,
                },
                "adaptive_threshold_min": t.bio_params.adaptive_threshold_min,
                "adaptive_threshold_max": t.bio_params.adaptive_threshold_max,
                "homeostasis_target_rate_hz": t.bio_params.homeostasis_target_rate_hz,
                "homeostasis_gain": t.bio_params.homeostasis_gain,
                "neurite_filter_tau_ms": t.bio_params.neurite_filter_tau_ms,
                "v_rest_mv": rest,
                "izh_rest_mv": t.bio_params.izh_rest_mv,
                "v_shift_mv": shift,
                "kernel_rest_mv": p.rest_mv,
                "thr_held": x_held,
                "rest_analytic_mv": rest_analytic,
                "saddle_analytic_mv": saddle_analytic,
                "rheobase": rheobase,
                "small_steps": small,
                "fi": fi,
            }),
        );
    }
    let doc = serde_json::json!({
        "instrument": "virtual_patch_clamp",
        "source_net": a.net.display().to_string(),
        "time_scale_model_per_real": a.time_scale,
        "warmup_real_ms": a.warmup_real_ms,
        "step_real_ms": a.step_real_ms,
        "early_real_ms": a.early_real_ms,
        "late_real_ms": a.late_real_ms,
        "current_unit": "Izhikevich mV/ms (tonic_current)",
        "synaptic_integration": format!("{:?}", src.aarnn_synaptic_integration),
        "types": report,
    });
    std::fs::write(&a.out, serde_json::to_string_pretty(&doc).unwrap())
        .map_err(|e| e.to_string())?;
    eprintln!("wrote {}", a.out.display());
    Ok(())
}
