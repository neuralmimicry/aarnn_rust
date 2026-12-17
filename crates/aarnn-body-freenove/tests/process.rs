// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The `aarnn-freenove` process on the simulated robot: what a hang-up, a
//! kill, a stop, Ctrl-Z, a dead guard, a second bridge or `relax` from
//! another shell does. The simulated board lives in a file every process
//! opens (`--mock-board`), so the tests see what the guard or `relax` put on
//! the servo outputs after the bridge is gone. Every test sends signals to
//! PIDs it started or read from the bridge's log, never by name.
use aarnn_body_freenove::{
    calibration::Calibration,
    contract::embedded_model,
    control,
    mock::SimWorld,
    replay::{OUTPUTS_SCHEMA, OutputCodeName, RecordedOutputs, ReplayBrain},
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    os::unix::process::ExitStatusExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

fn exe() -> Command {
    Command::new(env!("CARGO_BIN_EXE_aarnn-freenove"))
}
fn bin(state_dir: &Path) -> Command {
    let mut c = exe();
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
    // The local console exists (as /dev/tty1 does); the bridge never
    // creates it.
    std::fs::write(console(&d), b"").unwrap();
    d
}

/// The shared simulated board of a test.
fn board(dir: &Path) -> PathBuf {
    dir.join("board.bin")
}
/// The robot's local console stand-in (where presence codes are shown).
fn console(dir: &Path) -> PathBuf {
    dir.join("tty1")
}

/// Pulses on the 18 leg channels of the shared board, as the chips output
/// them now.
fn leg_pulses(board: &Path) -> Vec<Option<f64>> {
    let model = embedded_model().unwrap();
    let cal = Calibration::freenove_default(&model.io.output_names).unwrap();
    let w = SimWorld::read_board_file(board).unwrap();
    cal.joints.iter().map(|j| w.pulse_us(j.channel)).collect()
}
fn wait_board(board: &Path, what: &str, limit: Duration, ok: impl Fn(&[Option<f64>]) -> bool) {
    let deadline = Instant::now() + limit;
    loop {
        // The process under test creates the board file when it starts.
        let p = board.exists().then(|| leg_pulses(board));
        if p.as_deref().is_some_and(&ok) {
            return;
        }
        assert!(Instant::now() < deadline, "{what}: board {p:?}");
        thread::sleep(Duration::from_millis(20));
    }
}
fn all_relaxed(p: &[Option<f64>]) -> bool {
    p.iter().all(Option::is_none)
}
fn all_driven(p: &[Option<f64>]) -> bool {
    p.iter().all(Option::is_some)
}

/// Read everything a child writes to a pipe until every writer is gone.
fn collect(mut pipe: impl Read + Send + 'static) -> (Arc<Mutex<String>>, thread::JoinHandle<()>) {
    let log = Arc::new(Mutex::new(String::new()));
    let l = log.clone();
    let reader = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut buf) {
            if n == 0 {
                break;
            }
            l.lock()
                .unwrap()
                .push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    });
    (log, reader)
}

/// A running bridge (or jog) and everything it and its guard write to
/// stderr.
struct Run {
    child: Child,
    log: Arc<Mutex<String>>,
    reader: Option<thread::JoinHandle<()>>,
    stdin: Option<ChildStdin>,
}
impl Run {
    /// `run --mock` on the test's shared board, with its local console.
    fn start(dir: &Path, extra: &[&str]) -> Self {
        let mut c = bin(dir);
        c.args(["run", "--mock", "--mock-board"])
            .arg(board(dir))
            .arg("--presence-console")
            .arg(console(dir))
            .args(extra);
        Self::spawn(c, false)
    }
    fn spawn(mut c: Command, piped_stdin: bool) -> Self {
        let mut child = c
            .stdin(if piped_stdin {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (log, reader) = collect(child.stderr.take().unwrap());
        let stdin = child.stdin.take();
        Self {
            child,
            log,
            reader: Some(reader),
            stdin,
        }
    }
    fn pid(&self) -> u32 {
        self.child.id()
    }
    fn signal(&self, name: &str) {
        kill(name, self.pid());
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
    /// A JSON log line with `key` equal to `value`.
    fn logged(&self, key: &str, value: &str) -> Option<Value> {
        self.log()
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v[key] == value)
    }
    fn guard_pid(&self) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(v) = self.logged("guard", "started") {
                return v["pid"].as_u64().unwrap() as u32;
            }
            assert!(Instant::now() < deadline, "no guard:\n{}", self.log());
            thread::sleep(Duration::from_millis(20));
        }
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

fn kill(signal: &str, pid: u32) {
    let ok = Command::new("kill")
        .arg(format!("-{signal}"))
        .arg(pid.to_string())
        .status()
        .unwrap()
        .success();
    assert!(ok, "kill -{signal} {pid}");
}

fn call(dir: &Path, request: Value) -> Result<Value, String> {
    control::call(&dir.join(control::SOCKET_NAME), &request)
}
fn status(dir: &Path) -> Option<Value> {
    call(dir, json!({"cmd": "status"})).ok()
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

/// A bridge on the shared board with a holding brain, linked.
fn linked_bridge(dir: &Path) -> (Run, ReplayBrain) {
    let brain = holding_brain();
    let binding = dir.join("brain.json");
    let ok = bin(dir)
        .args(["brain-file", "--port", &brain.port.to_string(), "--out"])
        .arg(&binding)
        .stdout(Stdio::null())
        .status()
        .unwrap()
        .success();
    assert!(ok);
    let run = Run::start(dir, &["--brain", binding.to_str().unwrap()]);
    wait_for(dir, "brain link", Duration::from_secs(20), |v| {
        v["link"]["ready"] == true && v["link"]["exchanges"].as_u64().unwrap_or(0) > 50
    });
    (run, brain)
}

/// The person at the robot: asks for a code, reads it off the local
/// console (where the robot shows it besides beeping it), arms stand mode.
/// Returns the code.
fn arm_stand(dir: &Path) -> String {
    // The phrase alone (a script on the socket) is refused.
    let e = call(
        dir,
        json!({"cmd": "arm", "mode": "stand", "confirm": "ARM STAND"}),
    )
    .unwrap_err();
    assert!(e.contains("presence code"), "{e}");
    let v = call(dir, json!({"cmd": "presence", "mode": "stand"})).unwrap();
    let message = v["message"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    let code = loop {
        let text = std::fs::read_to_string(console(dir)).unwrap_or_default();
        if let Some(code) = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find_map(|v| v["presence_code"].as_str().map(str::to_string))
        {
            break code;
        }
        assert!(Instant::now() < deadline, "no code on the console");
        thread::sleep(Duration::from_millis(20));
    };
    assert!(
        !message.contains(&code),
        "the socket never carries the code"
    );
    call(
        dir,
        json!({"cmd": "arm", "mode": "stand", "confirm": "ARM STAND", "presence": code}),
    )
    .unwrap();
    let v = wait_for(dir, "armed", Duration::from_secs(10), |v| {
        v["state"] == "armed"
    });
    assert_eq!(v["energised"], 18, "{v}");
    wait_board(&board(dir), "driven", Duration::from_secs(2), all_driven);
    code
}

#[test]
fn a_hangup_while_armed_e_stops_relaxes_and_releases_the_guard() {
    let dir = state_dir("sighup");
    let (mut run, brain) = linked_bridge(&dir);
    let code = arm_stand(&dir);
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
    assert!(all_relaxed(&leg_pulses(&board(&dir))));
    // The presence code never reached stderr (the journal).
    assert!(log.contains("presence_code"), "{log}");
    assert!(!log.contains(&code), "the code leaked to stderr:\n{log}");
    // The hardware is free again.
    control::lock_hardware(&board(&dir)).unwrap();
    brain.stop();
}

#[test]
fn sigkill_while_armed_leaves_the_relax_to_the_guard() {
    let dir = state_dir("sigkill");
    let (mut run, brain) = linked_bridge(&dir);
    arm_stand(&dir);
    run.child.kill().unwrap(); // SIGKILL: no handler, no Drop
    let s = run.wait(Duration::from_secs(5));
    assert_eq!(s.signal(), Some(9));
    // The board keeps the last pulses until the guard relaxes it.
    wait_board(
        &board(&dir),
        "relaxed by the guard",
        Duration::from_secs(5),
        all_relaxed,
    );
    let log = run.drain(Duration::from_secs(15));
    assert!(
        log.contains("the bridge ended without confirming its relax"),
        "{log}"
    );
    assert!(log.contains(r#""guard":"relaxed""#), "{log}");
    control::lock_hardware(&board(&dir)).unwrap();
    brain.stop();
}

#[test]
fn a_stopped_bridge_is_killed_by_its_guard_which_relaxes_the_servos() {
    let dir = state_dir("sigstop");
    let (mut run, brain) = linked_bridge(&dir);
    arm_stand(&dir);
    // SIGSTOP cannot be caught: the whole process, its hardware thread and
    // watchdog included, freezes with the servos driven.
    let t = Instant::now();
    run.signal("STOP");
    wait_board(
        &board(&dir),
        "relaxed by the guard",
        Duration::from_secs(5),
        all_relaxed,
    );
    let took = t.elapsed();
    let s = run.wait(Duration::from_secs(5));
    assert_eq!(s.signal(), Some(9), "the guard killed it: {s:?}");
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains("no heartbeat from the bridge"), "{log}");
    assert!(log.contains("killed it"), "{log}");
    assert!(log.contains(r#""guard":"relaxed""#), "{log}");
    assert!(took < Duration::from_secs(3), "{took:?}");
    brain.stop();
}

#[test]
fn ctrl_z_e_stops_and_does_not_suspend() {
    let dir = state_dir("sigtstp");
    let (mut run, brain) = linked_bridge(&dir);
    arm_stand(&dir);
    run.signal("TSTP");
    wait_for(&dir, "e-stopped and relaxed", Duration::from_secs(5), |v| {
        v["state"] == "estopped" && v["energised"] == 0
    });
    wait_board(&board(&dir), "relaxed", Duration::from_secs(2), all_relaxed);
    // Still running (not suspended): it answers and exits on SIGTERM.
    thread::sleep(Duration::from_millis(500));
    assert!(status(&dir).is_some());
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains(r#""signal":"SIGTSTP""#), "{log}");
    assert!(!log.contains(r#""guard":"relaxed""#), "{log}");
    brain.stop();
}

#[test]
fn when_the_guard_dies_the_bridge_e_stops_and_refuses_to_arm() {
    let dir = state_dir("guard-dies");
    let (mut run, brain) = linked_bridge(&dir);
    arm_stand(&dir);
    kill("KILL", run.guard_pid());
    let v = wait_for(&dir, "e-stopped", Duration::from_secs(5), |v| {
        v["state"] == "estopped"
    });
    assert_eq!(v["guard_alive"], false, "{v}");
    wait_board(&board(&dir), "relaxed", Duration::from_secs(2), all_relaxed);
    call(&dir, json!({"cmd": "reset"})).unwrap();
    let e = call(&dir, json!({"cmd": "presence", "mode": "stand"})).unwrap_err();
    assert!(e.contains("guard"), "{e}");
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains(r#""guard":"lost""#), "{log}");
    brain.stop();
}

#[test]
fn a_second_bridge_under_another_home_is_refused_and_relax_e_stops_the_running_one() {
    let dir = state_dir("second");
    let mut run = Run::start(&dir, &[]);
    wait_for(&dir, "socket", Duration::from_secs(20), |_| true);
    // Another user (`sudo`): another HOME, so another state directory, but
    // the same bus.
    let other_home = dir.join("other-home");
    std::fs::create_dir_all(&other_home).unwrap();
    let out = exe()
        .env("HOME", &other_home)
        .env_remove("XDG_STATE_HOME")
        .args(["run", "--mock", "--mock-board"])
        .arg(board(&dir))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains(&format!("pid {}", run.pid())),
        "names the holder: {err}"
    );
    // The running bridge is untouched.
    assert_eq!(status(&dir).unwrap()["state"], "disarmed");
    // `relax` does not fight it on the bus: it sends an e-stop.
    let out = bin(&dir)
        .args(["relax", "--mock", "--mock-board"])
        .arg(board(&dir))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("sent it an e-stop"));
    assert_eq!(status(&dir).unwrap()["state"], "estopped");
    // A calibration tool is refused too, from any state directory.
    let out = exe()
        .env("HOME", &other_home)
        .env_remove("XDG_STATE_HOME")
        .args(["calibrate", "imu", "--mock", "--mock-board"])
        .arg(board(&dir))
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("in use"));
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    // With no bridge, `relax` takes the hardware itself.
    let out = bin(&dir)
        .args(["relax", "--mock", "--mock-board"])
        .arg(board(&dir))
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("all servo outputs off"));
}

#[test]
fn relax_from_another_shell_stops_a_running_jog() {
    let dir = state_dir("jog");
    let mut c = bin(&dir);
    c.args(["calibrate", "jog", "--mock", "--mock-board"])
        .arg(board(&dir));
    let mut jog = Run::spawn(c, true);
    {
        let stdin = jog.stdin.as_mut().unwrap();
        // Energise the first joint at the calibration pose.
        stdin.write_all(b"CALIBRATE ON STAND\nzero\n").unwrap();
        stdin.flush().unwrap();
    }
    wait_board(
        &board(&dir),
        "joint 0 driven",
        Duration::from_secs(10),
        |p| p[0].is_some(),
    );
    // Another shell (another state directory, the same bus).
    let other = dir.join("other-state");
    let out = bin(&other)
        .args(["relax", "--mock", "--mock-board"])
        .arg(board(&dir))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{out:?}\n{}", jog.log());
    assert!(
        text.contains(&format!(
            "pid {} holds the hardware: sent it SIGTERM",
            jog.pid()
        )),
        "{text}"
    );
    assert!(text.contains("all servo outputs off"), "{text}");
    let s = jog.wait(Duration::from_secs(10));
    assert_eq!(s.code(), Some(130), "{}", jog.log());
    assert!(all_relaxed(&leg_pulses(&board(&dir))));
    let log = jog.drain(Duration::from_secs(10));
    assert!(log.contains("SIGTERM: servos relaxed"), "{log}");
}
