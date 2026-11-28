// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Lock-step MuJoCo closed loop of the `ciona_tadpole` body (feature `sim`).
//!
//! One process owns the physics and the network: per 2 ms frame the muscle
//! drive decoded from the previous frame's outputs is applied (low-passed
//! with the actuator's `decode_tau_s`, then delayed per joint by its
//! `conduction_delay_s`), the physics advances by its substeps, and the
//! body's sensors (the adapter's own `legacy` measurement code) are read and
//! mapped to the network's transducer channels by `neural_sensory_names`.
//! The network runs through the explorer's worker recipe
//! (`net::run` -> `aarnn_explorer::exec::run_with`), so the open-loop
//! contracts and this loop see identical network semantics. Nothing here
//! opens AER, robot, audio or HID bindings.

use std::path::PathBuf;

use aarnn_mujoco::aer::Model;
use aarnn_mujoco::legacy::Senses;
use aarnn_mujoco::native::Physics;
use serde_json::{Value, json};

use crate::net;

pub struct Options {
    pub network: PathBuf,
    pub model: PathBuf,
    pub record: PathBuf,
    pub trial: String,
    pub seconds: f64,
    pub seed: u64,
    pub trace_every: usize,
}

/// Trial protocol: lamp schedule, start pose, virtual touch.
struct Protocol {
    lamp: f64,
    schedule: Vec<[f64; 2]>,
    /// (yaw, pitch) of the start pose (rad); pitch > 0 is head-up.
    yaw: f64,
    pitch: f64,
    /// Virtual touch: (receptor group, onset s, duration s).
    touch: Option<(&'static str, f64, f64)>,
    /// Event time for before/after windows (dimming or touch onset).
    event_s: Option<f64>,
}

fn protocol(kind: &str, seconds: f64, seed: u64) -> Result<Protocol, String> {
    let mut rng = fastrand::Rng::with_seed(seed.wrapping_mul(0x9e37_79b9) ^ 0x5eed);
    let yaw = rng.f64() * std::f64::consts::TAU;
    let base = Protocol {
        lamp: 1.0,
        schedule: Vec::new(),
        yaw,
        pitch: 0.0,
        touch: None,
        event_s: None,
    };
    Ok(match kind {
        "swim" | "phototaxis" => base,
        "dark" => Protocol { lamp: 0.0, ..base },
        "shadow" => {
            let t = (seconds / 2.0).max(0.5);
            Protocol {
                schedule: vec![[t, 0.2]],
                event_s: Some(t),
                ..base
            }
        }
        "gravity-up" => Protocol { pitch: 1.0, ..base },
        "gravity-down" => Protocol {
            pitch: -1.0,
            ..base
        },
        "touch-trunk" | "touch-tail" => {
            let t = (seconds / 2.0).max(0.5);
            Protocol {
                touch: Some((
                    if kind == "touch-trunk" {
                        "trunk"
                    } else {
                        "tail"
                    },
                    t,
                    0.03,
                )),
                event_s: Some(t),
                ..base
            }
        }
        k => {
            return Err(format!(
                "trial {k:?}: swim, dark, phototaxis, shadow, gravity-up, gravity-down, touch-trunk, touch-tail"
            ));
        }
    })
}

fn quat_yaw_pitch(yaw: f64, pitch: f64) -> [f64; 4] {
    // q = q_yaw(z) * q_pitch(y); MuJoCo pitch about +y lowers the nose, so a
    // head-up pitch is a negative rotation about y.
    let (cy, sy) = ((yaw / 2.0).cos(), (yaw / 2.0).sin());
    let (cp, sp) = ((-pitch / 2.0).cos(), (-pitch / 2.0).sin());
    [cy * cp, -sy * sp, cy * sp, sy * cp]
}

fn quat_mul(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0] * b[0] - a[1] * b[1] - a[2] * b[2] - a[3] * b[3],
        a[0] * b[1] + a[1] * b[0] + a[2] * b[3] - a[3] * b[2],
        a[0] * b[2] - a[1] * b[3] + a[2] * b[0] + a[3] * b[1],
        a[0] * b[3] + a[1] * b[2] - a[2] * b[1] + a[3] * b[0],
    ]
}

/// Body sensor readings at a static pose (spawn position, yaw/pitch/roll in
/// rad, lamp intensity), keyed by the network channel each sensor drives.
/// Used to derive the open-loop contract stimuli from the body itself.
pub fn pose_sensors(
    model_xml: &std::path::Path,
    record_path: &std::path::Path,
    yaw: f64,
    pitch: f64,
    roll: f64,
    lamp: f64,
) -> Result<Vec<(String, f64)>, String> {
    let raw = std::fs::read_to_string(record_path)
        .map_err(|e| format!("{}: {e}", record_path.display()))?;
    let record: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let mut model: Model =
        serde_json::from_value(record.clone()).map_err(|e| format!("record: {e}"))?;
    if let Some(light) = model.scene.as_mut().and_then(|s| s.light.as_mut()) {
        light.intensity = lamp;
        light.schedule.clear();
    }
    let mut physics = Physics::load(model_xml)?;
    let mut q = physics.qpos().to_vec();
    let base = quat_yaw_pitch(yaw, pitch);
    let r = [(roll / 2.0).cos(), (roll / 2.0).sin(), 0.0, 0.0];
    q[3..7].copy_from_slice(&quat_mul(base, r));
    physics.set_qpos(&q)?;
    let mut senses = Senses::default();
    let v = senses.measure(&mut physics, &model, 1)?;
    let names = record["io"]["neural_sensory_names"]
        .as_array()
        .ok_or("record io has no neural_sensory_names")?;
    Ok(names
        .iter()
        .zip(v)
        .map(|(n, x)| (n.as_str().unwrap_or("").to_string(), x))
        .collect())
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

pub fn run(o: &Options) -> Result<Value, String> {
    let network = net::load(&o.network)?;
    let raw =
        std::fs::read_to_string(&o.record).map_err(|e| format!("{}: {e}", o.record.display()))?;
    let record: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let mut model: Model =
        serde_json::from_value(record.clone()).map_err(|e| format!("record: {e}"))?;
    let proto = protocol(&o.trial, o.seconds, o.seed)?;
    if let Some(light) = model.scene.as_mut().and_then(|s| s.light.as_mut()) {
        light.intensity = proto.lamp;
        light.schedule = proto.schedule.clone();
    } else {
        return Err("record scene has no light".into());
    }
    let neural: Vec<String> = record["io"]["neural_sensory_names"]
        .as_array()
        .ok_or("record io has no neural_sensory_names")?
        .iter()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect();
    if neural.len() != model.io.sensors.len() {
        return Err("neural_sensory_names and sensors differ in length".into());
    }
    // Body sensor -> network channel (a reduced network may lack none: the
    // explorer protects I/O, but check).
    let mut chan = Vec::with_capacity(neural.len());
    for n in &neural {
        chan.push(
            network
                .sensory
                .iter()
                .position(|s| s == n)
                .ok_or_else(|| format!("network has no sensory channel {n}"))?,
        );
    }
    let outputs: Vec<String> = record["io"]["output_names"]
        .as_array()
        .ok_or("record io has no output_names")?
        .iter()
        .map(|x| x.as_str().unwrap_or("").to_string())
        .collect();
    let out_index: Vec<usize> = outputs
        .iter()
        .map(|n| {
            network
                .outputs
                .iter()
                .position(|s| s == n)
                .ok_or_else(|| format!("network has no output {n}"))
        })
        .collect::<Result<_, _>>()?;
    // Touch groups by mount body.
    let group_of = |i: usize| -> Option<&'static str> {
        let s = &model.io.sensors[i];
        if s.kind != "legacy-contact" {
            return None;
        }
        match s.body.as_deref() {
            Some("trunk") => Some("trunk"),
            Some(b) if b.starts_with("tail_seg_") => Some("tail"),
            _ => None,
        }
    };
    let timestep = record["timestep_s"]
        .as_f64()
        .ok_or("record has no timestep_s")?;
    let frame_s = model.io.dt_us as f64 * 1e-6;
    let substeps = (frame_s / timestep).round() as usize;
    if substeps == 0 || ((substeps as f64) * timestep - frame_s).abs() > 1e-9 {
        return Err("frame is not a whole number of physics steps".into());
    }
    let body_length = record["body_length_m"]
        .as_f64()
        .ok_or("record has no body_length_m")?;
    let mut physics = Physics::load(&o.model)?;
    let actuators: Vec<usize> = model
        .actuators
        .iter()
        .map(|a| physics.actuator(&a.name))
        .collect::<Result<_, _>>()?;
    let delays: Vec<usize> = record["actuators"]
        .as_array()
        .ok_or("record has no actuators")?
        .iter()
        .map(|a| (a["conduction_delay_s"].as_f64().unwrap_or(0.0) / timestep).round() as usize)
        .collect();
    let keep: Vec<f64> = model
        .actuators
        .iter()
        .map(|a| (-frame_s / a.decode_tau_s.unwrap_or(0.02)).exp())
        .collect();
    let trunk = physics.body("trunk")?;
    let mut q = physics.qpos().to_vec();
    let spawn = record["scene"]["spawn_m"]
        .as_array()
        .map(|a| {
            [
                a[0].as_f64().unwrap_or(0.0),
                a[1].as_f64().unwrap_or(0.0),
                a[2].as_f64().unwrap_or(0.0),
            ]
        })
        .unwrap_or([q[0], q[1], q[2]]);
    q[..3].copy_from_slice(&spawn);
    q[3..7].copy_from_slice(&quat_yaw_pitch(proto.yaw, proto.pitch));
    physics.set_qpos(&q)?;
    let lamp = model
        .scene
        .as_ref()
        .and_then(|s| s.light.as_ref())
        .unwrap()
        .position_m;

    let frames = (o.seconds / frame_s).round() as usize;
    let max_delay = delays.iter().copied().max().unwrap_or(0);
    let mut drive = vec![0.0f64; actuators.len()];
    let mut history: Vec<Vec<f64>> = vec![vec![0.0; max_delay + 1]; actuators.len()];
    let mut head = 0usize;
    let mut senses = Senses::default();
    let mut step: u64 = 0;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    let mut pos = Vec::with_capacity(frames);
    let mut heading = Vec::with_capacity(frames);
    let mut trace = Vec::new();
    let mut fault: Option<String> = None;
    let nsens = network.sensory.len();
    let mut input = |f: usize, last: &[f32]| -> Vec<f32> {
        let mut values = vec![0.0f32; nsens];
        if fault.is_some() {
            return values;
        }
        // 1. Muscle drive from the previous frame's outputs.
        let out: Vec<f64> = out_index
            .iter()
            .map(|&k| f64::from(last.get(k).copied().unwrap_or(0.0)))
            .collect();
        for (j, a) in model.actuators.iter().enumerate() {
            let target: f64 = a
                .readout
                .iter()
                .map(|c| c.coefficient * out.get(c.channel).copied().unwrap_or(0.0))
                .sum::<f64>()
                .clamp(-1.0, 1.0);
            drive[j] = drive[j] * keep[j] + (1.0 - keep[j]) * target;
        }
        let l: f64 = outputs
            .iter()
            .zip(&out)
            .filter(|(n, _)| n.starts_with("mul"))
            .map(|(_, v)| v)
            .sum();
        let r: f64 = outputs
            .iter()
            .zip(&out)
            .filter(|(n, _)| n.starts_with("mur"))
            .map(|(_, v)| v)
            .sum();
        left.push(l);
        right.push(r);
        // 2. Physics substeps with per-joint conduction delay.
        for _ in 0..substeps {
            head = (head + 1) % (max_delay + 1);
            for j in 0..actuators.len() {
                history[j][head] = drive[j];
                let at = (head + max_delay + 1 - delays[j]) % (max_delay + 1);
                if let Err(e) = physics.control(actuators[j], history[j][at], true) {
                    fault = Some(e);
                }
            }
            physics.step();
        }
        if !physics.qpos().iter().all(|v| v.is_finite()) {
            fault = Some(format!("non-finite physics state at frame {f}"));
            return values;
        }
        // 3. Sensors -> transducer channels.
        step += 1;
        match senses.measure(&mut physics, &model, step) {
            Ok(v) => {
                let t = (f + 1) as f64 * frame_s;
                for (i, x) in v.iter().enumerate() {
                    let mut x = *x;
                    if let (Some((g, at, dur)), Some(group)) = (proto.touch, group_of(i)) {
                        if g == group && t >= at && t < at + dur {
                            x = 1.0;
                        }
                    }
                    values[chan[i]] = x as f32;
                }
            }
            Err(e) => fault = Some(e),
        }
        if let Ok((p, rot, _)) = physics.body_state(trunk) {
            pos.push(p);
            heading.push([rot[0][0], rot[1][0], rot[2][0]]);
            if o.trace_every > 0 && f % o.trace_every == 0 {
                trace.push(json!({
                    "t": (f + 1) as f64 * frame_s, "pos": p,
                    "heading": [rot[0][0], rot[1][0], rot[2][0]], "up": [rot[0][2], rot[1][2], rot[2][2]],
                    "left": l, "right": r,
                }));
            }
        }
        values
    };
    let run = net::run(&network, o.seed, frames, false, &mut input)?;
    drop(input);
    if let Some(e) = fault {
        return Err(format!("closed loop fault: {e}"));
    }
    // Metrics.
    let n = pos.len();
    let secs = n as f64 * frame_s;
    let path: f64 = pos
        .windows(2)
        .map(|w| {
            (0..3)
                .map(|i| (w[1][i] - w[0][i]).powi(2))
                .sum::<f64>()
                .sqrt()
        })
        .sum();
    let disp: [f64; 3] = std::array::from_fn(|i| pos[n - 1][i] - pos[0][i]);
    let beats = net::beats(&left, &right, frame_s * 1000.0);
    let activity: Vec<f64> = left.iter().zip(&right).map(|(a, b)| a + b).collect();
    let toward = |k: usize| -> f64 {
        let d: [f64; 3] = std::array::from_fn(|i| lamp[i] - pos[k][i]);
        let nd = d.iter().map(|x| x * x).sum::<f64>().sqrt().max(1e-9);
        (0..3).map(|i| heading[k][i] * d[i] / nd).sum()
    };
    let half = n / 2;
    let lamp_dist = |k: usize| -> f64 {
        (0..3)
            .map(|i| (lamp[i] - pos[k][i]).powi(2))
            .sum::<f64>()
            .sqrt()
    };
    let mut summary = json!({
        "trial": o.trial, "seed": o.seed, "seconds": secs,
        "network": o.network.display().to_string(),
        "beats": beats,
        "path_bl_per_s": path / body_length / secs.max(1e-9),
        "net_bl_per_s": disp.iter().map(|x| x * x).sum::<f64>().sqrt() / body_length / secs.max(1e-9),
        "dz_bl": disp[2] / body_length,
        "mean_activity": mean(&activity),
        "mean_up_heading_second_half": mean(&heading[half..].iter().map(|h| h[2]).collect::<Vec<_>>()),
        "mean_lamp_heading_second_half": mean(&(half..n).map(toward).collect::<Vec<_>>()),
        "lamp_approach_bl": (lamp_dist(0) - lamp_dist(n - 1)) / body_length,
        "start": {"yaw": proto.yaw, "pitch": proto.pitch},
        "hidden_spikes": run.hidden_spikes, "wall_ms": run.wall_ms,
    });
    if let Some(ev) = proto.event_s {
        let k = ((ev / frame_s).round() as usize).min(n);
        let w = ((1.0 / frame_s) as usize).min(k).min(n - k);
        let before = &activity[k - w..k];
        let after = &activity[k..k + w];
        let lb = net::beats(&left[k - w..k], &right[k - w..k], frame_s * 1000.0);
        let la = net::beats(&left[k..k + w], &right[k..k + w], frame_s * 1000.0);
        // Response latency: end of the first 20 ms window (sliding by one
        // frame, within 500 ms) whose mean activity exceeds the mean of the
        // 20 ms windows of the second before the event by 2 SD (floor 0.05).
        // None: no response.
        let win = ((0.02 / frame_s).round() as usize).max(1);
        let means: Vec<f64> = before.chunks(win).map(mean).collect();
        let mu = mean(&means);
        let sd = (means.iter().map(|x| (x - mu).powi(2)).sum::<f64>() / means.len().max(1) as f64)
            .sqrt();
        let level = mu + (2.0 * sd).max(0.05);
        let horizon = ((0.5 / frame_s) as usize).min(n - k);
        let latency = (0..horizon.saturating_sub(win))
            .find(|&i| mean(&activity[k + i..k + i + win]) > level)
            .map(|i| (i + win) as f64 * frame_s * 1000.0);
        let moved: f64 = pos[k..k + w]
            .windows(2)
            .map(|p| {
                (0..3)
                    .map(|i| (p[1][i] - p[0][i]).powi(2))
                    .sum::<f64>()
                    .sqrt()
            })
            .sum();
        summary["event"] = json!({
            "at_s": ev, "window_s": w as f64 * frame_s,
            "activity_before": mean(before), "activity_after": mean(after),
            "beats_before": lb, "beats_after": la,
            "latency_ms": latency, "path_after_bl": moved / body_length,
        });
    }
    Ok(json!({"summary": summary, "trace": trace}))
}
