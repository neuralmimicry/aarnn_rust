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
//! terminal and asks the person at the robot to type the mode's phrase.
use crate::{
    bridge::{BrainLink, Bridge, HardwarePort},
    safety::{Request, State},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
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

/// One wire request: `{"cmd":"status"}` or a safety request
/// (`{"cmd":"arm","mode":"stand","confirm":"ARM STAND"}`, `disarm`, `estop`,
/// `reset`, `{"cmd":"shadow","on":true}`, `accept_stand`).
#[derive(Debug, Clone, PartialEq)]
pub enum ControlRequest {
    Status,
    Safety(Request),
}
impl ControlRequest {
    pub fn parse(line: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(line).map_err(|e| format!("bad request: {e}"))?;
        if v["cmd"] == "status" {
            return Ok(Self::Status);
        }
        serde_json::from_value::<Request>(v)
            .map(Self::Safety)
            .map_err(|e| format!("bad request: {e}"))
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StandAcceptance {
    pub calibration_digest: String,
    pub clean_stand_s: f64,
    pub accepted_unix_s: f64,
}

/// Has a clean stand session been accepted for this calibration?
pub fn stand_accepted(state_dir: &Path, calibration_digest: &str) -> bool {
    std::fs::read(state_dir.join(STAND_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<StandAcceptance>(&b).ok())
        .is_some_and(|a| a.calibration_digest == calibration_digest)
}
pub fn persist_stand(
    state_dir: &Path,
    calibration_digest: &str,
    clean_stand_s: f64,
) -> Result<(), String> {
    let a = StandAcceptance {
        calibration_digest: calibration_digest.into(),
        clean_stand_s,
        accepted_unix_s: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.),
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
pub async fn serve(
    path: PathBuf,
    tx: SyncSender<ControlMsg>,
    stop: Arc<AtomicBool>,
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
        tokio::spawn(async move {
            let (read, mut write) = stream.into_split();
            let limited = tokio::io::AsyncReadExt::take(read, 64 * 1024);
            let mut lines = tokio::io::BufReader::new(limited).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let answer = match ControlRequest::parse(&line) {
                    Err(e) => json!({"ok": false, "error": e}),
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
        ControlRequest::Safety(r) => {
            let res = bridge.request(&r, now);
            if res.is_ok() && r == Request::AcceptStand {
                let digest = bridge.calibration().digest();
                if let Err(e) =
                    persist_stand(state_dir, &digest, bridge.supervisor().clean_stand_s())
                {
                    eprintln!("{{\"warning\":\"stand acceptance not saved\",\"reason\":{e:?}}}");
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
        while let Ok(msg) = rx.try_recv() {
            handle(bridge, msg, now, &settings.state_dir);
        }
        let stop =
            settings.stop.load(Ordering::Relaxed) || settings.max_s.is_some_and(|m| now >= m);
        if stop && stopping_since.is_none() {
            stopping_since = Some(now);
            if bridge.state().actuating() || *bridge.state() == State::Shadow {
                let _ = bridge.request(&Request::Estop, now);
            }
        }
        bridge.tick(now);
        if settings.log_events {
            for e in bridge.take_console() {
                if let Ok(s) = serde_json::to_string(&e) {
                    eprintln!("{s}");
                }
            }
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
                    Err(e) => eprintln!("{{\"link\":\"reconnect failed\",\"reason\":{e:?}}}"),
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
