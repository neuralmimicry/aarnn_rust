// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The `aarnn-freenove` process on the simulated robot: what a hang-up, a
//! kill or a second bridge does. Every test sends signals to the PID of the
//! child it started, never by name.
use aarnn_body_freenove::{
    contract::embedded_model,
    control,
    replay::{OUTPUTS_SCHEMA, OutputCodeName, RecordedOutputs, ReplayBrain},
};
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn bin(state_dir: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_aarnn-freenove"));
    c.arg("--state-dir").arg(state_dir);
    c
}

fn state_dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("freenove-proc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    let ok = bin(&d)
        .args(["calibrate", "init"])
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok, "calibrate init");
    d
}

/// A running bridge and everything it (and its guard) writes to stderr.
struct Run {
    child: Child,
    log: Arc<Mutex<String>>,
    reader: Option<thread::JoinHandle<()>>,
}
impl Run {
    fn start(dir: &Path, extra: &[&str]) -> Self {
        let mut child = bin(dir)
            .args(["run", "--mock"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut err = child.stderr.take().unwrap();
        let log = Arc::new(Mutex::new(String::new()));
        let l = log.clone();
        // Reads until every writer is gone: the bridge and its guard.
        let reader = thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                l.lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&buf[..n]));
            }
        });
        Self {
            child,
            log,
            reader: Some(reader),
        }
    }
    fn pid(&self) -> u32 {
        self.child.id()
    }
    fn signal(&self, name: &str) {
        let ok = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.pid().to_string())
            .status()
            .unwrap()
            .success();
        assert!(ok, "kill -{name}");
    }
    fn wait(&mut self, limit: Duration) -> ExitStatus {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(s) = self.child.try_wait().unwrap() {
                return s;
            }
            if Instant::now() > deadline {
                let _ = self.child.kill();
                panic!("no exit within {limit:?}:\n{}", self.log());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    /// Wait until the stderr pipe closes (the guard has exited too).
    fn drain(&mut self, limit: Duration) -> String {
        if let Some(r) = self.reader.take() {
            let deadline = Instant::now() + limit;
            while !r.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(r.is_finished(), "stderr still open:\n{}", self.log());
            r.join().unwrap();
        }
        self.log()
    }
    fn log(&self) -> String {
        self.log.lock().unwrap().clone()
    }
}
impl Drop for Run {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn status(dir: &Path) -> Option<Value> {
    control::call(&dir.join(control::SOCKET_NAME), &json!({"cmd": "status"})).ok()
}
fn wait_for(dir: &Path, what: &str, limit: Duration, ok: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(v) = status(dir)
            && ok(&v)
        {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "{what}: last status {:?}",
            status(dir)
        );
        thread::sleep(Duration::from_millis(50));
    }
}

/// A brain holding every joint at the calibration pose for a minute.
fn holding_brain() -> ReplayBrain {
    let model = embedded_model().unwrap();
    let n = model.io.output_names.len();
    let outputs = RecordedOutputs {
        schema: OUTPUTS_SCHEMA.into(),
        model_digest: model.digest.clone(),
        io_digest: model.io.digest.clone(),
        output_code: OutputCodeName::PulseDensity,
        outputs: n,
        first_step: 0,
        frames: (0..30_000u64)
            .step_by(2)
            .map(|k| (k, (0..n).map(|i| (i, 1)).collect()))
            .collect(),
        masks: Vec::new(),
        note: "test: hold".into(),
    };
    ReplayBrain::start(outputs, &model, 0).unwrap()
}

#[test]
fn a_hangup_while_armed_e_stops_relaxes_and_releases_the_guard() {
    let dir = state_dir("sighup");
    let brain = holding_brain();
    let binding = dir.join("brain.json");
    let ok = bin(&dir)
        .args(["brain-file", "--port", &brain.port.to_string(), "--out"])
        .arg(&binding)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let mut run = Run::start(&dir, &["--brain", binding.to_str().unwrap()]);
    wait_for(&dir, "brain link", Duration::from_secs(20), |v| {
        v["link"]["ready"] == true && v["link"]["exchanges"].as_u64().unwrap_or(0) > 50
    });
    let socket = dir.join(control::SOCKET_NAME);
    control::call(
        &socket,
        &json!({"cmd": "arm", "mode": "stand", "confirm": "ARM STAND"}),
    )
    .unwrap();
    let v = wait_for(&dir, "armed", Duration::from_secs(10), |v| {
        v["state"] == "armed"
    });
    assert_eq!(v["energised"], 18, "{v}");
    // The SSH session drops.
    run.signal("HUP");
    let s = run.wait(Duration::from_secs(10));
    assert!(s.success(), "{s:?}\n{}", run.log());
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains(r#""signal":"SIGHUP""#), "{log}");
    assert!(log.contains(r#""trigger":"signal""#), "stop event:\n{log}");
    assert!(log.contains(r#""hardware":"relaxed""#), "{log}");
    assert!(
        !log.contains(r#""guard":"relaxed""#),
        "a confirmed relax releases the guard:\n{log}"
    );
    // The hardware is free again.
    control::lock_hardware(&dir).unwrap();
    brain.stop();
}

#[test]
fn sigkill_leaves_the_relax_to_the_guard() {
    let dir = state_dir("sigkill");
    let mut run = Run::start(&dir, &[]);
    wait_for(&dir, "socket", Duration::from_secs(20), |_| true);
    run.child.kill().unwrap(); // SIGKILL: no handler, no Drop
    let s = run.wait(Duration::from_secs(5));
    assert!(!s.success());
    let log = run.drain(Duration::from_secs(15));
    assert!(
        log.contains("the bridge ended without confirming its relax"),
        "{log}"
    );
    assert!(log.contains(r#""guard":"relaxed""#), "{log}");
    control::lock_hardware(&dir).unwrap();
}

#[test]
fn a_second_bridge_is_refused_and_relax_e_stops_the_running_one() {
    let dir = state_dir("second");
    let mut run = Run::start(&dir, &[]);
    wait_for(&dir, "socket", Duration::from_secs(20), |_| true);
    let out = bin(&dir).args(["run", "--mock"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("pid {}", run.pid())),
        "names the holder: {err}"
    );
    // The running bridge is untouched.
    assert_eq!(status(&dir).unwrap()["state"], "disarmed");
    // `relax` does not fight it on the bus: it sends an e-stop.
    let out = bin(&dir).args(["relax", "--mock"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("sent it an e-stop"));
    assert_eq!(status(&dir).unwrap()["state"], "estopped");
    // A calibration tool is refused too.
    let out = bin(&dir)
        .args(["calibrate", "imu", "--mock"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("in use"));
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    // With no bridge, `relax` takes the hardware itself.
    let out = bin(&dir).args(["relax", "--mock"]).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("all servo outputs off"));
}
