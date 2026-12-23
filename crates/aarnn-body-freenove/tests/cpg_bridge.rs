// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The hexapod CPG network driving the simulated robot through the whole
//! bridge: the strict AER1 reference client, the shared motor decoder, the
//! safety supervisor, the calibration and the datasheet drivers.
//!
//! The hermetic test serves the recorded outputs of the real CPG network
//! (`scripts/build_hexapod_cpg_network_json.py` in `nn_tcp_server --model
//! aarnn --learning aarnn`, captured with `aarnn-freenove simulate --record`
//! and `extract-outputs`) through the replay brain over loopback TCP. The
//! ignored test runs the live network:
//!
//! ```text
//! NM_NN_TCP_SERVER=target/release/examples/nn_tcp_server \
//! NM_HEXAPOD_CPG_NETWORK=target/qa/hexapod_cpg.json \
//! NM_HEXAPOD_CPG_CONFIG=target/qa/hexapod_cpg.config.json \
//!   cargo test -p aarnn-body-freenove --test cpg_bridge -- --ignored
//! ```
use aarnn_body_freenove::{
    FRAME_S, JOINTS,
    bridge::{BrainLink, Bridge, BridgeOptions, HardwareTiming, InlineHardware, joint_channels},
    calibration::Calibration,
    contract::embedded_model,
    mock::{MockRobot, mock_robot},
    replay::{RecordedOutputs, ReplayBrain},
    safety::{Mode, Request, SafetyConfig, State},
};
use aarnn_embodiment::aer::{Binding, Client, Model};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/hexapod_cpg_outputs.json"
);

fn verified(model: &Model) -> Calibration {
    let mut cal = Calibration::freenove_default(&model.io.output_names).unwrap();
    cal.verified.directions = true;
    cal.verified.offsets = true;
    cal.verified.limits = true;
    cal.verified.imu_axes = true;
    cal.verified.battery_scale = true;
    cal
}

fn binding(model: &Model, id: &str, port: u16) -> Binding {
    Binding {
        brain_id: id.into(),
        brain_generation: 1,
        model_digest: model.digest.clone(),
        io_digest: model.io.digest.clone(),
        host: "127.0.0.1".into(),
        port,
        sensor_names: None,
    }
}

struct Walk {
    commands: Vec<[f64; JOINTS]>,
    final_state: State,
    /// Leg pulses on the simulated PCA9685s just before the bridge stopped.
    final_pulses: Vec<Option<f64>>,
    cal: Calibration,
    recording: Option<PathBuf>,
}

/// Arm floor mode once the brain answers, then walk for `seconds`.
fn walk(link: Box<dyn BrainLink>, seconds: f64, record: Option<&Path>) -> Walk {
    let model = embedded_model().unwrap();
    let cal = verified(&model);
    let (hal, world): (MockRobot, _) = mock_robot();
    let hw = InlineHardware::new(hal, joint_channels(&cal), HardwareTiming::new(200.)).unwrap();
    let opts = BridgeOptions {
        lockstep: Some(Duration::from_secs(20)),
        stand_accepted: true,
        ..BridgeOptions::default()
    };
    let mut bridge: Bridge<InlineHardware<MockRobot>> =
        Bridge::new(model, cal.clone(), hw, Some(link), opts).unwrap();
    let recording = record.map(|dir| {
        bridge
            .start_recording(
                dir,
                "cpg-walk",
                "mock",
                serde_json::json!({"test": "cpg_bridge"}),
            )
            .unwrap()
    });
    let mut t = 0.;
    let mut commands = Vec::new();
    let mut armed = false;
    while t < seconds {
        let r = bridge.tick(t);
        t += FRAME_S;
        if let Some(f) = bridge.link_status().and_then(|s| s.fault) {
            panic!("brain link fault at {t:.3} s: {f}");
        }
        if !armed && t >= 0.3 {
            // The person at the robot reads the presence code.
            bridge.presence_challenge(Mode::Floor, t).unwrap();
            let code = bridge.presence_code().map(str::to_string);
            bridge
                .request_present(
                    &Request::Arm {
                        mode: Mode::Floor,
                        confirm: "ARM FLOOR".into(),
                    },
                    code.as_deref(),
                    t,
                )
                .unwrap();
            armed = true;
        }
        if matches!(bridge.state(), State::Armed { .. }) {
            commands.push(std::array::from_fn(|i| {
                r.decision.commands[i].expect("armed joints are driven")
            }));
        }
    }
    bridge.finish_recording().unwrap();
    let final_pulses = {
        let w = world.lock().unwrap();
        cal.joints.iter().map(|j| w.pulse_us(j.channel)).collect()
    };
    let final_state = bridge.state().clone();
    // Dropping the bridge drops the board, which relaxes every servo.
    drop(bridge);
    {
        let w = world.lock().unwrap();
        assert!(
            (0..32).all(|ch| w.pulse_us(ch).is_none()),
            "relaxed on drop"
        );
    }
    Walk {
        commands,
        final_state,
        final_pulses,
        cal,
        recording,
    }
}

fn check_gait(w: &Walk, min_swing_deg: f64) {
    assert!(
        matches!(
            w.final_state,
            State::Armed {
                mode: Mode::Floor,
                ..
            }
        ),
        "{:?}",
        w.final_state
    );
    assert!(
        w.commands.len() > 1000,
        "armed for {} frames",
        w.commands.len()
    );
    let v = SafetyConfig::default().floor.max_velocity_dps.to_radians() * FRAME_S;
    for pair in w.commands.windows(2) {
        for (i, (&now, &before)) in pair[1].iter().zip(&pair[0]).enumerate() {
            let [lo, hi] = w.cal.limits_rad(i);
            assert!(now >= lo - 1e-9 && now <= hi + 1e-9);
            assert!((now - before).abs() <= v + 1e-9);
        }
    }
    // After the wake blend, every leg steps: coxa and femur swing.
    let tail = &w.commands[w.commands.len() / 2..];
    for i in 0..JOINTS {
        let (lo, hi) = tail
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), c| {
                (a.min(c[i]), b.max(c[i]))
            });
        let swing = (hi - lo).to_degrees();
        if i % 3 != 2 {
            assert!(
                swing >= min_swing_deg,
                "{}: swing {swing:.1} deg",
                w.cal.joints[i].joint
            );
        }
    }
    // The simulated PCA9685s carried the final command on every leg servo.
    let last = w.commands.last().unwrap();
    for (i, j) in w.cal.joints.iter().enumerate() {
        let p = w.final_pulses[i].expect("driven");
        assert!(
            (p - w.cal.pulse_us(i, last[i])).abs() < 60.,
            "{} {p}",
            j.joint
        );
    }
}

#[test]
fn the_recorded_hexapod_cpg_walks_the_robot_within_limits() {
    let model = embedded_model().unwrap();
    let outputs = RecordedOutputs::load(Path::new(FIXTURE)).unwrap();
    let seconds = outputs.duration_steps() as f64 * FRAME_S - 0.05;
    let brain = ReplayBrain::start(outputs.clone(), &model, 0).unwrap();
    let client = Client::start(
        model.clone(),
        binding(&model, "freenove-cpg-fixture", brain.port),
    )
    .unwrap();
    let dir = std::env::temp_dir().join(format!("aarnn-freenove-cpg-{}", std::process::id()));
    let w = walk(Box::new(client), seconds, Some(&dir));
    check_gait(&w, 8.);
    // The recording carries every applied brain frame: extracting it gives
    // back the served outputs, frame for frame.
    let again = RecordedOutputs::load(w.recording.as_ref().unwrap()).unwrap();
    let served: std::collections::BTreeMap<_, _> = outputs.frames.iter().cloned().collect();
    assert!(again.frames.len() as f64 >= 0.99 * seconds / FRAME_S);
    for (k, spikes) in &again.frames {
        assert_eq!(
            served
                .get(&(k + again.first_step))
                .cloned()
                .unwrap_or_default(),
            *spikes,
            "frame {k}"
        );
    }
    brain.stop();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
#[ignore = "needs a release nn_tcp_server and the generated hexapod CPG network"]
fn the_live_hexapod_cpg_walks_the_robot_within_limits() {
    let server = std::env::var("NM_NN_TCP_SERVER").expect("NM_NN_TCP_SERVER");
    let network = std::env::var("NM_HEXAPOD_CPG_NETWORK").expect("NM_HEXAPOD_CPG_NETWORK");
    // The builder's --config-out; the generated body config also works.
    let config = std::env::var("NM_HEXAPOD_CPG_CONFIG")
        .unwrap_or_else(|_| "sim/content/embodiments/generated/hexapod.config.json".into());
    let model = embedded_model().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = std::env::temp_dir().join(format!("aarnn-freenove-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let contract = dir.join("brain.json");
    let mut v = serde_json::to_value(binding(&model, "freenove-cpg-live", port)).unwrap();
    v["s_names"] = serde_json::json!(model.io.sensors.iter().map(|s| &s.name).collect::<Vec<_>>());
    v["o_names"] = serde_json::json!(model.io.output_names);
    std::fs::write(&contract, v.to_string()).unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let (log, err) = (dir.join("server.out"), dir.join("server.err"));
    let mut child = std::process::Command::new(server)
        .current_dir(&root)
        .env("NM_AER_REFERENCE_CONTRACT", &contract)
        .env("NM_DISABLE_OPENCL", "1")
        .env("RAYON_NUM_THREADS", "2")
        .args([
            "--tcp",
            &format!("127.0.0.1:{port}"),
            // The designed circuits are AARNN cells (graded outputs), as in
            // the closed-loop probe.
            "--model",
            "aarnn",
            "--learning",
            "aarnn",
            "--config",
            &config,
            "--network",
            &network,
        ])
        .stdout(std::fs::File::create(&log).unwrap())
        .stderr(std::fs::File::create(&err).unwrap())
        .spawn()
        .unwrap();
    // Wait for the listener (the strict server takes one peer: no probing).
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let text = std::fs::read_to_string(&log).unwrap_or_default()
            + &std::fs::read_to_string(&err).unwrap_or_default();
        if text.contains("listening on") {
            break;
        }
        assert!(child.try_wait().unwrap().is_none(), "server exited: {text}");
        assert!(
            std::time::Instant::now() < deadline,
            "server did not listen: {text}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let client = Client::start(model.clone(), binding(&model, "freenove-cpg-live", port)).unwrap();
    let w = walk(Box::new(client), 12., None);
    let _ = child.kill();
    let _ = child.wait();
    check_gait(&w, 8.);
    std::fs::remove_dir_all(&dir).ok();
}
