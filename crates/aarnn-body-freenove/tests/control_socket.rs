// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The operator side: the control socket's dedicated e-stop path, the
//! exclusive hardware lock and the stand acceptance that unlocks floor mode.
use aarnn_body_freenove::{
    control::{self, ControlMsg, ControlRequest, LockAttempt, StandAcceptance},
    safety::SafetyConfig,
};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn state_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("freenove-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    control::ensure_state_dir(&d).unwrap();
    d
}

#[test]
fn an_estop_over_the_socket_never_waits_behind_a_full_queue() {
    let dir = state_dir("estop-queue");
    let socket = dir.join(control::SOCKET_NAME);
    let (tx, rx) = mpsc::sync_channel::<ControlMsg>(1);
    // The queue is full and nobody reads it (a busy control loop).
    let (reply, _pending) = tokio::sync::oneshot::channel();
    tx.try_send(ControlMsg {
        request: ControlRequest::Status,
        reply,
    })
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let estop = Arc::new(AtomicBool::new(false));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let served = rt.spawn(control::serve(
        socket.clone(),
        tx,
        stop.clone(),
        estop.clone(),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let t = Instant::now();
    let v = control::call(&socket, &json!({"cmd": "estop"})).unwrap();
    assert!(estop.load(Ordering::SeqCst), "the flag is set at once");
    assert!(t.elapsed() < Duration::from_secs(1));
    assert!(v["message"].as_str().unwrap().contains("flagged"), "{v}");
    // Any other request with the queue full is refused, not hung.
    let e = control::call(&socket, &json!({"cmd": "status"})).unwrap_err();
    assert!(e.contains("busy"), "{e}");
    stop.store(true, Ordering::SeqCst);
    rt.block_on(served).unwrap().unwrap();
    drop(rx);
}

#[test]
fn the_wire_carries_the_presence_code_only_on_the_arm_request() {
    assert_eq!(
        ControlRequest::parse(r#"{"cmd":"presence"}"#).unwrap(),
        ControlRequest::Presence
    );
    match ControlRequest::parse(
        r#"{"cmd":"arm","mode":"floor","confirm":"ARM FLOOR","presence":"1234"}"#,
    )
    .unwrap()
    {
        ControlRequest::Safety { presence, .. } => assert_eq!(presence.as_deref(), Some("1234")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_hardware_lock_is_exclusive_and_names_its_holder() {
    let dir = state_dir("lock");
    let held = control::lock_hardware(&dir).unwrap();
    match control::try_lock_hardware(&dir).unwrap() {
        LockAttempt::Held { pid } => assert_eq!(pid, Some(std::process::id())),
        LockAttempt::Acquired(_) => panic!("a second owner got the hardware"),
    }
    let e = control::lock_hardware(&dir).unwrap_err();
    assert!(e.contains(&std::process::id().to_string()), "{e}");
    let t = Instant::now();
    assert!(control::lock_hardware_wait(&dir, Duration::from_millis(100)).is_err());
    assert!(t.elapsed() >= Duration::from_millis(100));
    // Released with its holder; a waiter gets it.
    let d2 = dir.clone();
    let waiter =
        std::thread::spawn(move || control::lock_hardware_wait(&d2, Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(100));
    drop(held);
    waiter.join().unwrap().unwrap();
}

#[test]
fn floor_mode_needs_safety_settings_no_looser_than_the_accepted_stand_session() {
    let dir = state_dir("stand");
    assert!(control::stand_accepted(&dir, "cal", &SafetyConfig::default()).is_err());
    let base = SafetyConfig::default();
    control::persist_stand(&dir, "cal", 75., &base).unwrap();
    control::stand_accepted(&dir, "cal", &base).unwrap();
    // Another calibration.
    assert!(control::stand_accepted(&dir, "other", &base).is_err());
    // Stricter is fine, looser is not.
    let stricter = SafetyConfig {
        tilt_floor_deg: 25.,
        dead_man_ms: 150.,
        ..SafetyConfig::default()
    };
    control::stand_accepted(&dir, "cal", &stricter).unwrap();
    let looser = SafetyConfig {
        tilt_floor_deg: 45.,
        ..SafetyConfig::default()
    };
    let e = control::stand_accepted(&dir, "cal", &looser).unwrap_err();
    assert!(e.contains("tilt_floor_deg"), "{e}");
    // The record keeps the settings and their digest.
    let path = dir.join(control::STAND_FILE);
    let a: StandAcceptance = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(a.safety, base);
    assert_eq!(a.safety_digest, base.digest());
    // An edited record (settings loosened by hand) is refused.
    let mut edited = serde_json::to_value(&a).unwrap();
    edited["safety"]["tilt_floor_deg"] = json!(60.);
    std::fs::write(&path, serde_json::to_vec(&edited).unwrap()).unwrap();
    assert!(control::stand_accepted(&dir, "cal", &looser).is_err());
    // The old format (no safety settings) no longer counts.
    std::fs::write(
        &path,
        br#"{"calibration_digest":"cal","clean_stand_s":75,"accepted_unix_s":1}"#,
    )
    .unwrap();
    assert!(control::stand_accepted(&dir, "cal", &base).is_err());
}
