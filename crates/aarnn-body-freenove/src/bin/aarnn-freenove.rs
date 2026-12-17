// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-freenove`: the real Freenove Big Hexapod as an AARNN body.
//!
//! See `docs/runbooks/freenove-hexapod-bring-up.md` before running anything
//! on the robot. Every session starts disarmed; `arm` needs a person at an
//! interactive terminal on the robot (owner decision D2) and the presence
//! code the robot beeps.
//!
//! Commands that drive servos (`run`, `calibrate jog`) take the hardware
//! lock (an `flock` on the I2C device node), handle SIGINT, SIGTERM, SIGHUP
//! and SIGQUIT by relaxing every servo and exiting, handle SIGTSTP (Ctrl-Z)
//! by relaxing without suspending, ignore SIGTTIN and SIGTTOU, and start a
//! guard process. This process sends the guard a heartbeat every 50 ms while
//! its control loop makes progress; if the heartbeat stops (SIGSTOP, a
//! wedged loop) the guard kills it, and once this process is gone without
//! confirming its relax (SIGKILL, OOM, a crash) the guard takes the lock and
//! relaxes both PWM chips itself. The guard echoes every heartbeat: a guard
//! that goes quiet (stopped, wedged) counts as lost, which e-stops the
//! robot and refuses arming.
use aarnn_body_freenove::{
    JOINTS,
    bridge::{
        BrainLink, Bridge, BridgeOptions, HardwarePort, HardwareTiming, HwCommand, HwView,
        InlineHardware, ThreadedHardware, joint_channels,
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
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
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
    /// With --mock: the simulated board's register file, shared by every
    /// process that names it (default STATE_DIR/mock-board.bin). It is also
    /// what the hardware lock locks, as /dev/i2c-1 is on the robot.
    #[arg(long)]
    mock_board: Option<PathBuf>,
    /// Tests, with --mock: while this file exists, this process's simulated
    /// servo bus NACKs every PWM-chip transaction (its guard's does not).
    #[arg(long, hide = true)]
    mock_nack_while: Option<PathBuf>,
    /// Tests, with --mock: while this file exists, `run`'s control loop
    /// blocks (a wedged loop; every other thread keeps running).
    #[arg(long, hide = true)]
    mock_wedge_while: Option<PathBuf>,
}
impl HwArgs {
    /// The bus device the hardware lock is taken on: `/dev/i2c-1`, or the
    /// simulated board's file (created at power-on state if missing).
    fn device(&self, state_dir: &Path) -> Result<PathBuf, String> {
        if !self.mock {
            if self.mock_nack_while.is_some() || self.mock_wedge_while.is_some() {
                return Err("the --mock-* test switches need --mock".into());
            }
            return Ok(control::i2c_device());
        }
        let path = self
            .mock_board
            .clone()
            .unwrap_or_else(|| state_dir.join("mock-board.bin"));
        if !path.exists() {
            mock::SimWorld::on_board_file(&path)?;
        }
        Ok(path)
    }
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
    /// Also show presence codes on this local console (a screen on the
    /// robot, e.g. /dev/tty1). They never go to stdout, stderr or the
    /// journal; without this they are only beeped.
    #[arg(long)]
    presence_console: Option<PathBuf>,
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
    /// The device the hardware lock is on (the simulated board's file with
    /// --mock).
    #[arg(long)]
    device: PathBuf,
    #[arg(long)]
    mock: bool,
    #[arg(long)]
    servo_power_gpio: Option<u8>,
    /// Kill the bridge and relax when its heartbeat is this late (ms).
    #[arg(long, default_value_t = 300)]
    stall_ms: u64,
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
        Cmd::Guard(a) => guard(a),
    };
    if let Err(e) = result {
        log_line(&format!("aarnn-freenove: {e}"));
        std::process::exit(1);
    }
}

/// The robot on `device` (from `HwArgs::device`).
fn open_robot(hw: &HwArgs, device: &Path, cfg: BoardConfig) -> Result<Box<dyn RobotHal>, String> {
    if hw.mock {
        let mut world = mock::SimWorld::on_board_file(device)?;
        world.nack_pca_while = hw.mock_nack_while.clone();
        return Ok(Box::new(mock::mock_robot_with(world, cfg).0));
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

/// Heartbeat period of a guarded process.
const HEARTBEAT: Duration = Duration::from_millis(50);
/// A running control loop that has not advanced for this long withholds the
/// heartbeat (the guard then stops the process and relaxes).
const PROGRESS_STALL: Duration = Duration::from_millis(500);
/// After its control loop ends, a process has this long to confirm its relax
/// and exit before the heartbeat stops.
const EXIT_GRACE: Duration = Duration::from_secs(10);
/// A guard that has echoed none of the heartbeats sent over this long is
/// stopped or wedged: it counts as lost.
const GUARD_SILENT: Duration = Duration::from_millis(500);
/// A signal and the quit path may both ask `jog` to relax: the later one
/// waits this long for the first one's outcome.
const JOG_RELAX_WAIT: Duration = Duration::from_secs(5);

/// Make a pipe end non-blocking: a stopped peer must never block this side.
fn set_nonblocking(fd: RawFd) -> Result<(), std::io::Error> {
    // SAFETY: fcntl(2) on a descriptor this process owns; plain integers.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The program a process runs (`/proc/PID/exe`).
fn program_of(pid: u32) -> Result<PathBuf, std::io::Error> {
    std::fs::read_link(format!("/proc/{pid}/exe"))
}
/// Is this program `aarnn-freenove` (also after it was replaced on disk)?
fn is_aarnn_program(exe: &Path) -> bool {
    let name = exe
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = name.trim_end_matches(" (deleted)");
    let ours = std::env::current_exe()
        .ok()
        .and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned()));
    name == "aarnn-freenove" || ours.is_some_and(|o| o == name)
}
/// A handle on one process that a reused PID cannot redirect (a pidfd).
struct ProcessHandle(OwnedFd);
impl ProcessHandle {
    /// Pin the process that has `pid` now.
    fn pin(pid: u32) -> Result<Self, String> {
        let p = libc::pid_t::try_from(pid).map_err(|_| format!("pid {pid}: out of range"))?;
        // SAFETY: pidfd_open(2) takes a pid and flags and returns a new
        // descriptor (or -1), which is owned from here on.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, p, 0) };
        if raw < 0 {
            return Err(format!("pid {pid}: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a fresh descriptor from pidfd_open, owned by nobody else.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(raw as RawFd) }))
    }
    /// Pin `pid`, then check it runs `aarnn-freenove`. If the PID was
    /// reused after the pin, the handle still names the old process (and
    /// signalling it fails); if before, the program check refuses.
    fn aarnn(pid: u32) -> Result<Self, String> {
        let handle = Self::pin(pid)?;
        match program_of(pid) {
            Ok(exe) if is_aarnn_program(&exe) => Ok(handle),
            Ok(exe) => Err(format!(
                "pid {pid} runs {}, not aarnn-freenove: not signalled. Stop it yourself (it may be driving the servos), or switch the servo (LOAD) battery off",
                exe.display()
            )),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => Err(format!(
                "pid {pid} holds the hardware and belongs to another user: run `sudo aarnn-freenove relax`"
            )),
            Err(e) => Err(format!("pid {pid}: cannot read its program: {e}")),
        }
    }
    fn signal(&self, signal: libc::c_int) -> Result<(), std::io::Error> {
        // SAFETY: pidfd_send_signal(2) with our pidfd, no siginfo, no flags.
        let r = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                self.0.as_raw_fd(),
                signal,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        if r == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

/// Ignore SIGTTIN and SIGTTOU: a process that owns the servos must never be
/// stopped by the terminal (a background read then fails with EIO instead).
/// The dispositions are inherited by the guard and other children.
fn ignore_background_tty_signals() {
    // SAFETY: setting a signal disposition to SIG_IGN has no handler to run
    // and no memory effects; it only changes how the kernel treats these
    // two signals for this process.
    unsafe {
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
    }
}

fn send_signal(pid: u32, signal: libc::c_int) -> Result<(), std::io::Error> {
    let pid = libc::pid_t::try_from(pid).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    // SAFETY: kill(2) takes plain integers and has no memory effects.
    if unsafe { libc::kill(pid, signal) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
fn process_alive(pid: u32) -> bool {
    match send_signal(pid, 0) {
        Ok(()) => true,
        Err(e) => e.raw_os_error() == Some(libc::EPERM),
    }
}

/// The guard process of a command that drives servos, and the heartbeat
/// this process sends it. The guard ignores terminal and stop signals and
/// relaxes both PWM chips when the heartbeat stops or the pipe closes
/// without `clean`. This side watches the guard in turn: `alive` turns false
/// when it exits, the pipe breaks, or it echoes no heartbeat for
/// `GUARD_SILENT` (stopped or wedged). Both pipe ends are non-blocking.
struct Guard {
    child: Arc<Mutex<Child>>,
    alive: Arc<AtomicBool>,
    clean: Arc<AtomicBool>,
    /// Control frames so far (the run loop or the jog's command thread).
    progress: Arc<AtomicU64>,
    /// While set, the heartbeat needs `progress` to advance.
    gated: Arc<AtomicBool>,
    /// The heartbeat stops after this instant (an exit that hangs).
    deadline: Arc<Mutex<Option<Instant>>>,
    thread: Option<thread::JoinHandle<()>>,
}
fn spawn_guard(device: &Path, hw: &HwArgs, stall_ms: u64) -> Result<Guard, String> {
    use std::os::unix::process::CommandExt;
    let exe = std::env::current_exe().map_err(|e| format!("guard: {e}"))?;
    let mut cmd = Command::new(exe);
    cmd.arg("guard")
        .arg("--device")
        .arg(device)
        .arg("--stall-ms")
        .arg(stall_ms.to_string());
    if hw.mock {
        cmd.arg("--mock");
    }
    if let Some(n) = hw.servo_power_gpio {
        cmd.arg("--servo-power-gpio").arg(n.to_string());
    }
    // Its own process group: a terminal's SIGINT/SIGHUP/SIGTSTP to the
    // foreground job does not reach it (it ignores them anyway).
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("guard: {e}"))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().ok_or("guard: no stdout")?;
    // The guard's echoes: milliseconds since `t0` of the last one heard.
    let t0 = Instant::now();
    let echo_ms = Arc::new(AtomicU64::new(0));
    let (tx, rx) = mpsc::channel();
    {
        let echo_ms = echo_ms.clone();
        thread::spawn(move || {
            let mut out = std::io::BufReader::new(stdout);
            let mut line = String::new();
            let _ = out.read_line(&mut line);
            let _ = tx.send(line);
            let mut buf = [0u8; 64];
            loop {
                match out.read(&mut buf) {
                    Ok(0) => return,
                    Ok(_) => echo_ms.store(t0.elapsed().as_millis() as u64, Ordering::SeqCst),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return,
                }
            }
        });
    }
    match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(line) if line.trim() == "guard ready" => {}
        other => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("the guard process did not start: {other:?}"));
        }
    }
    let Some(mut stdin) = stdin else {
        return Err("guard: no stdin".into());
    };
    // A stopped guard stops reading: the heartbeat must never block on it.
    set_nonblocking(stdin.as_raw_fd()).map_err(|e| format!("guard: {e}"))?;
    let pid = child.id();
    log_line(&json!({"guard": "started", "pid": pid, "stall_ms": stall_ms}).to_string());
    let child = Arc::new(Mutex::new(child));
    let alive = Arc::new(AtomicBool::new(true));
    let clean = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(AtomicU64::new(0));
    let gated = Arc::new(AtomicBool::new(false));
    let deadline: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
    let thread = {
        let (child, alive, clean, progress, gated, deadline) = (
            child.clone(),
            alive.clone(),
            clean.clone(),
            progress.clone(),
            gated.clone(),
            deadline.clone(),
        );
        thread::spawn(move || {
            let mut last = (progress.load(Ordering::Relaxed), Instant::now());
            let mut withheld = false;
            // Beats sent without a break since then (a withheld beat is not
            // echoed, so silence only counts while we are sending).
            let mut sending_since: Option<Instant> = None;
            let mut silent_reported = false;
            loop {
                if clean.load(Ordering::SeqCst) {
                    if !matches!(stdin.write(b"C"), Ok(1)) {
                        log_line(
                            &json!({"guard": "clean marker not delivered", "next": "the guard relaxes the chips again after this process exits"})
                                .to_string(),
                        );
                    }
                    return;
                }
                let exited = child
                    .lock()
                    .map_or(true, |mut c| !matches!(c.try_wait(), Ok(None)));
                if exited {
                    alive.store(false, Ordering::SeqCst);
                    log_line(&json!({"guard": "exited", "pid": pid}).to_string());
                    return;
                }
                let p = progress.load(Ordering::Relaxed);
                if p != last.0 {
                    last = (p, Instant::now());
                }
                let stalled = gated.load(Ordering::SeqCst) && last.1.elapsed() > PROGRESS_STALL;
                let late = deadline
                    .lock()
                    .ok()
                    .and_then(|d| *d)
                    .is_some_and(|d| Instant::now() > d);
                if stalled || late {
                    sending_since = None;
                    if !withheld {
                        withheld = true;
                        log_line(
                            &json!({"guard": "heartbeat withheld", "reason": if stalled { "the control loop stalled" } else { "the exit took too long" }, "next": "the guard stops this process and relaxes the servos"})
                                .to_string(),
                        );
                    }
                } else {
                    match stdin.write(b".") {
                        Ok(_) => {}
                        // A full pipe: the guard is not reading (the echo
                        // check below notices).
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(_) => {
                            alive.store(false, Ordering::SeqCst);
                            log_line(&json!({"guard": "pipe broken", "pid": pid}).to_string());
                            return;
                        }
                    }
                    let since = *sending_since.get_or_insert_with(Instant::now);
                    let heard = t0 + Duration::from_millis(echo_ms.load(Ordering::SeqCst));
                    let quiet = Instant::now().saturating_duration_since(heard.max(since));
                    if quiet > GUARD_SILENT && !silent_reported {
                        silent_reported = true;
                        alive.store(false, Ordering::SeqCst);
                        log_line(
                            &json!({"guard": "silent", "pid": pid, "ms": quiet.as_millis() as u64, "reason": "it echoes no heartbeat: stopped or wedged", "action": "e-stop; arming refused until restart"})
                                .to_string(),
                        );
                    }
                }
                thread::sleep(HEARTBEAT);
            }
        })
    };
    Ok(Guard {
        child,
        alive,
        clean,
        progress,
        gated,
        deadline,
        thread: Some(thread),
    })
}
impl Guard {
    /// The heartbeat now needs the control loop to make progress.
    fn running(&self) {
        self.gated.store(true, Ordering::SeqCst);
    }
    /// The control loop ended: the heartbeat no longer needs progress, but
    /// stops if this process has not confirmed its relax within the grace.
    fn stopping(&self) {
        self.gated.store(false, Ordering::SeqCst);
        if let Ok(mut d) = self.deadline.lock() {
            *d = Some(Instant::now() + EXIT_GRACE);
        }
    }
    /// Our own relax was confirmed: the guard exits without touching the bus.
    fn clean(mut self) {
        self.clean.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            if let Ok(mut c) = self.child.lock()
                && let Ok(Some(_)) = c.try_wait()
            {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[derive(Debug)]
enum FromParent {
    Beat,
    Clean,
    Closed,
}

/// The guard's log: lines go to stderr from their own thread, so a stalled
/// journal or terminal never delays a relax. A full queue drops the line.
struct GuardLog {
    tx: Option<mpsc::SyncSender<String>>,
    done: mpsc::Receiver<()>,
}
impl GuardLog {
    fn start() -> Self {
        let (tx, rx) = mpsc::sync_channel::<String>(64);
        let (done_tx, done) = mpsc::channel();
        thread::spawn(move || {
            for line in rx {
                log_line(&line);
            }
            let _ = done_tx.send(());
        });
        Self { tx: Some(tx), done }
    }
    fn line(&self, v: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(v.to_string());
        }
    }
    /// Write out what is queued (bounded: the guard exits regardless).
    fn finish(mut self) {
        self.tx = None;
        let _ = self.done.recv_timeout(Duration::from_secs(2));
    }
}

fn guard(a: GuardArgs) -> Result<(), String> {
    let log = GuardLog::start();
    let out = guard_watch(&a, &log);
    log.finish();
    out
}

fn guard_watch(a: &GuardArgs, log: &GuardLog) -> Result<(), String> {
    use tokio::signal::unix::{SignalKind, signal};
    ignore_background_tty_signals();
    // Registering a handler replaces the default terminating or stopping
    // action; the streams are never polled, so the signals are absorbed.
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
                SignalKind::from_raw(libc::SIGTSTP),
            ]
            .into_iter()
            .map(signal)
            .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| format!("guard signals: {e}"))?;
    let parent = std::os::unix::process::parent_id();
    // Pinned now, so a stall can only ever kill this bridge.
    let parent_handle = ProcessHandle::pin(parent);
    {
        let mut out = std::io::stdout().lock();
        writeln!(out, "guard ready").map_err(|e| e.to_string())?;
        out.flush().map_err(|e| e.to_string())?;
    }
    // Echoes never block (a stopped bridge stops reading them).
    let _ = set_nonblocking(1);
    let echo = || {
        // SAFETY: write(2) of one byte from a static buffer to stdout.
        let _ = unsafe { libc::write(1, b".".as_ptr().cast(), 1) };
    };
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 64];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    for &b in &buf[..n] {
                        let ev = if b == b'C' {
                            FromParent::Clean
                        } else {
                            FromParent::Beat
                        };
                        if tx.send(ev).is_err() {
                            return;
                        }
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(FromParent::Closed);
    });
    let stall = Duration::from_millis(a.stall_ms);
    let reason = loop {
        match rx.recv_timeout(stall) {
            Ok(FromParent::Beat) => echo(),
            Ok(FromParent::Clean) => return Ok(()),
            Ok(FromParent::Closed) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                break "the bridge ended without confirming its relax".to_string();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Stopped (SIGSTOP, a debugger) or wedged: it must never
                // resume driving servos, so it is killed before the relax,
                // through the handle pinned at start (never a reused PID).
                let killed = match &parent_handle {
                    Ok(h) => h.signal(libc::SIGKILL).is_ok(),
                    Err(_) => {
                        std::os::unix::process::parent_id() == parent
                            && send_signal(parent, libc::SIGKILL).is_ok()
                    }
                };
                break format!(
                    "no heartbeat from the bridge (pid {parent}) for {} ms: it is stopped or wedged{}",
                    a.stall_ms,
                    if killed { "; killed it" } else { "" }
                );
            }
        }
    };
    log.line(json!({"guard": reason, "action": "relaxing the PWM chips"}));
    guard_take_and_relax(a, parent, log)
}

/// Take the hardware lock (the kernel releases it with the dead bridge) and
/// relax. Never gives up silently: while the lock stays held (a bus call
/// stuck in the kernel keeps the dying process and its lock) it cuts servo
/// power if a verified line is configured and says so loudly every 10 s.
/// It stands down only for a new holder that runs `aarnn-freenove` (every
/// one relaxes every servo when it starts); any other holder of the lock
/// (the lock is advisory) is waited out like a stuck one.
fn guard_take_and_relax(a: &GuardArgs, parent: u32, log: &GuardLog) -> Result<(), String> {
    let start = Instant::now();
    let mut warned: Option<Instant> = None;
    loop {
        let holder = match control::try_lock_hardware(&a.device) {
            Ok(LockAttempt::Acquired(_lock)) => return guard_relax(a, log),
            Ok(LockAttempt::Held { pid }) => pid,
            Err(e) => {
                if warned.is_none_or(|w| w.elapsed() >= Duration::from_secs(10)) {
                    log.line(json!({"guard": "cannot take the hardware lock", "reason": e}));
                    warned = Some(Instant::now());
                }
                None
            }
        };
        let program = holder.map(|p| program_of(p).map_err(|e| e.to_string()));
        if let Some(p) = holder
            && p != parent
            && !process_alive(parent)
            && program
                .as_ref()
                .is_some_and(|e| e.as_ref().is_ok_and(|e| is_aarnn_program(e)))
        {
            log.line(json!({"guard": "the hardware now belongs to another aarnn-freenove process, which relaxes every servo when it starts", "pid": p}));
            return Ok(());
        }
        if start.elapsed() >= Duration::from_secs(5)
            && warned.is_none_or(|w| w.elapsed() >= Duration::from_secs(10))
        {
            let power = guard_cut_power(a);
            log.line(json!({
                "guard": "SERVOS NOT RELAXED YET: the hardware lock is still held",
                "holder": holder,
                "holder_program": program.map(|p| p.map_or_else(|e| e, |e| e.display().to_string())),
                "servo_power": power,
                "do": "switch the servo (LOAD) battery off",
            }));
            warned = Some(Instant::now());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn guard_cut_power(a: &GuardArgs) -> String {
    match a.servo_power_gpio {
        None => "no servo-power line configured".into(),
        Some(n) if a.mock => format!("simulated: GPIO {n} would be driven off"),
        #[cfg(feature = "rpi")]
        Some(n) => match aarnn_body_freenove::rpi::cut_servo_power(n) {
            Ok(()) => format!("GPIO {n} driven off"),
            Err(e) => format!("GPIO {n} NOT driven off: {e}"),
        },
        #[cfg(not(feature = "rpi"))]
        Some(n) => format!("GPIO {n}: built without the `rpi` feature"),
    }
}

/// With the lock held: relax both chips, retrying until confirmed (it does
/// not exit with the servos possibly driven).
fn guard_relax(a: &GuardArgs, log: &GuardLog) -> Result<(), String> {
    let mut warned: Option<Instant> = None;
    loop {
        let results: Vec<(u8, Result<(), String>)> = if a.mock {
            match mock::SimWorld::on_board_file(&a.device) {
                Ok(world) => {
                    let (mut hal, _) = mock::mock_robot_with(world, BoardConfig::from_map(map()));
                    hal.chips()
                        .into_iter()
                        .map(|c| (c, hal.relax_chip(c)))
                        .collect()
                }
                Err(e) => vec![(0, Err(e))],
            }
        } else {
            #[cfg(feature = "rpi")]
            {
                aarnn_body_freenove::rpi::last_resort_relax(
                    a.servo_power_gpio,
                    Duration::from_secs(3),
                )
            }
            #[cfg(not(feature = "rpi"))]
            {
                vec![(0, Err("built without the `rpi` feature".to_string()))]
            }
        };
        let ok = results.iter().all(|(_, r)| r.is_ok());
        if ok || warned.is_none_or(|w| w.elapsed() >= Duration::from_secs(10)) {
            log.line(json!({
                "guard": if ok { "relaxed" } else { "RELAX NOT CONFIRMED: retrying; switch the servo (LOAD) battery off" },
                "mock": a.mock,
                "chips": results
                    .iter()
                    .map(|(c, r)| json!({"address": format!("0x{c:02x}"), "error": r.as_ref().err()}))
                    .collect::<Vec<_>>(),
                "servo_power": if ok { None } else { Some(guard_cut_power(a)) },
            }));
            warned = Some(Instant::now());
        }
        if ok {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(200));
    }
}

/// `relax`: with the hardware free, relax it directly. With a holder, stop
/// it first: the bridge of this state directory gets an e-stop over its
/// socket (it stays up, disarmed); any other `aarnn-freenove` holder
/// (`calibrate jog`, another user's bridge) gets SIGTERM through a pidfd
/// (never a reused PID), which every servo-driving command handles by
/// relaxing and exiting, and then the hardware is relaxed here. A holder
/// that is not `aarnn-freenove` is never signalled.
fn relax_cmd(state_dir: &Path, hw: &HwArgs) -> Result<(), String> {
    control::ensure_state_dir(state_dir)?;
    let device = hw.device(state_dir)?;
    let socket = state_dir.join(control::SOCKET_NAME);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut signalled: Option<u32> = None;
    loop {
        match control::try_lock_hardware(&device)? {
            LockAttempt::Acquired(lock) => {
                let mut h = open_robot(hw, &device, BoardConfig::from_map(map()))?;
                // No init: relax first, whatever state the chips are in.
                let until = Instant::now() + Duration::from_secs(3);
                let mut relaxed = h.relax_all();
                while relaxed.is_err() && Instant::now() < until {
                    thread::sleep(Duration::from_millis(20));
                    relaxed = h.relax_all();
                }
                let _ = h.set_servo_power(false);
                drop(h);
                drop(lock);
                relaxed?;
                println!("all servo outputs off");
                return Ok(());
            }
            LockAttempt::Held { pid } => {
                if signalled.is_none() {
                    let ours = control::call(&socket, &json!({"cmd": "status"}))
                        .ok()
                        .and_then(|v| v["pid"].as_u64())
                        .is_some_and(|p| pid.is_none_or(|h| u64::from(h) == p));
                    if ours && let Ok(v) = control::call(&socket, &json!({"cmd": "estop"})) {
                        println!(
                            "a bridge holds the hardware ({}): sent it an e-stop\n{}",
                            pid.map_or("pid unknown".into(), |p| format!("pid {p}")),
                            serde_json::to_string_pretty(&v).unwrap_or_default()
                        );
                        return Ok(());
                    }
                    if let Some(p) = pid {
                        match ProcessHandle::aarnn(p).map(|h| h.signal(libc::SIGTERM)) {
                            Ok(Ok(())) => {
                                println!(
                                    "pid {p} holds the hardware: sent it SIGTERM (it relaxes and exits)"
                                );
                                signalled = Some(p);
                            }
                            Ok(Err(e)) if e.raw_os_error() == Some(libc::EPERM) => {
                                return Err(format!(
                                    "pid {p} holds the hardware and belongs to another user: run `sudo aarnn-freenove relax`"
                                ));
                            }
                            // It exited meanwhile (or the lock outlived the
                            // PID it names): try the lock again until the
                            // deadline.
                            Ok(Err(_)) => {}
                            Err(_) if !process_alive(p) => {}
                            Err(e) => return Err(e),
                        }
                    }
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "the hardware lock on {} is still held ({}): switch the servo battery off",
                        device.display(),
                        pid.map_or("pid unknown".into(), |p| format!("pid {p}")),
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
        }
    }
}

/// SIGINT, SIGTERM, SIGHUP and SIGQUIT run `stop` once, on the first;
/// SIGTSTP (Ctrl-Z) runs `pause` each time and does not suspend the process.
/// Registering replaces each signal's default action for the rest of the
/// process's life. SIGTTIN and SIGTTOU are ignored.
fn on_signals(
    rt: &tokio::runtime::Runtime,
    stop: impl FnOnce(&'static str) + Send + 'static,
    mut pause: impl FnMut() + Send + 'static,
) {
    use tokio::signal::unix::{Signal, SignalKind, signal};
    ignore_background_tty_signals();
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
    let mut tstp = open(SignalKind::from_raw(libc::SIGTSTP), "SIGTSTP");
    async fn recv(s: &mut Option<Signal>) {
        match s {
            Some(s) => {
                s.recv().await;
            }
            None => std::future::pending::<()>().await,
        }
    }
    rt.spawn(async move {
        loop {
            recv(&mut tstp).await;
            pause();
        }
    });
    rt.spawn(async move {
        let name = tokio::select! {
            _ = recv(&mut int) => "SIGINT",
            _ = recv(&mut term) => "SIGTERM",
            _ = recv(&mut hup) => "SIGHUP",
            _ = recv(&mut quit) => "SIGQUIT",
        };
        stop(name);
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
    // One owner of the hardware, whichever user runs it: a second bridge, a
    // manual or `sudo` run next to the service, `relax` or a calibration
    // tool stops here, before any bus access.
    let device = a.hw.device(state_dir)?;
    let _lock = control::lock_hardware(&device)?;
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
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    let out = run_session(
        state_dir, &device, a, &rt, model, cal, safety, stand, binding,
    );
    // Never wait for runtime tasks on the way out (on any path): a task
    // blocked on the terminal would keep this process, and its lock, alive.
    rt.shutdown_background();
    out
}

#[allow(clippy::too_many_arguments)]
fn run_session(
    state_dir: &Path,
    device: &Path,
    a: RunArgs,
    rt: &tokio::runtime::Runtime,
    model: Model,
    cal: Calibration,
    safety: SafetyConfig,
    stand: bool,
    binding: Option<Binding>,
) -> Result<(), String> {
    // Signals, the control socket and the console come up first, so a
    // signal during hardware init is still an orderly stop.
    let stop = Arc::new(AtomicBool::new(false));
    let estop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::sync_channel::<ControlMsg>(16);
    let socket = state_dir.join(control::SOCKET_NAME);
    {
        let stop = stop.clone();
        let estop = estop.clone();
        on_signals(
            rt,
            move |name| {
                log_line(&json!({"signal": name, "action": "e-stop and relax"}).to_string());
                stop.store(true, Ordering::SeqCst);
            },
            move || {
                log_line(
                    &json!({"signal": "SIGTSTP", "action": "e-stop (relaxed); the bridge does not suspend while it owns the servos: q or Ctrl-C to quit"})
                        .to_string(),
                );
                estop.store(true, Ordering::SeqCst);
            },
        );
    }
    let stall_ms = (1.5 * safety.watchdog_ms).max(300.).round() as u64;
    let guard = spawn_guard(device, &a.hw, stall_ms)?;
    if std::io::stdin().is_terminal() {
        // A plain thread, not a runtime task: it may stay blocked on the
        // terminal and must never hold up the exit.
        let (tx, stop, estop) = (tx.clone(), stop.clone(), estop.clone());
        thread::spawn(move || {
            log_line("console: Enter = E-STOP, q = disarm and quit");
            let stdin = std::io::stdin();
            loop {
                let mut line = String::new();
                // EOF (a closed terminal) or EIO (a background job) ends the
                // console, not the run: SIGHUP is the stop.
                if !matches!(stdin.lock().read_line(&mut line), Ok(n) if n > 0) {
                    break;
                }
                if line.trim() != "q" {
                    estop.store(true, Ordering::SeqCst);
                    log_line("E-STOP requested");
                    continue;
                }
                let (reply, mut rx) = tokio::sync::oneshot::channel();
                let _ = tx.try_send(ControlMsg {
                    request: control::ControlRequest::safety(Request::Disarm),
                    reply,
                });
                let until = Instant::now() + Duration::from_secs(2);
                while Instant::now() < until {
                    if let Ok(v) = rx.try_recv() {
                        log_line(&v.map_or_else(|e| e, |v| v.to_string()));
                        break;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
                thread::sleep(Duration::from_secs_f64(3.5));
                stop.store(true, Ordering::SeqCst);
                break;
            }
        });
    }
    let served = {
        let (tx, stop, estop) = (tx.clone(), stop.clone(), estop.clone());
        rt.spawn(async move {
            let out = control::serve(socket, tx, stop.clone(), estop).await;
            if let Err(e) = &out {
                // No control socket = no way to disarm or e-stop from the
                // robot's shell: do not keep running.
                log_line(&json!({"control_socket": "failed", "reason": e}).to_string());
                stop.store(true, Ordering::SeqCst);
            }
            out
        })
    };
    drop(tx);

    let hw = match start_hardware(&a.hw, device, &cal, safety.watchdog_ms) {
        Ok(v) => v,
        Err(e) => {
            stop.store(true, Ordering::SeqCst);
            let _ = rt.block_on(served);
            // The guard is not told `clean`: it relaxes once we are gone.
            return Err(e);
        }
    };
    let (hw, epoch) = hw;
    let hw = RunPort {
        hw,
        wedge_while: a.hw.mock_wedge_while.clone(),
    };
    let link_model = model.clone();
    let make_link = binding.clone().map(|b| {
        move || -> Result<Box<dyn BrainLink>, String> {
            Client::start(link_model.clone(), b.clone()).map(|c| Box::new(c) as Box<dyn BrainLink>)
        }
    });
    let mut make_link: Option<control::LinkFactory> =
        make_link.map(|f| Box::new(f) as control::LinkFactory);
    // A failure from here on drops the hardware thread (which relaxes every
    // chip) and leaves the guard unconfirmed (it relaxes again after exit).
    let link = match make_link.as_mut() {
        Some(f) => Some(f()?),
        None => None,
    };
    let watchdog_ms = safety.watchdog_ms;
    let (presence_failures, presence_locked_for_s) = control::load_presence(state_dir);
    let opts = BridgeOptions {
        safety,
        camera: a.hw.camera,
        trace_every: a.trace_every,
        stand_accepted: stand,
        presence_failures,
        presence_locked_for_s,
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
        guard_alive: Some(guard.alive.clone()),
        progress: Some(guard.progress.clone()),
        presence_console: a.presence_console.clone(),
    };
    guard.running();
    let result = control::run_realtime(&mut bridge, epoch, rx, settings);
    guard.stopping();
    stop.store(true, Ordering::SeqCst);
    let recorded = bridge.finish_recording();
    // Stop the hardware thread: it relaxes every chip and reports whether
    // each confirmed. Only a confirmed relax releases the guard.
    let relaxed = bridge.hardware().hw.shutdown();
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
    match recorded {
        Ok(Some((rows, dropped))) => {
            log_line(&json!({"recording_rows": rows, "dropped": dropped}).to_string())
        }
        Ok(None) => {}
        Err(e) => log_line(&json!({"recording": "not finished", "reason": e}).to_string()),
    }
    match rt.block_on(served) {
        Ok(Err(e)) => log_line(&format!("control socket: {e}")),
        Err(_) => log_line("control socket task failed"),
        _ => {}
    }
    result.and(relaxed)
}

/// The run loop's hardware port. With `--mock-wedge-while` (tests) a view
/// blocks while that file exists: the control loop wedges, every other
/// thread (the hardware thread, the heartbeat) keeps running.
struct RunPort {
    hw: ThreadedHardware,
    wedge_while: Option<PathBuf>,
}
impl HardwarePort for RunPort {
    fn view(&mut self, now: f64) -> HwView {
        while self.wedge_while.as_ref().is_some_and(|p| p.exists()) {
            thread::sleep(Duration::from_millis(5));
        }
        self.hw.view(now)
    }
    fn command(&mut self, cmd: HwCommand) {
        self.hw.command(cmd);
    }
}

/// Open the robot and start its hardware thread (which relaxes every servo
/// during init).
fn start_hardware(
    hw: &HwArgs,
    device: &Path,
    cal: &Calibration,
    watchdog_ms: f64,
) -> Result<(ThreadedHardware, Instant), String> {
    let hal = open_robot(hw, device, BoardConfig::from_calibration(map(), cal))?;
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
                // The simulated person at the robot hears the presence code.
                let code = match a.arm {
                    Some(m) if !a.shadow => {
                        println!("{:?}", bridge.presence_challenge(m.into(), now));
                        bridge.presence_code().map(str::to_string)
                    }
                    _ => None,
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
    // Presence factor: the robot beeps a one-time code (and shows it on its
    // local console, if one is configured); the socket never carries it.
    let v = control::call(&socket, &json!({"cmd": "presence", "mode": mode}))?;
    println!("{}", v["message"].as_str().unwrap_or_default());
    let code = prompt("Presence code (the digits the robot beeped): ")?;
    let request = json!({"cmd": "arm", "mode": mode, "confirm": typed, "presence": code});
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
            let device = hw.device(state_dir)?;
            let _lock = control::lock_hardware(&device)?;
            calibrate_imu(&path, &model, &hw, &device)
        }
        CalCmd::Battery { hw, load_v, pi_v } => {
            let device = hw.device(state_dir)?;
            let _lock = control::lock_hardware(&device)?;
            calibrate_battery(&path, &model, &hw, &device, load_v, pi_v)
        }
        CalCmd::Jog(hw) => {
            let device = hw.device(state_dir)?;
            let _lock = control::lock_hardware(&device)?;
            jog(&device, &path, &model, &hw)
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

fn calibrate_imu(path: &Path, model: &Model, hw: &HwArgs, device: &Path) -> Result<(), String> {
    let mut cal = load_calibration(path, model)?;
    let mut hal = open_robot(hw, device, BoardConfig::from_calibration(map(), &cal))?;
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
    device: &Path,
    load_v: f64,
    pi_v: f64,
) -> Result<(), String> {
    let mut cal = load_calibration(path, model)?;
    let mut hal = open_robot(hw, device, BoardConfig::from_calibration(map(), &cal))?;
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

/// The jog's hardware thread and guard, and the outcome of its one relax.
/// A signal and the quit path may both ask to relax. The first caller stops
/// the hardware thread (which relaxes every chip) and, only when that relax
/// is confirmed, releases the guard. A later caller waits for that outcome
/// (up to `JOG_RELAX_WAIT`) and never releases the guard itself, so an
/// unconfirmed relax always leaves the guard to relax after exit.
struct JogRelax {
    hwt: Mutex<Option<ThreadedHardware>>,
    guard: Mutex<Option<Guard>>,
    outcome: Mutex<Option<bool>>,
    decided: Condvar,
}
impl JogRelax {
    fn guard_stopping(&self) {
        if let Ok(g) = self.guard.lock()
            && let Some(g) = g.as_ref()
        {
            g.stopping();
        }
    }
    /// True only when every chip confirmed its relax.
    fn relax(&self) -> bool {
        let taken = self.hwt.lock().ok().and_then(|mut h| h.take());
        let Some(mut hw) = taken else {
            return self.wait_outcome();
        };
        let ok = match hw.shutdown() {
            Ok(()) => {
                if let Some(g) = self.guard.lock().ok().and_then(|mut g| g.take()) {
                    g.clean();
                }
                true
            }
            Err(e) => {
                log_line(&format!(
                    "relax not confirmed ({e}): the guard relaxes the chips after exit"
                ));
                false
            }
        };
        if let Ok(mut o) = self.outcome.lock() {
            *o = Some(ok);
        }
        self.decided.notify_all();
        ok
    }
    fn wait_outcome(&self) -> bool {
        let deadline = Instant::now() + JOG_RELAX_WAIT;
        let Ok(mut o) = self.outcome.lock() else {
            return false;
        };
        loop {
            if let Some(ok) = *o {
                return ok;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            o = match self.decided.wait_timeout(o, left) {
                Ok((o, _)) => o,
                Err(_) => return false,
            };
        }
    }
}

fn jog(device: &Path, path: &Path, model: &Model, hw: &HwArgs) -> Result<(), String> {
    // The simulated robot also takes scripted input (tests).
    if !std::io::stdin().is_terminal() && !hw.mock {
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
    let safety = SafetyConfig::default();
    let stall_ms = (1.5 * safety.watchdog_ms).max(300.).round() as u64;
    let g = spawn_guard(device, hw, stall_ms)?;
    let (guard_alive, progress) = (g.alive.clone(), g.progress.clone());
    let hal = open_robot(hw, device, BoardConfig::from_calibration(map(), &cal))?;
    let epoch = Instant::now();
    let owner = Arc::new(JogRelax {
        hwt: Mutex::new(Some(ThreadedHardware::start(
            hal,
            joint_channels(&cal),
            HardwareTiming::new(safety.watchdog_ms),
            epoch,
        )?)),
        guard: Mutex::new(Some(g)),
        outcome: Mutex::new(None),
        decided: Condvar::new(),
    });
    thread::sleep(Duration::from_millis(700));
    let view = owner
        .hwt
        .lock()
        .map_err(|_| "lock")?
        .as_mut()
        .map(|h| h.view(0.))
        .unwrap_or_default();
    match view.battery {
        Some((_, b)) if b.load_v >= safety.arm_min_v => println!("load battery {:.2} V", b.load_v),
        other => {
            owner.relax();
            return Err(format!("battery too low or unread: {other:?}"));
        }
    }
    let shared = Arc::new(Mutex::new(JogShared {
        pulses: [None; JOINTS],
        power: false,
    }));
    let alive = Arc::new(AtomicBool::new(true));
    // Re-posts the jog command every 20 ms (if this process stalls, the
    // hardware watchdog relaxes everything within 200 ms) and is the
    // progress the guard heartbeat follows. Without a live guard nothing is
    // driven.
    {
        let (owner, shared, alive, guard_alive, progress) = (
            owner.clone(),
            shared.clone(),
            alive.clone(),
            guard_alive.clone(),
            progress.clone(),
        );
        thread::spawn(move || {
            let mut seq = 0;
            while alive.load(Ordering::Relaxed) {
                seq += 1;
                progress.fetch_add(1, Ordering::Relaxed);
                let (pulses, power) = match shared.lock() {
                    Ok(mut s) => {
                        if !guard_alive.load(Ordering::SeqCst) {
                            s.pulses = [None; JOINTS];
                            s.power = false;
                        }
                        (s.pulses, s.power)
                    }
                    Err(_) => break,
                };
                if let Ok(mut h) = owner.hwt.lock()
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
    // SIGINT, SIGTERM (`relax` from another shell), SIGHUP (the SSH session
    // or terminal went away) and SIGQUIT: relax at once, confirm, then exit.
    // SIGTSTP (Ctrl-Z): relax everything and carry on (no suspend).
    let paused = Arc::new(AtomicBool::new(false));
    {
        let (owner, shared, alive) = (owner.clone(), shared.clone(), alive.clone());
        let (shared2, paused2) = (shared.clone(), paused.clone());
        on_signals(
            &rt,
            move |name| {
                log_line(&format!("{name}: relaxing every servo"));
                if let Ok(mut s) = shared.lock() {
                    s.pulses = [None; JOINTS];
                    s.power = false;
                }
                owner.guard_stopping();
                alive.store(false, Ordering::Relaxed);
                let ok = owner.relax();
                log_line(&format!(
                    "{name}: servos {}",
                    if ok {
                        "relaxed"
                    } else {
                        "NOT confirmed relaxed (guard takes over)"
                    }
                ));
                std::process::exit(130);
            },
            move || {
                if let Ok(mut s) = shared2.lock() {
                    s.pulses = [None; JOINTS];
                    s.power = false;
                }
                paused2.store(true, Ordering::SeqCst);
                log_line(
                    "SIGTSTP (Ctrl-Z): every servo relaxed; jog does not suspend (quit to leave)",
                );
            },
        );
    }
    thread::spawn(move || rt.block_on(std::future::pending::<()>()));
    if let Ok(g) = owner.guard.lock()
        && let Some(g) = g.as_ref()
    {
        g.running();
    }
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
        if paused.swap(false, Ordering::SeqCst) {
            energised = [false; JOINTS];
            println!("(every servo was relaxed by Ctrl-Z: re-energise with zero or q)");
        }
        if !guard_alive.load(Ordering::SeqCst) {
            println!("the guard process is gone: every servo is relaxed; quit and start jog again");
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
    owner.guard_stopping();
    alive.store(false, Ordering::Relaxed);
    thread::sleep(Duration::from_millis(50));
    if owner.relax() {
        println!("servos relaxed");
        Ok(())
    } else {
        Err("relax not confirmed: the guard relaxes the chips after exit".into())
    }
}
