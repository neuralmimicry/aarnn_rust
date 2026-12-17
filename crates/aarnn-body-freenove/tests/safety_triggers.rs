// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Every stop path of the safety layer, end to end: the bridge, the safety
//! supervisor, the hardware loop and the datasheet drivers, against the
//! register-level simulated robot. "Relaxed" is checked on the simulated
//! PCA9685 registers (full-off bit set), not on the bridge's own state.
mod common;
use aarnn_body_freenove::{
    FRAME_S, JOINTS,
    bridge::{HardwarePort, HardwareTiming, HwCommand, ThreadedHardware, joint_channels},
    mock::mock_robot,
    safety::{Event, Frame, Mode, Request, SafetyConfig, State, StopAction, Supervisor, Trigger},
};
use aarnn_embodiment::aer::OutputCode;
use common::{FakeBrain, Rig, verified_calibration};
use std::time::{Duration, Instant};

#[test]
fn starts_disarmed_with_every_servo_relaxed() {
    let mut rig = Rig::new(FakeBrain::holding());
    // A stock server left a servo driving before the bridge started.
    rig.run(1.0);
    assert_eq!(rig.state(), State::Disarmed);
    assert!(rig.all_relaxed());
    assert!(!rig.world.lock().unwrap().buzzer);
}

#[test]
fn arming_needs_the_phrase_a_live_link_a_level_body_and_charge() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.run(0.3);
    let arm = |mode: Mode, confirm: &str| Request::Arm {
        mode,
        confirm: confirm.into(),
    };
    assert!(rig.request(arm(Mode::Stand, "yes")).is_err());
    // No link.
    rig.brain.0.lock().unwrap().silent = true;
    rig.run(0.3);
    assert!(
        rig.request(arm(Mode::Stand, "ARM STAND"))
            .unwrap_err()
            .contains("link")
    );
    rig.brain.0.lock().unwrap().silent = false;
    rig.run(0.3);
    // Not level.
    rig.tilt(0.3, 0.);
    rig.run(1.0);
    assert!(
        rig.request(arm(Mode::Stand, "ARM STAND"))
            .unwrap_err()
            .contains("level")
    );
    rig.tilt(0., 0.);
    rig.run(1.0);
    // Low charge.
    rig.world.lock().unwrap().adc_volts[0] = 6.8;
    rig.run(1.0);
    assert!(
        rig.request(arm(Mode::Stand, "ARM STAND"))
            .unwrap_err()
            .contains("battery")
    );
    rig.world.lock().unwrap().adc_volts[0] = 8.2;
    rig.run(1.0);
    assert!(rig.request(arm(Mode::Stand, "ARM STAND")).is_ok());
    assert!(rig.all_relaxed(), "nothing moves before the warning");
}

#[test]
fn operator_estop_relaxes_every_servo_at_once() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.5);
    assert!(rig.all_driven());
    rig.request(Request::Estop).unwrap();
    rig.run(0.01);
    assert!(rig.all_relaxed());
    assert_eq!(rig.stop_reason().as_deref(), Some("operator"));
    // Latched until reset, and reset only disarms.
    rig.run(1.0);
    assert!(rig.all_relaxed());
    rig.request(Request::Reset).unwrap();
    assert_eq!(rig.state(), State::Disarmed);
}

#[test]
fn link_loss_beyond_the_dead_man_relaxes_in_stand_mode() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.5);
    rig.brain.0.lock().unwrap().silent = true;
    rig.run(0.19);
    assert!(rig.all_driven(), "inside the 200 ms dead-man");
    rig.run(0.03);
    assert_eq!(rig.stop_reason().as_deref(), Some("link_loss"));
    rig.run(0.01);
    assert!(rig.all_relaxed());
}

#[test]
fn link_loss_in_floor_mode_sits_down_then_relaxes() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Floor);
    rig.run(0.5);
    rig.brain.0.lock().unwrap().silent = true;
    rig.run(0.25);
    assert!(matches!(rig.state(), State::Sitting { .. }));
    assert!(rig.all_driven(), "a sit keeps the legs under the body");
    rig.run(3.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("link_loss"));
    assert!(rig.all_relaxed());
}

#[test]
fn link_fault_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    rig.brain.0.lock().unwrap().fault = Some("peer closed".into());
    rig.run(0.01);
    assert_eq!(rig.stop_reason().as_deref(), Some("link_fault"));
    assert!(rig.all_relaxed());
}

#[test]
fn a_wrong_output_width_is_a_link_fault() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.brain.0.lock().unwrap().width = JOINTS + 1;
    rig.run(0.01);
    assert_eq!(rig.stop_reason().as_deref(), Some("link_fault"));
    assert!(rig.all_relaxed());
}

#[test]
fn low_battery_stops_after_the_debounce() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().adc_volts[0] = 6.0;
    rig.run(0.8);
    assert!(
        matches!(rig.state(), State::Armed { .. }),
        "a dip shorter than the debounce is tolerated"
    );
    rig.run(0.8);
    assert_eq!(rig.stop_reason().as_deref(), Some("battery_low"));
    assert!(rig.all_relaxed());
    // The Pi pack too.
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().adc_volts[4] = 6.0;
    rig.run(1.6);
    assert_eq!(rig.stop_reason().as_deref(), Some("battery_low"));
}

#[test]
fn a_silent_battery_monitor_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().nack.insert(0x48);
    // The last good reading is at most 0.5 s old when the ADC goes quiet.
    rig.run(2.0);
    assert!(matches!(rig.state(), State::Armed { .. }));
    rig.run(1.7);
    assert_eq!(rig.stop_reason().as_deref(), Some("battery_stale"));
    assert!(rig.all_relaxed());
}

#[test]
fn tilt_beyond_the_stand_limit_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.tilt(0., 20f64.to_radians());
    rig.run(1.0);
    assert_eq!(rig.stop_reason().as_deref(), Some("tilt"));
    assert!(rig.all_relaxed());
}

#[test]
fn floor_mode_tolerates_walking_tilt_but_not_a_fall() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Floor);
    rig.tilt(20f64.to_radians(), 0.);
    rig.run(1.0);
    assert!(matches!(rig.state(), State::Armed { .. }));
    rig.tilt(60f64.to_radians(), 0.);
    rig.run(1.0);
    assert_eq!(rig.stop_reason().as_deref(), Some("tilt"));
    assert!(rig.all_relaxed(), "a fall relaxes at once, never sits");
}

#[test]
fn free_fall_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().accel_mps2 = [0., 0., 0.5];
    rig.run(0.04);
    assert!(
        matches!(rig.state(), State::Armed { .. }),
        "shorter than 60 ms"
    );
    rig.run(0.05);
    assert_eq!(rig.stop_reason().as_deref(), Some("free_fall"));
    assert!(rig.all_relaxed());
}

#[test]
fn a_silent_imu_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().nack.insert(0x68);
    rig.run(0.15);
    assert!(matches!(rig.state(), State::Armed { .. }));
    rig.run(0.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("imu_stale"));
    assert!(rig.all_relaxed());
}

#[test]
fn a_command_out_of_range_stops() {
    // Graded brain: lf coxa at full activation = +90 deg, past the 40 deg
    // limit and the 10 deg margin; the rest hold.
    let brain = FakeBrain::new(
        OutputCode::PulseDensity,
        Box::new(|step| {
            let mut v = vec![(step % 2 == 0) as u32; JOINTS];
            v[0] = 1;
            v
        }),
    );
    let mut rig = Rig::new(brain);
    rig.run(0.3);
    rig.request(Request::Arm {
        mode: Mode::Stand,
        confirm: "ARM STAND".into(),
    })
    .unwrap();
    rig.run(4.0);
    assert_eq!(rig.stop_reason().as_deref(), Some("out_of_range"));
    assert!(rig.all_relaxed());
    let events = &rig.bridge.history;
    assert!(events.iter().any(|e| matches!(e, Event::Stop { trigger: Trigger::OutOfRange { joint, .. }, .. } if joint == "hex_o_000_lf_coxa")));
}

#[test]
fn a_non_finite_command_stops() {
    // The shared decoder clamps its outputs, so a non-finite target cannot
    // come from the wire; the supervisor still refuses one.
    let names = (0..JOINTS).map(|i| format!("j{i}")).collect();
    let cal = verified_calibration();
    let limits = std::array::from_fn(|i| cal.limits_rad(i));
    let mut s = Supervisor::new(
        SafetyConfig::default(),
        names,
        limits,
        cal.safe_pose_rad(),
        true,
        Ok(()),
    )
    .unwrap();
    let mut t = 0.;
    s.step(&Frame::nominal(t));
    s.request(
        &Request::Arm {
            mode: Mode::Stand,
            confirm: "ARM STAND".into(),
        },
        t,
    )
    .unwrap();
    while !matches!(s.state(), State::Armed { .. }) {
        t += FRAME_S;
        s.step(&Frame::nominal(t));
    }
    let mut f = Frame::nominal(t + FRAME_S);
    let mut net = cal.safe_pose_rad();
    net[4] = f64::NAN;
    f.network = Some(net);
    let d = s.step(&f);
    assert!(matches!(
        s.state(),
        State::EStopped {
            reason: Trigger::NonFinite { .. },
            ..
        }
    ));
    assert_eq!(d.commands, [None; JOINTS]);
}

#[test]
fn a_late_control_loop_stops() {
    // Hardware watchdog set longer here so the control-loop check is seen.
    let mut rig = Rig::with(
        FakeBrain::holding(),
        verified_calibration(),
        SafetyConfig::default(),
        true,
        400.,
    );
    rig.arm(Mode::Stand);
    rig.t += 0.25;
    rig.tick();
    assert_eq!(rig.stop_reason().as_deref(), Some("control_watchdog"));
    rig.run(0.01);
    assert!(rig.all_relaxed());
}

#[test]
fn the_hardware_watchdog_relaxes_when_the_control_loop_stalls() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.5);
    assert!(rig.all_driven());
    // The control loop stops calling tick; only the hardware loop runs.
    let t0 = rig.t;
    let mut t = t0;
    while t < t0 + 0.19 {
        t += 0.005;
        rig.bridge.hardware().run_alone(t);
    }
    assert!(rig.all_driven(), "inside the 200 ms watchdog");
    while t < t0 + 0.25 {
        t += 0.005;
        rig.bridge.hardware().run_alone(t);
    }
    assert!(rig.all_relaxed(), "relaxed by the hardware thread alone");
    // The control loop comes back: the latch e-stops it.
    rig.t = t;
    rig.tick();
    assert_eq!(rig.stop_reason().as_deref(), Some("hardware_watchdog"));
    rig.run(0.5);
    assert!(rig.all_relaxed());
    rig.request(Request::Reset).unwrap();
    rig.run(0.1);
    assert!(!rig.bridge.last_view().watchdog, "reset clears the latch");
    assert_eq!(rig.state(), State::Disarmed);
}

#[test]
fn a_servo_bus_fault_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    rig.world.lock().unwrap().nack.insert(0x40);
    rig.run(0.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("hardware_fault"));
    // The board that still answers is relaxed; the silent one cannot be
    // reached (the runbook's battery switch is the backstop).
    let w = rig.world.lock().unwrap();
    for j in &rig.cal.joints {
        if j.channel < 16 {
            assert_eq!(w.pulse_us(j.channel), None, "{}", j.joint);
        }
    }
}

#[test]
fn the_estop_button_hook_is_off_by_default_and_stops_when_fitted() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    assert_eq!(
        rig.world.lock().unwrap().button,
        None,
        "no button configured by default"
    );
    rig.world.lock().unwrap().button = Some(false);
    rig.run(0.2);
    assert!(matches!(rig.state(), State::Armed { .. }));
    rig.world.lock().unwrap().button = Some(true);
    rig.run(0.01);
    assert_eq!(rig.stop_reason().as_deref(), Some("button"));
    assert!(rig.all_relaxed());
    assert!(rig.request(Request::Reset).unwrap_err().contains("button"));
    rig.world.lock().unwrap().button = Some(false);
    rig.run(0.05);
    rig.request(Request::Reset).unwrap();
}

#[test]
fn shadow_mode_never_drives_a_servo_and_logs_would_be_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.run(0.3);
    rig.request(Request::Shadow { on: true }).unwrap();
    let mut shadowed = 0;
    for _ in 0..1500 {
        let r = rig.tick();
        assert_eq!(r.pulses_us, [None; JOINTS]);
        if r.decision.shadow.is_some() {
            shadowed += 1;
        }
    }
    assert!(shadowed > 1000);
    assert!(rig.all_relaxed());
    rig.tilt(0.5, 0.);
    rig.run(1.0);
    assert_eq!(rig.state(), State::Shadow, "shadow mode only logs");
    assert!(rig.bridge.history.iter().any(|e| matches!(
        e,
        Event::WouldStop {
            trigger: Trigger::Tilt { .. },
            ..
        }
    )));
    assert!(rig.all_relaxed());
}

#[test]
fn floor_mode_needs_a_clean_stand_session_and_a_verified_calibration() {
    // Unverified calibration: floor refused even with a stand session.
    let model_cal = {
        let m = aarnn_body_freenove::contract::embedded_model().unwrap();
        aarnn_body_freenove::calibration::Calibration::freenove_default(&m.io.output_names).unwrap()
    };
    let mut rig = Rig::with(
        FakeBrain::holding(),
        model_cal,
        SafetyConfig::default(),
        true,
        200.,
    );
    rig.run(0.3);
    let err = rig
        .request(Request::Arm {
            mode: Mode::Floor,
            confirm: "ARM FLOOR".into(),
        })
        .unwrap_err();
    assert!(err.contains("not verified"), "{err}");
    // Verified calibration, no stand session yet.
    let mut rig = Rig::with(
        FakeBrain::holding(),
        verified_calibration(),
        SafetyConfig::default(),
        false,
        200.,
    );
    rig.run(0.3);
    assert!(
        rig.request(Request::Arm {
            mode: Mode::Floor,
            confirm: "ARM FLOOR".into()
        })
        .unwrap_err()
        .contains("stand")
    );
    rig.arm(Mode::Stand);
    rig.run(61.);
    rig.request(Request::Disarm).unwrap();
    rig.run(0.05);
    assert!(rig.all_relaxed());
    rig.request(Request::AcceptStand).unwrap();
    rig.arm(Mode::Floor);
}

#[test]
fn a_disarm_in_floor_mode_sits_before_relaxing() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Floor);
    rig.run(1.0);
    rig.request(Request::Disarm).unwrap();
    rig.run(1.0);
    assert!(rig.all_driven());
    rig.run(2.1);
    assert_eq!(rig.state(), State::Disarmed);
    assert!(rig.all_relaxed());
    assert!(rig.bridge.history.iter().all(|e| !matches!(
        e,
        Event::Stop {
            action: StopAction::Relax,
            ..
        }
    )));
}

#[test]
fn the_threaded_hardware_relaxes_by_itself_in_real_time() {
    let cal = verified_calibration();
    let (hal, world) = mock_robot();
    let epoch = Instant::now();
    let mut hw =
        ThreadedHardware::start(hal, joint_channels(&cal), HardwareTiming::new(200.), epoch)
            .unwrap();
    let pulses: [Option<f64>; JOINTS] =
        std::array::from_fn(|i| Some(cal.pulse_us(i, cal.safe_pose_rad()[i])));
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut seq = 0;
    while Instant::now() < deadline {
        seq += 1;
        hw.command(HwCommand {
            seq,
            issued_s: epoch.elapsed().as_secs_f64(),
            pulses_us: pulses,
            servo_power: true,
            buzzer: false,
            clear_latch: false,
        });
        std::thread::sleep(Duration::from_millis(10));
    }
    let driven = |w: &aarnn_body_freenove::mock::SimWorld| {
        cal.joints
            .iter()
            .filter(|j| w.pulse_us(j.channel).is_some())
            .count()
    };
    assert_eq!(driven(&world.lock().unwrap()), JOINTS);
    // The poster goes quiet (a hung control loop).
    std::thread::sleep(Duration::from_millis(350));
    assert_eq!(driven(&world.lock().unwrap()), 0);
    assert!(hw.view(0.).watchdog);
    drop(hw);
}

#[test]
fn dropping_the_threaded_hardware_relaxes_everything() {
    let cal = verified_calibration();
    let (hal, world) = mock_robot();
    let epoch = Instant::now();
    let mut hw =
        ThreadedHardware::start(hal, joint_channels(&cal), HardwareTiming::new(200.), epoch)
            .unwrap();
    hw.command(HwCommand {
        seq: 1,
        issued_s: epoch.elapsed().as_secs_f64() + 10.,
        pulses_us: [Some(1500.); JOINTS],
        servo_power: true,
        buzzer: false,
        clear_latch: false,
    });
    std::thread::sleep(Duration::from_millis(60));
    assert!(
        world
            .lock()
            .unwrap()
            .pulse_us(cal.joints[0].channel)
            .is_some()
    );
    drop(hw);
    let w = world.lock().unwrap();
    assert!(cal.joints.iter().all(|j| w.pulse_us(j.channel).is_none()));
}

#[test]
fn every_command_stays_inside_limits_and_slew_under_a_wild_brain() {
    // Random graded activations on every joint, re-drawn every 100 ms.
    let mut seed = 0x9e3779b97f4a7c15u64;
    let mut levels = [0.5f64; JOINTS];
    let brain = FakeBrain::new(
        OutputCode::PulseDensity,
        Box::new(move |step| {
            if step % 50 == 0 {
                for l in levels.iter_mut() {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    // Stay inside the out-of-range margin so the stream runs.
                    *l = 0.35 + 0.3 * (seed % 1000) as f64 / 1000.;
                }
            }
            levels
                .iter()
                .map(|l| ((step as f64 * l).fract() + l >= 1.) as u32)
                .collect()
        }),
    );
    let mut rig = Rig::new(brain);
    rig.arm(Mode::Floor);
    let cfg = SafetyConfig::default();
    let vmax = cfg.floor.max_velocity_dps.to_radians() * FRAME_S;
    let mut prev: Option<[Option<f64>; JOINTS]> = None;
    for _ in 0..5000 {
        let r = rig.tick();
        for i in 0..JOINTS {
            let q = r.decision.commands[i].expect("armed");
            let [lo, hi] = rig.cal.limits_rad(i);
            assert!(q >= lo - 1e-9 && q <= hi + 1e-9);
            if let Some(Some(p)) = prev.map(|p| p[i]) {
                assert!(
                    (q - p).abs() <= vmax + 1e-9,
                    "slew {}",
                    (q - p).abs() / FRAME_S
                );
            }
        }
        prev = Some(r.decision.commands);
    }
    assert!(
        matches!(rig.state(), State::Armed { .. }),
        "{:?}",
        rig.state()
    );
}
