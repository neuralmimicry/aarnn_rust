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
    safety::{Decision, Event, Frame, Mode, Request, SafetyConfig, State, Supervisor},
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
    /// Latched: a servo write failed.
    pub fault: Option<String>,
    pub energised: usize,
    pub servo_writes: u64,
    pub power_line: bool,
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
        }
    }
}

/// The hardware side: owns the robot, runs on one thread (or inline in
/// tests with simulated time).
pub struct HardwareLoop<H: RobotHal> {
    hal: H,
    channels: [u8; JOINTS],
    timing: HardwareTiming,
    energised: [bool; JOINTS],
    written: [Option<f64>; JOINTS],
    last_servo_write: f64,
    last_refresh: f64,
    last_battery: Option<f64>,
    power_on: bool,
    buzzer: bool,
    pub view: HwView,
}
impl<H: RobotHal> HardwareLoop<H> {
    /// Bring the chips up with every servo relaxed.
    pub fn new(mut hal: H, channels: [u8; JOINTS], timing: HardwareTiming) -> Result<Self, String> {
        hal.init()?;
        hal.set_buzzer(false)?;
        let power_line = hal.set_servo_power(false)?;
        Ok(Self {
            hal,
            channels,
            timing,
            energised: [false; JOINTS],
            written: [None; JOINTS],
            last_servo_write: f64::NEG_INFINITY,
            last_refresh: f64::NEG_INFINITY,
            last_battery: None,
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
    /// Relax everything (servos off, power line off, buzzer off).
    pub fn relax(&mut self) -> Result<(), String> {
        let r = self.hal.relax_all();
        self.energised = [false; JOINTS];
        self.written = [None; JOINTS];
        let _ = self.hal.set_servo_power(false);
        self.power_on = false;
        let _ = self.hal.set_buzzer(false);
        self.buzzer = false;
        self.view.energised = 0;
        r
    }
    /// One hardware cycle at `now` against the newest command.
    pub fn cycle(&mut self, now: f64, cmd: &HwCommand) -> &HwView {
        self.view.cycle_s = Some(now);
        self.view.cycles += 1;
        match self.hal.read_imu() {
            Ok(s) => {
                self.view.imu = Some((now, s));
                self.view.imu_error = None;
            }
            Err(e) => self.view.imu_error = Some(e),
        }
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

        let wants = cmd.pulses_us.iter().any(Option::is_some);
        if self.view.watchdog || self.view.fault.is_some() {
            if cmd.clear_latch && !wants {
                self.view.watchdog = false;
                self.view.fault = None;
            }
            return &self.view;
        }
        let stale = now - cmd.issued_s > self.timing.watchdog_s;
        if stale {
            if self.energised.iter().any(|e| *e) || self.power_on {
                self.view.watchdog = true;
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

/// Hardware loop on its own thread (the robot).
pub struct ThreadedHardware {
    mailbox: Arc<Mutex<HwCommand>>,
    view: Arc<Mutex<HwView>>,
    stop: Arc<AtomicBool>,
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
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (m, v, s) = (mailbox.clone(), view.clone(), stop.clone());
        let handle = thread::Builder::new()
            .name("freenove-hardware".into())
            .spawn(move || {
                let mut lp = match HardwareLoop::new(hal, channels, timing) {
                    Ok(lp) => {
                        let _ = ready_tx.send(Ok(()));
                        lp
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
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
                let _ = lp.relax();
                if let Ok(mut out) = v.lock() {
                    *out = lp.view.clone();
                }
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
            handle: Some(handle),
        })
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
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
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
        }
    }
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
    clear_latch: bool,
    last_view: HwView,
    /// The newest supervisor events (status display).
    pub history: Vec<Event>,
    console: Vec<Event>,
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
            clear_latch: false,
            last_view: HwView::default(),
            history: Vec::new(),
            console: Vec::new(),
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
    pub fn request(&mut self, r: &Request, now: f64) -> Result<String, String> {
        let out = self.supervisor.request(r, now);
        if out.is_ok() && matches!(r, Request::Reset) {
            self.clear_latch = true;
        }
        if out.is_ok() && matches!(r, Request::Arm { .. }) {
            // A fresh session: the decoder starts clean.
            self.actuation.arm();
        }
        self.drain_events();
        out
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
        let clear = std::mem::take(&mut self.clear_latch);
        self.seq += 1;
        self.hw.command(HwCommand {
            seq: self.seq,
            issued_s: now,
            pulses_us: pulses,
            servo_power: decision.servo_power,
            buzzer: decision.buzzer,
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
