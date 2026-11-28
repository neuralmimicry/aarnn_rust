// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `platynereis-trials`: closed-loop trials of the Platynereis connectome
//! model in the native MuJoCo larva (`platynereis_larva`).
//!
//! The network runs through the explorer's execution path
//! (`aarnn_explorer::exec::run_with`: same encoder, two runner steps per 2 ms
//! frame, same output read-out), so a closed-loop trial executes the network
//! exactly as the open-loop contract does. Each frame the closure applies the
//! previous frame's effector outputs to the body, advances MuJoCo by one 2 ms
//! step and returns the body's transducer readings (adapter `legacy-larva-*`).
//!
//! Body binding (`platynereis-effector-pool-v1`): every effector output cell
//! is bound by its group (sparse document `group`, `side`, `region`,
//! `body_um`): ciliated cells to the nearest ciliary sector of their band (by
//! azimuth about the body axis), longitudinal muscles to the trunk bends,
//! parapodial muscles to the chaetal bundle of their segment and side. A
//! sector's beat is the mean `beat_factor` of its cells (the band mean when
//! no cell maps to it). Effectors of other groups drive nothing.
//!
//! `--brainless` runs the body with resting beating (body calibration).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use aarnn_embodiment::aer::Model;
use aarnn_embodiment::larva::{self, Habitat, Pulse};
use aarnn_explorer::exec::{self, RunSpec};
use aarnn_mujoco::legacy::Senses;
use aarnn_mujoco::native::Physics;
use anyhow::{Context, Result, anyhow, bail};
use clap::Parser;
use serde_json::{Value, json};

/// Contract conditions shared with `platynereis suite`.
#[allow(dead_code)]
#[path = "suite.rs"]
mod suite;

#[derive(Parser)]
#[command(name = "platynereis-trials")]
struct Cli {
    /// Generated body (sim/content/embodiments/generated/platynereis_larva.xml).
    #[arg(long)]
    model: PathBuf,
    /// Converted network (aarnn-explorer-sparse-v1) for the output binding.
    #[arg(long)]
    sparse: Option<PathBuf>,
    /// Explorer project and source name of the network to run.
    #[arg(long)]
    project: Option<PathBuf>,
    #[arg(long)]
    source: Option<String>,
    /// Or a native snapshot file (e.g. `aarnn-explorer derive --write`).
    #[arg(long)]
    network: Option<PathBuf>,
    /// Neuron IDs to remove (one per line), lowered before the run.
    #[arg(long)]
    remove: Option<PathBuf>,
    /// Resting beating, no network.
    #[arg(long)]
    brainless: bool,
    /// swim | light-side | light-top | uv | pressure | startle | all
    #[arg(long, default_value = "all")]
    condition: String,
    #[arg(long, value_delimiter = ',', default_value = "1")]
    seeds: Vec<u64>,
    /// Override the condition length (s).
    #[arg(long)]
    seconds: Option<f64>,
    #[arg(long)]
    out: PathBuf,
    /// Also write each trial's trajectory (every 10th frame).
    #[arg(long)]
    trajectory: bool,
    /// Label stored in the result.
    #[arg(long, default_value = "")]
    label: String,
    /// Open-loop probe of the contract conditions instead of closed-loop
    /// trials: per-group effector activity, active cells, step cost.
    #[arg(long)]
    probe: bool,
    /// Probe: multiply hidden->hidden and hidden->output weights.
    #[arg(long, default_value = "1")]
    w_scale: f64,
    /// Probe: multiply transducer (sensory->hidden) weights.
    #[arg(long, default_value = "1")]
    in_scale: f64,
    /// Probe: add to the tonic current of ciliated cells (types EFF:<band>).
    #[arg(long, default_value = "0")]
    cilia_tonic: f64,
}

fn scale_matrix(m: &mut Value, f: f64) {
    if let Some(d) = m["data"].as_array_mut() {
        for x in d.iter_mut() {
            if let Some(v) = x.as_f64() {
                *x = json!(v * f);
            }
        }
    }
}

/// Open-loop probe of the six contract conditions (suite.rs timings).
fn probe(cli: &Cli, snap: &Value, sparse: &Value) -> Result<Value> {
    let mut snap = snap.clone();
    if cli.w_scale != 1.0 {
        for m in snap["w_hh_rec"].as_array_mut().into_iter().flatten() {
            scale_matrix(m, cli.w_scale);
        }
        scale_matrix(&mut snap["w_out"], cli.w_scale);
    }
    if cli.in_scale != 1.0 {
        scale_matrix(&mut snap["w_in"], cli.in_scale);
    }
    if cli.cilia_tonic != 0.0 {
        for t in snap["net"]["neuron_types"]
            .as_array_mut()
            .into_iter()
            .flatten()
        {
            let name = t["name"].as_str().unwrap_or("").to_string();
            if [
                "prototroch",
                "akrotroch",
                "metatroch",
                "crescentcell",
                "paratroch",
            ]
            .iter()
            .any(|b| name == format!("EFF:{b}"))
            {
                let v = t["bio_params"]["tonic_current"].as_f64().unwrap_or(0.0);
                t["bio_params"]["tonic_current"] = json!(v + cli.cilia_tonic);
            }
        }
    }
    let labels = &snap["connectome_labels"];
    let list = |k: &str| -> Vec<String> {
        labels[k]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (sens, hid, outs) = (
        list("sensory_nodes"),
        list("hidden_nodes"),
        list("output_nodes"),
    );
    let meta: BTreeMap<&str, &Value> = sparse["neurons"]
        .as_array()
        .context("sparse neurons")?
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let group = |id: &str| -> String {
        meta.get(id)
            .and_then(|n| n["group"].as_str().or(n["cell_type"].as_str()))
            .unwrap_or("?")
            .to_string()
    };
    let mut rows = Vec::new();
    for c in &suite::CONDITIONS {
        let n_frames = (suite::DURATION_MS / 2) as usize;
        let mut frames = vec![vec![0.0f32; sens.len()]; n_frames];
        for (ch, a, b, v) in c.stimulus {
            let i = sens
                .iter()
                .position(|s| s == ch)
                .context("stimulus channel")?;
            for f in (*a / 2) as usize..(*b / 2) as usize {
                frames[f][i] = *v as f32;
            }
        }
        let spec = RunSpec {
            seed: cli.seeds.first().copied().unwrap_or(1),
            frames,
            background_p: 0.0,
            noise_seed: 1,
            record_events: true,
            graded_events: false,
            plasticity_policy: "frozen".into(),
            silence: vec![],
        };
        let r = exec::run(&snap, &spec)?;
        let s0 = sens.len() as u32;
        let mut spikes = vec![0u64; hid.len()];
        for e in &r.events {
            if e.neuron >= s0 && ((e.neuron - s0) as usize) < hid.len() {
                spikes[(e.neuron - s0) as usize] += 1;
            }
        }
        let active = spikes.iter().filter(|&&x| x > 0).count();
        let mut by_type: BTreeMap<String, (u64, usize)> = BTreeMap::new();
        for (j, &n) in spikes.iter().enumerate() {
            if n > 0 {
                let e = by_type.entry(group(&hid[j])).or_default();
                e.0 += n;
                e.1 += 1;
            }
        }
        let (w0, w1) = ((c.window.0 / 2) as usize, (c.window.1 / 2) as usize);
        let mut by_group: BTreeMap<String, (f64, usize)> = BTreeMap::new();
        for (k, id) in outs.iter().enumerate() {
            let m = r.output_series[w0..w1]
                .iter()
                .map(|f| f[k] as f64)
                .sum::<f64>()
                / (w1 - w0) as f64;
            let e = by_group.entry(group(id)).or_default();
            e.0 += m;
            e.1 += 1;
        }
        let mut top: Vec<(String, u64, usize)> =
            by_type.into_iter().map(|(k, (s, n))| (k, s, n)).collect();
        top.sort_by(|a, b| b.1.cmp(&a.1));
        top.truncate(25);
        rows.push(json!({
            "condition": c.id, "hidden_active": active, "hidden": hid.len(),
            "hidden_spikes": r.hidden_spikes, "step_ns_p50": r.step_ns_p50, "wall_ms": r.wall_ms,
            "output_group_mean": by_group.iter().map(|(k, (s, n))| (k.clone(), json!(s / *n as f64))).collect::<serde_json::Map<_, _>>(),
            "top_active_types": top,
        }));
        eprintln!(
            "{}: active {active}/{} spikes {} step p50 {} us",
            c.id,
            hid.len(),
            r.hidden_spikes,
            r.step_ns_p50 / 1000
        );
    }
    Ok(
        json!({"schema": "platynereis-probe-v1", "w_scale": cli.w_scale, "in_scale": cli.in_scale,
              "cilia_tonic": cli.cilia_tonic, "conditions": rows}),
    )
}

const DT: f64 = 0.002;

struct Condition {
    id: &'static str,
    seconds: f64,
    /// Stimulus onset (s); metrics compare after onset with before.
    onset: f64,
    what: &'static str,
}

const CONDITIONS: [Condition; 6] = [
    Condition {
        id: "swim",
        seconds: 12.0,
        onset: 2.0,
        what: "darkness: free helical swimming",
    },
    Condition {
        id: "light-side",
        seconds: 20.0,
        onset: 2.0,
        what: "cyan light from the +y side (phototaxis)",
    },
    Condition {
        id: "light-top",
        seconds: 16.0,
        onset: 2.0,
        what: "cyan light from above",
    },
    Condition {
        id: "uv",
        seconds: 20.0,
        onset: 2.0,
        what: "non-directional UV-violet (UV avoidance)",
    },
    Condition {
        id: "pressure",
        seconds: 12.0,
        onset: 4.0,
        what: "+100 mbar pressure step (barotaxis)",
    },
    Condition {
        id: "startle",
        seconds: 6.0,
        onset: 3.0,
        what: "200 ms water vibration (startle)",
    },
];

fn habitat_for(base: &Habitat, c: &Condition, t_end: f64) -> Habitat {
    let mut h = base.clone();
    let on = |v: f64| {
        vec![Pulse {
            start_s: c.onset,
            end_s: t_end + 1.0,
            value: v,
        }]
    };
    h.light.cyan = 0.0;
    h.light.uv = 0.0;
    h.light.schedule = vec![];
    match c.id {
        "light-side" => {
            h.light.direction = [0.0, -1.0, 0.0];
            h.light.cyan = 0.8;
            h.light.schedule = on(1.0);
        }
        "light-top" => {
            h.light.direction = [0.0, 0.0, -1.0];
            h.light.cyan = 0.8;
            h.light.schedule = on(1.0);
        }
        "uv" => {
            // Non-directional: the eyes see it from above; the cPRCs are
            // non-directional.
            h.light.direction = [0.0, 0.0, -1.0];
            h.light.uv = 0.8;
            h.light.schedule = on(1.0);
        }
        "pressure" => h.pressure_steps = on(100.0),
        "startle" => {
            h.vibration = vec![Pulse {
                start_s: c.onset,
                end_s: c.onset + 0.2,
                value: 1.0,
            }]
        }
        _ => {}
    }
    h
}

/// Output cell -> body channel binding.
#[derive(Default)]
struct Binding {
    /// (output index, generator index)
    cilia: Vec<(usize, usize)>,
    pitch_dorsal: Vec<usize>,
    pitch_ventral: Vec<usize>,
    yaw_right: Vec<usize>,
    yaw_left: Vec<usize>,
    /// Chaetal bundles in body order (sg1l, sg1r, ..., sg3r).
    chaeta: Vec<Vec<usize>>,
    unbound: BTreeMap<String, usize>,
}

fn circular(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(std::f64::consts::TAU);
    d.min(std::f64::consts::TAU - d)
}

fn bind(output_ids: &[String], sparse: &Value, h: &Habitat) -> Result<Binding> {
    let meta: BTreeMap<&str, &Value> = sparse["neurons"]
        .as_array()
        .context("sparse neurons")?
        .iter()
        .filter_map(|n| Some((n["id"].as_str()?, n)))
        .collect();
    let mut b = Binding {
        chaeta: vec![Vec::new(); 6],
        ..Default::default()
    };
    for (k, id) in output_ids.iter().enumerate() {
        let n = meta
            .get(id.as_str())
            .with_context(|| format!("output {id} not in the sparse document"))?;
        let group = n["group"].as_str().unwrap_or("");
        let side = n["side"].as_str().unwrap_or("");
        let seg = n["region"].as_str().unwrap_or("");
        let body = n["body_um"].as_array();
        let (y, z) = (
            body.and_then(|a| a.get(1)?.as_f64()).unwrap_or(0.0),
            body.and_then(|a| a.get(2)?.as_f64()).unwrap_or(0.0),
        );
        match n["mechanics"].as_str().unwrap_or("none") {
            "cilia" => {
                let az = y.atan2(z);
                let g = h
                    .cilia
                    .generators
                    .iter()
                    .enumerate()
                    .filter(|(_, g)| g.band == group)
                    .min_by(|a, b| {
                        circular(a.1.azimuth_rad, az).total_cmp(&circular(b.1.azimuth_rad, az))
                    })
                    .map(|(i, _)| i)
                    .with_context(|| format!("no ciliary generator for band {group}"))?;
                b.cilia.push((k, g));
            }
            "bend" => {
                if group == "longitudinal_dorsal" {
                    b.pitch_dorsal.push(k);
                } else {
                    b.pitch_ventral.push(k);
                }
                match side {
                    "left_side" => b.yaw_left.push(k),
                    "right_side" => b.yaw_right.push(k),
                    _ => {}
                }
            }
            "chaeta" => {
                let s = match seg {
                    "segment_1" => Some(0),
                    "segment_2" => Some(1),
                    "segment_3" => Some(2),
                    _ => None,
                };
                let lr = match side {
                    "left_side" => Some(0),
                    "right_side" => Some(1),
                    _ => None,
                };
                match (s, lr) {
                    (Some(s), Some(lr)) => b.chaeta[2 * s + lr].push(k),
                    _ => *b.unbound.entry(format!("chaeta {seg} {side}")).or_default() += 1,
                }
            }
            _ => *b.unbound.entry(group.to_string()).or_default() += 1,
        }
    }
    Ok(b)
}

fn mean(xs: &[usize], out: &[f32]) -> f64 {
    if xs.is_empty() {
        return 0.0;
    }
    xs.iter().map(|&k| out[k] as f64).sum::<f64>() / xs.len() as f64
}

/// Body controls from one frame of outputs: (muscle controls in actuator
/// order, beat factor per generator).
fn controls(b: &Binding, h: &Habitat, out: &[f32]) -> (Vec<f64>, Vec<f64>) {
    let pitch = mean(&b.pitch_dorsal, out) - mean(&b.pitch_ventral, out);
    let yaw = mean(&b.yaw_right, out) - mean(&b.yaw_left, out);
    let mut m = vec![pitch.clamp(-1.0, 1.0), yaw.clamp(-1.0, 1.0)];
    for c in &b.chaeta {
        m.push(mean(c, out).clamp(0.0, 1.0));
    }
    let n = h.cilia.generators.len();
    let mut sum = vec![0.0; n];
    let mut cnt = vec![0usize; n];
    let mut band: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    for &(k, g) in &b.cilia {
        let f = larva::beat_factor(&h.cilia, out[k] as f64);
        sum[g] += f;
        cnt[g] += 1;
        let e = band.entry(h.cilia.generators[g].band.as_str()).or_default();
        e.0 += f;
        e.1 += 1;
    }
    let beats = (0..n)
        .map(|g| {
            if cnt[g] > 0 {
                sum[g] / cnt[g] as f64
            } else {
                band.get(h.cilia.generators[g].band.as_str())
                    .map(|(s, c)| s / *c as f64)
                    .unwrap_or(1.0)
            }
        })
        .collect();
    (m, beats)
}

fn rotate(r: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (0..3).map(|j| r[i][j] * v[j]).sum())
}

struct Body {
    physics: Physics,
    model: Model,
    senses: Senses,
    actuators: Vec<usize>,
    gen_body: Vec<usize>,
    head: usize,
    chaeta_q: Vec<usize>,
    step: u64,
}

impl Body {
    fn load(path: &Path, h: &Habitat, seed: u64) -> Result<Self> {
        let mut model = aarnn_mujoco::schema::load_model(path).map_err(|e| anyhow!(e))?;
        if let Some(s) = model.scene.as_mut() {
            s.larva = Some(h.clone());
        }
        let mut physics = Physics::load(path).map_err(|e| anyhow!(e))?;
        let actuators = model
            .actuators
            .iter()
            .map(|a| physics.actuator(&a.name).map_err(|e| anyhow!(e)))
            .collect::<Result<Vec<_>>>()?;
        let gen_body = h
            .cilia
            .generators
            .iter()
            .map(|g| physics.body(&g.body).map_err(|e| anyhow!(e)))
            .collect::<Result<Vec<_>>>()?;
        let head = physics.body("head").map_err(|e| anyhow!(e))?;
        let chaeta_q = model
            .actuators
            .iter()
            .filter(|a| a.joint.starts_with("chaeta_"))
            .map(|a| {
                physics
                    .joint(&a.joint)
                    .map(|(q, _)| q)
                    .map_err(|e| anyhow!(e))
            })
            .collect::<Result<Vec<_>>>()?;
        // Release orientation: anterior up, tilted by up to 30 degrees and
        // rolled at random (seeded), so seeds sample different helices.
        let mut rng = fastrand::Rng::with_seed(seed ^ 0x9e37_79b9_7f4a_7c15);
        let tilt = rng.f64() * 30f64.to_radians();
        let az = rng.f64() * std::f64::consts::TAU;
        let roll = rng.f64() * std::f64::consts::TAU;
        // Body x (anterior) towards the tilted vertical: rotate -90 deg about
        // y (x -> +z), then roll about the new long axis, then tilt.
        let q = qmul(
            qaxis([az.cos(), az.sin(), 0.0], tilt),
            qmul(
                qaxis([0.0, 1.0, 0.0], -std::f64::consts::FRAC_PI_2),
                qaxis([1.0, 0.0, 0.0], roll),
            ),
        );
        let mut qpos = physics.qpos().to_vec();
        qpos[3..7].copy_from_slice(&q);
        physics.set_qpos(&qpos).map_err(|e| anyhow!(e))?;
        Ok(Body {
            physics,
            model,
            senses: Senses::default(),
            actuators,
            gen_body,
            head,
            chaeta_q,
            step: 0,
        })
    }

    fn advance(&mut self, h: &Habitat, muscles: &[f64], beats: &[f64]) -> Result<()> {
        for (i, &a) in self.actuators.iter().enumerate() {
            self.physics
                .control(a, muscles.get(i).copied().unwrap_or(0.0), true)
                .map_err(|e| anyhow!(e))?;
        }
        self.physics.clear_forces();
        for (g, gen_) in h.cilia.generators.iter().enumerate() {
            let body = self.gen_body[g];
            let (p, r, _) = self.physics.body_state(body).map_err(|e| anyhow!(e))?;
            let off = rotate(r, gen_.point_m);
            let point = std::array::from_fn(|i| p[i] + off[i]);
            let f = rotate(r, gen_.force_n);
            let force = f.map(|x| x * beats[g]);
            self.physics
                .force_at(body, force, point)
                .map_err(|e| anyhow!(e))?;
        }
        self.physics.step();
        self.step += 1;
        Ok(())
    }

    fn sensors(&mut self) -> Result<Vec<f32>> {
        Ok(self
            .senses
            .measure(&mut self.physics, &self.model, self.step)
            .map_err(|e| anyhow!(e))?
            .into_iter()
            .map(|v| v as f32)
            .collect())
    }

    fn state(&self) -> Result<([f64; 3], [[f64; 3]; 3], [f64; 6])> {
        self.physics.body_state(self.head).map_err(|e| anyhow!(e))
    }
}

fn qaxis(axis: [f64; 3], angle: f64) -> [f64; 4] {
    let (s, c) = (angle / 2.0).sin_cos();
    [c, axis[0] * s, axis[1] * s, axis[2] * s]
}
fn qmul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

/// Per-frame record for the metrics.
#[derive(Clone, Copy)]
struct Sample {
    t: f64,
    p: [f64; 3],
    /// Body x axis in the world frame.
    ax: [f64; 3],
    /// Angular velocity about the body x axis (rad/s).
    spin: f64,
    beat_proto: f64,
    chaeta: f64,
    bend: f64,
}

fn metrics(s: &[Sample], onset: f64, light_dir: Option<[f64; 3]>) -> Value {
    let win =
        |a: f64, b: f64| -> Vec<&Sample> { s.iter().filter(|x| x.t >= a && x.t < b).collect() };
    let t_end = s.last().map(|x| x.t).unwrap_or(0.0);
    let stats = |w: &[&Sample]| -> Value {
        if w.len() < 3 {
            return Value::Null;
        }
        let dur = w[w.len() - 1].t - w[0].t;
        let path: f64 = w
            .windows(2)
            .map(|p| {
                let d: [f64; 3] = std::array::from_fn(|i| p[1].p[i] - p[0].p[i]);
                (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
            })
            .sum();
        let net: [f64; 3] = std::array::from_fn(|i| w[w.len() - 1].p[i] - w[0].p[i]);
        let spin = w.iter().map(|x| x.spin).sum::<f64>() / w.len() as f64;
        // Helix radius: RMS distance of the path from its running mean over
        // one rotation period.
        let period = if spin.abs() > 1e-6 {
            std::f64::consts::TAU / spin.abs()
        } else {
            1.0
        };
        let half = ((period / 2.0) / DT).round() as usize;
        let mut rr = 0.0;
        let mut nr = 0usize;
        for i in half..w.len().saturating_sub(half) {
            let mut c = [0.0; 3];
            for x in &w[i - half..=i + half] {
                for k in 0..3 {
                    c[k] += x.p[k];
                }
            }
            let m = (2 * half + 1) as f64;
            let d: [f64; 3] = std::array::from_fn(|k| w[i].p[k] - c[k] / m);
            rr += d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
            nr += 1;
        }
        let toward = light_dir.map(|d| -(net[0] * d[0] + net[1] * d[1] + net[2] * d[2]));
        let up = w.iter().map(|x| x.ax[2]).sum::<f64>() / w.len() as f64;
        json!({
            "seconds": dur,
            "path_speed_mm_s": path / dur,
            "net_speed_mm_s": (net[0] * net[0] + net[1] * net[1] + net[2] * net[2]).sqrt() / dur,
            "vertical_velocity_mm_s": net[2] / dur,
            "straightness": if path > 0.0 { (net[0] * net[0] + net[1] * net[1] + net[2] * net[2]).sqrt() / path } else { 0.0 },
            "spin_rad_s": spin,
            "rotation_period_s": period,
            "helix_radius_um": if nr > 0 { (rr / nr as f64).sqrt() * 1000.0 } else { 0.0 },
            "helix_pitch_um": path / dur * period * 1000.0,
            "toward_light_mm": toward,
            "toward_light_index": toward.map(|t| if path > 0.0 { t / path } else { 0.0 }),
            "mean_axis_up": up,
            "prototroch_beat": w.iter().map(|x| x.beat_proto).sum::<f64>() / w.len() as f64,
            "min_prototroch_beat": w.iter().map(|x| x.beat_proto).fold(f64::INFINITY, f64::min),
            "max_chaeta_rad": w.iter().map(|x| x.chaeta).fold(0.0, f64::max),
            "max_abs_bend_rad": w.iter().map(|x| x.bend.abs()).fold(0.0, f64::max),
        })
    };
    let pre = win(0.5, onset);
    let post = win(onset, t_end + 1.0);
    let early = win(onset, onset + 1.0);
    json!({"before": stats(&pre), "after": stats(&post), "first_second_after": stats(&early)})
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let base: Habitat = {
        let m = aarnn_mujoco::schema::load_model(&cli.model).map_err(|e| anyhow!(e))?;
        m.scene
            .and_then(|s| s.larva)
            .context("model record has no scene larva habitat")?
    };
    let (snapshot, output_ids, sensory_ids) = if cli.brainless {
        (None, vec![], vec![])
    } else {
        let mut snap: Value = if let Some(p) = &cli.network {
            serde_json::from_slice(&std::fs::read(p)?)?
        } else {
            let project = cli.project.as_ref().context("--project or --network")?;
            let source = cli.source.as_ref().context("--source")?;
            let index: Value = serde_json::from_slice(&std::fs::read(project.join("index.json"))?)?;
            let rec_h = index["sources"][source.as_str()]
                .as_str()
                .with_context(|| format!("source {source} not in the project"))?;
            let obj = |h: &str| project.join("objects/sha256").join(&h[..2]).join(&h[2..]);
            let rec: Value = serde_json::from_slice(&std::fs::read(obj(rec_h))?)?;
            let snap_h = rec["snapshot_object"]
                .as_str()
                .context("source is not executable")?;
            serde_json::from_slice(&std::fs::read(obj(snap_h))?)?
        };
        if let Some(r) = &cli.remove {
            let ids: Vec<String> = std::fs::read_to_string(r)?
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
                .map(String::from)
                .collect();
            let (topo, _) = aarnn_explorer::model::from_native(&snap.to_string())?;
            let prot = aarnn_explorer::lesion::Protection {
                protect_io: true,
                ..Default::default()
            };
            snap = aarnn_explorer::lesion::lower(&topo, &snap, &ids, &[], &prot)?.0;
        }
        let labels = &snap["connectome_labels"];
        let ids = |k: &str| -> Vec<String> {
            labels[k]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let (o, s) = (ids("output_nodes"), ids("sensory_nodes"));
        (Some(snap), o, s)
    };
    let sparse: Option<Value> = match &cli.sparse {
        Some(p) => Some(serde_json::from_slice(&std::fs::read(p)?)?),
        None => None,
    };
    if cli.probe {
        let (Some(snap), Some(sp)) = (&snapshot, &sparse) else {
            bail!("--probe needs a network and --sparse");
        };
        let r = probe(&cli, snap, sp)?;
        std::fs::write(&cli.out, serde_json::to_vec_pretty(&r)?)?;
        return Ok(());
    }
    let binding = match (&snapshot, &sparse) {
        (Some(_), Some(sp)) => bind(&output_ids, sp, &base)?,
        (Some(_), None) => bail!("--sparse is required with a network"),
        _ => Binding::default(),
    };
    let record_sensors: Vec<String> = aarnn_mujoco::schema::load_model(&cli.model)
        .map_err(|e| anyhow!(e))?
        .io
        .sensors
        .iter()
        .map(|s| s.name.clone())
        .collect();
    if snapshot.is_some() && sensory_ids != record_sensors {
        bail!("network sensory channels {sensory_ids:?} differ from the body's {record_sensors:?}");
    }
    let proto: Vec<usize> = base
        .cilia
        .generators
        .iter()
        .enumerate()
        .filter(|(_, g)| g.band == "prototroch")
        .map(|(i, _)| i)
        .collect();
    let conds: Vec<&Condition> = CONDITIONS
        .iter()
        .filter(|c| cli.condition == "all" || cli.condition.split(',').any(|x| x == c.id))
        .collect();
    if conds.is_empty() {
        bail!("unknown condition {}", cli.condition);
    }
    let mut trials = Vec::new();
    for c in &conds {
        for &seed in &cli.seeds {
            let seconds = cli.seconds.unwrap_or(c.seconds);
            let h = habitat_for(&base, c, seconds);
            let mut body = Body::load(&cli.model, &h, seed)?;
            let n_frames = (seconds / DT).round() as usize;
            let mut samples: Vec<Sample> = Vec::with_capacity(n_frames);
            let mut fault: Option<String> = None;
            let started = std::time::Instant::now();
            let mut frame = |f: usize, out: &[f32], body: &mut Body| -> Result<Vec<f32>> {
                let (m, beats) = if out.is_empty() {
                    (
                        vec![0.0; body.actuators.len()],
                        vec![1.0; h.cilia.generators.len()],
                    )
                } else {
                    controls(&binding, &h, out)
                };
                body.advance(&h, &m, &beats)?;
                let (p, r, v) = body.state()?;
                let ax = [r[0][0], r[1][0], r[2][0]];
                let spin = v[0] * ax[0] + v[1] * ax[1] + v[2] * ax[2];
                let q = body.physics.qpos();
                samples.push(Sample {
                    t: (f + 1) as f64 * DT,
                    p,
                    ax,
                    spin,
                    beat_proto: proto.iter().map(|&g| beats[g]).sum::<f64>()
                        / proto.len().max(1) as f64,
                    chaeta: body.chaeta_q.iter().map(|&i| q[i]).fold(0.0, f64::max),
                    bend: q[7],
                });
                body.sensors()
            };
            let mut net_out = Value::Null;
            if let Some(snap) = &snapshot {
                let spec = RunSpec {
                    seed,
                    frames: vec![],
                    background_p: 0.0,
                    noise_seed: seed,
                    record_events: false,
                    graded_events: false,
                    plasticity_policy: "frozen".into(),
                    silence: vec![],
                };
                let r = exec::run_with(snap, &spec, n_frames, &mut |f, out| match frame(
                    f, out, &mut body,
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        fault.get_or_insert(e.to_string());
                        vec![0.0; record_sensors.len()]
                    }
                })?;
                net_out = json!({"hidden": r.hidden, "outputs": r.outputs, "hidden_spikes": r.hidden_spikes,
                                 "step_ns_p50": r.step_ns_p50, "output_digest": r.digest});
            } else {
                for f in 0..n_frames {
                    frame(f, &[], &mut body)?;
                }
            }
            if let Some(e) = fault {
                bail!("trial {} seed {seed}: {e}", c.id);
            }
            let light = (h.light.cyan > 0.0).then_some(h.light.direction);
            let mut t = json!({
                "condition": c.id, "what": c.what, "seed": seed, "seconds": seconds, "onset_s": c.onset,
                "metrics": metrics(&samples, c.onset, light), "network": net_out,
                "wall_s": started.elapsed().as_secs_f64(),
            });
            if cli.trajectory {
                t["trajectory"] = samples
                    .iter()
                    .step_by(10)
                    .map(|s| json!([s.t, s.p[0], s.p[1], s.p[2], s.ax[2], s.beat_proto, s.chaeta]))
                    .collect();
            }
            eprintln!(
                "{} seed {seed}: {}",
                c.id,
                serde_json::to_string(&t["metrics"]["after"]).unwrap_or_default()
            );
            trials.push(t);
        }
    }
    let unbound: BTreeMap<String, usize> = binding.unbound.clone();
    let result = json!({
        "schema": "platynereis-trials-v1", "label": cli.label, "binding": "platynereis-effector-pool-v1",
        "model": cli.model, "brainless": cli.brainless, "network_source": cli.source, "network_file": cli.network,
        "removed": cli.remove, "outputs": output_ids.len(),
        "bound": {"cilia": binding.cilia.len(), "pitch_dorsal": binding.pitch_dorsal.len(),
                   "pitch_ventral": binding.pitch_ventral.len(), "yaw_left": binding.yaw_left.len(),
                   "yaw_right": binding.yaw_right.len(),
                   "chaeta": binding.chaeta.iter().map(Vec::len).collect::<Vec<_>>(), "unbound": unbound},
        "trials": trials,
    });
    std::fs::write(&cli.out, serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}
