// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The operator side: the control socket's dedicated e-stop path, the
//! exclusive hardware lock, the presence-code record and the stand
//! acceptance that unlocks floor mode.
use aarnn_body_freenove::{
    bridge::PRESENCE_LOCKOUT_S,
    control::{self, ControlMsg, ControlRequest, LockAttempt, StandAcceptance},
    safety::{Mode, SafetyConfig},
};
use serde_json::json;
use std::{
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn state_dir(name: &str) -> PathBuf {
    // The control socket lives in this directory, and a Unix socket path must
    // fit in sun_path (108 bytes on Linux). CARGO_TARGET_TMPDIR on a CI runner
    // is already ~95 bytes, so use the system temp dir, or /tmp if even that
    // leaves too little room.
    let leaf = format!("freenove-{name}-{}", std::process::id());
    let mut d = std::env::temp_dir().join(&leaf);
    if d.join("control.sock").as_os_str().len() >= 100 {
        d = PathBuf::from("/tmp").join(&leaf);
    }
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
        ControlRequest::parse(r#"{"cmd":"presence","mode":"stand"}"#).unwrap(),
        ControlRequest::Presence { mode: Mode::Stand }
    );
    assert!(ControlRequest::parse(r#"{"cmd":"presence"}"#).is_err());
    match ControlRequest::parse(
        r#"{"cmd":"arm","mode":"floor","confirm":"ARM FLOOR","presence":"123451"}"#,
    )
    .unwrap()
    {
        ControlRequest::Safety { presence, .. } => {
            assert_eq!(presence.as_deref(), Some("123451"))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_hardware_lock_is_on_the_device_and_names_its_holder() {
    // The lock is on the bus device itself (here a stand-in file), not in a
    // state directory: every user and state directory shares it.
    let dir = state_dir("lock");
    let device = dir.join("i2c-1");
    std::fs::write(&device, b"").unwrap();
    assert!(control::try_lock_hardware(&dir.join("missing")).is_err());
    let held = control::lock_hardware(&device).unwrap();
    // The holder's PID comes from the kernel's lock table.
    assert_eq!(control::lock_holder(&device), Some(std::process::id()));
    match control::try_lock_hardware(&device).unwrap() {
        LockAttempt::Held { pid } => assert_eq!(pid, Some(std::process::id())),
        LockAttempt::Acquired(_) => panic!("a second owner got the hardware"),
    }
    let e = control::lock_hardware(&device).unwrap_err();
    assert!(e.contains(&std::process::id().to_string()), "{e}");
    let t = Instant::now();
    assert!(control::lock_hardware_wait(&device, Duration::from_millis(100)).is_err());
    assert!(t.elapsed() >= Duration::from_millis(100));
    // Released with its holder; a waiter gets it.
    let d2 = device.clone();
    let waiter =
        std::thread::spawn(move || control::lock_hardware_wait(&d2, Duration::from_secs(5)));
    std::thread::sleep(Duration::from_millis(100));
    drop(held);
    waiter.join().unwrap().unwrap();
    assert_eq!(control::lock_holder(&device), None);
    // A read-only device node (as /dev/i2c-1 is for the i2c group) locks.
    let mut perms = std::fs::metadata(&device).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&device, perms).unwrap();
    control::lock_hardware(&device).unwrap();
}

#[test]
fn a_presence_lockout_survives_a_restart_and_a_bad_record_locks_out() {
    let dir = state_dir("presence");
    assert_eq!(control::load_presence(&dir), (0, 0.));
    control::persist_presence(&dir, 2, 0.).unwrap();
    assert_eq!(control::load_presence(&dir), (2, 0.));
    control::persist_presence(&dir, 0, 300.).unwrap();
    let (f, left) = control::load_presence(&dir);
    assert_eq!(f, 0);
    // (A loaded machine may take a few seconds between the two calls.)
    assert!((290. ..=300.).contains(&left), "{left}");
    // A record that runs out is a clean slate.
    std::fs::write(
        dir.join(control::PRESENCE_FILE),
        br#"{"failures":0,"locked_until_unix_s":1}"#,
    )
    .unwrap();
    assert_eq!(control::load_presence(&dir), (0, 0.));
    // An unreadable (edited) record locks out rather than unlocking.
    std::fs::write(dir.join(control::PRESENCE_FILE), b"{oops").unwrap();
    assert_eq!(control::load_presence(&dir), (0, PRESENCE_LOCKOUT_S));
    // A far-future lockout is capped at the lockout length.
    std::fs::write(
        dir.join(control::PRESENCE_FILE),
        br#"{"failures":0,"locked_until_unix_s":1e12}"#,
    )
    .unwrap();
    assert_eq!(control::load_presence(&dir).1, PRESENCE_LOCKOUT_S);
}

#[test]
fn only_a_missing_presence_record_is_a_clean_slate() {
    let dir = state_dir("presence-unreadable");
    let record = dir.join(control::PRESENCE_FILE);
    assert_eq!(control::load_presence(&dir), (0, 0.));
    // A directory in its place (EISDIR).
    std::fs::create_dir(&record).unwrap();
    assert_eq!(control::load_presence(&dir), (0, PRESENCE_LOCKOUT_S));
    std::fs::remove_dir(&record).unwrap();
    // No permission to read it (root reads anything, so only as a user).
    control::persist_presence(&dir, 0, 0.).unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).unwrap();
    // SAFETY: geteuid(2) has no arguments and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        assert_eq!(control::load_presence(&dir), (0, PRESENCE_LOCKOUT_S));
    }
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(control::load_presence(&dir), (0, 0.));
}

#[test]
fn opening_the_local_console_never_blocks() {
    let dir = state_dir("console-open");
    // A FIFO with no reader: a blocking open for writing would wait forever.
    let fifo = dir.join("fifo");
    let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
    // SAFETY: mkfifo(3) with a valid C string.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(control::open_local_console(&fifo).map(|_| ()));
    });
    let opened = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the open blocked");
    let e = opened.unwrap_err();
    assert_eq!(e.raw_os_error(), Some(libc::ENXIO), "{e}");
    // A missing console is never created.
    assert!(control::open_local_console(&dir.join("tty-missing")).is_err());
    assert!(!dir.join("tty-missing").exists());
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
