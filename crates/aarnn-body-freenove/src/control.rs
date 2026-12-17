// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Operator control: the local control socket and the real-time run loop.
//!
//! Owner decision D2 (17 Dec): the robot is armed only on the robot itself.
//! The one control path is a Unix socket in a 0700 state directory on the
//! Pi, mode 0600, that accepts only peers running as the same user (checked
//! with the kernel's peer credentials). There is no network control
//! endpoint and no remote or authenticated arm path in this crate: the
//! engine link carries sensor and motor spikes only and cannot change the
//! safety state. Adding a remote arm path is a separate, reviewed change.
//!
//! `aarnn-freenove arm` additionally refuses to run without an interactive
//! terminal and asks the person at the robot to type the mode's phrase;
//! floor arming also needs the one-time presence code that only the robot
//! itself shows (`Bridge::presence_challenge`).
//!
//! One process at a time owns the hardware: `run`, `relax` and the
//! calibration tools take an exclusive lock on `hardware.lock` in the state
//! directory before touching the bus, and refuse to start while it is held.
use crate::{
    bridge::{BrainLink, Bridge, HardwarePort},
    safety::{Request, SafetyConfig, State, Trigger},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::{BufRead, BufReader, Read, Seek, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        net::UnixStream as StdUnixStream,
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt},
    net::UnixListener,
    sync::oneshot,
};

/// Is any network arm path compiled in? Always false (owner decision D2).
pub const REMOTE_ARM: bool = false;

pub const SOCKET_NAME: &str = "control.sock";
pub const STAND_FILE: &str = "stand-accepted.json";
pub const LOCK_NAME: &str = "hardware.lock";

/// Write one line to stderr without ever panicking (`eprintln!` panics when
/// stderr is gone, for example after the terminal hung up).
pub fn log_line(line: &str) {
    let mut e = std::io::stderr().lock();
    let _ = e.write_all(line.as_bytes());
    let _ = e.write_all(b"\n");
    let _ = e.flush();
}

/// One wire request: `{"cmd":"status"}`, `{"cmd":"presence"}` (start a
/// floor-arm presence challenge) or a safety request
/// (`{"cmd":"arm","mode":"stand","confirm":"ARM STAND"}`, floor arming with
/// `"presence":"CODE"`, `disarm`, `estop`, `reset`,
/// `{"cmd":"shadow","on":true}`, `accept_stand`).
#[derive(Debug, Clone, PartialEq)]
pub enum ControlRequest {
    Status,
    Presence,
    Safety {
        request: Request,
        presence: Option<String>,
    },
}
impl ControlRequest {
    pub fn parse(line: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("bad request: {e}"))?;
        if v["cmd"] == "status" {
            return Ok(Self::Status);
        }
        if v["cmd"] == "presence" {
            return Ok(Self::Presence);
        }
        let presence = v["presence"].as_str().map(str::to_string);
        serde_json::from_value::<Request>(v)
            .map(|request| Self::Safety { request, presence })
            .map_err(|e| format!("bad request: {e}"))
    }
    pub fn safety(request: Request) -> Self {
        Self::Safety {
            request,
            presence: None,
        }
    }
}

/// The exclusive hardware lock (an `flock` on `hardware.lock`, released by
/// the kernel when the process ends however it ends). The file holds the
/// owner's PID for the error message.
#[derive(Debug)]
pub struct HardwareLock {
    _file: File,
    pub path: PathBuf,
}
/// Result of trying the hardware lock.
#[derive(Debug)]
pub enum LockAttempt {
    Acquired(HardwareLock),
    Held { pid: Option<u32> },
}
/// Try the hardware lock once.
pub fn try_lock_hardware(state_dir: &Path) -> Result<LockAttempt, String> {
    let path = state_dir.join(LOCK_NAME);
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {
            let _ = file.set_len(0);
            let _ = file.rewind();
            let _ = writeln!(file, "{}", std::process::id());
            let _ = file.flush();
            Ok(LockAttempt::Acquired(HardwareLock { _file: file, path }))
        }
        Err(TryLockError::WouldBlock) => {
            let mut text = String::new();
            let _ = file.read_to_string(&mut text);
            Ok(LockAttempt::Held {
                pid: text.trim().parse().ok(),
            })
        }
        Err(TryLockError::Error(e)) => Err(format!("{}: {e}", path.display())),
    }
}
fn held_message(pid: Option<u32>) -> String {
    format!(
        "the hardware is in use by {} (a running bridge, the systemd service, a calibration tool or a guard finishing its relax): stop it first",
        pid.map_or("another process".to_string(), |p| format!("pid {p}"))
    )
}
/// Take the hardware lock or explain who holds it.
pub fn lock_hardware(state_dir: &Path) -> Result<HardwareLock, String> {
    match try_lock_hardware(state_dir)? {
        LockAttempt::Acquired(l) => Ok(l),
        LockAttempt::Held { pid } => Err(held_message(pid)),
    }
}
/// Take the hardware lock, waiting up to `timeout` for its holder to exit.
pub fn lock_hardware_wait(state_dir: &Path, timeout: Duration) -> Result<HardwareLock, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match try_lock_hardware(state_dir)? {
            LockAttempt::Acquired(l) => return Ok(l),
            LockAttempt::Held { pid } if Instant::now() >= deadline => {
                return Err(held_message(pid));
            }
            LockAttempt::Held { .. } => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

pub struct ControlMsg {
    pub request: ControlRequest,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

/// The default state directory: `$XDG_STATE_HOME/aarnn-freenove` or
/// `~/.local/state/aarnn-freenove`.
pub fn default_state_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).join("aarnn-freenove");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".local/state/aarnn-freenove")
}

/// Create the state directory with mode 0700.
pub fn ensure_state_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// A clean stand session, accepted for one calibration under one set of
/// safety settings.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StandAcceptance {
    pub calibration_digest: String,
    pub clean_stand_s: f64,
    pub accepted_unix_s: f64,
    /// The safety settings the stand session ran under, and their digest.
    pub safety: SafetyConfig,
    pub safety_digest: String,
}

/// Does an accepted stand session unlock floor mode for this calibration
/// under these safety settings? They must be the same or stricter than the
/// stand session's (an older file without them does not count).
pub fn stand_accepted(
    state_dir: &Path,
    calibration_digest: &str,
    safety: &SafetyConfig,
) -> Result<(), String> {
    let path = state_dir.join(STAND_FILE);
    let bytes = std::fs::read(&path).map_err(|_| "no stand session accepted yet".to_string())?;
    let a: StandAcceptance = serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "{}: {e} (re-run and accept a stand session)",
            path.display()
        )
    })?;
    if a.calibration_digest != calibration_digest {
        return Err("the stand session was accepted on a different calibration".into());
    }
    if a.safety.digest() != a.safety_digest {
        return Err(format!("{}: safety digest mismatch", path.display()));
    }
    a.safety.validate()?;
    safety.at_least_as_strict_as(&a.safety)
}
pub fn persist_stand(
    state_dir: &Path,
    calibration_digest: &str,
    clean_stand_s: f64,
    safety: &SafetyConfig,
) -> Result<(), String> {
    let a = StandAcceptance {
        calibration_digest: calibration_digest.into(),
        clean_stand_s,
        accepted_unix_s: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.),
        safety: safety.clone(),
        safety_digest: safety.digest(),
    };
    let path = state_dir.join(STAND_FILE);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(&a).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
}

/// Serve the control socket until `stop` is set. Runs on the async runtime;
/// it only forwards requests to the control loop and never touches the bus.
/// An e-stop never waits in the request queue: it sets `estop`, which the
/// control loop checks every frame.
pub async fn serve(
    path: PathBuf,
    tx: SyncSender<ControlMsg>,
    stop: Arc<AtomicBool>,
    estop: Arc<AtomicBool>,
) -> Result<(), String> {
    if path.exists() {
        if StdUnixStream::connect(&path).is_ok() {
            return Err(format!(
                "{} is in use: another bridge is running",
                path.display()
            ));
        }
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| e.to_string())?;
    // The state directory was created by this process: its owner is us.
    let uid = std::fs::metadata(path.parent().unwrap_or(Path::new(".")))
        .map_err(|e| e.to_string())?
        .uid();
    while !stop.load(Ordering::Relaxed) {
        let accepted = tokio::time::timeout(Duration::from_millis(250), listener.accept()).await;
        let Ok(Ok((stream, _))) = accepted else {
            continue;
        };
        match stream.peer_cred() {
            Ok(c) if c.uid() == uid || c.uid() == 0 => {}
            _ => continue,
        }
        let tx = tx.clone();
        let estop = estop.clone();
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let limited = tokio::io::AsyncReadExt::take(read, 64 * 1024);
            let mut lines = tokio::io::BufReader::new(limited).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let answer = match ControlRequest::parse(&line) {
                    Err(e) => json!({"ok": false, "error": e}),
                    Ok(ControlRequest::Safety {
                        request: Request::Estop,
                        ..
                    }) => {
                        estop.store(true, Ordering::SeqCst);
                        // Confirm with a status read, which the loop answers
                        // after applying the flag.
                        let (reply, rx) = oneshot::channel();
                        let state = match tx.try_send(ControlMsg {
                            request: ControlRequest::Status,
                            reply,
                        }) {
                            Ok(()) => {
                                match tokio::time::timeout(Duration::from_secs(2), rx).await {
                                    Ok(Ok(Ok(v))) => v["state"].clone(),
                                    _ => Value::Null,
                                }
                            }
                            Err(_) => Value::Null,
                        };
                        json!({"ok": true, "result": {
                            "message": if state.is_null() {
                                "E-STOP flagged: the control loop applies it on its next frame"
                            } else {
                                "E-STOP: all servos relaxed"
                            },
                            "state": state,
                        }})
                    }
                    Ok(request) => {
                        let (reply, rx) = oneshot::channel();
                        match tx.try_send(ControlMsg { request, reply }) {
                            Err(TrySendError::Full(_)) => {
                                json!({"ok": false, "error": "control loop busy"})
                            }
                            Err(TrySendError::Disconnected(_)) => {
                                json!({"ok": false, "error": "bridge stopping"})
                            }
                            Ok(()) => {
                                match tokio::time::timeout(Duration::from_secs(2), rx).await {
                                    Ok(Ok(Ok(v))) => json!({"ok": true, "result": v}),
                                    Ok(Ok(Err(e))) => json!({"ok": false, "error": e}),
                                    _ => {
                                        json!({"ok": false, "error": "no answer from the control loop"})
                                    }
                                }
                            }
                        }
                    }
                };
                let mut out = answer.to_string();
                out.push('\n');
                if write.write_all(out.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

/// Send one request to a running bridge (CLI side, blocking).
pub fn call(socket: &Path, request: &Value) -> Result<Value, String> {
    let mut s = StdUnixStream::connect(socket)
        .map_err(|e| format!("{}: {e} (is the bridge running?)", socket.display()))?;
    s.set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|e| e.to_string())?;
    let mut line = request.to_string();
    line.push('\n');
    s.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
    let mut answer = String::new();
    BufReader::new(&s)
        .read_line(&mut answer)
        .map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_str(&answer).map_err(|e| format!("bad answer: {e}"))?;
    if v["ok"] == true {
        Ok(v["result"].clone())
    } else {
        Err(v["error"].as_str().unwrap_or("request failed").to_string())
    }
}

/// Re-creates the brain link after a fault.
pub type LinkFactory = Box<dyn FnMut() -> Result<Box<dyn BrainLink>, String>>;

/// Settings of the real-time loop.
pub struct RunSettings {
    pub state_dir: PathBuf,
    pub stop: Arc<AtomicBool>,
    /// Dedicated e-stop path (socket, console): checked every frame, never
    /// queued.
    pub estop: Arc<AtomicBool>,
    /// Exit with an error when the hardware thread's heartbeat is older
    /// than this (s): a hung bus call. The process then exits without its
    /// clean marker and the guard relaxes the chips.
    pub hardware_stall_s: f64,
    /// Stop after this long (tests, timed sessions).
    pub max_s: Option<f64>,
    /// Re-create the brain link after a fault (only while not actuating).
    pub reconnect: Option<LinkFactory>,
    pub reconnect_every_s: f64,
    /// Print supervisor events as JSON lines on stderr.
    pub log_events: bool,
}

/// Handle one control message.
fn handle<P: HardwarePort>(bridge: &mut Bridge<P>, msg: ControlMsg, now: f64, state_dir: &Path) {
    let out = match msg.request {
        ControlRequest::Status => Ok(bridge.status_json()),
        ControlRequest::Presence => bridge
            .presence_challenge(now)
            .map(|m| json!({"message": m, "state": bridge.state().name()})),
        ControlRequest::Safety { request, presence } => {
            let res = bridge.request_present(&request, presence.as_deref(), now);
            if res.is_ok() && request == Request::AcceptStand {
                let digest = bridge.calibration().digest();
                if let Err(e) = persist_stand(
                    state_dir,
                    &digest,
                    bridge.supervisor().clean_stand_s(),
                    bridge.supervisor().config(),
                ) {
                    log_line(
                        &json!({"warning": "stand acceptance not saved", "reason": e}).to_string(),
                    );
                }
            }
            res.map(|m| json!({"message": m, "state": bridge.state().name()}))
        }
    };
    let _ = msg.reply.send(out);
}

/// Run the 2 ms control loop on the calling (dedicated, non-async) thread
/// until `stop` is set. On stop the robot is e-stopped (relaxed) and the
/// loop keeps ticking briefly so the hardware thread applies it.
pub fn run_realtime<P: HardwarePort>(
    bridge: &mut Bridge<P>,
    epoch: Instant,
    rx: Receiver<ControlMsg>,
    mut settings: RunSettings,
) -> Result<(), String> {
    let period = Duration::from_micros(2000);
    let mut next = Instant::now();
    let mut last_reconnect = f64::NEG_INFINITY;
    let mut stopping_since: Option<f64> = None;
    loop {
        let now = epoch.elapsed().as_secs_f64();
        // The e-stop flag first, so a status read queued behind it sees it.
        if settings.estop.swap(false, Ordering::SeqCst) {
            let _ = bridge.request(&Request::Estop, now);
        }
        while let Ok(msg) = rx.try_recv() {
            handle(bridge, msg, now, &settings.state_dir);
        }
        let stop =
            settings.stop.load(Ordering::Relaxed) || settings.max_s.is_some_and(|m| now >= m);
        if stop && stopping_since.is_none() {
            stopping_since = Some(now);
            if bridge.state().actuating() || *bridge.state() == State::Shadow {
                // The process is stopping (signal, console quit, time limit).
                bridge.stop_now(Trigger::Signal, now);
            }
        }
        bridge.tick(now);
        if settings.log_events {
            for e in bridge.take_console() {
                if let Ok(s) = serde_json::to_string(&e) {
                    log_line(&s);
                }
            }
        }
        // The presence code goes only to this process's own stderr: the
        // robot's console or its journal.
        for line in bridge.take_local_console() {
            log_line(&line);
        }
        let silent = bridge.hardware_silent_s(now);
        if bridge.last_view().stopped || silent > settings.hardware_stall_s {
            return Err(format!(
                "hardware thread {} (heartbeat {silent:.2} s old): exiting so the guard relaxes the chips",
                if bridge.last_view().stopped {
                    "ended"
                } else {
                    "stalled"
                }
            ));
        }
        if let Some(t) = stopping_since
            && now - t >= 0.1
        {
            return Ok(());
        }
        let faulted = bridge.link_status().is_some_and(|s| s.fault.is_some());
        if faulted
            && !bridge.state().actuating()
            && now - last_reconnect >= settings.reconnect_every_s
        {
            last_reconnect = now;
            if let Some(make) = settings.reconnect.as_mut() {
                bridge.set_link(None);
                match make() {
                    Ok(link) => bridge.set_link(Some(link)),
                    Err(e) => {
                        log_line(&json!({"link": "reconnect failed", "reason": e}).to_string())
                    }
                }
            }
        }
        next += period;
        let wait = next.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            // Behind: do not burst; the supervisor sees the gap.
            next = Instant::now();
        } else {
            std::thread::sleep(wait);
        }
    }
}
