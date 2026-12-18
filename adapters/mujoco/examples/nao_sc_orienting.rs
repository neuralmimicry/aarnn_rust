// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Superior-colliculus orienting in the native MuJoCo NAO: the biomimetic
//! primate visual pathway (aarnn-pathways: retina -> LGN -> V1, retina and
//! V1 -> SC -> brainstem gaze generator) sees the scene through the NAO's
//! two head cameras and moves HeadYaw / HeadPitch. Nothing is scripted: a
//! target moves in the world and the head turns only through the network.
//!
//! Preparation: the torso is fixed to the world (the freejoint removed; a
//! "head-free, body-fixed" orienting test) and every other joint holds its
//! starting pose with its own position servo. A bright sphere (mocap body,
//! no contacts) moves on a 1.2 m circle around the head.
//!
//! Every 2 ms frame: one native ray per photoreceptor along its optical
//! axis (the `legacy-photoreceptor` contract: camera-frame direction, cone
//! adaptation, pulse density), two runner `step_sync(1.0)` substeps, the
//! HeadYaw/HeadPitch position code (graded outputs) decoded as servo
//! targets (lo + r (hi - lo), 50 ms smoothing), one MuJoCo step.
//!
//! ```text
//! AARNN_MUJOCO_DIR=$HOME/Developer/mujoco-3.17.0 cargo run --release -p aarnn-mujoco \
//!   --features native --example nao_sc_orienting -- TEMPLATE.json NAO.xml OUT_DIR [depth [trial,...]]
//! ```
use std::path::PathBuf;
use std::time::Instant;

use aarnn_mujoco::native::Physics;
use aarnn_pathways::framework::{self, BodySpec, PathwayDepth, PathwayKind};
use aarnn_pathways::lattice::{angle_between, az_el_from_dir};
use aarnn_pathways::snapshot::{self, SnapshotSpec, joint_range_deg};
use aarnn_pathways::transduction::{Cone, PulseDensity};
use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};
use serde_json::{Value, json};

const TARGET: &str = "sc_orienting_target";

fn rotate(r: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (0..3).map(|j| r[i][j] * v[j]).sum())
}

struct Receptor {
    camera: String,
    dir: [f64; 3],
    cone: Cone,
    pd: PulseDensity,
}

/// Body-fixed MJCF with the orienting target.
fn prepare_mjcf(src: &str, out: &std::path::Path) -> Result<PathBuf, String> {
    let xml = std::fs::read_to_string(src).map_err(|e| format!("{src}: {e}"))?;
    if !xml.contains("<freejoint name=\"root\" />") {
        return Err("NAO MJCF has no root freejoint".into());
    }
    let xml = xml.replace("<freejoint name=\"root\" />", "");
    let target = format!(
        "<body name=\"{TARGET}\" mocap=\"true\" pos=\"1.2 0 0.5\"><geom type=\"sphere\" size=\"0.07\" rgba=\"1 1 1 1\" contype=\"0\" conaffinity=\"0\" /></body></worldbody>"
    );
    let xml = xml.replacen("</worldbody>", &target, 1);
    // The generated NAO model has no external assets.
    let dst = out.join("nao_sc_orienting.xml");
    std::fs::write(&dst, xml).map_err(|e| e.to_string())?;
    Ok(dst)
}

struct Trial {
    name: &'static str,
    /// World azimuth (deg, + left of the torso's forward) and elevation of
    /// the target relative to the head, as a function of time (s); None =
    /// hidden (parked far behind).
    path: fn(f64) -> Option<(f64, f64)>,
    seconds: f64,
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        return Err("usage: TEMPLATE.json NAO.xml OUT_DIR [depth [trial,...]]".into());
    }
    let out = PathBuf::from(&args[2]);
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let depth = match args.get(3).map(String::as_str) {
        Some(d) => *PathwayDepth::ALL
            .iter()
            .find(|x| x.name() == d)
            .ok_or("depth")?,
        None => PathwayDepth::Core,
    };
    let tpl: Value =
        serde_json::from_str(&std::fs::read_to_string(&args[0]).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let body = BodySpec::nao_v6();
    let mut sel = framework::select_pathways(&body, None, depth).ok_or("no pathway")?;
    sel.pathways.retain(|k| *k == PathwayKind::Vision);
    let mut frag = framework::build(&body, &sel)?;
    let outputs = snapshot::body_outputs(&body, &mut frag);
    let mut spec = SnapshotSpec::new("nao", tpl, outputs);
    spec.depth = framework::runtime_depth(sel.biomimicry);
    let net_path = out.join(format!("nao_vision_{}.network.json", depth.name()));
    snapshot::write_snapshot(&frag, &spec, &net_path)?;
    let records = snapshot::embodiment_sensors(&body, &frag, "HeadPitch_link", "vision_pathway")?;
    let raw = std::fs::read_to_string(&net_path).map_err(|e| e.to_string())?;
    let mjcf = prepare_mjcf(&args[1], &out)?;

    let trials = [
        Trial {
            name: "appears_left_20",
            path: |t| (t >= 0.3).then_some((20.0, 0.0)),
            seconds: 3.0,
        },
        Trial {
            name: "appears_right_20",
            path: |t| (t >= 0.3).then_some((-20.0, 0.0)),
            seconds: 3.0,
        },
        Trial {
            name: "moves_left_to_right",
            path: |t| (t >= 0.3).then(|| (30.0 - 12.0 * (t - 0.3), 0.0)),
            seconds: 5.0,
        },
        Trial {
            name: "no_target",
            path: |_| None,
            seconds: 3.0,
        },
    ];
    let mut report = Vec::new();
    // Optional fifth argument: comma-separated trial names to run.
    let only: Option<Vec<&str>> = args.get(4).map(|s| s.split(',').collect());
    for trial in trials
        .iter()
        .filter(|t| only.as_ref().is_none_or(|o| o.contains(&t.name)))
    {
        let mut physics = Physics::load(&mjcf)?;
        // Hold every joint at its starting pose; the head is the network's.
        let actuators: Vec<String> = vec![
            "HeadYaw",
            "HeadPitch",
            "LShoulderPitch",
            "LShoulderRoll",
            "LElbowYaw",
            "LElbowRoll",
            "LWristYaw",
            "LHipYawPitch",
            "LHipRoll",
            "LHipPitch",
            "LKneePitch",
            "LAnklePitch",
            "LAnkleRoll",
            "RHipRoll",
            "RHipPitch",
            "RKneePitch",
            "RAnklePitch",
            "RAnkleRoll",
            "RShoulderPitch",
            "RShoulderRoll",
            "RElbowYaw",
            "RElbowRoll",
            "RWristYaw",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let mut held = Vec::new();
        for a in &actuators {
            if let (Ok(idx), Ok((q, _))) = (physics.actuator(a), physics.joint(a)) {
                held.push((a.clone(), idx, q, physics.qpos()[q]));
            }
        }
        let (yaw_act, yaw_q) = (physics.actuator("HeadYaw")?, physics.joint("HeadYaw")?.0);
        let (pitch_act, pitch_q) = (
            physics.actuator("HeadPitch")?,
            physics.joint("HeadPitch")?.0,
        );
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        runner
            .import_network_json(&raw)
            .map_err(|e| e.to_string())?;
        fastrand::seed(7);
        runner.set_dt(1.0);
        let mut receptors: Vec<Receptor> = records
            .iter()
            .map(|r| {
                let d: Vec<f64> = r["direction"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap())
                    .collect();
                Receptor {
                    camera: r["camera"].as_str().unwrap().into(),
                    dir: [d[0], d[1], d[2]],
                    cone: Cone::default(),
                    pd: PulseDensity::default(),
                }
            })
            .collect();
        let zeros = vec![0i8; receptors.len()];
        let mut spikes = vec![0i8; receptors.len()];
        let yr = joint_range_deg("HeadYaw");
        let pr = joint_range_deg("HeadPitch");
        let (mut yaw_cmd, mut pitch_cmd) = (0.0f64, 0.0f64);
        let frames = (trial.seconds / 0.002) as usize;
        let (mut net_ns, mut sense_ns) = (0u128, 0u128);
        let mut trace = Vec::new();
        let mut first_turn = None;
        let mut err0 = None;
        for i in 0..frames {
            let t = i as f64 * 0.002;
            // Place the target relative to the head's pivot (CameraTop).
            let (cam_pos, _, _) = physics.camera_state("CameraTop")?;
            let tgt = (trial.path)(t);
            let pos = match tgt {
                Some((az, el)) => {
                    let (a, e) = (az.to_radians(), el.to_radians());
                    [
                        cam_pos[0] + 1.2 * e.cos() * a.cos(),
                        cam_pos[1] + 1.2 * e.cos() * a.sin(),
                        cam_pos[2] + 1.2 * e.sin(),
                    ]
                }
                None => [-20.0, 0.0, -5.0],
            };
            physics.set_mocap_pose(TARGET, pos, [1.0, 0.0, 0.0, 0.0])?;
            physics.forward();
            let t0 = Instant::now();
            let top = physics.camera_state("CameraTop")?;
            let bottom = physics.camera_state("CameraBottom")?;
            for (k, r) in receptors.iter_mut().enumerate() {
                let (p, cr, owner) = if r.camera == "CameraTop" { top } else { bottom };
                let mut ray = rotate(cr, r.dir);
                let n = ray.iter().map(|v| v * v).sum::<f64>().sqrt();
                ray = ray.map(|v| v / n);
                let light = physics.ray_light(p, ray, owner)?;
                spikes[k] = i8::from(r.pd.step(r.cone.step(light, 0.002)));
            }
            let t1 = Instant::now();
            runner.step_sync(1.0, Some(spikes.as_slice()));
            runner.step_sync(1.0, Some(zeros.as_slice()));
            let outs: Vec<f64> = runner
                .graded_activation_o()
                .iter()
                .map(|x| x.unwrap_or(0.0))
                .collect();
            net_ns += t1.elapsed().as_nanos();
            sense_ns += (t1 - t0).as_nanos();
            // Position code -> servo targets (50 ms smoothing).
            let yaw_t = (yr[0] + outs[0] * (yr[1] - yr[0])).to_radians();
            let pitch_t = (pr[0] + outs[1] * (pr[1] - pr[0])).to_radians();
            yaw_cmd += (yaw_t - yaw_cmd) * 0.002 / 0.05;
            pitch_cmd += (pitch_t - pitch_cmd) * 0.002 / 0.05;
            for (_, idx, _, q0) in &held {
                physics.set_control(*idx, *q0)?;
            }
            physics.set_control(yaw_act, yaw_cmd)?;
            physics.set_control(pitch_act, pitch_cmd)?;
            physics.step();
            let yaw = physics.qpos()[yaw_q].to_degrees();
            let pitch = physics.qpos()[pitch_q].to_degrees();
            // Target direction in the top camera's frame.
            let (cp, cr, _) = physics.camera_state("CameraTop")?;
            let err = tgt.map(|_| {
                let v = [pos[0] - cp[0], pos[1] - cp[1], pos[2] - cp[2]];
                // camera frame: x right, y up, -z forward -> head-like (fwd, left, up)
                let local: [f64; 3] =
                    std::array::from_fn(|i| (0..3).map(|j| cr[j][i] * v[j]).sum());
                let (az, el) = az_el_from_dir([-local[2], -local[0], local[1]]);
                (az, el, angle_between((az, el), (0.0, 0.0)))
            });
            if err0.is_none() {
                err0 = err.map(|e| e.2);
            }
            if first_turn.is_none() && tgt.is_some() && (yaw.abs() > 2.0 || pitch.abs() > 2.0) {
                first_turn = Some(t);
            }
            if i % 25 == 0 {
                trace.push(json!({"t_s": t, "head_yaw_deg": yaw, "head_pitch_deg": pitch, "target_world": tgt,
                    "target_in_camera_deg": err.map(|e| [e.0, e.1]), "off_axis_deg": err.map(|e| e.2)}));
            }
        }
        let yaw = physics.qpos()[yaw_q].to_degrees();
        let pitch = physics.qpos()[pitch_q].to_degrees();
        let last = trace.last().cloned().unwrap_or(json!({}));
        let errs: Vec<f64> = trace
            .iter()
            .filter_map(|x| x["off_axis_deg"].as_f64())
            .collect();
        let mean_err = if errs.is_empty() {
            f64::NAN
        } else {
            errs.iter().sum::<f64>() / errs.len() as f64
        };
        let f = frames as f64;
        println!(
            "{:<22} final yaw {yaw:+6.1} pitch {pitch:+6.1} deg; target off camera axis start {} end {} mean {mean_err:.1} deg; first turn {}; network {:.2} ms/frame, rays+transduction {:.0} us/frame",
            trial.name,
            err0.map_or("-".into(), |e| format!("{e:.1}")),
            last["off_axis_deg"]
                .as_f64()
                .map_or("-".into(), |e| format!("{e:.1}")),
            first_turn.map_or("-".into(), |t| format!("{:.0} ms", t * 1e3)),
            net_ns as f64 / f / 1e6,
            sense_ns as f64 / f / 1e3
        );
        report.push(json!({"trial": trial.name, "final_yaw_deg": yaw, "final_pitch_deg": pitch, "start_off_axis_deg": err0,
            "mean_off_axis_deg": mean_err, "first_turn_s": first_turn, "network_ms_per_frame": net_ns as f64 / f / 1e6,
            "sensing_us_per_frame": sense_ns as f64 / f / 1e3, "trace": trace}));
    }
    let rp = out.join(format!("nao_sc_orienting_{}.json", depth.name()));
    std::fs::write(
        &rp,
        serde_json::to_string_pretty(&json!({"depth": depth.name(), "receptors": records.len(),
        "hidden": frag.cells.len(), "trials": report}))
        .unwrap(),
    )
    .map_err(|e| e.to_string())?;
    println!("wrote {}", rp.display());
    Ok(())
}
