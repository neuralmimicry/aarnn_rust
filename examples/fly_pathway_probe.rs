// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Open-loop pathway probe of an imported fly connectome: a protocol of
//! stimulus blocks delivered through the network's own sensory channels
//! (the drosophila_senses_v1 contract the MuJoCo world drives), with the mean
//! response of named connectome cell types read out per block.
//!
//! The encoding is `fly_pair_brains`' (and so the closed loop's): 2 ms frames,
//! two `step_sync(1.0)` substeps with the frame's spike channels on the first,
//! the profile encoder's random floor (1 % per channel and frame, 8 % when the
//! frame is silent) unless the network passes AER spikes through, and graded
//! photoreceptors released tonically at `level / 255 x 35.4` Hz (model) on
//! both substeps. Nothing about the network is changed except what `--net`
//! names (controls such as neuromodulation off). There is no body: only the
//! channels a block names (and the floor) carry input.
//!
//! A block may also depolarise cells of named types to spike at a rate. That
//! is a test manipulation (optogenetic-like activation), reported as such and
//! never used in the closed loop.
//!
//! Protocol (JSON):
//!
//! ```text
//! { "eye_background": 120,                      // graded level of every eye channel
//!   "lattice": "tools/fly-pair-mujoco/lattice/drosophila_eye_lattice_banc_v888.json",
//!   "groups": { "L1": "L1", "T4": "T4*", "GF": "DNp01", "JO-AB": "JO-A*,JO-B*",
//!               "LPLC2 right": "LPLC2@R" },
//!   "blocks": [
//!     { "name": "settle", "ms": 200 },
//!     { "name": "loom", "ms": 400, "eye": { "pattern": "loom", "eye": "r",
//!       "az_deg": -60, "el_deg": 0, "l_over_v_ms": 40, "theta0_deg": 10,
//!       "theta1_deg": 90, "dark": 20 } },
//!     { "name": "song", "ms": 400, "spikes": [ { "channels": "dros_s_jo_*_a,dros_s_jo_*_b",
//!       "hz": 200, "pulse_ms": 4, "ipi_ms": 35 } ] },
//!     { "name": "pIP10", "ms": 400, "depolarise": [ { "types": "pIP10", "hz": 100 } ] } ] }
//! ```
//!
//! Eye patterns (`eye`: `l`, `r` or `both`; the other eye stays at the
//! background): `flash` (every channel at `level`), `loom` (a dark disc whose
//! angular size follows an object approaching at constant speed,
//! `theta = 2 atan(l/v / (t_c - t))` from `theta0` to `theta1`), `recede` (the
//! same, time-reversed), `dim` (the disc of the final size, uniformly darkened
//! as the looming disc's covered fraction grows: the luminance-matched
//! control), `grating` (a sinusoidal grating of `wavelength_deg` and
//! `contrast` about the background drifting at `speed_deg_s` along azimuth,
//! or elevation with `"axis": "el"`). Ommatidium directions come from the
//! lattice; the disc edge is smoothed over one acceptance angle.
//!
//! `--bio TYPE:field=value` sets a neuron type's bio parameter and
//! `--bio field=value` the network default (`aarnn_bio`), for controls.
//! `--sensory-type NAME` moves every sensory channel node to a new type copied
//! from its current one (the afferent neurons keep theirs), so `--bio NAME:...`
//! changes only the stimulus-to-afferent coupling. `--cell-spikes PATH`
//! writes every hidden cell's spike count per block. Each
//! block also reports a census of every hidden cell by region (spiking
//! cells' rate distribution and membrane potential; graded cells counted
//! apart).
//!
//! ```text
//! cargo run --release --features growth3d,morpho --example fly_pathway_probe -- \
//!   --network banc_v888_complete.snapshot.json --protocol vision.json --out vision_banc.json \
//!   [--net aarnn_neuromod_transmission_enabled=false] [--seed 7] [--bin-ms 10]
//! ```
use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{Runner, decode_snapshot_with_profile_backfill};
use aarnn_rust::sim::{Learning, NeuronModel};
use serde::Deserialize;
use serde_json::{Value, json};

/// Spike-equivalent release (model Hz) of a photoreceptor at full
/// depolarisation, as `fly_pair_brains`.
const PHOTORECEPTOR_RELEASE_HZ: f64 = 100.0 / std::f64::consts::SQRT_2 / 2.0;

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct SpikeStim {
    channels: String,
    hz: f64,
    /// Pulsed delivery: `pulse_ms` on every `ipi_ms` (0 = continuous).
    pulse_ms: f64,
    ipi_ms: f64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct EyeStim {
    pattern: String,
    eye: String,
    level: f64,
    az_deg: f64,
    el_deg: f64,
    l_over_v_ms: f64,
    theta0_deg: f64,
    theta1_deg: f64,
    dark: f64,
    /// `grating`: spatial period (deg), drift speed (deg/s; positive moves
    /// towards larger azimuth, or elevation with `axis` "el"), Michelson
    /// contrast about the background.
    wavelength_deg: f64,
    speed_deg_s: f64,
    contrast: f64,
    axis: String,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Depolarise {
    types: String,
    hz: f64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Block {
    name: String,
    ms: f64,
    spikes: Vec<SpikeStim>,
    eye: Option<EyeStim>,
    depolarise: Vec<Depolarise>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Protocol {
    eye_background: f64,
    lattice: String,
    groups: BTreeMap<String, String>,
    blocks: Vec<Block>,
}

#[derive(Deserialize, Default)]
struct Labels {
    #[serde(default)]
    hidden_nodes: Vec<String>,
    #[serde(default)]
    sensory_nodes: Vec<String>,
}

/// `*` matches any run of characters; a comma separates alternatives.
fn glob_any(patterns: &str, s: &str) -> bool {
    patterns
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .any(|p| glob(p, s))
}

fn glob(p: &str, s: &str) -> bool {
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return p == s;
    }
    let mut rest = s;
    for (i, part) in parts.iter().enumerate() {
        if i == 0 {
            match rest.strip_prefix(part) {
                Some(r) => rest = r,
                None => return false,
            }
        } else if i == parts.len() - 1 {
            return rest.ends_with(part);
        } else {
            match rest.find(part) {
                Some(k) => rest = &rest[k + part.len()..],
                None => return false,
            }
        }
    }
    true
}

/// Whether a hidden label `region:type:side:id` matches `patterns`: comma
/// separated type globs, each optionally restricted to one side
/// (`LPLC2@R`).
fn label_matches(patterns: &str, label: &str) -> bool {
    let mut f = label.split(':');
    let _region = f.next();
    let t = f.next().unwrap_or("");
    let side = f.next().unwrap_or("");
    patterns
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .any(|p| match p.split_once('@') {
            Some((tp, sd)) => sd == side && glob(tp, t),
            None => glob(p, t),
        })
}

struct Args {
    network: PathBuf,
    protocol: PathBuf,
    out: PathBuf,
    seed: u64,
    bin_ms: f64,
    net_set: Vec<(String, Value)>,
    /// `(type name or "*" for net.aarnn_bio, field, value)`.
    bio_set: Vec<(String, String, Value)>,
    /// Neuron type given to every sensory channel node (a copy of the
    /// channels' current type), so `--bio` can tune the stimulus-to-afferent
    /// coupling apart from the afferent neurons, which share the type.
    sensory_type: Option<String>,
    /// Write every hidden cell's spike count per block here.
    cell_spikes: Option<PathBuf>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        network: PathBuf::new(),
        protocol: PathBuf::new(),
        out: PathBuf::from("pathway_probe.json"),
        seed: 7,
        bin_ms: 10.0,
        net_set: Vec::new(),
        bio_set: Vec::new(),
        sensory_type: None,
        cell_spikes: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--network" => a.network = v()?.into(),
            "--protocol" => a.protocol = v()?.into(),
            "--out" => a.out = v()?.into(),
            "--seed" => a.seed = v()?.parse().map_err(|_| "seed")?,
            "--bin-ms" => a.bin_ms = v()?.parse().map_err(|_| "bin-ms")?,
            "--net" => {
                let kv = v()?;
                let (k, val) = kv
                    .split_once('=')
                    .ok_or(format!("--net {kv}: field=value"))?;
                let val = serde_json::from_str(val).unwrap_or_else(|_| Value::String(val.into()));
                a.net_set.push((k.to_string(), val));
            }
            "--bio" => {
                // TYPE:field=value (a neuron type's bio params) or field=value
                // (the network's default aarnn_bio)
                let kv = v()?;
                let (k, val) = kv
                    .split_once('=')
                    .ok_or(format!("--bio {kv}: [TYPE:]field=value"))?;
                let (t, f) = k.rsplit_once(':').unwrap_or(("*", k));
                let val = serde_json::from_str(val).unwrap_or_else(|_| Value::String(val.into()));
                a.bio_set.push((t.to_string(), f.to_string(), val));
            }
            "--sensory-type" => a.sensory_type = Some(v()?),
            "--cell-spikes" => a.cell_spikes = Some(v()?.into()),
            o => return Err(format!("unknown argument {o}")),
        }
    }
    if a.network.as_os_str().is_empty() || a.protocol.as_os_str().is_empty() {
        return Err("--network and --protocol are required".into());
    }
    Ok(a)
}

/// One eye channel: sensory index, eye (0 left, 1 right), direction.
struct EyeChannel {
    index: usize,
    eye: usize,
    dir: [f64; 3],
}

fn unit(az: f64, el: f64) -> [f64; 3] {
    [el.cos() * az.cos(), el.cos() * az.sin(), el.sin()]
}

fn angle(a: &[f64; 3], b: &[f64; 3]) -> f64 {
    (a[0] * b[0] + a[1] * b[1] + a[2] * b[2])
        .clamp(-1.0, 1.0)
        .acos()
}

/// Eye channels (`dros_s_eye_{l|r}_{id}_{r16|r7|r8}`) with their ommatidium
/// directions from the lattice.
fn eye_channels(sensory: &[String], lattice: &str) -> Result<(Vec<EyeChannel>, f64), String> {
    if lattice.is_empty() {
        return Ok((Vec::new(), 0.08));
    }
    let v: Value = serde_json::from_str(
        &std::fs::read_to_string(lattice).map_err(|e| format!("{lattice}: {e}"))?,
    )
    .map_err(|e| format!("{lattice}: {e}"))?;
    let fwhm = v["acceptance_fwhm_rad"].as_f64().unwrap_or(0.08);
    let mut dirs: [BTreeMap<u64, [f64; 3]>; 2] = [BTreeMap::new(), BTreeMap::new()];
    for e in v["eyes"].as_array().ok_or("lattice has no eyes")? {
        let s = if e["side"] == "left" { 0 } else { 1 };
        for o in e["ommatidia"].as_array().ok_or("eye has no ommatidia")? {
            let id = o["id"].as_u64().ok_or("ommatidium id")?;
            let az = o["az_rad"].as_f64().ok_or("az_rad")?;
            let el = o["el_rad"].as_f64().ok_or("el_rad")?;
            dirs[s].insert(id, unit(az, el));
        }
    }
    let mut out = Vec::new();
    for (i, l) in sensory.iter().enumerate() {
        let Some(rest) = l.strip_prefix("dros_s_eye_") else {
            continue;
        };
        let mut f = rest.split('_');
        let (Some(side), Some(id)) = (f.next(), f.next()) else {
            continue;
        };
        let eye = if side == "l" { 0 } else { 1 };
        let Ok(id) = id.parse::<u64>() else {
            continue;
        };
        let Some(dir) = dirs[eye].get(&id) else {
            return Err(format!("{l}: ommatidium {id} is not in the lattice"));
        };
        out.push(EyeChannel {
            index: i,
            eye,
            dir: *dir,
        });
    }
    Ok((out, fwhm))
}

/// Graded level of one eye channel at time `t_ms` into the block.
fn eye_level(st: &EyeStim, ch: &EyeChannel, t_ms: f64, block_ms: f64, bg: f64, fwhm: f64) -> f64 {
    let on_eye = match st.eye.as_str() {
        "l" => ch.eye == 0,
        "r" => ch.eye == 1,
        _ => true,
    };
    if !on_eye {
        return bg;
    }
    let disc = |theta_half: f64| -> f64 {
        // 1 inside the disc, 0 outside, smoothed over one acceptance angle
        let c = unit(st.az_deg.to_radians(), st.el_deg.to_radians());
        let d = angle(&c, &ch.dir);
        let x = ((theta_half + fwhm / 2.0 - d) / fwhm).clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    // angular size of an object approaching at constant speed, reaching
    // theta1 at the end of the block
    let loom_theta = |t: f64| -> f64 {
        let lv = st.l_over_v_ms.max(1.0);
        let th0 = st.theta0_deg.to_radians();
        let th1 = st.theta1_deg.to_radians();
        // time to contact at which theta = th1 is the block end
        let tc_end = lv / (th1 / 2.0).tan();
        let tc_start = lv / (th0 / 2.0).tan();
        let span = (tc_start - tc_end).max(1e-9);
        // map block time onto [tc_start, tc_end]
        let tc = tc_start - span * (t / block_ms).clamp(0.0, 1.0);
        2.0 * (lv / tc).atan()
    };
    match st.pattern.as_str() {
        "flash" => st.level,
        "loom" => {
            let w = disc(loom_theta(t_ms) / 2.0);
            bg + (st.dark - bg) * w
        }
        "recede" => {
            let w = disc(loom_theta(block_ms - t_ms) / 2.0);
            bg + (st.dark - bg) * w
        }
        "dim" => {
            // the final disc, darkened by the looming disc's covered solid-angle fraction
            let th = loom_theta(t_ms) / 2.0;
            let th1 = st.theta1_deg.to_radians() / 2.0;
            let frac = (1.0 - th.cos()) / (1.0 - th1.cos()).max(1e-9);
            let w = disc(th1);
            bg + (st.dark - bg) * w * frac.clamp(0.0, 1.0)
        }
        "grating" => {
            // sinusoidal luminance grating drifting along azimuth (or elevation)
            let along = if st.axis == "el" {
                ch.dir[2].clamp(-1.0, 1.0).asin().to_degrees()
            } else {
                ch.dir[1].atan2(ch.dir[0]).to_degrees()
            };
            let lambda = st.wavelength_deg.max(1.0);
            let phase = (along - st.speed_deg_s * t_ms / 1000.0) / lambda;
            bg * (1.0 + st.contrast.clamp(0.0, 1.0) * (std::f64::consts::TAU * phase).sin())
        }
        _ => bg,
    }
}

struct Group {
    name: String,
    cells: Vec<usize>,
    spikes: u64,
    graded: f64,
    graded_n: usize,
    active: Vec<bool>,
    bins: Vec<f64>,
    bin_spikes: u64,
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let t_load = Instant::now();
    let proto: Protocol = serde_json::from_str(
        &std::fs::read_to_string(&a.protocol).map_err(|e| format!("protocol: {e}"))?,
    )
    .map_err(|e| format!("protocol: {e}"))?;
    let raw =
        std::fs::read_to_string(&a.network).map_err(|e| format!("{}: {e}", a.network.display()))?;
    let labels = {
        let key = "\"connectome_labels\":";
        let at = raw.rfind(key).ok_or("network has no connectome_labels")?;
        let mut de = serde_json::Deserializer::from_str(&raw[at + key.len()..]);
        let l: Labels = serde::Deserialize::deserialize(&mut de).map_err(|e| e.to_string())?;
        l
    };
    let mut snap = decode_snapshot_with_profile_backfill(&raw).map_err(|e| e.to_string())?;
    drop(raw);
    if !a.net_set.is_empty() {
        let mut v = serde_json::to_value(&snap.net).map_err(|e| e.to_string())?;
        let obj = v.as_object_mut().ok_or("net is not an object")?;
        for (k, val) in &a.net_set {
            if !obj.contains_key(k) {
                return Err(format!("no network field {k}"));
            }
            obj.insert(k.clone(), val.clone());
        }
        snap.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    if let Some(name) = &a.sensory_type {
        let topo = snap
            .topo
            .as_mut()
            .ok_or("--sensory-type: the snapshot has no topology")?;
        let from = topo
            .sensory_nodes
            .first()
            .and_then(|n| n.type_name.clone())
            .ok_or("--sensory-type: the sensory nodes have no type")?;
        if snap.net.neuron_types.iter().all(|t| &t.name != name) {
            let mut t = snap
                .net
                .neuron_types
                .iter()
                .find(|t| t.name == from)
                .cloned()
                .ok_or(format!("--sensory-type: no neuron type {from}"))?;
            t.name = name.clone();
            snap.net.neuron_types.push(t);
        }
        for n in topo.sensory_nodes.iter_mut() {
            n.type_name = Some(name.clone());
        }
    }
    if !a.bio_set.is_empty() {
        let mut v = serde_json::to_value(&snap.net).map_err(|e| e.to_string())?;
        for (t, f, val) in &a.bio_set {
            let target = if t == "*" {
                v.get_mut("aarnn_bio")
            } else {
                v.get_mut("neuron_types")
                    .and_then(Value::as_array_mut)
                    .and_then(|ts| {
                        ts.iter_mut()
                            .find(|x| x.get("name").and_then(Value::as_str) == Some(t.as_str()))
                    })
                    .and_then(|x| x.get_mut("bio_params"))
            }
            .ok_or(format!("--bio: no bio params for type {t}"))?;
            if target.is_null() {
                *target = json!({});
            }
            target
                .as_object_mut()
                .ok_or(format!("--bio: bio params of {t} are not an object"))?
                .insert(f.clone(), val.clone());
        }
        snap.net = serde_json::from_value(v).map_err(|e| format!("--bio: {e}"))?;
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
    let load_s = t_load.elapsed().as_secs_f64();
    let n_s = runner.net.num_sensory_neurons;
    let hidden0 = runner.v_h.first().map(|v| v.len()).unwrap_or(0);
    if labels.sensory_nodes.len() != n_s {
        return Err(format!(
            "{} sensory labels for {n_s} sensory cells",
            labels.sensory_nodes.len()
        ));
    }
    let pass_through = matches!(
        runner.net.spike_io.input_strategy,
        aarnn_rust::spike_io::profiles::SpikeInputEncodingStrategy::Threshold
    );
    let (eye, fwhm) = eye_channels(&labels.sensory_nodes, &proto.lattice)?;
    let mut is_graded = vec![false; n_s];
    for e in &eye {
        is_graded[e.index] = true;
    }
    let mut groups: Vec<Group> = proto
        .groups
        .iter()
        .map(|(name, pat)| {
            let cells: Vec<usize> = labels
                .hidden_nodes
                .iter()
                .enumerate()
                .filter(|(_, l)| label_matches(pat, l))
                .map(|(j, _)| j)
                .filter(|&j| j < hidden0)
                .collect();
            Group {
                name: name.clone(),
                active: vec![false; cells.len()],
                cells,
                spikes: 0,
                graded: 0.0,
                graded_n: 0,
                bins: Vec::new(),
                bin_spikes: 0,
            }
        })
        .collect();
    let mut effective_net = serde_json::to_value(&runner.net).unwrap_or(Value::Null);
    if let Some(o) = effective_net.as_object_mut() {
        o.remove("brain_regions");
        o.remove("neuron_types");
    }
    let info = json!({
        "network": a.network, "protocol": a.protocol, "load_s": load_s,
        "sensory": n_s, "hidden": hidden0, "eye_channels": eye.len(),
        "pass_through": pass_through,
        "growth_enabled": runner.net.growth_enabled,
        "plasticity_enabled": runner.net.aarnn_plasticity_enabled,
        "neuromod_transmission_enabled": runner.net.aarnn_neuromod_transmission_enabled,
        "neuromod_env_enabled": runner.net.aarnn_neuromod_env_enabled,
        "depth": runner.net.aarnn_layer_depth,
        "net_set": a.net_set.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<serde_json::Map<_, _>>(),
        "bio_set": a.bio_set.iter().map(|(t, f, v)| json!([t, f, v])).collect::<Vec<_>>(),
        "sensory_type": a.sensory_type,
        "effective_net": effective_net,
        "groups": groups.iter().map(|g| (g.name.clone(), json!(g.cells.len()))).collect::<serde_json::Map<_, _>>(),
    });
    eprintln!("[probe] {info}");
    for g in &groups {
        if g.cells.is_empty() {
            eprintln!("[probe] warning: group {} matches no hidden cell", g.name);
        }
    }
    // Census: every hidden cell by its region (the label's first field).
    let mut region_names: Vec<String> = Vec::new();
    let region_of: Vec<usize> = labels
        .hidden_nodes
        .iter()
        .take(hidden0)
        .map(|l| {
            let r = l.split(':').next().unwrap_or("").to_string();
            match region_names.iter().position(|x| *x == r) {
                Some(i) => i,
                None => {
                    region_names.push(r);
                    region_names.len() - 1
                }
            }
        })
        .collect();
    let graded_cell: Vec<bool> = runner
        .graded_equivalent_rate_h(0)
        .iter()
        .take(hidden0)
        .map(Option::is_some)
        .collect();
    let mut rng = fastrand::Rng::with_seed(a.seed);
    let bin_frames = ((a.bin_ms / 2.0).round() as u64).max(1);
    let mut results = Vec::new();
    let mut cell_counts: Vec<Value> = Vec::new();
    let t_run = Instant::now();
    let mut steps_total = 0u64;
    for b in &proto.blocks {
        let frames = ((b.ms / 2.0).round() as u64).max(1);
        // channel sets of the block's spike stimuli
        let stims: Vec<(Vec<usize>, &SpikeStim)> = b
            .spikes
            .iter()
            .map(|s| {
                let idx: Vec<usize> = labels
                    .sensory_nodes
                    .iter()
                    .enumerate()
                    .filter(|(i, l)| !is_graded[*i] && glob_any(&s.channels, l))
                    .map(|(i, _)| i)
                    .collect();
                (idx, s)
            })
            .collect();
        let depol: Vec<(Vec<usize>, f64)> = b
            .depolarise
            .iter()
            .map(|d| {
                let cells: Vec<usize> = labels
                    .hidden_nodes
                    .iter()
                    .enumerate()
                    .filter(|(j, l)| *j < hidden0 && label_matches(&d.types, l))
                    .map(|(j, _)| j)
                    .collect();
                (cells, d.hz)
            })
            .collect();
        for g in groups.iter_mut() {
            g.spikes = 0;
            g.graded = 0.0;
            g.graded_n = 0;
            g.active.iter_mut().for_each(|x| *x = false);
            g.bins.clear();
            g.bin_spikes = 0;
        }
        let mut hidden_spikes = 0u64;
        let mut cell_spk = vec![0u32; hidden0];
        // per region: V sum, V samples, samples below -80 mV (spiking cells)
        let mut v_acc = vec![(0.0f64, 0u64, 0u64); region_names.len()];
        let t_block = Instant::now();
        for k in 0..frames {
            let t_ms = k as f64 * 2.0;
            let mut input = vec![0i8; n_s];
            for (idx, s) in &stims {
                let on = if s.pulse_ms > 0.0 && s.ipi_ms > 0.0 {
                    (t_ms % s.ipi_ms) < s.pulse_ms
                } else {
                    true
                };
                if !on {
                    continue;
                }
                let p = (s.hz * 0.002).clamp(0.0, 1.0);
                for &i in idx {
                    if rng.f64() < p {
                        input[i] = 1;
                    }
                }
            }
            let mut graded = Vec::with_capacity(eye.len());
            for e in &eye {
                let level = match &b.eye {
                    Some(st) => eye_level(st, e, t_ms, b.ms, proto.eye_background, fwhm),
                    None => proto.eye_background,
                }
                .clamp(0.0, 255.0)
                .round();
                if level > 0.0 {
                    graded.push((e.index, level / 255.0 * PHOTORECEPTOR_RELEASE_HZ));
                }
            }
            let graded_active = !graded.is_empty();
            if !eye.is_empty() {
                let sent = graded.len();
                runner.set_graded_sensory_rates(graded);
                let accepted = runner.graded_sensory_rates().len();
                assert_eq!(
                    accepted,
                    sent,
                    "the runner dropped {} of {sent} graded photoreceptor channels",
                    sent - accepted
                );
            }
            if !pass_through {
                let silent = !graded_active && input.iter().all(|x| *x == 0);
                let floor = if silent { 0.08 } else { 0.01 };
                for (i, x) in input.iter_mut().enumerate() {
                    if *x == 0 && !is_graded[i] && rng.f64() < floor {
                        *x = 1;
                    }
                }
            }
            let zero = vec![0i8; n_s];
            let mut frame_spk = vec![0u8; hidden0];
            for sub in 0..2 {
                for (cells, hz) in &depol {
                    let p = (hz / 1000.0).clamp(0.0, 1.0);
                    for &j in cells {
                        if rng.f64() < p {
                            // Test manipulation (optogenetic-like): depolarise to spike.
                            runner.v_h[0][j] = 40.0;
                        }
                    }
                }
                let out = runner.step_sync(1.0, Some(if sub == 0 { &input } else { &zero }));
                steps_total += 1;
                if let Some(l) = out.spk_h.first() {
                    for (j, x) in l.iter().enumerate().take(hidden0) {
                        if *x != 0 {
                            frame_spk[j] += 1;
                            cell_spk[j] += 1;
                            hidden_spikes += 1;
                        }
                    }
                }
            }
            if k % 10 == 9
                && let Some(v) = runner.v_h.first()
            {
                for (j, &vj) in v.iter().enumerate().take(hidden0) {
                    if !graded_cell.get(j).copied().unwrap_or(false) && region_of.get(j).is_some() {
                        let acc = &mut v_acc[region_of[j]];
                        acc.0 += vj;
                        acc.1 += 1;
                        if vj < -80.0 {
                            acc.2 += 1;
                        }
                    }
                }
            }
            let graded_h = runner.graded_equivalent_rate_h(0);
            for g in groups.iter_mut() {
                let mut gr = 0.0;
                let mut gn = 0usize;
                for (m, &j) in g.cells.iter().enumerate() {
                    let s = u64::from(frame_spk[j]);
                    if s > 0 {
                        g.active[m] = true;
                    }
                    g.spikes += s;
                    g.bin_spikes += s;
                    if let Some(Some(r)) = graded_h.get(j) {
                        gr += r;
                        gn += 1;
                    }
                }
                g.graded += gr;
                g.graded_n = g.graded_n.max(gn);
                if (k + 1) % bin_frames == 0 {
                    let n = g.cells.len().max(1) as f64;
                    g.bins
                        .push(g.bin_spikes as f64 / (n * bin_frames as f64 * 0.002));
                    g.bin_spikes = 0;
                }
            }
        }
        let secs = frames as f64 * 0.002;
        let mut gout = serde_json::Map::new();
        for g in &groups {
            let n = g.cells.len();
            let spiking = n.saturating_sub(g.graded_n).max(1) as f64;
            gout.insert(
                g.name.clone(),
                json!({
                    "cells": n,
                    "hz": g.spikes as f64 / (spiking * secs),
                    "graded_cells": g.graded_n,
                    "graded_hz": if g.graded_n > 0 { g.graded / (g.graded_n as f64 * frames as f64) } else { 0.0 },
                    "frac_active": if n > 0 { g.active.iter().filter(|x| **x).count() as f64 / n as f64 } else { 0.0 },
                    "bins_hz": g.bins.iter().map(|x| (x * 100.0).round() / 100.0).collect::<Vec<_>>(),
                }),
            );
        }
        // Census of the block: spiking cells' rates and membrane potential
        // per region; graded cells are counted apart.
        let mut census = serde_json::Map::new();
        let v_now = runner.v_h.first().cloned().unwrap_or_default();
        for (ri, rname) in region_names.iter().enumerate() {
            let mut hz: Vec<f64> = Vec::new();
            let mut vs: Vec<f64> = Vec::new();
            let mut graded_n = 0usize;
            for j in 0..hidden0 {
                if region_of[j] != ri {
                    continue;
                }
                if graded_cell[j] {
                    graded_n += 1;
                    continue;
                }
                hz.push(f64::from(cell_spk[j]) / secs);
                if let Some(v) = v_now.get(j) {
                    vs.push(*v);
                }
            }
            hz.sort_by(f64::total_cmp);
            vs.sort_by(f64::total_cmp);
            let q = |x: &[f64], f: f64| -> f64 {
                if x.is_empty() {
                    0.0
                } else {
                    x[((x.len() - 1) as f64 * f).round() as usize]
                }
            };
            let n = hz.len().max(1) as f64;
            let (vsum, vn, vlow) = v_acc[ri];
            census.insert(
                rname.clone(),
                json!({
                    "spiking_cells": hz.len(), "graded_cells": graded_n,
                    "mean_hz": hz.iter().sum::<f64>() / n,
                    "median_hz": q(&hz, 0.5), "p90_hz": q(&hz, 0.9), "p99_hz": q(&hz, 0.99),
                    "max_hz": hz.last().copied().unwrap_or(0.0),
                    "frac_silent": hz.iter().filter(|x| **x == 0.0).count() as f64 / n,
                    "frac_over_1hz": hz.iter().filter(|x| **x > 1.0).count() as f64 / n,
                    "frac_over_10hz": hz.iter().filter(|x| **x > 10.0).count() as f64 / n,
                    "v_mean_mv": if vn > 0 { vsum / vn as f64 } else { 0.0 },
                    "frac_v_below_minus80": if vn > 0 { vlow as f64 / vn as f64 } else { 0.0 },
                    "v_end_p5_mv": q(&vs, 0.05), "v_end_p50_mv": q(&vs, 0.5), "v_end_p95_mv": q(&vs, 0.95),
                }),
            );
        }
        let wall = t_block.elapsed().as_secs_f64();
        let r = json!({
            "name": b.name, "ms": b.ms,
            "stimulus_channels": stims.iter().map(|(i, _)| i.len()).collect::<Vec<_>>(),
            "depolarised_cells": depol.iter().map(|(c, _)| c.len()).collect::<Vec<_>>(),
            "hidden_hz": hidden_spikes as f64 / (hidden0.max(1) as f64 * secs),
            "neuromod_levels": runner.neuromod_levels(),
            "neuromod_sample": runner.neuromod_sample,
            "hidden_cells_now": runner.v_h.iter().map(|v| v.len()).sum::<usize>(),
            "wall_s": wall,
            "ms_per_step": wall * 1000.0 / (frames as f64 * 2.0),
            "groups": gout,
            "census": census,
        });
        eprintln!(
            "[probe] block {} done: {:.1} s wall ({:.0} ms/step), hidden {:.2} Hz",
            b.name,
            wall,
            wall * 1000.0 / (frames as f64 * 2.0),
            hidden_spikes as f64 / (hidden0.max(1) as f64 * secs)
        );
        results.push(r);
        if let Some(path) = &a.cell_spikes {
            cell_counts.push(json!({"name": b.name, "ms": b.ms, "counts": cell_spk}));
            let doc = json!({"network": a.network, "hidden": hidden0, "blocks": cell_counts});
            std::fs::write(path, serde_json::to_string(&doc).unwrap())
                .map_err(|e| e.to_string())?;
        }
        let partial = json!({"info": info, "blocks": results, "complete": false});
        std::fs::write(&a.out, serde_json::to_string_pretty(&partial).unwrap())
            .map_err(|e| e.to_string())?;
    }
    let run_s = t_run.elapsed().as_secs_f64();
    let doc = json!({
        "info": info, "blocks": results, "complete": true,
        "run_s": run_s, "steps": steps_total,
        "ms_per_step": run_s * 1000.0 / steps_total.max(1) as f64,
        "plasticity_site_stats": runner.dopamine_site_stats,
    });
    let mut f = std::fs::File::create(&a.out).map_err(|e| e.to_string())?;
    f.write_all(serde_json::to_string_pretty(&doc).unwrap().as_bytes())
        .map_err(|e| e.to_string())?;
    eprintln!("[probe] wrote {} ({run_s:.0} s)", a.out.display());
    Ok(())
}
