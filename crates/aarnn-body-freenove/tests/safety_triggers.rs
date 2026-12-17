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
    bridge::{
        BrainLink, Bridge, BridgeOptions, HardwarePort, HardwareTiming, HwCommand, PRESENCE_DIGITS,
        PRESENCE_LOCKOUT_S, PRESENCE_MAX_FAILURES, ThreadedHardware, joint_channels,
    },
    contract::embedded_model,
    control::{self, RunSettings},
    drivers::mpu6050,
    mock::{SimWorld, mock_robot},
    safety::{Event, Frame, Mode, Request, SafetyConfig, State, StopAction, Supervisor, Trigger},
};
use aarnn_embodiment::aer::OutputCode;
use common::{FakeBrain, Rig, verified_calibration};
use std::{
    sync::{Arc, atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};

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
    // Stand mode too needs the presence code the robot beeps: the phrase
    // alone (a script on the socket) is refused.
    assert!(
        rig.request(arm(Mode::Stand, "ARM STAND"))
            .unwrap_err()
            .contains("presence code")
    );
    assert_eq!(rig.state(), State::Disarmed);
    assert!(rig.request_arm(Mode::Stand).is_ok());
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
    rig.request_arm(Mode::Stand).unwrap();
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
fn a_servo_bus_fault_stops_and_the_failed_chip_is_relaxed_once_the_bus_recovers() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    rig.world.lock().unwrap().nack.insert(0x40);
    rig.run(0.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("hardware_fault"));
    // The board that still answers is relaxed; the silent one is reported
    // unconfirmed, not assumed relaxed.
    {
        let w = rig.world.lock().unwrap();
        for j in &rig.cal.joints {
            if j.channel < 16 {
                assert_eq!(w.pulse_us(j.channel), None, "{}", j.joint);
            } else {
                assert!(w.pulse_us(j.channel).is_some(), "{} still driven", j.joint);
            }
        }
    }
    assert_eq!(rig.bridge.last_view().unrelaxed, vec![0x40]);
    assert!(rig.bridge.last_view().energised > 0);
    assert_eq!(
        rig.bridge.status_json()["unrelaxed_chips"],
        serde_json::json!(["0x40"])
    );
    // No reset while the chip is unconfirmed.
    let e = rig.request(Request::Reset).unwrap_err();
    assert!(e.contains("0x40"), "{e}");
    rig.run(0.5);
    assert!(rig.bridge.last_view().fault.is_some());
    assert!(!rig.all_relaxed());
    // The bus recovers: the retry relaxes the chip with no operator action.
    rig.world.lock().unwrap().nack.remove(&0x40);
    rig.run(0.05);
    assert!(rig.all_relaxed());
    assert!(rig.bridge.last_view().unrelaxed.is_empty());
    assert_eq!(rig.bridge.last_view().energised, 0);
    // Only now does a reset clear the latch.
    rig.request(Request::Reset).unwrap();
    rig.run(0.05);
    assert!(rig.bridge.last_view().fault.is_none());
    assert_eq!(rig.state(), State::Disarmed);
}

#[test]
fn a_servo_write_cut_short_by_a_nack_is_a_fault_and_relaxes_every_chip() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    // The next write to 0x41 is acknowledged for the pointer and the ON
    // bytes only.
    rig.world.lock().unwrap().partial_nack.insert(0x41, 3);
    rig.run(0.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("hardware_fault"));
    assert!(rig.all_relaxed());
    assert!(rig.bridge.last_view().unrelaxed.is_empty());
    // A relax write cut short is retried until confirmed.
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    {
        let mut w = rig.world.lock().unwrap();
        w.nack.insert(0x40);
    }
    rig.run(0.05);
    assert_eq!(rig.bridge.last_view().unrelaxed, vec![0x40]);
    {
        let mut w = rig.world.lock().unwrap();
        w.nack.remove(&0x40);
        // The first retry's ALL_LED_OFF loses its data byte.
        w.partial_nack.insert(0x40, 1);
    }
    rig.run(0.1);
    assert!(rig.all_relaxed());
    assert!(rig.bridge.last_view().unrelaxed.is_empty());
}

#[test]
fn starting_over_a_stock_server_relaxes_the_servos_it_left_driven() {
    let mut world = SimWorld::new();
    for ch in [2, 9, 16, 25, 31] {
        world.drive_as_stock_server(ch, 1700.);
    }
    assert!(world.pulse_us(16).is_some() && world.pulse_us(2).is_some());
    let mut rig = Rig::with_world(
        world,
        FakeBrain::holding(),
        verified_calibration(),
        SafetyConfig::default(),
        true,
        200.,
    );
    {
        let w = rig.world.lock().unwrap();
        for ch in 0..32 {
            assert_eq!(w.pulse_us(ch), None, "channel {ch} relaxed by init");
        }
    }
    rig.run(0.5);
    assert_eq!(rig.state(), State::Disarmed);
    assert!(rig.all_relaxed());
}

#[test]
fn a_frozen_imu_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.world.lock().unwrap().imu_frozen = true;
    rig.run(0.15);
    assert!(
        matches!(rig.state(), State::Armed { .. }),
        "within the 200 ms of identical samples"
    );
    rig.run(0.1);
    assert_eq!(rig.stop_reason().as_deref(), Some("imu_stale"));
    assert!(rig.all_relaxed());
    let err = rig.bridge.last_view().imu_error.clone().unwrap_or_default();
    assert!(err.contains("frozen"), "{err}");
    // It cannot be armed again while frozen.
    rig.request(Request::Reset).unwrap();
    rig.run(0.1);
    assert!(
        rig.request(Request::Arm {
            mode: Mode::Stand,
            confirm: "ARM STAND".into()
        })
        .unwrap_err()
        .contains("IMU")
    );
}

#[test]
fn an_imu_that_fell_back_asleep_stops() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    // A brown-out reset: PWR_MGMT_1 back to SLEEP; the data registers hold.
    rig.world.lock().unwrap().imu_regs[mpu6050::PWR_MGMT_1 as usize] = 0x40;
    rig.run(0.6);
    assert_eq!(rig.stop_reason().as_deref(), Some("imu_stale"));
    assert!(rig.all_relaxed());
    let err = rig.bridge.last_view().imu_error.clone().unwrap_or_default();
    assert!(err.contains("asleep"), "{err}");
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
    // Random graded activations over the WHOLE 0..1 range on every joint,
    // re-drawn every 100 ms: the decoder asks for up to +-90 deg, far past
    // every joint limit. The widest allowed out-of-range margin and delay
    // let the stream run long enough for the commands to pin at the limits.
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
                    *l = (seed % 1001) as f64 / 1000.;
                }
            }
            levels
                .iter()
                .map(|l| ((step as f64 * l).fract() + l >= 1.) as u32)
                .collect()
        }),
    );
    let cfg = SafetyConfig {
        out_of_range_margin_deg: 30.,
        out_of_range_ms: 500.,
        ..SafetyConfig::default()
    };
    let mut rig = Rig::with(brain, verified_calibration(), cfg.clone(), true, 200.);
    rig.arm(Mode::Floor);
    let vmax = cfg.floor.max_velocity_dps.to_radians() * FRAME_S;
    let mut prev: Option<[Option<f64>; JOINTS]> = None;
    let mut decoded_beyond = [false; JOINTS];
    let mut at_limit = [[false; 2]; JOINTS];
    let mut armed_frames = 0;
    for _ in 0..15000 {
        let r = rig.tick();
        if !matches!(rig.state(), State::Armed { .. }) {
            break;
        }
        armed_frames += 1;
        for i in 0..JOINTS {
            let q = r.decision.commands[i].expect("armed");
            let [lo, hi] = rig.cal.limits_rad(i);
            assert!(q >= lo - 1e-9 && q <= hi + 1e-9, "inside the limits");
            if let Some(n) = r.network
                && (n[i] < lo || n[i] > hi)
            {
                decoded_beyond[i] = true;
            }
            at_limit[i][0] |= q <= lo + 1e-6;
            at_limit[i][1] |= q >= hi - 1e-6;
            // The pulse is the joint's own limit pulse range, never past it.
            if let Some(p) = r.pulses_us[i] {
                let (a, b) = (rig.cal.pulse_us(i, lo), rig.cal.pulse_us(i, hi));
                assert!(p >= a.min(b) - 1e-6 && p <= a.max(b) + 1e-6);
            }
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
    assert!(armed_frames > 2500, "armed for {armed_frames} frames");
    assert!(
        decoded_beyond.iter().all(|b| *b),
        "the brain asked past every joint's limits: {decoded_beyond:?}"
    );
    let pinned = at_limit.iter().filter(|l| l[0] || l[1]).count();
    let both = at_limit.iter().filter(|l| l[0] && l[1]).count();
    assert!(
        pinned >= 15 && both >= 6,
        "commands reached the limits: {at_limit:?}"
    );
    // Whatever ended the run, nothing on the wire left the servo range.
    let w = rig.world.lock().unwrap();
    assert!(
        w.pulse_log
            .iter()
            .all(|(_, _, p)| p.is_none_or(|p| (499. ..=2501.).contains(&p)))
    );
    drop(w);
    if let State::EStopped { reason, .. } = rig.state() {
        assert_eq!(reason.name(), "out_of_range");
        rig.run(0.05);
        assert!(rig.all_relaxed());
    }
}

/// Decode the buzzer for `seconds`: beeps per digit (gaps over 0.6 s split
/// digits).
fn hear(rig: &mut Rig, seconds: f64) -> String {
    let t0 = rig.t;
    let (mut on, mut rises) = (false, Vec::new());
    while rig.t < t0 + seconds {
        rig.tick();
        let b = rig.world.lock().unwrap().buzzer;
        if b && !on {
            rises.push(rig.t);
        }
        on = b;
    }
    if rises.is_empty() {
        return String::new();
    }
    let mut groups = vec![1u32];
    for w in rises.windows(2) {
        if w[1] - w[0] > 0.6 {
            groups.push(1);
        } else {
            *groups.last_mut().unwrap() += 1;
        }
    }
    groups.iter().map(|g| char::from(b'0' + *g as u8)).collect()
}

fn arm_request(mode: Mode) -> Request {
    Request::Arm {
        mode,
        confirm: mode.phrase().into(),
    }
}

#[test]
fn arming_in_either_mode_needs_the_presence_code_the_robot_beeps() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.run(0.3);
    for mode in [Mode::Stand, Mode::Floor] {
        let e = rig.bridge.request(&arm_request(mode), rig.t).unwrap_err();
        assert!(e.contains("presence code"), "{mode:?}: {e}");
    }
    // The challenge reply never carries the code; the buzzer and the local
    // console queue do.
    let msg = rig.bridge.presence_challenge(Mode::Floor, rig.t).unwrap();
    let code = rig.bridge.presence_code().unwrap().to_string();
    assert_eq!(code.len(), PRESENCE_DIGITS);
    assert_eq!(PRESENCE_DIGITS, 6);
    assert!(code.bytes().all(|b| (b'1'..=b'5').contains(&b)), "{code}");
    assert!(!msg.contains(&code));
    assert!(!rig.bridge.status_json().to_string().contains(&code));
    assert!(
        rig.bridge
            .take_local_console()
            .iter()
            .any(|l| l.contains(&code))
    );
    let heard = hear(&mut rig, 40.);
    assert_eq!(heard, format!("{code}{code}"), "the code, twice");
    assert!(
        rig.bridge
            .take_console()
            .iter()
            .all(|e| !serde_json::to_string(e).unwrap().contains(&code))
    );
    // Expired after 90 s.
    rig.run(51.);
    let e = rig
        .bridge
        .request_present(&arm_request(Mode::Floor), Some(&code), rig.t)
        .unwrap_err();
    assert!(e.contains("presence code"), "{e}");
    assert_eq!(rig.state(), State::Disarmed);
    // A code is good only for the mode it was asked for.
    rig.bridge.presence_challenge(Mode::Stand, rig.t).unwrap();
    let code = rig.bridge.presence_code().unwrap().to_string();
    let e = rig
        .bridge
        .request_present(&arm_request(Mode::Floor), Some(&code), rig.t)
        .unwrap_err();
    assert!(e.contains("stand mode"), "{e}");
    // Rate limited.
    assert!(
        rig.bridge
            .presence_challenge(Mode::Floor, rig.t)
            .unwrap_err()
            .contains("wait")
    );
    // The right code arms (after the rate limit).
    let code = rig.presence_code(Mode::Floor);
    rig.bridge
        .request_present(&arm_request(Mode::Floor), Some(&code), rig.t)
        .unwrap();
    assert!(matches!(rig.state(), State::Arming { .. }));
}

/// Three wrong codes in a row; returns the last refusal.
fn three_wrong_codes(rig: &mut Rig) -> String {
    let mut last = String::new();
    for k in 1..=PRESENCE_MAX_FAILURES {
        let code = rig.presence_code(Mode::Stand);
        let wrong = if code == "111111" { "222222" } else { "111111" };
        last = rig
            .bridge
            .request_present(&arm_request(Mode::Stand), Some(wrong), rig.t)
            .unwrap_err();
        assert!(last.contains("wrong presence code"), "{last}");
        let (failures, left) = rig.bridge.presence_lockout(rig.t);
        if k < PRESENCE_MAX_FAILURES {
            assert_eq!((failures, left), (k, 0.));
        } else {
            assert!(left > PRESENCE_LOCKOUT_S - 1., "{left}");
        }
    }
    last
}

#[test]
fn three_wrong_presence_codes_lock_arming_out() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.run(0.3);
    let e = three_wrong_codes(&mut rig);
    assert!(e.contains("locked out"), "{e}");
    // The alarm sounds at the robot.
    rig.run(0.5);
    assert!(rig.world.lock().unwrap().buzzer, "lockout alarm");
    // No new codes, and no arming, while locked out.
    let e = rig
        .bridge
        .presence_challenge(Mode::Stand, rig.t)
        .unwrap_err();
    assert!(e.contains("locked out"), "{e}");
    assert!(
        rig.bridge
            .request(&arm_request(Mode::Stand), rig.t)
            .unwrap_err()
            .contains("locked out")
    );
    // Every failed attempt is on record (the run loop logs the console).
    let refused = rig
        .bridge
        .history
        .iter()
        .filter(|e| matches!(e, Event::Refused { reason, .. } if reason.starts_with("wrong presence code")))
        .count();
    assert_eq!(refused, 3);
    let status = rig.bridge.status_json();
    assert!(
        status["presence_lockout_s"].as_f64().unwrap() > 500.,
        "{status}"
    );
    // Still locked a few minutes later.
    rig.run(120.);
    assert!(rig.bridge.presence_lockout(rig.t).1 > 0.);
    assert!(
        rig.bridge
            .presence_challenge(Mode::Stand, rig.t)
            .unwrap_err()
            .contains("locked out")
    );
}

#[test]
fn a_lockout_carried_over_from_the_last_run_holds_until_it_runs_out() {
    // The run's state file says 3 s of lockout are left (restarting the
    // bridge does not reset it), and one wrong code was already given.
    let opts = BridgeOptions {
        stand_accepted: true,
        presence_failures: 1,
        presence_locked_for_s: 3.,
        ..BridgeOptions::default()
    };
    let mut rig = Rig::with_options(
        SimWorld::new(),
        FakeBrain::holding(),
        verified_calibration(),
        opts,
        200.,
    );
    rig.run(0.3);
    assert!(
        rig.bridge
            .presence_challenge(Mode::Stand, rig.t)
            .unwrap_err()
            .contains("locked out")
    );
    rig.run(3.);
    assert_eq!(rig.bridge.presence_lockout(rig.t), (1, 0.));
    rig.arm(Mode::Stand);
    // A good code clears the count.
    assert_eq!(rig.bridge.presence_lockout(rig.t), (0, 0.));
}

#[test]
fn with_an_estop_button_fitted_the_presence_challenge_needs_a_press() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.world.lock().unwrap().button = Some(false);
    rig.run(0.3);
    rig.bridge.presence_challenge(Mode::Floor, rig.t).unwrap();
    let code = rig.bridge.presence_code().unwrap().to_string();
    rig.run(0.2);
    let e = rig
        .bridge
        .request_present(&arm_request(Mode::Floor), Some(&code), rig.t)
        .unwrap_err();
    assert!(e.contains("button"), "{e}");
    // Press and release while the challenge is open.
    let code = rig.presence_code(Mode::Floor);
    rig.bridge
        .request_present(&arm_request(Mode::Floor), Some(&code), rig.t)
        .unwrap();
    assert!(matches!(rig.state(), State::Arming { .. }));
}

#[test]
fn with_an_estop_button_fitted_a_press_at_the_robot_ends_a_lockout() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.world.lock().unwrap().button = Some(false);
    rig.run(0.3);
    three_wrong_codes(&mut rig);
    let e = rig
        .bridge
        .presence_challenge(Mode::Stand, rig.t)
        .unwrap_err();
    assert!(e.contains("press and release the e-stop button"), "{e}");
    rig.world.lock().unwrap().button = Some(true);
    rig.run(0.05);
    assert!(rig.bridge.presence_lockout(rig.t).1 > 0., "a press alone");
    rig.world.lock().unwrap().button = Some(false);
    rig.run(0.05);
    assert_eq!(rig.bridge.presence_lockout(rig.t), (0, 0.));
    rig.run(10.);
    rig.arm(Mode::Stand);
}

#[test]
fn the_estop_flag_is_applied_on_the_next_frame() {
    let mut rig = Rig::new(FakeBrain::holding());
    rig.arm(Mode::Stand);
    rig.run(0.2);
    assert!(rig.all_driven());
    let (_tx, rx) = mpsc::sync_channel(1);
    let estop = Arc::new(AtomicBool::new(true));
    let epoch = Instant::now() - Duration::from_secs_f64(rig.t);
    let state_dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    control::run_realtime(
        &mut rig.bridge,
        epoch,
        rx,
        RunSettings {
            state_dir,
            stop: Arc::new(AtomicBool::new(false)),
            estop: estop.clone(),
            hardware_stall_s: 0.4,
            max_s: Some(rig.t + 0.1),
            reconnect: None,
            reconnect_every_s: 2.,
            log_events: false,
            guard_alive: None,
            progress: None,
            presence_console: None,
        },
    )
    .unwrap();
    assert!(!estop.load(std::sync::atomic::Ordering::SeqCst));
    assert!(rig.bridge.history.iter().any(|e| matches!(
        e,
        Event::Stop {
            trigger: Trigger::Operator,
            ..
        }
    )));
    rig.t = epoch.elapsed().as_secs_f64();
    rig.run(0.02);
    assert!(rig.all_relaxed());
}

#[test]
fn a_panic_inside_a_driver_call_relaxes_and_latches() {
    let cal = verified_calibration();
    let (hal, world) = mock_robot();
    let epoch = Instant::now();
    let mut hw =
        ThreadedHardware::start(hal, joint_channels(&cal), HardwareTiming::new(200.), epoch)
            .unwrap();
    let pulses: [Option<f64>; JOINTS] =
        std::array::from_fn(|i| Some(cal.pulse_us(i, cal.safe_pose_rad()[i])));
    let post = |hw: &mut ThreadedHardware, ms: u64| {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            hw.command(HwCommand {
                seq: 1,
                issued_s: epoch.elapsed().as_secs_f64(),
                pulses_us: pulses,
                servo_power: true,
                buzzer: false,
                clear_latch: false,
            });
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    post(&mut hw, 150);
    let driven = |w: &SimWorld| {
        cal.joints
            .iter()
            .filter(|j| w.pulse_us(j.channel).is_some())
            .count()
    };
    assert_eq!(driven(&world.lock().unwrap()), JOINTS);
    world.lock().unwrap().panic_on_imu = true;
    post(&mut hw, 150);
    let v = hw.view(0.);
    assert!(
        v.fault.as_deref().unwrap_or("").contains("panicked"),
        "{v:?}"
    );
    assert!(v.stopped && hw.finished());
    assert_eq!(driven(&world.lock().unwrap()), 0);
    hw.shutdown().unwrap();
}

#[test]
fn a_hung_bus_call_ends_the_run_loop_and_shutdown_does_not_block() {
    let model = embedded_model().unwrap();
    let cal = verified_calibration();
    let (hal, world) = mock_robot();
    let epoch = Instant::now();
    let hw = ThreadedHardware::start(hal, joint_channels(&cal), HardwareTiming::new(200.), epoch)
        .unwrap();
    let link: Box<dyn BrainLink> = Box::new(FakeBrain::holding());
    let mut bridge = Bridge::new(model, cal, hw, Some(link), BridgeOptions::default()).unwrap();
    {
        let world = world.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            world.lock().unwrap().hang = true;
        });
    }
    let (_tx, rx) = mpsc::sync_channel(1);
    let started = Instant::now();
    let out = control::run_realtime(
        &mut bridge,
        epoch,
        rx,
        RunSettings {
            state_dir: std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")),
            stop: Arc::new(AtomicBool::new(false)),
            estop: Arc::new(AtomicBool::new(false)),
            hardware_stall_s: 0.4,
            max_s: Some(10.),
            reconnect: None,
            reconnect_every_s: 2.,
            log_events: false,
            guard_alive: None,
            progress: None,
            presence_console: None,
        },
    );
    let e = out.unwrap_err();
    assert!(e.contains("stalled"), "{e}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    // The hung thread is not joined: shutdown returns within its 2 s bound
    // and does not claim a relax.
    let t = Instant::now();
    let r = bridge.hardware().shutdown();
    assert!(r.is_err());
    assert!(t.elapsed() < Duration::from_secs(3));
    world.lock().unwrap().hang = false;
}
