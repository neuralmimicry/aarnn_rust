// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-freenove`: the real Freenove Big Hexapod as an AARNN body.
//!
//! See `docs/runbooks/freenove-hexapod-bring-up.md` before running anything
//! on the robot. Every session starts disarmed; `arm` needs a person at an
//! interactive terminal on the robot (owner decision D2), and floor arming
//! also the presence code the robot beeps.
//!
//! Commands that drive servos (`run`, `calibrate jog`) take the hardware
//! lock, handle SIGINT, SIGTERM, SIGHUP and SIGQUIT by relaxing every
//! servo, and start a guard process: if this process dies without
//! confirming its relax (SIGKILL, OOM, a hung bus call), the guard takes the
//! lock and relaxes both PWM chips itself.
use aarnn_body_freenove::{
    JOINTS,
    bridge::{
        BrainLink, Bridge, BridgeOptions, HardwarePort, HardwareTiming, HwCommand, InlineHardware,
        ThreadedHardware, joint_channels,
    },
    calibration::Calibration,
    compare,
    contract::embedded_model,
    control::{self, ControlMsg, LockAttempt, RunSettings, log_line},
    hal::{BoardConfig, RobotHal},
    hardware::{MAP_JSON, map},
    mock,
    replay::{RecordedOutputs, ReplayBrain},
    safety::{Mode, Request, SafetyConfig},
    sensors::SensorPipeline,
};
use aarnn_embodiment::aer::{Binding, Client, Model};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{
    io::{BufRead, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

#[derive(Parser)]
#[command(
    name = "aarnn-freenove",
    version,
    about = "Freenove Big Hexapod (FNK0052) body bridge for AARNN"
)]
struct Cli {
    /// State directory (calibration, stand acceptance, control socket).
    #[arg(long, global = true)]
    state_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum ModeArg {
    Stand,
    Floor,
}
impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Stand => Mode::Stand,
            ModeArg::Floor => Mode::Floor,
        }
    }
}

#[derive(Args, Clone, Default)]
struct HwArgs {
    /// Use the register-level simulated robot instead of the hardware.
    #[arg(long)]
    mock: bool,
    /// Servo-power line (vendor code: BCM 4, high = off). Off until verified.
    #[arg(long)]
    servo_power_gpio: Option<u8>,
    /// E-stop button input (BCM). Wire it NORMALLY CLOSED to ground: an
    /// open contact or a cut wire reads high and stops. Off by default.
    #[arg(long)]
    estop_gpio: Option<u8>,
    /// Camera luminance channel via rpicam-vid (off: the channel is
    /// flagged unavailable and fed its neutral value).
    #[arg(long)]
    camera: bool,
    #[arg(long)]
    no_sonar: bool,
}

#[derive(Args)]
struct RunArgs {
    #[command(flatten)]
    hw: HwArgs,
    /// Calibration file (default: STATE_DIR/calibration.json).
    #[arg(long)]
    calibration: Option<PathBuf>,
    /// Brain binding (JSON: brain_id, brain_generation, model_digest,
    /// io_digest, host, port). The endpoint must be loopback: reach a remote
    /// engine through an SSH tunnel.
    #[arg(long)]
    brain: Option<PathBuf>,
    /// Record the run (JSON lines) into this directory.
    #[arg(long)]
    record: Option<PathBuf>,
    /// Safety overrides (JSON, any subset of the safety config).
    #[arg(long)]
    safety: Option<PathBuf>,
    #[arg(long, default_value_t = 10)]
    trace_every: u64,
    /// Stop after this many seconds.
    #[arg(long)]
    max_s: Option<f64>,
}

#[derive(Args)]
struct SimArgs {
    #[arg(long)]
    calibration: Option<PathBuf>,
    #[arg(long)]
    brain: PathBuf,
    #[arg(long, default_value_t = 20.)]
    seconds: f64,
    /// Arm in this mode once the brain answers (simulated robot only).
    #[arg(long)]
    arm: Option<ModeArg>,
    /// Shadow mode instead of arming.
    #[arg(long)]
    shadow: bool,
    /// Treat the calibration as verified (simulated robot only).
    #[arg(long)]
    assume_verified: bool,
    #[arg(long)]
    record: Option<PathBuf>,
    #[arg(long, default_value_t = 10)]
    trace_every: u64,
}

#[derive(Subcommand)]
enum CalCmd {
    /// Write the documented defaults (unverified).
    Init {
        #[arg(long)]
        force: bool,
    },
    Show,
    /// Interactive joint jog on the stand: offsets, directions, limits.
    Jog(HwArgs),
    /// IMU axes and gyro bias (level, then nose up).
    Imu(HwArgs),
    /// Battery scale from multimeter readings.
    Battery {
        #[command(flatten)]
        hw: HwArgs,
        #[arg(long)]
        load_v: f64,
        #[arg(long)]
        pi_v: f64,
    },
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the bridge on the robot (starts disarmed).
    Run(RunArgs),
    /// Run the bridge against the simulated robot in lock step with a brain.
    Simulate(SimArgs),
    Status,
    /// Arm (interactive terminal on the robot, typed phrase).
    Arm {
        #[arg(long, value_enum)]
        mode: ModeArg,
    },
    Disarm,
    Estop,
    Reset,
    Shadow {
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    AcceptStand,
    Calibrate {
        #[command(subcommand)]
        what: CalCmd,
    },
    /// Body contract: digests, channel provenance, joint-to-servo map.
    Contract {
        #[arg(long)]
        camera: bool,
    },
    /// The documented hardware facts this crate relies on.
    Facts,
    /// Write a brain binding for this body: the bridge's `--brain` file and
    /// `nn_tcp_server`'s NM_AER_REFERENCE_CONTRACT file in one.
    BrainFile {
        #[arg(long, default_value_t = 7071)]
        port: u16,
        #[arg(long, default_value = "freenove-hexapod")]
        brain_id: String,
        #[arg(long, default_value_t = 1)]
        generation: u64,
        #[arg(long)]
        out: PathBuf,
    },
    /// Serve recorded brain outputs over AER1 (twin replay).
    ReplayBrain {
        #[arg(long)]
        from: PathBuf,
        #[arg(long, default_value_t = 0)]
        port: u16,
        #[arg(long)]
        seconds: Option<f64>,
    },
    /// Extract the brain outputs of a recording into a compact file.
    ExtractOutputs {
        #[arg(long)]
        from: PathBuf,
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare a real recording with a twin trace.
    Compare {
        real: PathBuf,
        twin: PathBuf,
    },
    /// Relax every servo (also the systemd ExecStopPost). With a bridge
    /// running it sends that bridge an e-stop instead of touching the bus.
    Relax(HwArgs),
    /// Internal: the last-resort relax process `run` and `jog` start.
    #[command(hide = true)]
    Guard(GuardArgs),
}

#[derive(Args)]
struct GuardArgs {
    #[arg(long)]
    mock: bool,
    #[arg(long)]
    servo_power_gpio: Option<u8>,
}

fn main() {
    let cli = Cli::parse();
    let state_dir = cli
        .state_dir
        .clone()
        .unwrap_or_else(control::default_state_dir);
    let result = match cli.cmd {
        Cmd::Run(a) => run(&state_dir, a),
        Cmd::Simulate(a) => simulate(&state_dir, a),
        Cmd::Status => send(&state_dir, json!({"cmd": "status"})),
        Cmd::Arm { mode } => arm(&state_dir, mode.into()),
        Cmd::Disarm => send(&state_dir, json!({"cmd": "disarm"})),
        Cmd::Estop => send(&state_dir, json!({"cmd": "estop"})),
        Cmd::Reset => send(&state_dir, json!({"cmd": "reset"})),
        Cmd::Shadow { state } => send(&state_dir, json!({"cmd": "shadow", "on": state == "on"})),
        Cmd::AcceptStand => send(&state_dir, json!({"cmd": "accept_stand"})),
        Cmd::Calibrate { what } => calibrate(&state_dir, what),
        Cmd::Contract { camera } => contract_cmd(camera),
        Cmd::Facts => {
            println!("{MAP_JSON}");
            Ok(())
        }
        Cmd::BrainFile {
            port,
            brain_id,
            generation,
            out,
        } => brain_file(port, brain_id, generation, &out),
        Cmd::ReplayBrain {
            from,
            port,
            seconds,
        } => replay_brain(&from, port, seconds),
        Cmd::ExtractOutputs { from, out } => RecordedOutputs::load(&from).and_then(|o| {
            let mut bytes = serde_json::to_vec(&o.compacted()).map_err(|e| e.to_string())?;
            bytes.push(b'\n');
            std::fs::write(&out, bytes).map_err(|e| e.to_string())?;
            println!("{} frames -> {}", o.frames.len(), out.display());
            Ok(())
        }),
        Cmd::Compare { real, twin } => compare::compare(&real, &twin).map(|r| {
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        }),
        Cmd::Relax(hw) => relax_cmd(&state_dir, &hw),
        Cmd::Guard(a) => guard(&state_dir, a),
    };
    if let Err(e) = result {
        log_line(&format!("aarnn-freenove: {e}"));
        std::process::exit(1);
    }
}

fn open_robot(hw: &HwArgs, cfg: BoardConfig) -> Result<Box<dyn RobotHal>, String> {
    if hw.mock {
        return Ok(Box::new(
            mock::mock_robot_with(mock::SimWorld::new(), cfg).0,
        ));
    }
    #[cfg(feature = "rpi")]
    {
        let opts = aarnn_body_freenove::rpi::PiOptions {
            servo_power_gpio: hw.servo_power_gpio,
            estop_gpio: hw.estop_gpio,
            camera: hw.camera,
            sonar: !hw.no_sonar,
        };
        Ok(Box::new(aarnn_body_freenove::rpi::robot(&opts, cfg)?))
    }
    #[cfg(not(feature = "rpi"))]
    {
        let _ = (
            hw.servo_power_gpio,
            hw.estop_gpio,
            hw.camera,
            hw.no_sonar,
            cfg,
        );
        Err("built without the `rpi` feature: only --mock is available".into())
    }
}

// --- last-resort relax -------------------------------------------------------

/// The guard process of a command that drives servos. It ignores terminal
/// and stop signals and waits on a pipe from its parent. The parent writes
/// `clean` once its own relax was confirmed; on any other end of the pipe
/// (the parent was killed, ran out of memory, or exited with a hung
/// hardware thread) the guard waits for the hardware lock, which the kernel
/// releases with the dead parent, and relaxes both PWM chips itself.
struct Guard {
    child: Child,
    stdin: Option<ChildStdin>,
}
fn spawn_guard(state_dir: &Path, hw: &HwArgs) -> Result<Guard, String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("guard: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("--state-dir").arg(state_dir).arg("guard");
    if hw.mock {
        cmd.arg("--mock");
    }
    if let Some(n) = hw.servo_power_gpio {
        cmd.arg("--servo-power-gpio").arg(n.to_string());
    }
    // Its own process group: a terminal's SIGINT/SIGHUP to the foreground
    // job does not reach it (it ignores them anyway).
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("guard: {e}"))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("guard: no stdout")?;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(line) if line.trim() == "guard ready" => Ok(Guard { child, stdin }),
        other => {
            let _ = child.kill();
            let _ = child.wait();
            Err(format!("the guard process did not start: {other:?}"))
        }
    }
}
impl Guard {
    /// Our own relax was confirmed: the guard exits without touching the bus.
    fn clean(mut self) {
        if let Some(mut s) = self.stdin.take() {
            let _ = s.write_all(b"clean\n");
            let _ = s.flush();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

fn guard(state_dir: &Path, a: GuardArgs) -> Result<(), String> {
    use tokio::signal::unix::{SignalKind, signal};
    // Registering a handler replaces the default terminating action; the
    // streams are never polled, so the signals are simply absorbed.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let _signals = rt
        .block_on(async {
            [
                SignalKind::hangup(),
                SignalKind::interrupt(),
                SignalKind::terminate(),
                SignalKind::quit(),
            ]
            .into_iter()
            .map(signal)
            .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| format!("guard signals: {e}"))?;
    {
        let mut out = std::io::stdout().lock();
        writeln!(out, "guard ready").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    let mut text = String::new();
    let _ = std::io::stdin().read_to_string(&mut text);
    if text.lines().any(|l| l.trim() == "clean") {
        return Ok(());
    }
    log_line(
        &json!({"guard": "the bridge ended without confirming its relax: relaxing the PWM chips"})
            .to_string(),
    );
    let _lock = control::lock_hardware_wait(state_dir, Duration::from_secs(10))?;
    if a.mock {
        // The simulated board died with its process: run the same relax
        // on a fresh one so the path is exercised.
        let (mut hal, _) = mock::mock_robot();
        let ok = hal.relax_all().is_ok();
        log_line(&json!({"guard": "relaxed", "mock": true, "confirmed": ok}).to_string());
        return Ok(());
    }
    #[cfg(feature = "rpi")]
    {
        let results =
            aarnn_body_freenove::rpi::last_resort_relax(a.servo_power_gpio, Duration::from_secs(3));
        let ok = results.iter().all(|(_, r)| r.is_ok());
        log_line(
            &json!({
                "guard": if ok { "relaxed" } else { "relax NOT confirmed: switch the servo battery off" },
                "chips": results
                    .iter()
                    .map(|(a, r)| json!({"address": format!("0x{a:02x}"), "error": r.as_ref().err()}))
                    .collect::<Vec<_>>(),
            })
            .to_string(),
        );
        if ok {
            Ok(())
        } else {
            Err("last-resort relax not confirmed".into())
        }
    }
    #[cfg(not(feature = "rpi"))]
    {
        let _ = a.servo_power_gpio;
        Err("built without the `rpi` feature: no hardware to relax".into())
    }
}

/// `relax`: with the hardware free, relax it directly; with a bridge holding
/// it, send that bridge an e-stop over its socket (never fight it on the
/// bus). Waits for a guard or an exiting bridge to let go of the lock.
fn relax_cmd(state_dir: &Path, hw: &HwArgs) -> Result<(), String> {
    control::ensure_state_dir(state_dir)?;
    let socket = state_dir.join(control::SOCKET_NAME);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match control::try_lock_hardware(state_dir)? {
            LockAttempt::Acquired(lock) => {
                let mut h = open_robot(hw, BoardConfig::from_map(map()))?;
                // No init: relax first, whatever state the chips are in.
                let relaxed = h.relax_all();
                let _ = h.set_servo_power(false);
                drop(h);
                drop(lock);
                relaxed?;
                println!("all servo outputs off");
                return Ok(());
            }
            LockAttempt::Held { pid } => {
                if let Ok(v) = control::call(&socket, &json!({"cmd": "estop"})) {
                    println!(
                        "a bridge holds the hardware ({}): sent it an e-stop\n{}",
                        pid.map_or("pid unknown".into(), |p| format!("pid {p}")),
                        serde_json::to_string_pretty(&v).unwrap_or_default()
                    );
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "the hardware lock is held ({}) and no bridge answers on {}",
                        pid.map_or("pid unknown".into(), |p| format!("pid {p}")),
                        socket.display()
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// Handle SIGINT, SIGTERM, SIGHUP and SIGQUIT: `f` runs once, on the
/// first. Registering replaces each signal's default (terminating) action
/// for the rest of the process's life.
fn on_stop_signals(rt: &tokio::runtime::Runtime, f: impl FnOnce(&'static str) + Send + 'static) {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    let _enter = rt.enter();
    let open = |kind: SignalKind, name: &str| match signal(kind) {
        Ok(s) => Some(s),
        Err(e) => {
            log_line(
                &json!({"warning": "no signal handler", "signal": name, "reason": e.to_string()})
                    .to_string(),
            );
            None
        }
    };
    let mut int = open(SignalKind::interrupt(), "SIGINT");
    let mut term = open(SignalKind::terminate(), "SIGTERM");
    let mut hup = open(SignalKind::hangup(), "SIGHUP");
    let mut quit = open(SignalKind::quit(), "SIGQUIT");
    async fn recv(s: &mut Option<Signal>) {
        match s {
            Some(s) => {
                s.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    }
    rt.spawn(async move {
        let name = tokio::select! {
            _ = recv(&mut int) => "SIGINT",
            _ = recv(&mut term) => "SIGTERM",
            _ = recv(&mut hup) => "SIGHUP",
            _ = recv(&mut quit) => "SIGQUIT",
        };
        f(name);
        // The streams stay alive (later signals are absorbed).
        std::future::pending::<()>().await;
    });
}

fn calibration_path(state_dir: &Path, given: Option<PathBuf>) -> PathBuf {
    given.unwrap_or_else(|| state_dir.join("calibration.json"))
}

fn load_calibration(path: &Path, model: &Model) -> Result<Calibration, String> {
    if !path.exists() {
        return Err(format!(
            "{} missing: run `aarnn-freenove calibrate init` first",
            path.display()
        ));
    }
    let cal = Calibration::load(path)?;
    cal.validate(&model.io.output_names)?;
    Ok(cal)
}

fn load_binding(path: &Path) -> Result<Binding, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn load_safety(path: Option<&Path>) -> Result<SafetyConfig, String> {
    let cfg = match path {
        Some(p) => {
            let bytes = std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", p.display()))?
        }
        None => SafetyConfig::default(),
    };
    cfg.validate()?;
    Ok(cfg)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn run(state_dir: &Path, a: RunArgs) -> Result<(), String> {
    control::ensure_state_dir(state_dir)?;
    // One owner of the hardware: a second bridge, a manual run next to the
    // service, `relax` or a calibration tool stops here, before any bus
    // access.
    let _lock = control::lock_hardware(state_dir)?;
    log_line(&json!({"bridge": "starting", "pid": std::process::id()}).to_string());
    let model = embedded_model()?;
    let cal = load_calibration(&calibration_path(state_dir, a.calibration.clone()), &model)?;
    let safety = load_safety(a.safety.as_deref())?;
    let stand = match control::stand_accepted(state_dir, &cal.digest(), &safety) {
        Ok(()) => true,
        Err(reason) => {
            log_line(&json!({"floor_mode": "locked", "reason": reason}).to_string());
            false
        }
    };
    let binding = a.brain.as_deref().map(load_binding).transpose()?;
    if let Some(b) = &binding {
        b.validate(&model)?;
    }

    // Signals, the control socket and the console come up first, so a
    // signal during hardware init is still an orderly stop.
    let stop = Arc::new(AtomicBool::new(false));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<ControlMsg>(16);
    let socket = state_dir.join(control::SOCKET_NAME);
    let console = std::io::stdin().is_terminal();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    {
        let stop = stop.clone();
        on_stop_signals(&rt, move |name| {
            log_line(&json!({"signal": name, "action": "e-stop and relax"}).to_string());
            stop.store(true, Ordering::SeqCst);
        });
    }
    let guard = spawn_guard(state_dir, &a.hw)?;
    if console {
        let (tx, stop, estop) = (tx.clone(), stop.clone(), estop.clone());
        rt.spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
            log_line("console: Enter = E-STOP, q = disarm and quit");
            while let Ok(Some(line)) = lines.next_line().await {
                if line.trim() != "q" {
                    estop.store(true, Ordering::SeqCst);
                    log_line("E-STOP requested");
                    continue;
                }
                let (reply, rx) = tokio::sync::oneshot::channel();
                let _ = tx.try_send(ControlMsg {
                    request: control::ControlRequest::safety(Request::Disarm),
                    reply,
                });
                if let Ok(Ok(Ok(v))) = tokio::time::timeout(Duration::from_secs(2), rx).await {
                    log_line(&v.to_string());
                }
                tokio::time::sleep(Duration::from_secs_f64(3.5)).await;
                stop.store(true, Ordering::SeqCst);
                break;
            }
            // A closed terminal (EOF) is not a stop by itself: SIGHUP is.
        });
    }
    let served = {
        let (tx, stop, estop) = (tx.clone(), stop.clone(), estop.clone());
        rt.spawn(async move {
            let out = control::serve(socket, tx, stop.clone(), estop).await;
            if let Err(e) = &out {
                // No control socket = no way to disarm or e-stop remotely
                // from the robot's shell: do not keep running.
                log_line(&json!({"control_socket": "failed", "reason": e}).to_string());
                stop.store(true, Ordering::SeqCst);
            }
            out
        })
    };
    drop(tx);

    let (hw, epoch) = match start_hardware(&a.hw, &cal, safety.watchdog_ms) {
        Ok(v) => v,
        Err(e) => {
            stop.store(true, Ordering::SeqCst);
            let _ = rt.block_on(served);
            rt.shutdown_background();
            // The guard is not told `clean`: it relaxes once we are gone.
            return Err(e);
        }
    };
    let link_model = model.clone();
    let make_link = binding.clone().map(|b| {
        move || -> Result<Box<dyn BrainLink>, String> {
            Client::start(link_model.clone(), b.clone()).map(|c| Box::new(c) as Box<dyn BrainLink>)
        }
    });
    let mut make_link: Option<control::LinkFactory> =
        make_link.map(|f| Box::new(f) as control::LinkFactory);
    let link = match make_link.as_mut() {
        Some(f) => Some(f()?),
        None => None,
    };
    let watchdog_ms = safety.watchdog_ms;
    let opts = BridgeOptions {
        safety,
        camera: a.hw.camera,
        trace_every: a.trace_every,
        stand_accepted: stand,
        ..BridgeOptions::default()
    };
    let mut bridge = Bridge::new(model, cal, hw, link, opts)?;
    if let Some(dir) = &a.record {
        let path = bridge.start_recording(
            dir,
            &format!("freenove-run-{}", unix_now()),
            if a.hw.mock {
                "mock"
            } else {
                "freenove-fnk0052"
            },
            json!({"brain": binding}),
        )?;
        log_line(&json!({"recording": path.display().to_string()}).to_string());
    }
    let settings = RunSettings {
        state_dir: state_dir.to_path_buf(),
        stop: stop.clone(),
        estop,
        hardware_stall_s: (2. * watchdog_ms * 1e-3).max(0.4),
        max_s: a.max_s,
        reconnect: make_link,
        reconnect_every_s: 2.,
        log_events: true,
    };
    let result = control::run_realtime(&mut bridge, epoch, rx, settings);
    stop.store(true, Ordering::SeqCst);
    if let Some((rows, dropped)) = bridge.finish_recording()? {
        log_line(&json!({"recording_rows": rows, "dropped": dropped}).to_string());
    }
    // Stop the hardware thread: it relaxes every chip and reports whether
    // each confirmed. Only a confirmed relax releases the guard.
    let relaxed = bridge.hardware().shutdown();
    match &relaxed {
        Ok(()) => {
            log_line(&json!({"hardware": "relaxed", "chips_confirmed": true}).to_string());
            guard.clean();
        }
        Err(e) => log_line(
            &json!({"hardware": "relax not confirmed", "reason": e, "guard": "relaxes the chips after this process exits"})
                .to_string(),
        ),
    }
    drop(bridge);
    match rt.block_on(served) {
        Ok(Err(e)) => log_line(&format!("control socket: {e}")),
        Err(_) => log_line("control socket task failed"),
        _ => {}
    }
    rt.shutdown_background();
    result.and(relaxed)
}

/// Open the robot and start its hardware thread (which relaxes every servo
/// during init).
fn start_hardware(
    hw: &HwArgs,
    cal: &Calibration,
    watchdog_ms: f64,
) -> Result<(ThreadedHardware, Instant), String> {
    let hal = open_robot(hw, BoardConfig::from_calibration(map(), cal))?;
    let epoch = Instant::now();
    let threaded = ThreadedHardware::start(
        hal,
        joint_channels(cal),
        HardwareTiming::new(watchdog_ms),
        epoch,
    )?;
    Ok((threaded, epoch))
}

fn simulate(state_dir: &Path, a: SimArgs) -> Result<(), String> {
    let model = embedded_model()?;
    let path = calibration_path(state_dir, a.calibration.clone());
    let mut cal = if path.exists() {
        load_calibration(&path, &model)?
    } else {
        Calibration::freenove_default(&model.io.output_names)?
    };
    if a.assume_verified {
        cal.verified.directions = true;
        cal.verified.offsets = true;
        cal.verified.limits = true;
        cal.verified.imu_axes = true;
        cal.verified.battery_scale = true;
    }
    let binding = load_binding(&a.brain)?;
    let (hal, _world) = mock::mock_robot();
    let safety = SafetyConfig::default();
    let hw = InlineHardware::new(
        hal,
        joint_channels(&cal),
        HardwareTiming::new(safety.watchdog_ms),
    )?;
    let link: Box<dyn BrainLink> = Box::new(Client::start(model.clone(), binding.clone())?);
    let opts = BridgeOptions {
        safety,
        trace_every: a.trace_every,
        lockstep: Some(Duration::from_secs(10)),
        stand_accepted: matches!(a.arm, Some(ModeArg::Floor)),
        ..BridgeOptions::default()
    };
    let mut bridge = Bridge::new(model, cal, hw, Some(link), opts)?;
    if let Some(dir) = &a.record {
        let p = bridge.start_recording(
            dir,
            &format!("freenove-sim-{}", unix_now()),
            "mock",
            json!({"brain": binding}),
        )?;
        eprintln!("{{\"recording\":{:?}}}", p.display().to_string());
    }
    let frames = (a.seconds / aarnn_body_freenove::FRAME_S).round() as u64;
    let mut requested = false;
    let mut max_dev = [0f64; JOINTS];
    let mut energised_frames = 0u64;
    let safe = bridge.calibration().safe_pose_rad();
    for k in 0..frames {
        let now = k as f64 * aarnn_body_freenove::FRAME_S;
        let r = bridge.tick(now);
        for e in bridge.take_console() {
            eprintln!("{}", serde_json::to_string(&e).unwrap_or_default());
        }
        if !requested
            && now >= 0.5
            && bridge
                .link_status()
                .is_some_and(|s| s.ready && s.exchanges > 0)
        {
            requested = true;
            let req = if a.shadow {
                Some(Request::Shadow { on: true })
            } else {
                a.arm.map(|m| Request::Arm {
                    mode: m.into(),
                    confirm: Mode::from(m).phrase().into(),
                })
            };
            if let Some(req) = req {
                // The simulated robot's own console shows the presence code.
                let code = if matches!(a.arm, Some(ModeArg::Floor)) {
                    println!("{:?}", bridge.presence_challenge(now));
                    bridge.presence_code().map(str::to_string)
                } else {
                    None
                };
                println!("{:?}", bridge.request_present(&req, code.as_deref(), now));
            }
        }
        if r.decision.commands.iter().any(Option::is_some) {
            energised_frames += 1;
        }
        for i in 0..JOINTS {
            if let Some(q) = r.decision.commands[i] {
                max_dev[i] = max_dev[i].max((q - safe[i]).abs());
            }
        }
        if let Some(f) = bridge.link_status().and_then(|s| s.fault) {
            eprintln!("brain link fault: {f}");
            break;
        }
    }
    let rec = bridge.finish_recording()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "frames": bridge.step_count(),
            "state": bridge.state().name(),
            "energised_frames": energised_frames,
            "max_joint_travel_from_safe_deg": max_dev.iter().map(|d| (d.to_degrees() * 10.).round() / 10.).collect::<Vec<_>>(),
            "link": bridge.link_status().map(|s| json!({"exchanges": s.exchanges, "fault": s.fault, "output_spikes": s.output_spikes})),
            "recording": rec,
        }))
        .unwrap_or_default()
    );
    Ok(())
}

fn send(state_dir: &Path, req: Value) -> Result<(), String> {
    let v = control::call(&state_dir.join(control::SOCKET_NAME), &req)?;
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    Ok(())
}

fn prompt(text: &str) -> Result<String, String> {
    print!("{text}");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    Ok(line.trim().to_string())
}

fn arm(state_dir: &Path, mode: Mode) -> Result<(), String> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err("arming needs an interactive terminal on the robot (owner decision D2: no scripted or remote arming)".into());
    }
    let socket = state_dir.join(control::SOCKET_NAME);
    let status = control::call(&socket, &json!({"cmd": "status"}))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&status).unwrap_or_default()
    );
    match mode {
        Mode::Stand => println!(
            "\nSTAND MODE checklist:\n  - the robot is on its stand, every foot clear of the stand and the table\n  - nothing within reach of the legs; hands away\n  - you can reach the battery switch\n  - another terminal is ready with `aarnn-freenove estop`, or the run console is focused (Enter = e-stop)\n"
        ),
        Mode::Floor => println!(
            "\nFLOOR MODE checklist:\n  - a clean stand session was accepted for this calibration\n  - 1 m of clear, flat floor around the robot; no cables under it\n  - you stay within reach of the battery switch\n  - e-stop ready (Enter in the run console, or `aarnn-freenove estop`)\n"
        ),
    }
    let typed = prompt(&format!(
        "Type {} to arm (anything else cancels): ",
        mode.phrase()
    ))?;
    if typed != mode.phrase() {
        return Err("cancelled".into());
    }
    let mut request = json!({"cmd": "arm", "mode": mode, "confirm": typed});
    if mode == Mode::Floor {
        // Presence factor: the robot beeps a one-time code and prints it
        // only on the bridge's own console; the socket never carries it.
        let v = control::call(&socket, &json!({"cmd": "presence"}))?;
        println!("{}", v["message"].as_str().unwrap_or_default());
        let code = prompt("Presence code (the digits the robot beeped): ")?;
        request["presence"] = json!(code);
    }
    let v = control::call(&socket, &request)?;
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    Ok(())
}

fn contract_cmd(camera: bool) -> Result<(), String> {
    let model = embedded_model()?;
    let pipeline = SensorPipeline::new(&model, camera, BridgeOptions::default().energy)?;
    let m = map();
    let joints: Vec<Value> = model
        .io
        .output_names
        .iter()
        .map(|n| {
            let (leg, kind, ch) = m.joint(n).ok_or_else(|| format!("{n} unmapped"))?;
            let (addr, pin) = m.board_channel(ch).ok_or("channel")?;
            Ok(json!({"joint": n, "freenove_leg": leg.freenove_leg, "kind": kind, "freenove_channel": ch, "pca9685": format!("0x{addr:02x}"), "pca_channel": pin}))
        })
        .collect::<Result<_, String>>()?;
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "profile": model.profile_id,
            "model_digest": model.digest,
            "io_digest": model.io.digest,
            "sensory": model.io.sensors.len(),
            "outputs": model.io.output_names.len(),
            "channels": pipeline.channels(),
            "joints": joints,
            "remote_arm_compiled_in": control::REMOTE_ARM,
        }))
        .unwrap_or_default()
    );
    Ok(())
}

fn brain_file(port: u16, brain_id: String, generation: u64, out: &Path) -> Result<(), String> {
    let model = embedded_model()?;
    let v = json!({
        "brain_id": brain_id,
        "brain_generation": generation,
        "model_digest": model.digest,
        "io_digest": model.io.digest,
        "s_names": model.io.sensors.iter().map(|s| &s.name).collect::<Vec<_>>(),
        "o_names": model.io.output_names,
        "host": "127.0.0.1",
        "port": port,
    });
    let b: Binding = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    b.validate(&model)?;
    std::fs::write(
        out,
        serde_json::to_string_pretty(&v).map_err(|e| e.to_string())? + "\n",
    )
    .map_err(|e| format!("{}: {e}", out.display()))?;
    println!("wrote {}", out.display());
    Ok(())
}

fn replay_brain(from: &Path, port: u16, seconds: Option<f64>) -> Result<(), String> {
    let model = embedded_model()?;
    let outputs = RecordedOutputs::load(from)?;
    let frames = outputs.frames.len();
    let brain = ReplayBrain::start(outputs, &model, port)?;
    println!(
        "{}",
        json!({"replay_brain": format!("127.0.0.1:{}", brain.port), "frames": frames, "model_digest": model.digest, "io_digest": model.io.digest})
    );
    let t0 = Instant::now();
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    thread::spawn(move || {
        if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            rt.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
            });
        }
        s.store(true, Ordering::Relaxed);
    });
    while !stop.load(Ordering::Relaxed) && seconds.is_none_or(|s| t0.elapsed().as_secs_f64() < s) {
        thread::sleep(Duration::from_millis(50));
    }
    eprintln!("served {} frames", brain.served.load(Ordering::Relaxed));
    brain.stop();
    Ok(())
}

// --- calibration -----------------------------------------------------------

fn calibrate(state_dir: &Path, what: CalCmd) -> Result<(), String> {
    control::ensure_state_dir(state_dir)?;
    let model = embedded_model()?;
    let path = state_dir.join("calibration.json");
    match what {
        CalCmd::Init { force } => {
            if path.exists() && !force {
                return Err(format!(
                    "{} exists (use --force to overwrite)",
                    path.display()
                ));
            }
            let cal = Calibration::freenove_default(&model.io.output_names)?;
            cal.save(&path)?;
            println!(
                "wrote {} (documented defaults, all unverified)",
                path.display()
            );
            Ok(())
        }
        CalCmd::Show => {
            let cal = load_calibration(&path, &model)?;
            println!("{}", serde_json::to_string_pretty(&cal).unwrap_or_default());
            println!(
                "digest {}\nfloor ready: {:?}",
                cal.digest(),
                cal.floor_ready()
            );
            Ok(())
        }
        // The tools below drive the bus directly: the hardware lock first
        // (a running bridge or service holds it).
        CalCmd::Imu(hw) => {
            let _lock = control::lock_hardware(state_dir)?;
            calibrate_imu(&path, &model, &hw)
        }
        CalCmd::Battery { hw, load_v, pi_v } => {
            let _lock = control::lock_hardware(state_dir)?;
            calibrate_battery(&path, &model, &hw, load_v, pi_v)
        }
        CalCmd::Jog(hw) => {
            let _lock = control::lock_hardware(state_dir)?;
            jog(state_dir, &path, &model, &hw)
        }
    }
}

fn mean_imu(hal: &mut dyn RobotHal, n: usize) -> Result<([f64; 3], [f64; 3]), String> {
    let (mut a, mut g) = ([0.; 3], [0.; 3]);
    for _ in 0..n {
        let s = hal.read_imu()?;
        for k in 0..3 {
            a[k] += s.accel_mps2[k] / n as f64;
            g[k] += s.gyro_rps[k] / n as f64;
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok((a, g))
}

fn calibrate_imu(path: &Path, model: &Model, hw: &HwArgs) -> Result<(), String> {
    let mut cal = load_calibration(path, model)?;
    let mut hal = open_robot(hw, BoardConfig::from_calibration(map(), &cal))?;
    hal.init()?;
    prompt("Place the robot level and still (servos relaxed), then press Enter")?;
    let (level, bias) = mean_imu(hal.as_mut(), 200)?;
    prompt("Lift the FRONT (head end) 30 to 45 degrees and hold still, then press Enter")?;
    let (nose, _) = mean_imu(hal.as_mut(), 200)?;
    let axes = aarnn_body_freenove::calibration::imu_axes_from_poses(level, nose)?;
    // Bias in body axes.
    let body_bias = aarnn_body_freenove::sensors::to_body(axes, [0.; 3], [0.; 3], bias).gyro_rps;
    println!("body axes from sensor axes: {axes:?}\ngyro bias (rad/s, body): {body_bias:?}");
    if prompt("Save and mark imu_axes verified? [y/N] ")?.eq_ignore_ascii_case("y") {
        cal.imu.axes = axes;
        cal.imu.gyro_bias_rps = body_bias;
        cal.verified.imu_axes = true;
        cal.validate(&model.io.output_names)?;
        cal.save(path)?;
        println!("saved {}", path.display());
    }
    Ok(())
}

fn calibrate_battery(
    path: &Path,
    model: &Model,
    hw: &HwArgs,
    load_v: f64,
    pi_v: f64,
) -> Result<(), String> {
    let mut cal = load_calibration(path, model)?;
    let mut hal = open_robot(hw, BoardConfig::from_calibration(map(), &cal))?;
    hal.init()?;
    let b = hal.read_battery()?;
    if b.load_count == 0 || b.pi_count == 0 {
        return Err(format!("ADC reads zero: {b:?}"));
    }
    let sl = load_v / f64::from(b.load_count);
    let sp = pi_v / f64::from(b.pi_count);
    println!(
        "load: {} counts -> {sl:.5} V/count; Pi: {} counts -> {sp:.5} V/count",
        b.load_count, b.pi_count
    );
    if (sl - sp).abs() / sl.max(sp) > 0.05 {
        return Err("the two channels disagree by more than 5 %: the dividers differ; record both and report".into());
    }
    cal.battery.volts_per_count = (sl + sp) / 2.;
    cal.verified.battery_scale = true;
    cal.validate(&model.io.output_names)?;
    cal.save(path)?;
    println!(
        "saved {} (volts_per_count {:.5})",
        path.display(),
        cal.battery.volts_per_count
    );
    Ok(())
}

/// What the person at the robot should see for a positive move of a joint
/// (the twin's conventions, `kinematics::foot_position`).
fn expected_motion(name: &str) -> &'static str {
    let (leg, kind) = aarnn_body_freenove::hardware::split_joint(name).unwrap_or(("l", "coxa"));
    match (leg.starts_with('l'), kind) {
        (_, "coxa") => "the leg swings COUNTER-CLOCKWISE seen from above",
        (true, "femur") => "the knee (femur) LIFTS (left side)",
        (false, "femur") => "the knee (femur) DROPS (right side)",
        (true, _) => "the foot (tibia) swings OUTWARD, away from the body (left side)",
        (false, _) => "the foot (tibia) swings INWARD, under the body (right side)",
    }
}

struct JogShared {
    pulses: [Option<f64>; JOINTS],
    power: bool,
}

/// Stop the jog's hardware thread (it relaxes every chip) and, when that
/// relax is confirmed, release the guard.
fn jog_relax(hwt: &Mutex<Option<ThreadedHardware>>, guard: &Mutex<Option<Guard>>) -> bool {
    let relaxed = hwt
        .lock()
        .ok()
        .and_then(|mut h| h.take())
        .map(|mut h| h.shutdown());
    match relaxed {
        Some(Ok(())) | None => {
            if let Some(g) = guard.lock().ok().and_then(|mut g| g.take()) {
                g.clean();
            }
            true
        }
        Some(Err(e)) => {
            log_line(&format!(
                "relax not confirmed ({e}): the guard relaxes the chips after exit"
            ));
            false
        }
    }
}

fn jog(state_dir: &Path, path: &Path, model: &Model, hw: &HwArgs) -> Result<(), String> {
    if !std::io::stdin().is_terminal() {
        return Err("jog needs an interactive terminal on the robot".into());
    }
    let mut cal = load_calibration(path, model)?;
    println!("Joint jog: the robot must be ON ITS STAND with every foot clear.");
    if prompt("Type CALIBRATE ON STAND to continue: ")? != "CALIBRATE ON STAND" {
        return Err("cancelled".into());
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let guard = Arc::new(Mutex::new(Some(spawn_guard(state_dir, hw)?)));
    let hal = open_robot(hw, BoardConfig::from_calibration(map(), &cal))?;
    let epoch = Instant::now();
    let safety = SafetyConfig::default();
    let hwt = Arc::new(Mutex::new(Some(ThreadedHardware::start(
        hal,
        joint_channels(&cal),
        HardwareTiming::new(safety.watchdog_ms),
        epoch,
    )?)));
    thread::sleep(Duration::from_millis(700));
    let view = hwt
        .lock()
        .map_err(|_| "lock")?
        .as_mut()
        .map(|h| h.view(0.))
        .unwrap_or_default();
    match view.battery {
        Some((_, b)) if b.load_v >= safety.arm_min_v => println!("load battery {:.2} V", b.load_v),
        other => {
            jog_relax(&hwt, &guard);
            return Err(format!("battery too low or unread: {other:?}"));
        }
    }
    let shared = Arc::new(Mutex::new(JogShared {
        pulses: [None; JOINTS],
        power: false,
    }));
    let alive = Arc::new(AtomicBool::new(true));
    // Heartbeat: re-posts the jog command; if this process stalls, the
    // hardware watchdog relaxes everything within 200 ms.
    {
        let (hwt, shared, alive) = (hwt.clone(), shared.clone(), alive.clone());
        thread::spawn(move || {
            let mut seq = 0;
            while alive.load(Ordering::Relaxed) {
                seq += 1;
                let (pulses, power) = match shared.lock() {
                    Ok(s) => (s.pulses, s.power),
                    Err(_) => break,
                };
                if let Ok(mut h) = hwt.lock()
                    && let Some(h) = h.as_mut()
                {
                    h.command(HwCommand {
                        seq,
                        issued_s: epoch.elapsed().as_secs_f64(),
                        pulses_us: pulses,
                        servo_power: power,
                        buzzer: false,
                        clear_latch: false,
                    });
                }
                thread::sleep(Duration::from_millis(20));
            }
        });
    }
    // SIGINT, SIGTERM, SIGHUP (the SSH session or terminal went away) and
    // SIGQUIT: relax at once, confirm, then exit.
    {
        let (hwt, guard, shared, alive) =
            (hwt.clone(), guard.clone(), shared.clone(), alive.clone());
        on_stop_signals(&rt, move |name| {
            if let Ok(mut s) = shared.lock() {
                s.pulses = [None; JOINTS];
                s.power = false;
            }
            alive.store(false, Ordering::Relaxed);
            let ok = jog_relax(&hwt, &guard);
            log_line(&format!(
                "{name}: servos {}",
                if ok {
                    "relaxed"
                } else {
                    "NOT confirmed relaxed (guard takes over)"
                }
            ));
            std::process::exit(130);
        });
    }
    thread::spawn(move || rt.block_on(std::future::pending::<()>()));
    let names = model.io.output_names.clone();
    let mut q = [0f64; JOINTS];
    let mut energised = [false; JOINTS];
    let mut sel = 0usize;
    let mut dir_ok = [false; JOINTS];
    let mut swept = [false; JOINTS];
    // Every command is clamped to the joint's limits (the driver clamps
    // the pulse to the servo range again).
    let set = |cal: &Calibration, i: usize, q_deg: f64| {
        let j = &cal.joints[i];
        let q = q_deg.clamp(j.min_deg.min(j.max_deg), j.max_deg.max(j.min_deg));
        if let Ok(mut s) = shared.lock() {
            s.power = true;
            s.pulses[i] = Some(cal.pulse_us(i, q.to_radians()));
        }
    };
    // Shaped move at 60 deg/s.
    let move_to = |cal: &Calibration, i: usize, from: f64, to: f64| {
        let steps = ((to - from).abs() / 1.2).ceil().max(1.) as usize;
        for k in 1..=steps {
            set(cal, i, from + (to - from) * k as f64 / steps as f64);
            thread::sleep(Duration::from_millis(20));
        }
    };
    println!(
        "commands: help | list | sel NAME|N | q DEG | + [D] | - [D] | zero | off D | dir | sweep | min DEG | max DEG | relax | relax-all | pose calib | pose safe | verify directions|offsets|limits | save | quit"
    );
    let stdin = std::io::stdin();
    loop {
        print!("[{}] {:+.1} deg> ", names[sel], q[sel]);
        std::io::stdout().flush().ok();
        // An unreadable terminal ends the session (and relaxes below).
        let mut line = String::new();
        if !matches!(stdin.lock().read_line(&mut line), Ok(n) if n > 0) {
            break;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let arg = |k: usize| words.get(k).and_then(|w| w.parse::<f64>().ok());
        let j = &cal.joints[sel];
        let (lo, hi) = (j.min_deg, j.max_deg);
        match words.as_slice() {
            [] => {}
            ["help"] => println!(
                "q: twin angle (0 = calibration pose: coxa radial, femur horizontal, tibia vertical). off: servo offset. dir: +10 deg test. sweep: min->max->0."
            ),
            ["list"] => {
                for (i, n) in names.iter().enumerate() {
                    let jc = &cal.joints[i];
                    println!(
                        "{i:2} {n:20} ch {:2} dir {:+} off {:+.1} limits [{:+.0},{:+.0}] q {:+.1} {}{}",
                        jc.channel,
                        jc.direction,
                        jc.offset_deg,
                        jc.min_deg,
                        jc.max_deg,
                        q[i],
                        if dir_ok[i] { "dir-ok " } else { "" },
                        if swept[i] { "swept" } else { "" }
                    );
                }
            }
            ["sel", w] => match w
                .parse::<usize>()
                .ok()
                .filter(|i| *i < JOINTS)
                .or_else(|| names.iter().position(|n| n.ends_with(w)))
            {
                Some(i) => sel = i,
                None => println!("no joint {w}"),
            },
            ["q", _] | ["+", ..] | ["-", ..] | ["zero"] => {
                let target = match words[0] {
                    "q" => arg(1),
                    "+" => Some(q[sel] + arg(1).unwrap_or(2.)),
                    "-" => Some(q[sel] - arg(1).unwrap_or(2.)),
                    _ => Some(0.),
                };
                match target {
                    Some(t) if (lo..=hi).contains(&t) => {
                        if !energised[sel] {
                            println!("energising {} (it may snap to position)", names[sel]);
                            set(&cal, sel, t);
                            energised[sel] = true;
                        } else {
                            move_to(&cal, sel, q[sel], t);
                        }
                        q[sel] = t;
                    }
                    Some(t) => println!("{t:+.1} is outside the limits [{lo:+.0}, {hi:+.0}]"),
                    None => println!("q needs an angle"),
                }
            }
            ["off", _] => match arg(1) {
                Some(d) => {
                    // The whole calibration is re-validated: the offset must
                    // keep every limit inside the servo's 0..180 deg.
                    let mut trial = cal.clone();
                    trial.joints[sel].offset_deg += d;
                    match trial.validate(&names) {
                        Ok(()) => {
                            cal = trial;
                            if energised[sel] {
                                set(&cal, sel, q[sel]);
                            }
                            println!("offset {:+.1}", cal.joints[sel].offset_deg);
                        }
                        Err(e) => println!("refused: {e}"),
                    }
                }
                None => println!("off needs degrees"),
            },
            ["dir"] => {
                if !energised[sel] {
                    println!("energise the joint first (zero)");
                    continue;
                }
                let base = q[sel];
                let t = (base + 10.).min(hi);
                println!(
                    "moving +{:.0} deg: expect {}",
                    t - base,
                    expected_motion(&names[sel])
                );
                move_to(&cal, sel, base, t);
                let ok = prompt(
                    "Did it move that way? [y = yes / f = flip direction / anything else = unsure] ",
                )
                .unwrap_or_default();
                move_to(&cal, sel, t, base);
                match ok.as_str() {
                    "y" => dir_ok[sel] = true,
                    "f" => {
                        let mut trial = cal.clone();
                        trial.joints[sel].direction = -trial.joints[sel].direction;
                        dir_ok[sel] = false;
                        match trial.validate(&names) {
                            Ok(()) => {
                                cal = trial;
                                set(&cal, sel, q[sel]);
                                println!("direction flipped; re-zero the offset and run dir again");
                            }
                            Err(e) => println!(
                                "not flipped: {e} (adjust the offset or limits first)"
                            ),
                        }
                    }
                    _ => dir_ok[sel] = false,
                }
            }
            ["sweep"] => {
                if !energised[sel] {
                    println!("energise the joint first (zero)");
                    continue;
                }
                println!(
                    "sweeping to min {lo:+.0}, max {hi:+.0}, then 0: watch for collisions; Ctrl-C relaxes"
                );
                move_to(&cal, sel, q[sel], lo);
                move_to(&cal, sel, lo, hi);
                move_to(&cal, sel, hi, 0.);
                q[sel] = 0.;
                swept[sel] = prompt("Clear of collisions over the whole range? [y/N] ")
                    .is_ok_and(|a| a == "y");
            }
            ["min", _] | ["max", _] => match arg(1) {
                Some(v) => {
                    let mut trial = cal.clone();
                    if words[0] == "min" {
                        trial.joints[sel].min_deg = v;
                    } else {
                        trial.joints[sel].max_deg = v;
                    }
                    match trial.validate(&names) {
                        Ok(()) => {
                            cal = trial;
                            swept[sel] = false;
                            println!(
                                "limits [{:+.0}, {:+.0}] (sweep again)",
                                cal.joints[sel].min_deg, cal.joints[sel].max_deg
                            );
                        }
                        Err(e) => println!("refused: {e}"),
                    }
                }
                None => println!("needs an angle"),
            },
            ["relax"] => {
                if let Ok(mut s) = shared.lock() {
                    s.pulses[sel] = None;
                }
                energised[sel] = false;
            }
            ["relax-all"] => {
                if let Ok(mut s) = shared.lock() {
                    s.pulses = [None; JOINTS];
                    s.power = false;
                }
                energised = [false; JOINTS];
            }
            ["pose", which @ ("calib" | "safe")] => {
                let target: [f64; JOINTS] = if *which == "calib" {
                    [0.; JOINTS]
                } else {
                    std::array::from_fn(|i| cal.safe_pose_deg[i])
                };
                for leg in 0..6 {
                    for i in 3 * leg..3 * leg + 3 {
                        if energised[i] {
                            move_to(&cal, i, q[i], target[i]);
                        } else {
                            set(&cal, i, target[i]);
                            energised[i] = true;
                        }
                        q[i] = target[i];
                    }
                    thread::sleep(Duration::from_millis(150));
                }
            }
            ["verify", "directions"] => {
                if dir_ok.iter().all(|d| *d) {
                    cal.verified.directions = true;
                    println!("directions verified");
                } else {
                    println!("run dir on every joint first (list shows dir-ok)");
                }
            }
            ["verify", "offsets"] => {
                if dir_ok.iter().all(|d| *d)
                    && prompt(
                        "In `pose calib`, is every coxa radial, every femur horizontal and every tibia vertical? [y/N] ",
                    )
                    .is_ok_and(|a| a == "y")
                {
                    cal.verified.offsets = true;
                    println!("offsets verified");
                } else {
                    println!("not verified");
                }
            }
            ["verify", "limits"] => {
                if swept.iter().all(|s| *s) {
                    cal.verified.limits = true;
                    println!("limits verified");
                } else {
                    println!("sweep every joint first (list shows swept)");
                }
            }
            ["save"] => match cal.validate(&names).and_then(|_| cal.save(path)) {
                Ok(()) => println!("saved {} (digest {})", path.display(), cal.digest()),
                Err(e) => println!("not saved: {e}"),
            },
            ["quit"] | ["exit"] => break,
            _ => println!("unknown command (help)"),
        }
    }
    if let Ok(mut s) = shared.lock() {
        s.pulses = [None; JOINTS];
        s.power = false;
    }
    thread::sleep(Duration::from_millis(100));
    alive.store(false, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(50));
    if jog_relax(&hwt, &guard) {
        println!("servos relaxed");
        Ok(())
    } else {
        Err("relax not confirmed: the guard relaxes the chips after exit".into())
    }
}
