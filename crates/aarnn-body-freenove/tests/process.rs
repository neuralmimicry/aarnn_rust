// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The `aarnn-freenove` process on the simulated robot: what a hang-up, a
//! kill, a stop, Ctrl-Z, a wedged control loop, a dead or stopped guard, a
//! second bridge, a foreign lock holder or `relax` from another shell does. The simulated board lives in a file every process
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
    ffi::CStr,
    fs::File,
    io::{Read, Write},
    os::{
        fd::FromRawFd,
        unix::process::{CommandExt, ExitStatusExt},
    },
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
    // The bridge binds its control socket in this directory, and a Unix
    // socket path must fit in sun_path (108 bytes on Linux).
    // CARGO_TARGET_TMPDIR on a CI runner is already ~95 bytes, so use the
    // system temp dir, or /tmp if even that leaves too little room.
    let leaf = format!("freenove-proc-{name}-{}", std::process::id());
    let mut d = std::env::temp_dir().join(&leaf);
    if d.join(control::SOCKET_NAME).as_os_str().len() >= 100 {
        d = PathBuf::from("/tmp").join(&leaf);
    }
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
    linked_bridge_with(dir, &[])
}
fn linked_bridge_with(dir: &Path, extra: &[&str]) -> (Run, ReplayBrain) {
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
    let mut args = vec!["--brain", binding.to_str().unwrap()];
    args.extend_from_slice(extra);
    let run = Run::start(dir, &args);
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

#[test]
fn a_wedged_control_loop_is_killed_by_the_guard_which_relaxes() {
    let dir = state_dir("wedge");
    let wedge = dir.join("wedge");
    let (mut run, brain) =
        linked_bridge_with(&dir, &["--mock-wedge-while", wedge.to_str().unwrap()]);
    arm_stand(&dir);
    // The control loop blocks; the hardware thread and the heartbeat
    // thread keep running.
    let t = Instant::now();
    std::fs::write(&wedge, b"").unwrap();
    // The hardware thread's own watchdog relaxes first (no fresh command).
    wait_board(
        &board(&dir),
        "relaxed by the hardware watchdog",
        Duration::from_secs(2),
        all_relaxed,
    );
    let relaxed = t.elapsed();
    let s = run.wait(Duration::from_secs(5));
    let killed = t.elapsed();
    assert_eq!(
        s.signal(),
        Some(9),
        "the guard killed it: {s:?}\n{}",
        run.log()
    );
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains("the control loop stalled"), "{log}");
    assert!(log.contains("no heartbeat from the bridge"), "{log}");
    assert!(log.contains(r#""guard":"relaxed""#), "{log}");
    assert!(all_relaxed(&leg_pulses(&board(&dir))));
    // Documented: ~0.2 s to the watchdog relax, ~0.85 s to the kill.
    assert!(relaxed < Duration::from_millis(700), "{relaxed:?}");
    assert!(killed < Duration::from_millis(1500), "{killed:?}");
    brain.stop();
}

#[test]
fn a_stopped_guard_is_noticed_the_bridge_e_stops_and_refuses_to_arm() {
    let dir = state_dir("guard-stopped");
    let (mut run, brain) = linked_bridge(&dir);
    arm_stand(&dir);
    let guard = run.guard_pid();
    // A stopped guard could not relax anything: it echoes no heartbeat.
    kill("STOP", guard);
    let v = wait_for(&dir, "e-stopped", Duration::from_secs(3), |v| {
        v["state"] == "estopped" && v["energised"] == 0
    });
    assert_eq!(v["guard_alive"], false, "{v}");
    wait_board(&board(&dir), "relaxed", Duration::from_secs(2), all_relaxed);
    call(&dir, json!({"cmd": "reset"})).unwrap();
    let e = call(&dir, json!({"cmd": "presence", "mode": "stand"})).unwrap_err();
    assert!(e.contains("guard"), "{e}");
    kill("KILL", guard);
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    let log = run.drain(Duration::from_secs(10));
    assert!(log.contains(r#""guard":"silent""#), "{log}");
    brain.stop();
}

#[test]
fn quit_and_a_hangup_together_on_a_failing_bus_leave_the_relax_to_the_guard() {
    let dir = state_dir("jog-overlap");
    let failing = dir.join("bus-fails");
    let mut c = bin(&dir);
    c.args(["calibrate", "jog", "--mock", "--mock-board"])
        .arg(board(&dir))
        .arg("--mock-nack-while")
        .arg(&failing);
    let mut jog = Run::spawn(c, true);
    {
        let stdin = jog.stdin.as_mut().unwrap();
        stdin.write_all(b"CALIBRATE ON STAND\nzero\n").unwrap();
        stdin.flush().unwrap();
    }
    wait_board(
        &board(&dir),
        "joint 0 driven",
        Duration::from_secs(10),
        |p| p[0].is_some(),
    );
    // The servo bus fails: this process can no longer relax the chips (its
    // guard's bus still works).
    std::fs::write(&failing, b"").unwrap();
    thread::sleep(Duration::from_millis(100));
    // `quit` starts the relax; the hang-up arrives while it is retrying.
    {
        let stdin = jog.stdin.as_mut().unwrap();
        stdin.write_all(b"quit\n").unwrap();
        stdin.flush().unwrap();
    }
    thread::sleep(Duration::from_millis(400));
    jog.signal("HUP");
    let s = jog.wait(Duration::from_secs(15));
    assert!(!s.success(), "{s:?}\n{}", jog.log());
    // Neither caller released the guard: it relaxes the driven joint.
    wait_board(
        &board(&dir),
        "relaxed by the guard",
        Duration::from_secs(5),
        |p| p[0].is_none(),
    );
    let log = jog.drain(Duration::from_secs(15));
    // The hang-up was handled while the first relax was still retrying
    // (about 1 s on a failing bus), and never claimed a relax it did not see
    // confirmed. Which of the two then exits the process first varies.
    assert!(
        log.contains("SIGHUP: relaxing every servo"),
        "the hang-up arrived during the relax:\n{log}"
    );
    assert!(!log.contains("SIGHUP: servos relaxed"), "{log}");
    assert!(
        log.contains("the bridge ended without confirming its relax"),
        "{log}"
    );
    assert!(log.contains(r#""guard":"relaxed""#), "{log}");
}

#[test]
fn relax_never_signals_a_lock_holder_that_is_not_aarnn_freenove() {
    let dir = state_dir("foreign");
    SimWorld::on_board_file(&board(&dir)).unwrap();
    // Another program holds the (advisory) lock on the bus device.
    let mut holder = Command::new("flock")
        .arg("-o")
        .arg(board(&dir))
        .args(["sleep", "20"])
        .spawn()
        .expect("flock(1) from util-linux");
    let deadline = Instant::now() + Duration::from_secs(5);
    while control::lock_holder(&board(&dir)) != Some(holder.id()) {
        assert!(Instant::now() < deadline, "flock never took the lock");
        thread::sleep(Duration::from_millis(20));
    }
    let out = bin(&dir)
        .args(["relax", "--mock", "--mock-board"])
        .arg(board(&dir))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{out:?}");
    assert!(
        err.contains(&format!("pid {} runs", holder.id())) && err.contains("not signalled"),
        "{err}"
    );
    // Untouched.
    assert!(holder.try_wait().unwrap().is_none());
    holder.kill().unwrap();
    holder.wait().unwrap();
}

#[test]
fn the_local_console_never_becomes_the_bridges_controlling_terminal() {
    let dir = state_dir("console-ctty");
    // A terminal standing in for /dev/tty1.
    // SAFETY: plain libc pty calls on a descriptor this test owns.
    let (master, tty) = unsafe {
        let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK);
        assert!(m >= 0);
        assert_eq!(libc::grantpt(m), 0);
        assert_eq!(libc::unlockpt(m), 0);
        let mut name = [0 as libc::c_char; 128];
        assert_eq!(libc::ptsname_r(m, name.as_mut_ptr(), name.len()), 0);
        let tty = PathBuf::from(CStr::from_ptr(name.as_ptr()).to_str().unwrap());
        (File::from_raw_fd(m), tty)
    };
    let mut c = bin(&dir);
    c.args(["run", "--mock", "--mock-board"])
        .arg(board(&dir))
        .arg("--presence-console")
        .arg(&tty);
    // As under systemd: a session leader with no controlling terminal. It
    // would acquire a terminal it opened for reading without O_NOCTTY
    // (current Linux never lets a write-only open, like this one, acquire
    // it; O_NOCTTY makes that hold whatever the open mode or kernel).
    // SAFETY: setsid(2) is async-signal-safe.
    unsafe {
        c.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut run = Run::spawn(c, false);
    wait_for(&dir, "socket", Duration::from_secs(20), |_| true);
    call(&dir, json!({"cmd": "presence", "mode": "stand"})).unwrap();
    // The code reaches the terminal...
    let mut master = master;
    let mut text = String::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !text.contains("presence_code") {
        let mut buf = [0u8; 512];
        if let Ok(n) = master.read(&mut buf) {
            text.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        assert!(
            Instant::now() < deadline,
            "nothing on the terminal: {text:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    // ...and the bridge has no controlling terminal (tty_nr 0), so the
    // robot's keyboard can never signal it.
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", run.pid())).unwrap();
    let fields: Vec<&str> = stat.rsplit_once(") ").unwrap().1.split(' ').collect();
    assert_eq!(fields[4], "0", "tty_nr: {stat}");
    run.signal("TERM");
    assert!(run.wait(Duration::from_secs(10)).success(), "{}", run.log());
    let log = run.drain(Duration::from_secs(10));
    assert!(
        log.contains("issued: on the buzzer and the local console"),
        "{log}"
    );
}
