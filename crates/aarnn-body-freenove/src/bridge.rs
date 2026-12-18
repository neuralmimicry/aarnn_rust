// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The control loop and the hardware thread.
//!
//! Two threads, neither on the async runtime:
//!
//! - the **control loop** (`Bridge::tick`, every 2 ms engine frame) builds
//!   the 38 sensory values, exchanges one frame with the brain through the
//!   non-blocking AER1 reference client, decodes the outputs with the shared
//!   motor decoder (`Actuation`, as in the MuJoCo and Webots adapters),
//!   passes them through the safety supervisor, converts the result to servo
//!   pulses, advances the efference copy and posts the command;
//! - the **hardware thread** (`HardwareLoop`, ~200 Hz) owns the I2C bus and
//!   GPIO: it reads the IMU every cycle and the batteries twice a second,
//!   writes servo pulses at the 50 Hz PWM rate, and runs its own watchdog.
//!   If the control loop stops posting commands for longer than the
//!   watchdog, the hardware thread relaxes every servo and latches until an
//!   operator reset, whatever the rest of the process is doing.
//!
//! The two meet in a one-slot mailbox (newest command wins) and a snapshot
//! of the latest readings, so neither ever waits for the other.
use crate::{
    FRAME_S, JOINTS,
    calibration::Calibration,
    contract::ChannelInfo,
    hal::{BatterySample, ImuSample, RobotHal, ServoOut},
    hardware::map,
    kinematics,
    record::{QPOS_LAYOUT, Recorder, ReplyRecord, Row},
    safety::{Decision, Event, Frame, Mode, Request, SafetyConfig, State, Supervisor, Trigger},
    sensors::{
        Attitude, BodyImu, EnergyMap, Readings, SensorPipeline, kinematic_contacts, to_body,
    },
    servo_model::ServoEstimate,
};
use aarnn_embodiment::{
    actuation::Actuation,
    aer::{Capture, Client, Model, Reply, Status},
};
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Height of the twin's chassis at spawn (MJCF `chassis` body), used for the
/// replay pose whenever the real height cannot be estimated.
pub const TWIN_SPAWN_Z_M: f64 = 0.13;

/// The engine side of the bridge.
pub trait BrainLink: Send {
    fn submit(&mut self, capture: Capture) -> bool;
    fn receive(&mut self) -> Option<Reply>;
    fn status(&self) -> Status;
}
impl BrainLink for Client {
    fn submit(&mut self, capture: Capture) -> bool {
        Client::submit(self, capture)
    }
    fn receive(&mut self) -> Option<Reply> {
        Client::receive(self)
    }
    fn status(&self) -> Status {
        Client::status(self)
    }
}

/// The control loop's command to the hardware thread.
#[derive(Debug, Clone, PartialEq)]
pub struct HwCommand {
    pub seq: u64,
    /// Time the control loop issued it (s since the bridge epoch).
    pub issued_s: f64,
    /// Pulse per joint (output order); `None` = relaxed.
    pub pulses_us: [Option<f64>; JOINTS],
    pub servo_power: bool,
    pub buzzer: bool,
    /// Operator reset: clear a latched watchdog or fault (only honoured
    /// while every joint is relaxed).
    pub clear_latch: bool,
}
impl HwCommand {
    pub fn relaxed(issued_s: f64) -> Self {
        Self {
            seq: 0,
            issued_s,
            pulses_us: [None; JOINTS],
            servo_power: false,
            buzzer: false,
            clear_latch: false,
        }
    }
}

/// The hardware thread's latest readings and state.
#[derive(Debug, Clone, Default)]
pub struct HwView {
    pub cycle_s: Option<f64>,
    pub cycles: u64,
    pub imu: Option<(f64, ImuSample)>,
    pub imu_error: Option<String>,
    pub battery: Option<(f64, BatterySample)>,
    pub battery_error: Option<String>,
    /// Fresh sonar reading: `Some(Some(d))` echo, `Some(None)` no echo.
    pub sonar: Option<Option<f64>>,
    pub luminance: Option<f64>,
    pub button: Option<bool>,
    /// Latched: the control loop went quiet while servos were energised.
    pub watchdog: bool,
    /// Latched: a servo write failed, or the hardware thread panicked.
    pub fault: Option<String>,
    pub energised: usize,
    pub servo_writes: u64,
    pub power_line: bool,
    /// PWM chips (I2C addresses) whose relax has not been confirmed yet:
    /// their outputs may still be driven. Retried every `relax_retry_s`.
    pub unrelaxed: Vec<u8>,
    /// The hardware thread has ended (normally or after a panic).
    pub stopped: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct HardwareTiming {
    pub watchdog_s: f64,
    pub cycle_s: f64,
    pub servo_period_s: f64,
    pub battery_period_s: f64,
    pub sonar_max_age_s: f64,
    pub luminance_max_age_s: f64,
    /// Rewrite every energised channel at least this often.
    pub refresh_s: f64,
    /// Retry period for a chip whose relax was not acknowledged.
    pub relax_retry_s: f64,
    /// This many identical consecutive IMU samples = a frozen IMU.
    pub imu_frozen_reads: u32,
    /// How often the IMU's sleep bit is checked.
    pub imu_check_period_s: f64,
}
impl HardwareTiming {
    pub fn new(watchdog_ms: f64) -> Self {
        Self {
            watchdog_s: watchdog_ms * 1e-3,
            cycle_s: 0.005,
            servo_period_s: 0.02,
            battery_period_s: 0.5,
            sonar_max_age_s: 0.3,
            luminance_max_age_s: 0.5,
            refresh_s: 1.0,
            relax_retry_s: 0.02,
            // 40 x 5 ms = 200 ms: a live MPU-6050's noise changes its 14
            // data bytes every sample.
            imu_frozen_reads: 40,
            imu_check_period_s: 0.5,
        }
    }
}

/// The hardware side: owns the robot, runs on one thread (or inline in
/// tests with simulated time).
pub struct HardwareLoop<H: RobotHal> {
    hal: H,
    channels: [u8; JOINTS],
    /// PWM chip address of each joint.
    chip_of: [u8; JOINTS],
    timing: HardwareTiming,
    energised: [bool; JOINTS],
    written: [Option<f64>; JOINTS],
    last_servo_write: f64,
    last_refresh: f64,
    last_battery: Option<f64>,
    last_imu_check: Option<f64>,
    last_relax_try: f64,
    imu_raw: Option<[u8; 14]>,
    imu_same: u32,
    imu_asleep: bool,
    power_on: bool,
    buzzer: bool,
    pub view: HwView,
}
impl<H: RobotHal> HardwareLoop<H> {
    /// Bring the chips up with every servo relaxed.
    pub fn new(mut hal: H, channels: [u8; JOINTS], timing: HardwareTiming) -> Result<Self, String> {
        let m = map();
        let mut chip_of = [0u8; JOINTS];
        for (c, ch) in chip_of.iter_mut().zip(channels) {
            *c = m
                .board_channel(ch)
                .ok_or_else(|| format!("servo channel {ch} outside 0..31"))?
                .0;
        }
        hal.init()?;
        hal.set_buzzer(false)?;
        let power_line = hal.set_servo_power(false)?;
        Ok(Self {
            hal,
            channels,
            chip_of,
            timing,
            energised: [false; JOINTS],
            written: [None; JOINTS],
            last_servo_write: f64::NEG_INFINITY,
            last_refresh: f64::NEG_INFINITY,
            last_battery: None,
            last_imu_check: None,
            last_relax_try: f64::NEG_INFINITY,
            imu_raw: None,
            imu_same: 0,
            imu_asleep: false,
            power_on: false,
            buzzer: false,
            view: HwView {
                power_line,
                ..HwView::default()
            },
        })
    }
    pub fn hal(&mut self) -> &mut H {
        &mut self.hal
    }
    /// Relax everything (servos off, power line off, buzzer off). A chip
    /// whose writes were not all acknowledged stays in `view.unrelaxed`, its
    /// joints count as energised, and `cycle` keeps retrying it.
    pub fn relax(&mut self) -> Result<(), String> {
        self.written = [None; JOINTS];
        let _ = self.hal.set_servo_power(false);
        self.power_on = false;
        let _ = self.hal.set_buzzer(false);
        self.buzzer = false;
        let mut chips = self.hal.chips();
        for c in &self.view.unrelaxed {
            if !chips.contains(c) {
                chips.push(*c);
            }
        }
        self.view.unrelaxed = chips;
        self.retry_relax()
    }
    /// Relax every chip still unconfirmed. `Ok` once all are confirmed.
    pub fn retry_relax(&mut self) -> Result<(), String> {
        let mut errors = Vec::new();
        let mut left = Vec::new();
        for address in std::mem::take(&mut self.view.unrelaxed) {
            match self.hal.relax_chip(address) {
                Ok(()) => {
                    for i in 0..JOINTS {
                        if self.chip_of[i] == address {
                            self.energised[i] = false;
                        }
                    }
                }
                Err(e) => {
                    left.push(address);
                    errors.push(e);
                }
            }
        }
        self.view.unrelaxed = left;
        self.view.energised = self.energised.iter().filter(|e| **e).count();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }
    /// Retry the relax until every chip is confirmed or `deadline` passes
    /// (the hardware thread's last act).
    pub fn relax_until(&mut self, deadline: Instant) -> Result<(), String> {
        let mut out = self.relax();
        while out.is_err() && Instant::now() < deadline {
            thread::sleep(Duration::from_secs_f64(self.timing.relax_retry_s));
            out = self.retry_relax();
        }
        out
    }
    fn read_imu(&mut self, now: f64) {
        match self.hal.read_imu() {
            Ok(s) => {
                if self.imu_raw == Some(s.raw) {
                    self.imu_same = self.imu_same.saturating_add(1);
                } else {
                    self.imu_same = 0;
                    self.imu_raw = Some(s.raw);
                }
                if self.imu_asleep {
                    self.view.imu = None;
                    self.view.imu_error = Some("IMU asleep (PWR_MGMT_1 SLEEP set)".into());
                } else if self.imu_same + 1 >= self.timing.imu_frozen_reads {
                    // No fresh sample: the control loop sees no IMU and stops.
                    self.view.imu = None;
                    self.view.imu_error = Some(format!(
                        "IMU frozen: {} identical samples",
                        self.imu_same + 1
                    ));
                } else {
                    self.view.imu = Some((now, s));
                    self.view.imu_error = None;
                }
            }
            Err(e) => self.view.imu_error = Some(e),
        }
    }
    /// One hardware cycle at `now` against the newest command.
    pub fn cycle(&mut self, now: f64, cmd: &HwCommand) -> &HwView {
        self.view.cycle_s = Some(now);
        self.view.cycles += 1;
        if self
            .last_imu_check
            .is_none_or(|t| now - t >= self.timing.imu_check_period_s)
        {
            self.last_imu_check = Some(now);
            if let Ok(awake) = self.hal.imu_awake() {
                self.imu_asleep = !awake;
            }
        }
        self.read_imu(now);
        if self
            .last_battery
            .is_none_or(|t| now - t >= self.timing.battery_period_s)
        {
            self.last_battery = Some(now);
            match self.hal.read_battery() {
                Ok(b) => {
                    self.view.battery = Some((now, b));
                    self.view.battery_error = None;
                }
                Err(e) => self.view.battery_error = Some(e),
            }
        }
        self.view.sonar = self
            .hal
            .sonar()
            .filter(|s| s.at.elapsed().as_secs_f64() <= self.timing.sonar_max_age_s)
            .map(|s| s.distance_m);
        self.view.luminance = self
            .hal
            .luminance()
            .filter(|s| s.at.elapsed().as_secs_f64() <= self.timing.luminance_max_age_s)
            .map(|s| s.luminance);
        self.view.button = self.hal.estop_button();

        // A chip that did not confirm its relax is retried whatever else
        // happens, latched or not.
        if !self.view.unrelaxed.is_empty() && now - self.last_relax_try >= self.timing.relax_retry_s
        {
            self.last_relax_try = now;
            let _ = self.retry_relax();
        }
        let wants = cmd.pulses_us.iter().any(Option::is_some);
        if !self.view.unrelaxed.is_empty() && self.view.fault.is_none() && !self.view.watchdog {
            self.view.fault = Some("PWM chip relax not confirmed".into());
        }
        if self.view.watchdog || self.view.fault.is_some() {
            if cmd.clear_latch && !wants && self.view.unrelaxed.is_empty() {
                self.view.watchdog = false;
                self.view.fault = None;
            }
            return &self.view;
        }
        let stale = now - cmd.issued_s > self.timing.watchdog_s;
        if stale {
            if self.energised.iter().any(|e| *e) || self.power_on {
                self.view.watchdog = true;
                self.last_relax_try = now;
                if let Err(e) = self.relax() {
                    self.view.fault = Some(format!("relax after watchdog: {e}"));
                }
            } else if self.buzzer {
                let _ = self.hal.set_buzzer(false);
                self.buzzer = false;
            }
            return &self.view;
        }
        if cmd.buzzer != self.buzzer {
            let _ = self.hal.set_buzzer(cmd.buzzer);
            self.buzzer = cmd.buzzer;
        }
        if cmd.servo_power && !self.power_on {
            match self.hal.set_servo_power(true) {
                Ok(_) => self.power_on = true,
                Err(e) => {
                    self.view.fault = Some(format!("servo power: {e}"));
                    self.last_relax_try = now;
                    let _ = self.relax();
                    return &self.view;
                }
            }
        }
        // Relaxing is immediate; pulse changes go out at the PWM rate.
        let relaxing = (0..JOINTS).any(|i| self.energised[i] && cmd.pulses_us[i].is_none());
        let due = now - self.last_servo_write >= self.timing.servo_period_s - 1e-9;
        if relaxing || due {
            let refresh = now - self.last_refresh >= self.timing.refresh_s;
            let mut outputs = Vec::with_capacity(JOINTS);
            for i in 0..JOINTS {
                match cmd.pulses_us[i] {
                    Some(p) if due => {
                        if refresh || self.written[i].is_none_or(|w| (w - p).abs() >= 0.5) {
                            outputs.push((self.channels[i], ServoOut::PulseUs(p)));
                            self.written[i] = Some(p);
                            // Energised from the first attempt: a write that
                            // fails half way may have reached the chip.
                            self.energised[i] = true;
                        }
                    }
                    None if self.energised[i] || refresh => {
                        outputs.push((self.channels[i], ServoOut::Relax));
                        self.written[i] = None;
                    }
                    _ => {}
                }
            }
            if !outputs.is_empty() {
                if let Err(e) = self.hal.write_servos(&outputs) {
                    self.view.fault = Some(format!("servo write: {e}"));
                    self.last_relax_try = now;
                    let _ = self.relax();
                    return &self.view;
                }
                self.view.servo_writes += 1;
            }
            if due {
                self.last_servo_write = now;
            }
            if refresh {
                self.last_refresh = now;
            }
            for i in 0..JOINTS {
                self.energised[i] = self.written[i].is_some();
            }
            self.view.energised = self.energised.iter().filter(|e| **e).count();
        }
        if !cmd.servo_power && self.power_on && !self.energised.iter().any(|e| *e) {
            let _ = self.hal.set_servo_power(false);
            self.power_on = false;
        }
        &self.view
    }
}

/// How the control loop reaches the hardware.
pub trait HardwarePort {
    fn view(&mut self, now: f64) -> HwView;
    fn command(&mut self, cmd: HwCommand);
}

fn panic_text(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Hardware loop on its own thread (the robot).
///
/// A panic inside a driver call is caught: the thread relaxes every chip,
/// latches a fault and ends. A hung bus call cannot be caught; the control
/// loop sees the missing heartbeat (`HwView::cycle_s`) and the process exits
/// without its clean marker, so the guard process relaxes the chips.
pub struct ThreadedHardware {
    mailbox: Arc<Mutex<HwCommand>>,
    view: Arc<Mutex<HwView>>,
    stop: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}
impl ThreadedHardware {
    pub fn start<H: RobotHal + 'static>(
        hal: H,
        channels: [u8; JOINTS],
        timing: HardwareTiming,
        epoch: Instant,
    ) -> Result<Self, String> {
        let mailbox = Arc::new(Mutex::new(HwCommand::relaxed(f64::NEG_INFINITY)));
        let view = Arc::new(Mutex::new(HwView::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (m, v, s, d) = (mailbox.clone(), view.clone(), stop.clone(), done.clone());
        let handle = thread::Builder::new()
            .name("freenove-hardware".into())
            .spawn(move || {
                let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    HardwareLoop::new(hal, channels, timing)
                }));
                let mut lp = match started {
                    Ok(Ok(lp)) => {
                        let _ = ready_tx.send(Ok(()));
                        lp
                    }
                    Ok(Err(e)) => {
                        let _ = ready_tx.send(Err(e));
                        d.store(true, Ordering::SeqCst);
                        return;
                    }
                    Err(p) => {
                        let _ = ready_tx.send(Err(format!("panicked: {}", panic_text(&*p))));
                        d.store(true, Ordering::SeqCst);
                        return;
                    }
                };
                let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let period = Duration::from_secs_f64(timing.cycle_s);
                    let mut next = Instant::now();
                    while !s.load(Ordering::Relaxed) {
                        let now = epoch.elapsed().as_secs_f64();
                        let cmd = m
                            .lock()
                            .map(|c| c.clone())
                            .unwrap_or_else(|_| HwCommand::relaxed(f64::NEG_INFINITY));
                        let snapshot = lp.cycle(now, &cmd).clone();
                        if let Ok(mut out) = v.lock() {
                            *out = snapshot;
                        }
                        next += period;
                        let wait = next.saturating_duration_since(Instant::now());
                        if wait.is_zero() {
                            next = Instant::now();
                        } else {
                            thread::sleep(wait);
                        }
                    }
                }));
                if let Err(p) = &ran {
                    lp.view.fault = Some(format!("hardware thread panicked: {}", panic_text(&**p)));
                }
                let deadline = Instant::now() + Duration::from_secs(1);
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = lp.relax_until(deadline);
                }))
                .is_err()
                {
                    lp.view.fault = Some("hardware thread panicked while relaxing".into());
                }
                lp.view.stopped = true;
                if let Ok(mut out) = v.lock() {
                    *out = lp.view.clone();
                }
                d.store(true, Ordering::SeqCst);
                // `lp` drops here: the board's own Drop relaxes once more.
            })
            .map_err(|e| e.to_string())?;
        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = handle.join();
                return Err(format!("hardware init: {e}"));
            }
            Err(_) => return Err("hardware init timed out".into()),
        }
        Ok(Self {
            mailbox,
            view,
            stop,
            done,
            handle: Some(handle),
        })
    }
    /// Has the hardware thread ended?
    pub fn finished(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }
    /// Stop the thread, which relaxes every chip (retrying for up to 1 s).
    /// `Ok` only when every chip confirmed its relax. A thread hung in a bus
    /// call is left behind after 2 s (never joined), so the process can
    /// still exit and leave the relax to the guard. Idempotent.
    pub fn shutdown(&mut self) -> Result<(), String> {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
            if !self.done.load(Ordering::SeqCst) {
                drop(h); // detached: it may never return
                return Err("hardware thread hung: not joined, chips not confirmed relaxed".into());
            }
            let _ = h.join();
        }
        let v = self.view.lock().map(|v| v.clone()).unwrap_or_default();
        if !v.stopped {
            return Err("hardware thread did not report its final relax".into());
        }
        if v.unrelaxed.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "PWM chips {} did not confirm their relax",
                v.unrelaxed
                    .iter()
                    .map(|a| format!("0x{a:02x}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
        }
    }
}
impl HardwarePort for ThreadedHardware {
    fn view(&mut self, _now: f64) -> HwView {
        self.view.lock().map(|v| v.clone()).unwrap_or_default()
    }
    fn command(&mut self, cmd: HwCommand) {
        if let Ok(mut m) = self.mailbox.lock() {
            *m = cmd;
        }
    }
}
impl Drop for ThreadedHardware {
    /// Stopping the thread relaxes every servo.
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Hardware loop run inline on the caller's clock (tests, lock-step twin
/// comparison). One hardware cycle per `cycle_s` of simulated time.
pub struct InlineHardware<H: RobotHal> {
    pub hw: HardwareLoop<H>,
    cmd: HwCommand,
    last_cycle: Option<f64>,
}
impl<H: RobotHal> InlineHardware<H> {
    pub fn new(hal: H, channels: [u8; JOINTS], timing: HardwareTiming) -> Result<Self, String> {
        Ok(Self {
            hw: HardwareLoop::new(hal, channels, timing)?,
            cmd: HwCommand::relaxed(f64::NEG_INFINITY),
            last_cycle: None,
        })
    }
    /// Run the hardware cycle due at `now` without the control loop (a
    /// stalled control loop in tests).
    pub fn run_alone(&mut self, now: f64) -> HwView {
        self.view(now)
    }
}
impl<H: RobotHal> HardwarePort for InlineHardware<H> {
    fn view(&mut self, now: f64) -> HwView {
        if self
            .last_cycle
            .is_none_or(|t| now - t >= self.hw.timing.cycle_s - 1e-9)
        {
            self.last_cycle = Some(now);
            self.hw.cycle(now, &self.cmd);
        }
        self.hw.view.clone()
    }
    fn command(&mut self, cmd: HwCommand) {
        self.cmd = cmd;
    }
}

/// Bridge settings that are not calibration.
#[derive(Debug, Clone)]
pub struct BridgeOptions {
    pub safety: SafetyConfig,
    pub camera: bool,
    pub energy: EnergyMap,
    /// One recording row every this many frames (all replies are kept).
    pub trace_every: u64,
    /// Lock step: wait up to this long for each frame's reply (twin
    /// comparison and tests). `None` on the robot: never wait.
    pub lockstep: Option<Duration>,
    pub stand_accepted: bool,
    /// Presence-code state carried over from the last run (the state
    /// directory's record): wrong codes so far, and lockout seconds left.
    pub presence_failures: u32,
    pub presence_locked_for_s: f64,
}
impl Default for BridgeOptions {
    fn default() -> Self {
        Self {
            safety: SafetyConfig::default(),
            camera: false,
            energy: EnergyMap {
                empty_v: 6.4,
                full_v: 8.4,
            },
            trace_every: 10,
            lockstep: None,
            stand_accepted: false,
            presence_failures: 0,
            presence_locked_for_s: 0.,
        }
    }
}

/// How long a presence code stays valid (the beeps take up to 37 s).
pub const PRESENCE_TTL_S: f64 = 90.;
/// Minimum time between presence challenges.
pub const PRESENCE_MIN_INTERVAL_S: f64 = 10.;
/// Digits of a presence code, each 1..=5 beeped as that many beeps:
/// 5^6 = 15 625 codes.
pub const PRESENCE_DIGITS: usize = 6;
/// Wrong codes before arming locks out.
pub const PRESENCE_MAX_FAILURES: u32 = 3;
/// How long the lockout lasts. A press and release of the e-stop button
/// (when one is fitted) ends it early: that needs a person at the robot.
pub const PRESENCE_LOCKOUT_S: f64 = 600.;
/// Buzzer timing of a code: each beep on for `BEEP_ON_S` every
/// `BEEP_PERIOD_S`, `DIGIT_GAP_S` more between digits, the whole code twice
/// with `PASS_GAP_S` between, after `BEEP_LEAD_S`.
pub const BEEP_ON_S: f64 = 0.15;
pub const BEEP_PERIOD_S: f64 = 0.4;
pub const DIGIT_GAP_S: f64 = 0.8;
pub const PASS_GAP_S: f64 = 2.0;
pub const BEEP_LEAD_S: f64 = 0.5;
/// The buzzer sounds this long when a lockout starts.
pub const LOCKOUT_ALARM_S: f64 = 2.0;

/// The physical-presence factor for arming in either mode (owner decision
/// D2: the robot is armed only by a person at the robot). A one-time code
/// is beeped on the robot's buzzer and, if one is configured, written to a
/// local console (a screen on the robot); it never goes to the control
/// socket, stdout, stderr or the journal. When an e-stop button is fitted it
/// must also be pressed and released during the challenge. The code is
/// single-use: any arm attempt consumes it. Three wrong codes lock arming
/// out for ten minutes.
#[derive(Debug, Clone)]
struct PresenceChallenge {
    mode: Mode,
    code: String,
    issued_s: f64,
    needs_button: bool,
    pressed: bool,
    released: bool,
}

/// A random presence code from the kernel's generator.
fn presence_code() -> String {
    use std::io::Read;
    let mut bytes = [0u8; PRESENCE_DIGITS];
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .is_ok();
    if !ok {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
        );
        bytes.copy_from_slice(&h.finish().to_le_bytes()[..PRESENCE_DIGITS]);
    }
    bytes.iter().map(|b| char::from(b'1' + b % 5)).collect()
}

/// One control frame's result.
#[derive(Debug, Clone)]
pub struct TickReport {
    pub step: u64,
    pub decision: Decision,
    pub values: Vec<f64>,
    pub network: Option<[f64; JOINTS]>,
    pub pulses_us: [Option<f64>; JOINTS],
}

pub struct Bridge<P: HardwarePort> {
    model: Model,
    cal: Calibration,
    names: Vec<String>,
    pipeline: SensorPipeline,
    actuation: Actuation,
    supervisor: Supervisor,
    estimates: Vec<ServoEstimate>,
    attitude: Attitude,
    last_imu_at: Option<f64>,
    link: Option<Box<dyn BrainLink>>,
    hw: P,
    recorder: Option<Recorder>,
    opts: BridgeOptions,
    step: u64,
    last_now: Option<f64>,
    last_reply_at: Option<f64>,
    submitted: u64,
    replies: Vec<ReplyRecord>,
    events: Vec<Event>,
    seq: u64,
    /// An operator reset asks the hardware thread to clear its latch until
    /// it has (the mailbox keeps only the newest command, so a one-frame
    /// request could be overwritten before a hardware cycle sees it).
    clear_latch_until: Option<f64>,
    last_view: HwView,
    /// The newest supervisor events (status display).
    pub history: Vec<Event>,
    console: Vec<Event>,
    presence: Option<PresenceChallenge>,
    last_challenge_s: f64,
    presence_failures: u32,
    presence_locked_until: Option<f64>,
    /// The e-stop button was pressed during a lockout (a release ends it).
    lockout_pressed: bool,
    alarm_until: f64,
    /// Lines for the robot's local console only (never the socket, stdout,
    /// stderr or the journal).
    local: Vec<String>,
}

impl<P: HardwarePort> Bridge<P> {
    pub fn new(
        model: Model,
        cal: Calibration,
        hw: P,
        link: Option<Box<dyn BrainLink>>,
        opts: BridgeOptions,
    ) -> Result<Self, String> {
        let names = model.io.output_names.clone();
        cal.validate(&names)?;
        let limits: [[f64; 2]; JOINTS] = std::array::from_fn(|i| cal.limits_rad(i));
        let safe = cal.safe_pose_rad();
        let supervisor = Supervisor::new(
            opts.safety.clone(),
            names.clone(),
            limits,
            safe,
            opts.stand_accepted,
            cal.floor_ready(),
        )?;
        let pipeline = SensorPipeline::new(&model, opts.camera, opts.energy)?;
        let estimates = (0..JOINTS)
            .map(|i| ServoEstimate::new(cal.servo_model, safe[i]))
            .collect();
        let presence_failures = opts.presence_failures.min(PRESENCE_MAX_FAILURES - 1);
        let presence_locked_until = (opts.presence_locked_for_s > 0.)
            .then_some(opts.presence_locked_for_s.min(PRESENCE_LOCKOUT_S));
        Ok(Self {
            actuation: Actuation::new(&model),
            model,
            cal,
            names,
            pipeline,
            supervisor,
            estimates,
            attitude: Attitude::default(),
            last_imu_at: None,
            link,
            hw,
            recorder: None,
            opts,
            step: 0,
            last_now: None,
            last_reply_at: None,
            submitted: 0,
            replies: Vec::new(),
            events: Vec::new(),
            seq: 0,
            clear_latch_until: None,
            last_view: HwView::default(),
            history: Vec::new(),
            console: Vec::new(),
            presence: None,
            last_challenge_s: f64::NEG_INFINITY,
            presence_failures,
            presence_locked_until,
            lockout_pressed: false,
            alarm_until: f64::NEG_INFINITY,
            local: Vec::new(),
        })
    }
    pub fn supervisor(&self) -> &Supervisor {
        &self.supervisor
    }
    pub fn channels(&self) -> &[ChannelInfo] {
        self.pipeline.channels()
    }
    pub fn pipeline_mut(&mut self) -> &mut SensorPipeline {
        &mut self.pipeline
    }
    pub fn hardware(&mut self) -> &mut P {
        &mut self.hw
    }
    pub fn calibration(&self) -> &Calibration {
        &self.cal
    }
    pub fn model(&self) -> &Model {
        &self.model
    }
    pub fn step_count(&self) -> u64 {
        self.step
    }
    pub fn last_view(&self) -> &HwView {
        &self.last_view
    }
    pub fn link_status(&self) -> Option<Status> {
        self.link.as_ref().map(|l| l.status())
    }
    /// Replace the brain link (reconnect). The motor decoder restarts.
    pub fn set_link(&mut self, link: Option<Box<dyn BrainLink>>) {
        self.link = link;
        self.actuation.reset();
        self.actuation.arm();
        self.last_reply_at = None;
        self.submitted = 0;
    }
    /// Header of a recording of this bridge.
    pub fn record_header(&self, hardware: &str, extra: serde_json::Value) -> serde_json::Value {
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.);
        json!({
            "schema": crate::record::SCHEMA,
            "trace": "aarnn-freenove-run",
            "profile": self.model.profile_id,
            "hardware": hardware,
            "software": format!("aarnn-body-freenove {}", env!("CARGO_PKG_VERSION")),
            "started_unix_s": started,
            "started": format!("unix {started:.0}"),
            "model_digest": self.model.digest,
            "io_digest": self.model.io.digest,
            "frame_s": FRAME_S,
            "trace_every": self.opts.trace_every,
            "sensor_names": self.model.io.sensors.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "output_names": self.names,
            "channels": self.pipeline.channels(),
            "qpos_layout": QPOS_LAYOUT,
            "calibration_digest": self.cal.digest(),
            "calibration": self.cal,
            "servo_model": self.cal.servo_model,
            "safety": self.opts.safety,
            "hardware_map_schema": map().schema,
            "extra": extra,
        })
    }
    pub fn start_recording(
        &mut self,
        dir: &Path,
        name: &str,
        hardware: &str,
        extra: serde_json::Value,
    ) -> Result<std::path::PathBuf, String> {
        let header = self.record_header(hardware, extra);
        let rec = Recorder::create(dir, name, &header)?;
        let path = rec.path.clone();
        self.recorder = Some(rec);
        Ok(path)
    }
    pub fn finish_recording(&mut self) -> Result<Option<(u64, u64)>, String> {
        self.recorder.take().map(Recorder::finish).transpose()
    }
    /// An operator request. Reset also clears a latched hardware watchdog.
    /// Arming also needs the presence code (`request_present`).
    pub fn request(&mut self, r: &Request, now: f64) -> Result<String, String> {
        self.request_present(r, None, now)
    }
    /// Seconds of presence lockout left at `now`, if locked out.
    fn lockout_left(&self, now: f64) -> Option<f64> {
        self.presence_locked_until
            .map(|t| t - now)
            .filter(|left| *left > 0.)
    }
    /// Wrong presence codes since the last good one, and the seconds of
    /// lockout left (0 when not locked out).
    pub fn presence_lockout(&self, now: f64) -> (u32, f64) {
        (self.presence_failures, self.lockout_left(now).unwrap_or(0.))
    }
    fn lockout_message(&self, left: f64) -> String {
        format!(
            "arming is locked out after {PRESENCE_MAX_FAILURES} wrong presence codes: {:.0} s left{}",
            left.ceil(),
            if self.last_view.button.is_some() {
                ", or press and release the e-stop button at the robot"
            } else {
                ""
            }
        )
    }
    /// Start a presence challenge for arming in `mode`: a fresh one-time
    /// code is beeped on the buzzer (and queued for the local console). The
    /// reply never contains the code.
    pub fn presence_challenge(&mut self, mode: Mode, now: f64) -> Result<String, String> {
        if !matches!(self.supervisor.state(), State::Disarmed | State::Shadow) {
            return Err(format!(
                "presence challenges start from disarmed or shadow, not {}",
                self.supervisor.state().name()
            ));
        }
        if let Some(left) = self.lockout_left(now) {
            return Err(self.lockout_message(left));
        }
        if mode == Mode::Floor {
            if !self.supervisor.stand_accepted() {
                return Err("floor mode needs a clean stand-mode session on this calibration first (accept-stand)".into());
            }
            self.cal.floor_ready()?;
        }
        if now - self.last_challenge_s < PRESENCE_MIN_INTERVAL_S {
            return Err(format!(
                "wait {:.0} s before asking for another presence code",
                (PRESENCE_MIN_INTERVAL_S - (now - self.last_challenge_s)).ceil()
            ));
        }
        self.last_challenge_s = now;
        let needs_button = self.last_view.button.is_some();
        let code = presence_code();
        self.local.push(
            json!({
                "presence_code": code,
                "mode": mode,
                "valid_s": PRESENCE_TTL_S,
                "press_estop_button": needs_button,
            })
            .to_string(),
        );
        self.presence = Some(PresenceChallenge {
            mode,
            code,
            issued_s: now,
            needs_button,
            pressed: false,
            released: false,
        });
        Ok(format!(
            "presence code issued: the robot beeps its {PRESENCE_DIGITS} digits (each digit 1 to 5 beeps, a pause between digits, the whole code twice){}; valid {PRESENCE_TTL_S:.0} s, one attempt, {PRESENCE_MAX_FAILURES} wrong codes lock arming out for {:.0} min",
            if needs_button {
                "; press and release the e-stop button now"
            } else {
                ""
            },
            PRESENCE_LOCKOUT_S / 60.
        ))
    }
    /// The pending presence code. Only for in-process callers (tests and
    /// the simulator); the socket never exposes it.
    pub fn presence_code(&self) -> Option<&str> {
        self.presence.as_ref().map(|p| p.code.as_str())
    }
    /// Lines meant only for the robot's local console (a screen on the
    /// robot, never anything reachable over SSH).
    pub fn take_local_console(&mut self) -> Vec<String> {
        std::mem::take(&mut self.local)
    }
    fn check_presence(&mut self, mode: Mode, given: Option<&str>, now: f64) -> Result<(), String> {
        if let Some(left) = self.lockout_left(now) {
            return Err(self.lockout_message(left));
        }
        let p = self.presence.take().ok_or(
            "arming needs a presence code: run `aarnn-freenove arm` on the robot and enter the digits it beeps",
        )?;
        if p.mode != mode {
            return Err(format!(
                "that presence code was issued for {} mode",
                p.mode.name()
            ));
        }
        if now - p.issued_s > PRESENCE_TTL_S {
            return Err("the presence code expired: ask for a new one".into());
        }
        if p.needs_button && !(p.pressed && p.released) {
            return Err(
                "the e-stop button was not pressed and released during the challenge".into(),
            );
        }
        match given.map(str::trim) {
            Some(c) if c == p.code => {
                self.presence_failures = 0;
                Ok(())
            }
            Some(_) => {
                self.presence_failures += 1;
                if self.presence_failures >= PRESENCE_MAX_FAILURES {
                    self.presence_failures = 0;
                    self.presence_locked_until = Some(now + PRESENCE_LOCKOUT_S);
                    self.alarm_until = now + LOCKOUT_ALARM_S;
                    return Err(format!(
                        "wrong presence code: {}",
                        self.lockout_message(PRESENCE_LOCKOUT_S)
                    ));
                }
                Err(format!(
                    "wrong presence code ({} of {PRESENCE_MAX_FAILURES} before a {:.0} min lockout): ask for a new one",
                    self.presence_failures,
                    PRESENCE_LOCKOUT_S / 60.
                ))
            }
            None => Err("no presence code given: ask for a new one".into()),
        }
    }
    /// An operator request with the presence code (arming in either mode).
    pub fn request_present(
        &mut self,
        r: &Request,
        presence: Option<&str>,
        now: f64,
    ) -> Result<String, String> {
        if let Request::Arm { mode, confirm } = r
            && let Err(reason) = self
                .supervisor
                .check_arm(*mode, confirm)
                .and_then(|()| self.check_presence(*mode, presence, now))
        {
            let ev = Event::Refused {
                request: format!("{r:?}"),
                reason: reason.clone(),
                at: now,
            };
            self.history.push(ev.clone());
            self.console.push(ev.clone());
            if self.recorder.is_some() {
                self.events.push(ev);
            }
            return Err(reason);
        }
        if matches!(r, Request::Reset) {
            // Never reset while a chip may still be driving its servos.
            if !self.last_view.unrelaxed.is_empty() {
                return Err(format!(
                    "PWM chips {} have not confirmed their relax (the bridge keeps retrying): check the I2C wiring or switch the servo battery off",
                    self.last_view
                        .unrelaxed
                        .iter()
                        .map(|a| format!("0x{a:02x}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            // A hardware latch with the supervisor already disarmed.
            if *self.supervisor.state() == State::Disarmed
                && (self.last_view.watchdog || self.last_view.fault.is_some())
            {
                self.clear_latch_until = Some(now + 0.5);
                return Ok("hardware latch cleared".into());
            }
        }
        let out = self.supervisor.request(r, now);
        if out.is_ok() && matches!(r, Request::Reset) {
            self.clear_latch_until = Some(now + 0.5);
        }
        if out.is_ok() && matches!(r, Request::Arm { .. }) {
            // A fresh session: the decoder starts clean.
            self.actuation.arm();
        }
        self.drain_events();
        out
    }
    /// Stop now for `trigger` (a signal, a dedicated e-stop path).
    pub fn stop_now(&mut self, trigger: Trigger, now: f64) {
        self.supervisor.stop(trigger, now);
        self.drain_events();
    }
    /// Seconds since the hardware thread's last cycle (its heartbeat).
    pub fn hardware_silent_s(&self, now: f64) -> f64 {
        (now - self.last_view.cycle_s.unwrap_or(0.)).max(0.)
    }
    fn drain_events(&mut self) {
        let ev = self.supervisor.take_events();
        self.history.extend(ev.iter().cloned());
        if self.history.len() > 256 {
            let cut = self.history.len() - 256;
            self.history.drain(..cut);
        }
        self.console.extend(ev.iter().cloned());
        if self.recorder.is_some() {
            self.events.extend(ev);
        }
    }
    /// One 2 ms control frame at `now` (s since the bridge epoch).
    #[allow(clippy::needless_range_loop)]
    pub fn tick(&mut self, now: f64) -> TickReport {
        let gap = self.last_now.map(|t| (now - t).max(0.)).unwrap_or(FRAME_S);
        self.last_now = Some(now);
        let view = self.hw.view(now);
        let stale_ms = self.opts.safety.imu_stale_ms;
        if let Some(p) = self.presence.as_mut() {
            match view.button {
                Some(true) => p.pressed = true,
                Some(false) if p.pressed => p.released = true,
                _ => {}
            }
            if now - p.issued_s > PRESENCE_TTL_S {
                self.presence = None;
            }
        }
        if self.presence_locked_until.is_some() {
            if self.lockout_left(now).is_none() {
                self.presence_locked_until = None;
                self.lockout_pressed = false;
            } else {
                // A press and release of the e-stop button at the robot.
                match view.button {
                    Some(true) => self.lockout_pressed = true,
                    Some(false) if self.lockout_pressed => {
                        self.presence_locked_until = None;
                        self.lockout_pressed = false;
                        self.local.push(
                            json!({"presence_lockout": "ended by the e-stop button"}).to_string(),
                        );
                    }
                    _ => {}
                }
            }
        }

        // IMU -> body axes -> attitude.
        let imu = view.imu.map(|(at, s)| {
            (
                at,
                to_body(
                    self.cal.imu.axes,
                    self.cal.imu.gyro_bias_rps,
                    s.accel_mps2,
                    s.gyro_rps,
                ),
            )
        });
        if let Some((at, body)) = imu
            && self.last_imu_at != Some(at)
        {
            let dt = self
                .last_imu_at
                .map(|t| (at - t).clamp(0., 0.05))
                .unwrap_or(0.);
            self.attitude.update(&body, dt);
            self.last_imu_at = Some(at);
        }
        let imu_age = imu.map(|(at, _)| (now - at).max(0.));
        let fresh_imu: Option<BodyImu> = imu
            .filter(|(at, _)| (now - at) * 1e3 <= stale_ms)
            .map(|(_, b)| b);

        let state = self.supervisor.state().clone();
        let on_floor = matches!(state.mode(), Some(Mode::Floor)) && state.actuating();
        let joints: [f64; JOINTS] = std::array::from_fn(|i| self.estimates[i].position());
        let readings = Readings {
            imu: fresh_imu,
            attitude: self.attitude,
            sonar: view.sonar,
            load_v: view.battery.map(|(_, b)| b.load_v),
            luminance: view.luminance,
            joints,
            on_floor,
        };
        let mut pipeline_fault = None;
        let values = match self.pipeline.frame(&readings, gap.max(FRAME_S)) {
            Ok(v) => v,
            Err(e) => {
                pipeline_fault = Some(format!("sensor pipeline: {e}"));
                self.model
                    .io
                    .sensors
                    .iter()
                    .map(|s| crate::contract::neutral(&s.kind, s.axis, s.range))
                    .collect()
            }
        };

        // Brain exchange (never blocks unless lock step was asked for).
        let status = self.link.as_ref().map(|l| l.status());
        let neural_ready = status
            .as_ref()
            .is_some_and(|s| s.ready && s.fault.is_none());
        let mut link_fault = status.as_ref().and_then(|s| s.fault.clone());
        if neural_ready
            && let Some(link) = self.link.as_mut()
            && link.submit(Capture {
                step: self.step,
                timestamp_us: self.step * 2000,
                values: values.clone(),
            })
        {
            self.submitted += 1;
        }
        if let (Some(limit), true) = (self.opts.lockstep, neural_ready) {
            let waited = Instant::now();
            while let Some(link) = self.link.as_ref() {
                let s = link.status();
                if s.fault.is_some() || s.exchanges >= self.submitted || waited.elapsed() >= limit {
                    break;
                }
                thread::sleep(Duration::from_micros(100));
            }
        }
        // Decode in brain time: every reply is one 2 ms brain frame and
        // advances the shared decoder once; a frame whose reply has not
        // arrived yet holds the decoder (a late frame is not zero
        // activation). The dead-man below bounds how long a hold may last.
        // Lock step (the twin's mode) gives exactly one reply per frame.
        let mut replies = 0;
        while replies < 8 {
            let Some(r) = self.link.as_mut().and_then(|l| l.receive()) else {
                break;
            };
            replies += 1;
            self.replies.push(ReplyRecord {
                source_step: r.source_step,
                step: self.step,
                spikes: r
                    .spikes
                    .iter()
                    .enumerate()
                    .filter(|(_, n)| **n > 0)
                    .map(|(i, n)| (i, *n))
                    .collect(),
            });
            if let Err(e) =
                self.actuation
                    .select(&self.model, self.step, false, neural_ready, Some(&r), None)
            {
                link_fault = Some(format!("motor decoder: {e}"));
                break;
            }
            if neural_ready {
                self.last_reply_at = Some(now);
            }
        }
        if !neural_ready
            && replies == 0
            && let Err(e) = self
                .actuation
                .select(&self.model, self.step, false, false, None, None)
        {
            link_fault = Some(format!("motor decoder: {e}"));
        }
        let network: Option<[f64; JOINTS]> = if self.actuation.disarmed {
            None
        } else {
            let c = self.actuation.controls(&self.model);
            Some(std::array::from_fn(|i| c[i]))
        };
        let active: [bool; JOINTS] = std::array::from_fn(|i| self.actuation.active(i));

        // Safety.
        let hw_stalled = view
            .cycle_s
            .is_none_or(|t| (now - t) * 1e3 > self.opts.safety.watchdog_ms);
        let accel_g = fresh_imu.map(|b| {
            let [x, y, z] = b.accel_mps2;
            (x * x + y * y + z * z).sqrt() / crate::drivers::mpu6050::G
        });
        let frame = Frame {
            now,
            network,
            active,
            link_ready: neural_ready,
            link_age_s: self.last_reply_at.map(|t| (now - t).max(0.)),
            link_fault,
            imu_age_s: imu_age,
            tilt: fresh_imu.map(|_| (self.attitude.roll, self.attitude.pitch)),
            accel_g,
            battery: view.battery.map(|(_, b)| (b.load_v, b.pi_v)),
            battery_age_s: view.battery.map(|(at, _)| (now - at).max(0.)),
            button: view.button,
            hw_watchdog: view.watchdog,
            hw_fault: view.fault.clone().or(pipeline_fault).or_else(|| {
                hw_stalled
                    .then(|| format!("hardware thread silent (last cycle {:?})", view.cycle_s))
            }),
            loop_gap_s: gap,
        };
        let mut decision = self.supervisor.step(&frame);
        self.drain_events();

        // Joint angles -> pulses, with a last range check independent of the
        // supervisor (a bad calibration cannot command past 0..180 deg).
        let mut pulses = [None; JOINTS];
        let (pmin, pmax) = (
            self.cal.pwm.pulse_us_at_0_deg,
            self.cal.pwm.pulse_us_at_180_deg,
        );
        let mut bad = None;
        for i in 0..JOINTS {
            if let Some(q) = decision.commands[i] {
                let [lo, hi] = self.cal.limits_rad(i);
                let p = self.cal.pulse_us(i, q);
                if !q.is_finite()
                    || q < lo - 1e-9
                    || q > hi + 1e-9
                    || !p.is_finite()
                    || p < pmin.min(pmax)
                    || p > pmax.max(pmin)
                {
                    bad = Some(i);
                    break;
                }
                pulses[i] = Some(p);
            }
        }
        if let Some(i) = bad {
            self.supervisor.stop(
                crate::safety::Trigger::OutOfRange {
                    joint: self.names[i].clone(),
                    value_deg: decision.commands[i].unwrap_or(f64::NAN).to_degrees(),
                },
                now,
            );
            self.drain_events();
            pulses = [None; JOINTS];
            decision.commands = [None; JOINTS];
            decision.servo_power = false;
        }
        for (i, est) in self.estimates.iter_mut().enumerate() {
            est.update(now, gap.max(FRAME_S), decision.commands[i]);
        }
        if !view.watchdog && view.fault.is_none() {
            self.clear_latch_until = None;
        }
        let clear = self.clear_latch_until.is_some_and(|t| now <= t);
        let beep = self.presence_beep(now) || now < self.alarm_until;
        self.seq += 1;
        self.hw.command(HwCommand {
            seq: self.seq,
            issued_s: now,
            pulses_us: pulses,
            servo_power: decision.servo_power,
            buzzer: decision.buzzer || beep,
            clear_latch: clear && pulses.iter().all(Option::is_none),
        });

        if self.recorder.is_some() && self.step.is_multiple_of(self.opts.trace_every.max(1)) {
            let row = self.row(
                now, gap, &view, &values, &decision, network, &pulses, fresh_imu,
            );
            if let Some(rec) = &self.recorder {
                rec.push(row);
            }
        }
        self.last_view = view;
        let report = TickReport {
            step: self.step,
            decision,
            values,
            network,
            pulses_us: pulses,
        };
        self.step += 1;
        report
    }
    #[allow(clippy::too_many_arguments)]
    fn row(
        &mut self,
        now: f64,
        gap: f64,
        view: &HwView,
        values: &[f64],
        d: &Decision,
        network: Option<[f64; JOINTS]>,
        pulses: &[Option<f64>; JOINTS],
        imu: Option<BodyImu>,
    ) -> Row {
        let joints: [f64; JOINTS] = std::array::from_fn(|i| self.estimates[i].position());
        let state = self.supervisor.state();
        let z = if matches!(state.mode(), Some(Mode::Floor))
            && state.actuating()
            && self.estimates.iter().all(ServoEstimate::valid)
        {
            kinematic_contacts(&joints, &self.attitude, 0.01).1
        } else {
            TWIN_SPAWN_Z_M
        };
        let [qw, qx, qy, qz] = self.attitude.quaternion();
        let mut qpos = vec![0., 0., z, qw, qx, qy, qz];
        qpos.extend_from_slice(&joints);
        let status = self.link.as_ref().map(|l| l.status());
        Row {
            step: self.step,
            time_s: now,
            state: state.name(),
            mode: state.mode(),
            sensors: values.to_vec(),
            stale: self.pipeline.stale.clone(),
            joint_q: joints.to_vec(),
            estimate_valid: self.estimates.iter().map(ServoEstimate::valid).collect(),
            qpos,
            commanded_q: d.commands.to_vec(),
            shadow_q: d.shadow.map(|s| s.to_vec()),
            network_q: network.map(|n| n.to_vec()),
            pulses_us: pulses.to_vec(),
            motor_rates: self.actuation.rates().to_vec(),
            replies: std::mem::take(&mut self.replies),
            applied: self.actuation.applied,
            expired: self.actuation.expired,
            exchanges: status.as_ref().map(|s| s.exchanges).unwrap_or(0),
            pre_admission_gaps: status.as_ref().map(|s| s.pre_admission_gaps).unwrap_or(0),
            output_code: status.as_ref().map(|s| {
                match s.output_code {
                    aarnn_embodiment::aer::OutputCode::Spikes => "spikes",
                    aarnn_embodiment::aer::OutputCode::PulseDensity => "pulse_density",
                }
                .to_string()
            }),
            imu,
            attitude_rad: [self.attitude.roll, self.attitude.pitch, self.attitude.yaw],
            battery_v: view.battery.map(|(_, b)| [b.load_v, b.pi_v]),
            sonar_m: view.sonar,
            luminance: view.luminance,
            loop_gap_ms: gap * 1e3,
            events: std::mem::take(&mut self.events),
        }
    }
    /// The presence code on the buzzer: each digit d as d beeps
    /// (`BEEP_ON_S` on every `BEEP_PERIOD_S`), `DIGIT_GAP_S` more between
    /// digits, the whole code twice, only while disarmed or in shadow.
    fn presence_beep(&self, now: f64) -> bool {
        let Some(p) = &self.presence else {
            return false;
        };
        if !matches!(self.supervisor.state(), State::Disarmed | State::Shadow) {
            return false;
        }
        let digits: Vec<f64> = p.code.bytes().map(|b| f64::from(b - b'0')).collect();
        let once: f64 = digits.iter().map(|d| d * BEEP_PERIOD_S + DIGIT_GAP_S).sum();
        let mut t = now - p.issued_s - BEEP_LEAD_S;
        if t < 0. || t >= 2. * once + PASS_GAP_S {
            return false;
        }
        if t >= once + PASS_GAP_S {
            t -= once + PASS_GAP_S;
        } else if t >= once {
            return false;
        }
        for d in digits {
            if t < d * BEEP_PERIOD_S {
                return t % BEEP_PERIOD_S < BEEP_ON_S;
            }
            t -= d * BEEP_PERIOD_S + DIGIT_GAP_S;
            if t < 0. {
                return false;
            }
        }
        false
    }
    /// Supervisor events since the last call (operator console).
    pub fn take_console(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.console)
    }
    /// Compact status for the control socket.
    pub fn status_json(&self) -> serde_json::Value {
        let s = self.supervisor.state();
        let v = &self.last_view;
        let link = self.link.as_ref().map(|l| l.status());
        json!({
            "state": s.name(),
            "mode": s.mode(),
            "detail": format!("{s:?}"),
            "step": self.step,
            "stand_accepted": self.supervisor.stand_accepted(),
            "clean_stand_s": self.supervisor.clean_stand_s(),
            "floor_ready": self.cal.floor_ready().err(),
            "attitude_deg": [self.attitude.roll.to_degrees(), self.attitude.pitch.to_degrees()],
            "battery_v": v.battery.map(|(_, b)| [b.load_v, b.pi_v]),
            "imu_error": v.imu_error,
            "hardware_watchdog": v.watchdog,
            "hardware_fault": v.fault,
            "unrelaxed_chips": v.unrelaxed.iter().map(|a| format!("0x{a:02x}")).collect::<Vec<_>>(),
            "presence_pending": self.presence.as_ref().map(|p| p.mode),
            "presence_failures": self.presence_failures,
            "presence_lockout_s": self.lockout_left(self.last_now.unwrap_or(0.)).map(f64::ceil),
            "energised": v.energised,
            "button": v.button,
            "sonar_m": v.sonar,
            "link": link.map(|l| json!({
                "ready": l.ready,
                "fault": l.fault,
                "exchanges": l.exchanges,
                "pre_admission_gaps": l.pre_admission_gaps,
                "latency_us_p50": percentile(&l.latency_us, 0.5),
                "latency_us_p99": percentile(&l.latency_us, 0.99),
            })),
            "recording": self.recorder.as_ref().map(|r| r.path.display().to_string()),
            "recent_events": self.history.iter().rev().take(8).collect::<Vec<_>>(),
        })
    }
    /// The state a request needs (for the CLI's own checks).
    pub fn state(&self) -> &State {
        self.supervisor.state()
    }
}

fn percentile(v: &[u64], p: f64) -> Option<u64> {
    if v.is_empty() {
        return None;
    }
    let mut s = v.to_vec();
    s.sort_unstable();
    Some(s[((s.len() - 1) as f64 * p).round() as usize])
}

/// Joint channels of a calibration in output order.
pub fn joint_channels(cal: &Calibration) -> [u8; JOINTS] {
    std::array::from_fn(|i| cal.joints[i].channel)
}

/// The safe pose's feet (for the runbook's stand check).
pub fn safe_pose_feet(cal: &Calibration) -> [[f64; 3]; 6] {
    let q = cal.safe_pose_rad();
    std::array::from_fn(|leg| {
        let (side, row) = kinematics::LEGS[leg];
        kinematics::foot_position(side, row, [q[3 * leg], q[3 * leg + 1], q[3 * leg + 2]])
    })
}
