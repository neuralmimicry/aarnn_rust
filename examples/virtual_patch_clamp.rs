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
//! `--protocol syn` instead measures synaptic inputs per type: unitary
//! excitatory and inhibitory inputs (one presynaptic spike of weight
//! `±--w-unit` from a dedicated sensory cell) under voltage clamp (the
//! synaptic current at each `--hold-offsets` potential, from a holding
//! current that makes the holding state a fixed point, the cell reset to it
//! every step, against a control cell, with the clamp's one-step gain
//! calibrated by a test current; the current-voltage fit gives the
//! reversal and the conductance) and under current clamp (the PSP at each
//! `--cc-hold-currents` current, and the combined E+I input against the
//! sum of the two), and a scan of a steady excitatory drive (one presynaptic
//! spike every step) for the rate it evokes. Short-term plasticity is off
//! unless `--keep-stp`.
//!
//! Times and rates are given in model units and converted to real units
//! with `--time-scale` (model ms per real ms; the scaled fly bodies run
//! model time sqrt(8) slower than real time).
//!
//! cargo run --release --features growth3d,morpho --example virtual_patch_clamp -- \
//!   --net ckpt_net.json --types Motor,MN:tibia_flexor_fast --out pc.json
use std::path::PathBuf;

use aarnn_rust::aarnn::dynamics::izh_params_for;
use aarnn_rust::config::{AarnnBioParams, LIFParams, NetworkConfig, NeuronTypeConfig, STDPParams};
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
    /// `current` (current clamp, the default) or `syn` (unitary synaptic
    /// inputs under current and voltage clamp, and a steady drive scan).
    protocol: String,
    /// `syn`: voltage-clamp holding potentials, mV relative to each type's rest.
    hold_offsets: Vec<f64>,
    /// `syn`: current-clamp holding currents (mV/ms) for the unitary PSPs.
    cc_hold_currents: Vec<f64>,
    /// `syn`: magnitude of the unitary weight.
    w_unit: f64,
    /// `syn`: the steady excitatory drive scan, weights `0..=max` by `step`.
    drive_w_max: f64,
    drive_w_step: f64,
    /// `syn`: real-time windows for the unitary responses and the drive.
    psp_real_ms: f64,
    drive_real_ms: f64,
    /// `syn`: keep the network's short-term plasticity (default off: every
    /// presynaptic spike releases its full weight, so the drive is a steady
    /// conductance).
    keep_stp: bool,
}

/// `bio_params` fields that serialise only when set (`--set` may add them).
const OPTIONAL_BIO_KEYS: [&str; 5] = [
    "neurite_filter_tau_ms",
    "izh_rest_mv",
    "inhibitory_reversal_mv",
    "excitatory_reversal_mv",
    "dendritic_pic",
];

fn parse_list(s: &str) -> Result<Vec<f64>, String> {
    s.split(',')
        .map(|x| x.parse().map_err(|e| format!("{e}")))
        .collect()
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
        protocol: "current".to_string(),
        hold_offsets: vec![-20.0, -10.0, 0.0, 10.0],
        cc_hold_currents: vec![0.0, 1.0],
        w_unit: 1.0,
        drive_w_max: 1.0,
        drive_w_step: 0.02,
        psp_real_ms: 300.0,
        drive_real_ms: 500.0,
        keep_stp: false,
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
            "--small-steps" => a.small_steps = parse_list(&v()?)?,
            "--protocol" => a.protocol = v()?,
            "--hold-offsets" => a.hold_offsets = parse_list(&v()?)?,
            "--cc-hold-currents" => a.cc_hold_currents = parse_list(&v()?)?,
            "--w-unit" => a.w_unit = v()?.parse().map_err(|e| format!("{e}"))?,
            "--drive-w-max" => a.drive_w_max = v()?.parse().map_err(|e| format!("{e}"))?,
            "--drive-w-step" => a.drive_w_step = v()?.parse().map_err(|e| format!("{e}"))?,
            "--psp-real-ms" => a.psp_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--drive-real-ms" => a.drive_real_ms = v()?.parse().map_err(|e| format!("{e}"))?,
            "--keep-stp" => a.keep_stp = true,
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
    if a.protocol != "current" && a.protocol != "syn" {
        return Err(format!("--protocol {}: current or syn", a.protocol));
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
                if bio.get(key).is_none() && !OPTIONAL_BIO_KEYS.contains(&key.as_str()) {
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

/// A small runner from the source network's runtime configuration, sized
/// to the patched cells: no growth, no plasticity, no spontaneous drives,
/// `n_sensory` sensory cells and one output cell, every weight at zero.
/// Hidden cell `j` is typed `cell_types[j]` (a per-cell copy of a source
/// type) and starts at its kernel rest. `stp`: `Some(x)` sets the
/// network's short-term plasticity switch, `None` keeps it.
fn build_runner(
    src: &NetworkConfig,
    cell_types: &[(String, AarnnBioParams)],
    n_sensory: usize,
    stp: Option<bool>,
) -> Result<Runner, String> {
    let n = cell_types.len();
    let mut net = src.clone();
    net.clumping_design = aarnn_rust::config::ClumpingDesign::None;
    net.brain_regions = Vec::new();
    net.num_sensory_neurons = n_sensory;
    net.num_hidden_layers = 1;
    net.max_layers = 1;
    net.num_hidden_per_layer_initial = n;
    net.max_total_neurons = (n + n_sensory + 1) as u64;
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
    if let Some(on) = stp {
        net.aarnn_bio.stp_enabled = on;
    }
    net.neuron_types = cell_types
        .iter()
        .map(|(name, bio)| NeuronTypeConfig {
            name: name.clone(),
            bio_params: bio.clone(),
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
    if r.v_h[0].len() != n {
        return Err(format!(
            "runner has {} hidden cells, expected {n}",
            r.v_h[0].len()
        ));
    }
    if r.sparse_in.is_some() || r.w_in.dim() != (n, n_sensory) {
        return Err(format!(
            "expected a dense {n} x {n_sensory} w_in, found {:?} (sparse {})",
            r.w_in.dim(),
            r.sparse_in.is_some()
        ));
    }
    for (j, node) in r.topo.layers[0].iter_mut().enumerate() {
        node.type_name = Some(cell_types[j].0.clone());
    }
    for node in r.topo.output_nodes.iter_mut() {
        node.type_name = None;
    }
    r.sync_bio_from_topo();
    // Start each membrane at the kernel's rest for no offset; the warm-up
    // lets the adaptive-threshold clamp move it to the type's own rest.
    for (j, (_, bio)) in cell_types.iter().enumerate() {
        let (w, shift, b) = kernel_rest_frame(bio, None);
        r.v_h[0][j] = w + shift;
        if let Some(u) = r.u_h.as_mut() {
            u[0][j] = b * w;
        }
    }
    Ok(r)
}

/// The cell type's resting potential in its intrinsic frame, its frame
/// shift and its recovery coupling `b`: a measured rest (`izh_rest_mv`)
/// when set, else the RS lower root at threshold offset `x` (0 when
/// `None`). The absolute rest is `w + shift`.
fn kernel_rest_frame(bio: &AarnnBioParams, x: Option<f64>) -> (f64, f64, f64) {
    let p = izh_params_for(bio, 1.0);
    let shift = if p.v_shift_mv.is_finite() {
        p.v_shift_mv
    } else {
        0.0
    };
    // A measured rest shifts the intrinsic frame: v is absolute, u is in
    // the intrinsic frame.
    let w = match (p.rest_mv.filter(|r| r.is_finite()), x) {
        (Some(rest), None) => rest - shift,
        (_, x) => {
            let k = 5.0 - p.recovery_sensitivity_b;
            let disc = (k * k - 4.0 * 0.04 * (140.0 - x.unwrap_or(0.0))).max(0.0);
            (-k - disc.sqrt()) / 0.08
        }
    };
    (w, shift, p.recovery_sensitivity_b)
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let (src, types) = load_net(&a)?;
    if a.protocol == "syn" {
        return run_syn(&a, &src, &types);
    }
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
    let cell_types: Vec<(String, AarnnBioParams)> = cells
        .iter()
        .map(|c| {
            let t = types.iter().find(|t| t.name == c.ty).unwrap();
            (c.name.clone(), t.bio_params.clone())
        })
        .collect();
    let mut r = build_runner(&src, &cell_types, 1, None)?;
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

/// What a cell of the synaptic protocol receives from the three sensory
/// cells: s0 fires once (excitatory weight `+w_unit`), s1 fires once at
/// the same step (inhibitory weight `-w_unit`), s2 fires on every step of
/// the drive window (excitatory).
#[derive(Clone, Copy, PartialEq, Debug)]
enum SynInput {
    Control,
    /// Voltage clamp only: the control plus a small test current
    /// (`CLAMP_TEST_CURRENT`), which calibrates the clamp's one-step gain.
    Test,
    E,
    I,
    EI,
    Drive(f64),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum SynRole {
    /// Voltage clamp at the type's rest plus `offset` (mV).
    Clamp { offset: f64 },
    /// Current clamp at holding current `i_hold` (mV/ms).
    Current { i_hold: f64 },
    /// The drive scan: current clamp at rest, steady drive of weight `w`.
    Scan,
}

struct SynCell {
    ty: String,
    role: SynRole,
    input: SynInput,
    /// Voltage-clamp holding potential and recovery state.
    v_hold: f64,
    u_hold: f64,
    /// The cell's injected current (mV/ms): under voltage clamp the current
    /// that makes the holding state a fixed point of the intrinsic dynamics.
    i_tonic: f64,
}

/// Test current (mV/ms) of the voltage-clamp gain calibration.
const CLAMP_TEST_CURRENT: f64 = 0.05;

/// Peak (largest magnitude, signed), its time and the decay to 1/e of it.
fn peak_stats(x: &[f64], real: f64) -> serde_json::Value {
    let Some((k, &p)) = x
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
    else {
        return serde_json::Value::Null;
    };
    let onset = x.iter().position(|v| v.abs() > 1.0e-9);
    let half = x.iter().filter(|v| v.abs() >= 0.5 * p.abs()).count();
    let decay = x[k..]
        .iter()
        .position(|v| v.abs() < p.abs() / std::f64::consts::E);
    serde_json::json!({
        "peak": p,
        "onset_step": onset,
        "time_to_peak_real_ms": onset.map(|o| (k - o) as f64 / real),
        "half_width_real_ms": half as f64 / real,
        "decay_1e_real_ms": decay.map(|d| d as f64 / real),
        "integral_model": x.iter().sum::<f64>(),
    })
}

/// Least-squares line `y = s x + c`; `(s, c)`.
fn line_fit(pts: &[(f64, f64)]) -> Option<(f64, f64)> {
    let n = pts.len() as f64;
    if pts.len() < 2 {
        return None;
    }
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let sxx = pts.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
    let sxy = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>();
    (sxx > 0.0).then(|| (sxy / sxx, my - sxy / sxx * mx))
}

/// The synaptic protocol (measure only): per type, unitary excitatory and
/// inhibitory inputs under voltage clamp (the synaptic current against a
/// control cell held at the same potential, every step reset to the
/// holding state) and current clamp (the PSP against a control cell), the
/// combined E+I input against the sum of the two, and a scan of a steady
/// excitatory drive.
fn run_syn(a: &Args, src: &NetworkConfig, types: &[NeuronTypeConfig]) -> Result<(), String> {
    let mut cells: Vec<SynCell> = Vec::new();
    let n_scan = (a.drive_w_max / a.drive_w_step).round() as usize;
    for t in types {
        let b = &t.bio_params;
        let x0 = if b.adaptive_threshold_enabled {
            0.0f64
                .max(b.adaptive_threshold_min)
                .min(b.adaptive_threshold_max)
        } else {
            0.0
        };
        let (w_rest, shift, bb) = kernel_rest_frame(b, Some(x0));
        let rest = w_rest + shift;
        for &offset in &a.hold_offsets {
            let v_hold = rest + offset;
            // The holding current cancels the intrinsic drive at the holding
            // state (u on its nullcline, the type's resting threshold
            // offset), as a clamp amplifier's feedback current does.
            let w = v_hold - shift;
            let i_vc = -(0.04 * w * w + (5.0 - bb) * w + 140.0) + x0;
            for input in [
                SynInput::Control,
                SynInput::Test,
                SynInput::E,
                SynInput::I,
                SynInput::Drive(a.w_unit),
            ] {
                cells.push(SynCell {
                    ty: t.name.clone(),
                    role: SynRole::Clamp { offset },
                    input,
                    v_hold,
                    u_hold: bb * w,
                    i_tonic: i_vc
                        + if input == SynInput::Test {
                            CLAMP_TEST_CURRENT
                        } else {
                            0.0
                        },
                });
            }
        }
        for &i_hold in &a.cc_hold_currents {
            for input in [SynInput::Control, SynInput::E, SynInput::I, SynInput::EI] {
                cells.push(SynCell {
                    ty: t.name.clone(),
                    role: SynRole::Current { i_hold },
                    input,
                    v_hold: f64::NAN,
                    u_hold: f64::NAN,
                    i_tonic: i_hold,
                });
            }
        }
        for k in 0..=n_scan {
            cells.push(SynCell {
                ty: t.name.clone(),
                role: SynRole::Scan,
                input: SynInput::Drive(k as f64 * a.drive_w_step),
                v_hold: f64::NAN,
                u_hold: f64::NAN,
                i_tonic: 0.0,
            });
        }
    }
    let cell_types: Vec<(String, AarnnBioParams)> = cells
        .iter()
        .enumerate()
        .map(|(k, c)| {
            let t = types.iter().find(|t| t.name == c.ty).unwrap();
            let mut bio = t.bio_params.clone();
            bio.tonic_current = c.i_tonic;
            (format!("syn:{}:{k}", c.ty), bio)
        })
        .collect();
    let mut r = build_runner(src, &cell_types, 3, (!a.keep_stp).then_some(false))?;
    for (j, c) in cells.iter().enumerate() {
        let (e, i, d) = match c.input {
            SynInput::Control | SynInput::Test => (0.0, 0.0, 0.0),
            SynInput::E => (a.w_unit, 0.0, 0.0),
            SynInput::I => (0.0, -a.w_unit, 0.0),
            SynInput::EI => (a.w_unit, -a.w_unit, 0.0),
            SynInput::Drive(w) => (0.0, 0.0, w),
        };
        r.w_in[(j, 0)] = e;
        r.w_in[(j, 1)] = i;
        r.w_in[(j, 2)] = d;
    }
    let ms = |real: f64| (real * a.time_scale).round() as usize;
    let warm = ms(a.warmup_real_ms);
    let psp = ms(a.psp_real_ms);
    let drive = ms(a.drive_real_ms);
    let total = warm + psp + drive;
    let rec0 = warm - 20;
    let n = cells.len();
    let mut v_rec: Vec<Vec<f64>> = vec![Vec::with_capacity(total - rec0); n];
    let mut spikes: Vec<Vec<usize>> = vec![Vec::new(); n];
    let clamp = |r: &mut Runner| {
        for (j, c) in cells.iter().enumerate() {
            if let SynRole::Clamp { .. } = c.role {
                r.v_h[0][j] = c.v_hold;
                if let Some(u) = r.u_h.as_mut() {
                    u[0][j] = c.u_hold;
                }
            }
        }
    };
    let mut s = [0i8; 3];
    let mut thr_event = vec![0.0; n];
    for t in 0..total {
        s[0] = i8::from(t == warm);
        s[1] = s[0];
        s[2] = i8::from(t >= warm + psp);
        if t == warm {
            thr_event.copy_from_slice(r.thr_offset_h[0].as_slice().unwrap());
        }
        clamp(&mut r);
        let out = r.step_sync(1.0, Some(&s));
        for j in 0..n {
            if out.spk_h[0][j] != 0 {
                spikes[j].push(t);
            }
            if t >= rec0 {
                v_rec[j].push(r.v_h[0][j]);
            }
        }
    }
    let real = a.time_scale;
    let at = |t: usize| t - rec0;
    let to_real_hz = |count: usize, model_ms: usize| {
        if model_ms == 0 {
            0.0
        } else {
            count as f64 / (model_ms as f64 / real) * 1000.0
        }
    };
    let mut report = serde_json::Map::new();
    for t in types {
        let idx = |role: SynRole, input: SynInput| {
            cells
                .iter()
                .position(|c| c.ty == t.name && c.role == role && c.input == input)
                .unwrap()
        };
        let p = izh_params_for(&t.bio_params, 1.0);
        let shift = if p.v_shift_mv.is_finite() {
            p.v_shift_mv
        } else {
            0.0
        };
        // Voltage clamp: the synaptic current is the one-step difference
        // from the control cell started from the same holding state,
        // divided by the clamp's one-step gain (the test cell's difference
        // per unit test current).
        let mut vc = Vec::new();
        let mut iv_e = Vec::new();
        let mut iv_i = Vec::new();
        let mut iv_d = Vec::new();
        let mut clamp_spikes = 0usize;
        for &offset in &a.hold_offsets {
            let role = SynRole::Clamp { offset };
            let jc = idx(role, SynInput::Control);
            let v_hold = cells[jc].v_hold;
            let jt = idx(role, SynInput::Test);
            let gains: Vec<f64> = (warm..warm + psp)
                .map(|k| (v_rec[jt][at(k)] - v_rec[jc][at(k)]) / CLAMP_TEST_CURRENT)
                .collect();
            let gain = gains.iter().sum::<f64>() / gains.len() as f64;
            let gain_spread = gains
                .iter()
                .map(|g| (g - gain).abs())
                .fold(0.0f64, f64::max);
            let control_drift = (v_rec[jc][at(warm)] - v_hold).abs();
            let cur = |j: usize, t0: usize, len: usize| -> Vec<f64> {
                (t0..t0 + len)
                    .map(|k| (v_rec[j][at(k)] - v_rec[jc][at(k)]) / gain)
                    .collect()
            };
            let je = idx(role, SynInput::E);
            let ji = idx(role, SynInput::I);
            let jd = idx(role, SynInput::Drive(a.w_unit));
            for j in [jc, jt, je, ji, jd] {
                clamp_spikes += spikes[j].len();
            }
            let ie = cur(je, warm, psp);
            let ii = cur(ji, warm, psp);
            let id = cur(jd, warm + psp, drive);
            let ss0 = drive - drive / 5;
            let i_ss = id[ss0..].iter().sum::<f64>() / (drive - ss0) as f64;
            let pe = peak_stats(&ie, real);
            let pi = peak_stats(&ii, real);
            iv_e.push((v_hold, pe["peak"].as_f64().unwrap_or(0.0)));
            iv_i.push((v_hold, pi["peak"].as_f64().unwrap_or(0.0)));
            iv_d.push((v_hold, i_ss));
            vc.push(serde_json::json!({
                "offset_mv": offset,
                "v_hold_mv": v_hold,
                "holding_current": cells[jc].i_tonic,
                "clamp_gain": gain,
                "clamp_gain_max_dev": gain_spread,
                "control_one_step_drift_mv": control_drift,
                "epsc": pe,
                "ipsc": pi,
                "drive_steady_current": i_ss,
                "epsc_trace_first_60": &ie[..ie.len().min(60)],
                "ipsc_trace_first_60": &ii[..ii.len().min(60)],
            }));
        }
        let fit = |pts: &[(f64, f64)]| {
            line_fit(pts).map(|(s, c)| {
                serde_json::json!({
                    "slope": s,
                    "conductance": -s,
                    "reversal_mv": if s != 0.0 { Some(-c / s) } else { None },
                })
            })
        };
        // Current clamp: the PSP against the control cell.
        let mut cc = Vec::new();
        for &i_hold in &a.cc_hold_currents {
            let role = SynRole::Current { i_hold };
            let jc = idx(role, SynInput::Control);
            let pre = (warm - 20..warm).map(|k| v_rec[jc][at(k)]).sum::<f64>() / 20.0;
            let d = |j: usize| -> Vec<f64> {
                (warm..warm + psp)
                    .map(|k| v_rec[j][at(k)] - v_rec[jc][at(k)])
                    .collect()
            };
            let (je, ji, jei) = (
                idx(role, SynInput::E),
                idx(role, SynInput::I),
                idx(role, SynInput::EI),
            );
            let (de, di, dei) = (d(je), d(ji), d(jei));
            let lin: Vec<f64> = de.iter().zip(&di).map(|(x, y)| x + y).collect();
            let psp_spikes = |j: usize| {
                spikes[j]
                    .iter()
                    .filter(|&&k| (warm..warm + psp).contains(&k))
                    .count()
            };
            cc.push(serde_json::json!({
                "i_hold": i_hold,
                "v_pre_mv": pre,
                "thr_at_event": thr_event[jc],
                "epsp": peak_stats(&de, real),
                "ipsp": peak_stats(&di, real),
                "e_plus_i": peak_stats(&dei, real),
                "e_plus_i_linear_sum": peak_stats(&lin, real),
                "spikes_in_window": {
                    "control": psp_spikes(jc), "e": psp_spikes(je),
                    "i": psp_spikes(ji), "ei": psp_spikes(jei),
                },
                "epsp_trace_first_120": &de[..de.len().min(120)],
                "ipsp_trace_first_120": &di[..di.len().min(120)],
            }));
        }
        // Drive scan.
        let early = ms(a.early_real_ms).min(drive);
        let late = ms(a.late_real_ms).min(drive);
        let t0 = warm + psp;
        let mut scan = Vec::new();
        for k in 0..=n_scan {
            let w = k as f64 * a.drive_w_step;
            let j = idx(SynRole::Scan, SynInput::Drive(w));
            let in_win: Vec<usize> = spikes[j]
                .iter()
                .filter(|&&s| s >= t0)
                .map(|&s| s - t0)
                .collect();
            let n_e = in_win.iter().filter(|&&s| s < early).count();
            let n_l = in_win.iter().filter(|&&s| s >= drive - late).count();
            let v_mean = (t0..total).map(|k| v_rec[j][at(k)]).sum::<f64>() / drive as f64;
            scan.push(serde_json::json!({
                "w": w,
                "spikes": in_win.len(),
                "rate_mean_real_hz": to_real_hz(in_win.len(), drive),
                "rate_early_real_hz": to_real_hz(n_e, early),
                "rate_late_real_hz": to_real_hz(n_l, late),
                "v_mean_mv": v_mean,
                "pre_window_spikes": spikes[j].iter().filter(|&&s| s < t0).count(),
            }));
        }
        report.insert(
            t.name.clone(),
            serde_json::json!({
                "izh_rest_mv": t.bio_params.izh_rest_mv,
                "v_shift_mv": shift,
                "kernel_rest_mv": p.rest_mv,
                "synaptic_reference_mv": p.rest_mv,
                "exc_reversal_mv_param": p.exc_reversal_mv,
                "inh_reversal_mv_param": p.inh_reversal_mv,
                "voltage_clamp": vc,
                "iv_fit_epsc_peak": fit(&iv_e),
                "iv_fit_ipsc_peak": fit(&iv_i),
                "iv_fit_drive_steady": fit(&iv_d),
                "clamp_cell_spikes": clamp_spikes,
                "current_clamp": cc,
                "drive_scan": scan,
            }),
        );
    }
    let doc = serde_json::json!({
        "instrument": "virtual_patch_clamp",
        "protocol": "syn",
        "source_net": a.net.display().to_string(),
        "time_scale_model_per_real": a.time_scale,
        "warmup_real_ms": a.warmup_real_ms,
        "psp_real_ms": a.psp_real_ms,
        "drive_real_ms": a.drive_real_ms,
        "w_unit": a.w_unit,
        "stp": if a.keep_stp { "network" } else { "off" },
        "current_unit": "mV per model ms (Izhikevich, C = 1): voltage-clamp current = one-step dV against the control cell",
        "synaptic_integration": format!("{:?}", src.aarnn_synaptic_integration),
        "nmda_gate_model": format!("{:?}", src.aarnn_nmda_gate_model),
        "nmda_voltage_sensitivity": src.aarnn_nmda_voltage_sensitivity,
        "stp_in_source": src.aarnn_bio.stp_enabled,
        "types": report,
    });
    std::fs::write(&a.out, serde_json::to_string_pretty(&doc).unwrap())
        .map_err(|e| e.to_string())?;
    eprintln!("wrote {}", a.out.display());
    Ok(())
}
