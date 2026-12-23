// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Closed-loop run of a connectome extract in the native MuJoCo fly
//! (profile `aarnn-closed-loop-profile-v1`, written by
//! `aarnn-connectome-import profile`).
//!
//! Every 2 ms frame:
//! 1. the extract's motor readouts of the previous frame are decoded into
//!    position-servo targets (the legacy native projection);
//! 2. MuJoCo steps once (timestep 2 ms);
//! 3. the profile's transducers turn the front legs' joint angles, speeds
//!    and servo loads into proprioceptive input values, and the condition's
//!    descending neurons are driven after the warm-up;
//! 4. the explorer's executor (`aarnn_explorer::exec::run_with`, the real
//!    AARNN runner) steps the network on those inputs.
//!
//! Network variants: `intact`; `remove:FILE` (a JSON list of hidden neuron
//! IDs, e.g. a GNAT candidate's removal set); `random:N:SEED` (N premotor
//! neurons removed at random); `shuffle:SEED` (every non-readout edge gets a
//! random presynaptic cell of the same role, keeping each postsynaptic
//! cell's in-degree and synapse counts; the sign follows the new
//! presynaptic cell); and two noise-floor variants of the intact network,
//! `delay:F` (drive onset F frames later) and `sensorgain:X` (transducer
//! gains scaled by X).
//!
//! ```text
//! NM_REALTIME_IPC=1 NM_POINT_RECONSTRUCTION_MAX_CONNECTIONS=1 RAYON_NUM_THREADS=1 \
//! NM_SIM_PAR_MAX_WORKERS=1 cargo run --release -p aarnn-mujoco --features native \
//!   --example banc_closed_loop -- PROFILE.json EXTRACT.sparse.json BODY.xml VARIANT CONDITION OUT.trace.json
//! ```

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use aarnn_explorer::exec::{RunSpec, run_with};
use aarnn_explorer::lesion::{Protection, lower};
use aarnn_explorer::model::from_sparse;
use aarnn_mujoco::native::Physics;
use serde_json::{Value, json};

struct Actuator {
    index: usize,
    qpos: usize,
    dof: usize,
    lo: f64,
    hi: f64,
    fmax: f64,
    readout: Vec<(usize, f64)>,
    rate: f64,
    target: f64,
}

enum Kind {
    Angle,
    AngleInverse,
    Speed,
    Load,
}

fn shuffle(doc: &mut Value, seed: u64) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let neurons = doc["neurons"].as_array().cloned().unwrap_or_default();
    let role: HashMap<String, String> = neurons
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["role"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let sign: HashMap<String, Value> = neurons
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["sign"].clone(),
            )
        })
        .collect();
    let transmitter: HashMap<String, Value> = neurons
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["transmitter"].clone(),
            )
        })
        .collect();
    let edges = doc["edges"].as_array().cloned().unwrap_or_default();
    let (mut keep, mut by_role): (Vec<Value>, BTreeMap<String, Vec<Value>>) =
        (Vec::new(), BTreeMap::new());
    for e in edges {
        if e.get("count").is_none() {
            keep.push(e); // readout relays
            continue;
        }
        let r = role[e["pre"].as_str().unwrap_or("")].clone();
        by_role.entry(r).or_default().push(e);
    }
    let mut merged: BTreeMap<(String, String), Value> = BTreeMap::new();
    for (_, mut list) in by_role {
        let mut pres: Vec<String> = list
            .iter()
            .map(|e| e["pre"].as_str().unwrap_or("").to_string())
            .collect();
        rng.shuffle(&mut pres);
        for (e, p) in list.iter_mut().zip(pres) {
            let post = e["post"].as_str().unwrap_or("").to_string();
            let count = e["count"].as_u64().unwrap_or(0);
            // A modulatory presynaptic cell (no sign) keeps a modulatory edge.
            let entry = merged.entry((p.clone(), post.clone())).or_insert_with(|| {
                match &sign[&p] {
                    Value::Null => json!({"pre": p, "post": post, "count": 0,
                        "class": "modulatory", "transmitter": transmitter[&p]}),
                    s => {
                        json!({"pre": p, "post": post, "count": 0, "sign": s, "class": "chemical"})
                    }
                }
            });
            entry["count"] = (entry["count"].as_u64().unwrap_or(0) + count).into();
        }
    }
    keep.extend(merged.into_values());
    doc["edges"] = Value::Array(keep);
}

fn main() -> Result<(), String> {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 7 {
        return Err(
            "usage: banc_closed_loop PROFILE EXTRACT BODY.xml VARIANT CONDITION OUT".into(),
        );
    }
    let read = |p: &str| -> Result<Value, String> {
        serde_json::from_slice(&std::fs::read(p).map_err(|e| format!("{p}: {e}"))?)
            .map_err(|e| format!("{p}: {e}"))
    };
    let profile = read(&a[1])?;
    let mut doc = read(&a[2])?;
    let variant = a[4].clone();
    let condition = a[5].clone();
    if let Some(seed) = variant.strip_prefix("shuffle:") {
        shuffle(&mut doc, seed.parse().map_err(|_| "shuffle seed")?);
    }
    let (topo, snap) =
        from_sparse(&doc.to_string(), 200_000, 100_000_000).map_err(|e| format!("import: {e}"))?;
    let snap = snap.ok_or("extract is not executable")?;
    let premotor: Vec<String> = doc["neurons"]
        .as_array()
        .ok_or("neurons")?
        .iter()
        .filter(|n| n["group"] == "premotor")
        .filter_map(|n| n["id"].as_str().map(str::to_string))
        .collect();
    let remove: Vec<String> = if let Some(f) = variant.strip_prefix("remove:") {
        serde_json::from_value(read(f)?).map_err(|e| format!("remove list: {e}"))?
    } else if let Some(spec) = variant.strip_prefix("random:") {
        let (n, seed) = spec.split_once(':').ok_or("random:N:SEED")?;
        let n: usize = n.parse().map_err(|_| "random N")?;
        let mut rng = fastrand::Rng::with_seed(seed.parse().map_err(|_| "random seed")?);
        let mut pool = premotor.clone();
        rng.shuffle(&mut pool);
        pool.truncate(n);
        pool
    } else {
        Vec::new()
    };
    let snap = if remove.is_empty() {
        snap
    } else {
        let prot = Protection {
            protect_io: true,
            ..Default::default()
        };
        lower(&topo, &snap, &remove, &[], &prot)
            .map_err(|e| format!("lower: {e}"))?
            .0
    };
    let names = |k: &str| -> Vec<String> {
        snap["connectome_labels"][k]
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let (sens, outs) = (names("sensory_nodes"), names("output_nodes"));
    let hidden = names("hidden_nodes").len();
    let s_index: HashMap<&str, usize> = sens
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();
    let o_index: HashMap<&str, usize> = outs
        .iter()
        .enumerate()
        .map(|(i, s)| (s.as_str(), i))
        .collect();
    // Body.
    let mut physics = Physics::load(Path::new(&a[3]))?;
    let mut acts: Vec<Actuator> = Vec::new();
    let mut act_by_joint: HashMap<String, usize> = HashMap::new();
    for x in profile["actuators"].as_array().ok_or("actuators")? {
        let name = x["name"].as_str().ok_or("actuator name")?;
        let (qpos, dof) = physics.joint(x["joint"].as_str().unwrap_or(name))?;
        let lo = x["ctrlrange"][0].as_f64().ok_or("ctrlrange")?;
        let hi = x["ctrlrange"][1].as_f64().ok_or("ctrlrange")?;
        let readout = x["readout"]
            .as_array()
            .map(|r| {
                r.iter()
                    .filter_map(|e| {
                        Some((
                            *o_index.get(e["output"].as_str()?)?,
                            e["coefficient"].as_f64()?,
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
        act_by_joint.insert(x["joint"].as_str().unwrap_or(name).to_string(), acts.len());
        acts.push(Actuator {
            index: physics.actuator(name)?,
            qpos,
            dof,
            lo,
            hi,
            fmax: x["forcerange_max"].as_f64().unwrap_or(0.03),
            readout,
            rate: 0.0,
            target: 0.5 * (lo + hi),
        });
    }
    let mut sensors: Vec<(usize, Kind, usize)> = Vec::new();
    for s in profile["sensors"].as_array().ok_or("sensors")? {
        let kind = match s["kind"].as_str().unwrap_or("silent") {
            "angle" => Kind::Angle,
            "angle-inverse" => Kind::AngleInverse,
            "speed" => Kind::Speed,
            "load" => Kind::Load,
            _ => continue,
        };
        let Some(&ch) = s_index.get(s["input"].as_str().unwrap_or("")) else {
            continue;
        };
        let j = *act_by_joint
            .get(s["joint"].as_str().unwrap_or(""))
            .ok_or("sensor joint without actuator")?;
        sensors.push((ch, kind, j));
    }
    let cond = profile["conditions"]
        .as_array()
        .ok_or("conditions")?
        .iter()
        .find(|c| c["id"] == condition.as_str())
        .ok_or_else(|| format!("unknown condition {condition}"))?;
    let drive: Vec<(usize, f32)> = cond["drive"]
        .as_array()
        .map(|d| {
            d.iter()
                .filter_map(|x| {
                    Some((
                        *s_index.get(x["input"].as_str()?)?,
                        x["value"].as_f64()? as f32,
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    let frame_ms = profile["frame_ms"].as_f64().unwrap_or(2.0);
    let frames = (profile["duration_ms"].as_f64().unwrap_or(1000.0) / frame_ms) as usize;
    let warm = (profile["warmup_ms"].as_f64().unwrap_or(200.0) / frame_ms) as usize;
    let measure = (profile["measure_from_ms"].as_f64().unwrap_or(300.0) / frame_ms) as usize;
    let decay = (-frame_ms * 1e-3 / profile["decode"]["tau_s"].as_f64().unwrap_or(0.02)).exp();
    // Noise-floor variants of the intact network: `delay:F` starts the
    // drive F frames later, `sensorgain:X` scales every transducer by X.
    let delay: usize = variant
        .strip_prefix("delay:")
        .map(|f| f.parse().unwrap_or(0))
        .unwrap_or(0);
    let warm = warm + delay;
    let gain = profile["sensor_gain"].as_f64().unwrap_or(0.2)
        * variant
            .strip_prefix("sensorgain:")
            .map(|x| x.parse().unwrap_or(1.0))
            .unwrap_or(1.0);
    let speed_ref = profile["speed_ref_rad_s"].as_f64().unwrap_or(10.0);
    let kp = profile["servo_kp"].as_f64().unwrap_or(0.03);
    let thorax = physics.body("thorax")?;
    let start = physics.body_state(thorax)?.0;
    let front: Vec<usize> = (0..acts.len())
        .filter(|&i| !acts[i].readout.is_empty())
        .collect();
    let mut angles: Vec<Vec<f64>> = vec![Vec::new(); front.len()];
    let mut fault: Option<String> = None;
    let spec = RunSpec {
        seed: 1,
        frames: Vec::new(),
        background_p: 0.0,
        noise_seed: 0,
        record_events: false,
        graded_events: false,
        plasticity_policy: "frozen".into(),
        silence: vec![],
    };
    let out = run_with(&snap, &spec, frames, &mut |f, last| {
        // 1. Decode the previous frame's readouts (0.5 per spike per step).
        for x in acts.iter_mut() {
            let drive: f64 = x
                .readout
                .iter()
                .map(|&(o, c)| c * (last.get(o).copied().unwrap_or(0.0) as f64 * 2.0).round())
                .sum();
            x.rate = (x.rate * decay + drive).clamp(-1.0, 1.0);
            x.target = (0.5 * (x.lo + x.hi) + x.rate * 0.5 * (x.hi - x.lo)).clamp(x.lo, x.hi);
            if let Err(e) = physics.set_control(x.index, x.target) {
                fault.get_or_insert(e);
            }
        }
        // 2. One physics step (2 ms).
        physics.step();
        let (q, qd) = (physics.qpos().to_vec(), physics.qvel().to_vec());
        if !q.iter().all(|v| v.is_finite()) {
            fault.get_or_insert("non-finite physics state".into());
        }
        for (k, &i) in front.iter().enumerate() {
            if f >= measure {
                angles[k].push(q[acts[i].qpos]);
            }
        }
        // 3. Sensors and drive.
        let mut v = vec![0.0f32; sens.len()];
        for (ch, kind, j) in &sensors {
            let x = &acts[*j];
            let angle = ((q[x.qpos] - x.lo) / (x.hi - x.lo)).clamp(0.0, 1.0);
            let s = match kind {
                Kind::Angle => angle,
                Kind::AngleInverse => 1.0 - angle,
                Kind::Speed => (qd[x.dof].abs() / speed_ref).min(1.0),
                Kind::Load => ((kp * (x.target - q[x.qpos])).abs() / x.fmax).min(1.0),
            };
            v[*ch] = (gain * s) as f32;
        }
        if f >= warm {
            for &(ch, val) in &drive {
                v[ch] = val;
            }
        }
        v
    })
    .map_err(|e| format!("run: {e}"))?;
    if let Some(e) = fault {
        return Err(e);
    }
    let end = physics.body_state(thorax)?.0;
    let mut readout_mean = serde_json::Map::new();
    let win = &out.output_series[measure.min(out.output_series.len())..];
    for (k, name) in outs.iter().enumerate() {
        let m = win.iter().map(|r| r[k] as f64).sum::<f64>() / win.len().max(1) as f64;
        readout_mean.insert(name.clone(), json!(m));
    }
    let front_names: Vec<String> = front
        .iter()
        .map(|&i| {
            profile["actuators"][i]["joint"]
                .as_str()
                .unwrap_or("")
                .to_string()
        })
        .collect();
    let mut ang = serde_json::Map::new();
    for (k, n) in front_names.iter().enumerate() {
        ang.insert(n.clone(), json!(angles[k]));
    }
    let removed: BTreeSet<&String> = remove.iter().collect();
    let trace = json!({
        "schema": "aarnn-closed-loop-trace-v1",
        "profile_id": profile["profile_id"], "condition": condition, "network": variant,
        "hidden": hidden, "removed": removed.len(), "frames": frames, "measure_from_frame": measure,
        "output_digest": out.digest, "hidden_spikes": out.hidden_spikes, "wall_ms": out.wall_ms,
        "readout_mean": readout_mean, "front_joints": front_names, "angles": ang,
        "thorax_displacement_m": [end[0] - start[0], end[1] - start[1], end[2] - start[2]],
        "thorax_height_end_m": end[2],
    });
    std::fs::write(
        &a[6],
        serde_json::to_vec(&trace).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    println!(
        "{condition} {variant}: hidden {hidden}, hidden spikes {}, digest {}, thorax d = [{:.4}, {:.4}, {:.4}] m, {:.1} s",
        out.hidden_spikes,
        out.digest,
        end[0] - start[0],
        end[1] - start[1],
        end[2] - start[2],
        out.wall_ms / 1000.0
    );
    Ok(())
}
