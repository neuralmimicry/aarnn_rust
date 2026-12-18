// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The safety supervisor. Every servo command passes through it; the network
//! never reaches a servo directly. Physical actuation is risk class R5.
//!
//! Owner decision D2 (17 Dec 2026), the defaults below:
//! - every process starts `Disarmed` with all servos relaxed;
//! - arming needs a person at the robot's own command line typing the
//!   confirmation phrase (`ARM STAND` / `ARM FLOOR`); there is no remote or
//!   automatic arming path;
//! - floor mode needs a clean stand-mode session (legs off the ground) on
//!   the same calibration, and a calibration verified on the robot;
//! - a 200 ms dead-man on the engine link and a 200 ms control watchdog;
//! - an operator e-stop (CLI, keyboard, signal) and an optional GPIO e-stop
//!   button input (off by default; a latching switch is a hardware add-on).
//!
//! Automatic stops: engine link loss or fault, battery low or stale, IMU
//! tilt, free fall or stale IMU, a command out of range or not finite, a
//! control or hardware watchdog miss, a hardware fault. In floor mode a
//! stop whose cause leaves the body under control (link, battery, command
//! range) sits down first; everything else relaxes at once.
//!
//! Independent of the network, every command is clamped to the joint limits
//! and shaped by a velocity and acceleration limit.
use serde::{Deserialize, Serialize};

pub const JOINTS: usize = crate::JOINTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// On a stand, legs off the ground: the first live tests.
    Stand,
    /// Supervised walking on the floor.
    Floor,
}
impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Stand => "stand",
            Mode::Floor => "floor",
        }
    }
    pub fn phrase(self) -> &'static str {
        match self {
            Mode::Stand => "ARM STAND",
            Mode::Floor => "ARM FLOOR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "trigger", rename_all = "snake_case")]
pub enum Trigger {
    Operator,
    Button,
    Signal,
    LinkLoss { age_ms: Option<f64> },
    LinkFault { message: String },
    BatteryLow { load_v: f64, pi_v: f64 },
    BatteryStale,
    Tilt { roll_deg: f64, pitch_deg: f64 },
    FreeFall { accel_g: f64 },
    ImuStale { age_ms: Option<f64> },
    OutOfRange { joint: String, value_deg: f64 },
    NonFinite { joint: String },
    ControlWatchdog { gap_ms: f64 },
    HardwareWatchdog,
    HardwareFault { message: String },
}
impl Trigger {
    pub fn name(&self) -> &'static str {
        match self {
            Trigger::Operator => "operator",
            Trigger::Button => "button",
            Trigger::Signal => "signal",
            Trigger::LinkLoss { .. } => "link_loss",
            Trigger::LinkFault { .. } => "link_fault",
            Trigger::BatteryLow { .. } => "battery_low",
            Trigger::BatteryStale => "battery_stale",
            Trigger::Tilt { .. } => "tilt",
            Trigger::FreeFall { .. } => "free_fall",
            Trigger::ImuStale { .. } => "imu_stale",
            Trigger::OutOfRange { .. } => "out_of_range",
            Trigger::NonFinite { .. } => "non_finite",
            Trigger::ControlWatchdog { .. } => "control_watchdog",
            Trigger::HardwareWatchdog => "hardware_watchdog",
            Trigger::HardwareFault { .. } => "hardware_fault",
        }
    }
    /// Causes that leave the body under control, so a sit is possible.
    fn sittable(&self) -> bool {
        matches!(
            self,
            Trigger::LinkLoss { .. }
                | Trigger::LinkFault { .. }
                | Trigger::BatteryLow { .. }
                | Trigger::BatteryStale
                | Trigger::OutOfRange { .. }
                | Trigger::NonFinite { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopAction {
    /// Every servo unpowered at once.
    Relax,
    /// Controlled descent to the safe crouch, then relax.
    Sit,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Disarmed,
    Shadow,
    Arming {
        mode: Mode,
        since: f64,
    },
    Armed {
        mode: Mode,
        since: f64,
    },
    Sitting {
        mode: Mode,
        since: f64,
        reason: Option<Trigger>,
    },
    EStopped {
        reason: Trigger,
        at: f64,
    },
}
impl State {
    pub fn name(&self) -> &'static str {
        match self {
            State::Disarmed => "disarmed",
            State::Shadow => "shadow",
            State::Arming { .. } => "arming",
            State::Armed { .. } => "armed",
            State::Sitting { .. } => "sitting",
            State::EStopped { .. } => "estopped",
        }
    }
    pub fn mode(&self) -> Option<Mode> {
        match self {
            State::Arming { mode, .. }
            | State::Armed { mode, .. }
            | State::Sitting { mode, .. } => Some(*mode),
            _ => None,
        }
    }
    pub fn actuating(&self) -> bool {
        matches!(
            self,
            State::Arming { .. } | State::Armed { .. } | State::Sitting { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Motion {
    pub max_velocity_dps: f64,
    pub max_accel_dps2: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InactiveJoint {
    /// Keep the last command (a relaxed real servo loses its angle and snaps
    /// back at full speed when re-energised).
    Hold,
    /// Unpower the joint, as the twin's zero-gain inactive joint.
    Relax,
}

/// Safety parameters (owner decision D2 defaults; every value is configurable).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SafetyConfig {
    pub dead_man_ms: f64,
    pub watchdog_ms: f64,
    pub imu_stale_ms: f64,
    pub battery_stale_ms: f64,
    pub load_min_v: f64,
    pub pi_min_v: f64,
    pub arm_min_v: f64,
    pub battery_debounce_ms: f64,
    pub tilt_stand_deg: f64,
    pub tilt_floor_deg: f64,
    pub free_fall_g: f64,
    pub free_fall_ms: f64,
    pub out_of_range_margin_deg: f64,
    pub out_of_range_ms: f64,
    pub stand: Motion,
    pub floor: Motion,
    pub sit: Motion,
    pub warn_s: f64,
    pub stagger_s: f64,
    pub hold_s: f64,
    pub wake_s: f64,
    pub sit_s: f64,
    /// Floor-mode stops that sit first (trigger names); the rest relax.
    pub sit_on: Vec<String>,
    pub inactive_joint: InactiveJoint,
    /// Clean stand-mode time needed before floor mode may be accepted.
    pub min_stand_s: f64,
}
impl Default for SafetyConfig {
    fn default() -> Self {
        Self {
            dead_man_ms: 200.,
            watchdog_ms: 200.,
            imu_stale_ms: 200.,
            battery_stale_ms: 3000.,
            load_min_v: 6.4,
            pi_min_v: 6.4,
            arm_min_v: 7.0,
            battery_debounce_ms: 1000.,
            tilt_stand_deg: 12.,
            tilt_floor_deg: 35.,
            free_fall_g: 0.35,
            free_fall_ms: 60.,
            out_of_range_margin_deg: 10.,
            out_of_range_ms: 40.,
            stand: Motion {
                max_velocity_dps: 120.,
                max_accel_dps2: 1500.,
            },
            floor: Motion {
                max_velocity_dps: 240.,
                max_accel_dps2: 3000.,
            },
            sit: Motion {
                max_velocity_dps: 45.,
                max_accel_dps2: 400.,
            },
            warn_s: 1.5,
            stagger_s: 0.15,
            hold_s: 1.0,
            wake_s: 3.0,
            sit_s: 3.0,
            sit_on: [
                "link_loss",
                "link_fault",
                "battery_low",
                "battery_stale",
                "out_of_range",
                "non_finite",
            ]
            .map(String::from)
            .to_vec(),
            inactive_joint: InactiveJoint::Hold,
            min_stand_s: 60.,
        }
    }
}
/// Floor-mode stops that may sit instead of relaxing.
const SITTABLE: [&str; 6] = [
    "link_loss",
    "link_fault",
    "battery_low",
    "battery_stale",
    "out_of_range",
    "non_finite",
];

impl SafetyConfig {
    /// Every field must lie inside a safe range (NaN fails every check).
    pub fn validate(&self) -> Result<(), String> {
        let ranges: [(&str, f64, f64, f64); 23] = [
            ("dead_man_ms", self.dead_man_ms, 20., 1000.),
            ("watchdog_ms", self.watchdog_ms, 20., 1000.),
            ("imu_stale_ms", self.imu_stale_ms, 20., 1000.),
            // The battery is read every 500 ms.
            ("battery_stale_ms", self.battery_stale_ms, 1000., 10000.),
            ("load_min_v", self.load_min_v, 5.5, 8.4),
            ("pi_min_v", self.pi_min_v, 5.5, 8.4),
            ("arm_min_v", self.arm_min_v, 5.5, 8.4),
            ("battery_debounce_ms", self.battery_debounce_ms, 0., 5000.),
            ("tilt_stand_deg", self.tilt_stand_deg, 2., 60.),
            ("tilt_floor_deg", self.tilt_floor_deg, 5., 60.),
            ("free_fall_g", self.free_fall_g, 0.1, 0.8),
            ("free_fall_ms", self.free_fall_ms, 10., 500.),
            (
                "out_of_range_margin_deg",
                self.out_of_range_margin_deg,
                0.,
                30.,
            ),
            ("out_of_range_ms", self.out_of_range_ms, 2., 500.),
            ("warn_s", self.warn_s, 0.5, 10.),
            ("stagger_s", self.stagger_s, 0.05, 2.),
            ("hold_s", self.hold_s, 0.2, 10.),
            ("wake_s", self.wake_s, 0.5, 30.),
            ("sit_s", self.sit_s, 0.5, 30.),
            ("min_stand_s", self.min_stand_s, 30., 3600.),
            (
                "stand.max_velocity_dps",
                self.stand.max_velocity_dps,
                1.,
                360.,
            ),
            (
                "floor.max_velocity_dps",
                self.floor.max_velocity_dps,
                1.,
                360.,
            ),
            ("sit.max_velocity_dps", self.sit.max_velocity_dps, 1., 360.),
        ];
        for (name, v, lo, hi) in ranges {
            if !(lo..=hi).contains(&v) {
                return Err(format!("safety {name} = {v} outside {lo}..={hi}"));
            }
        }
        for (name, m) in [
            ("stand", self.stand),
            ("floor", self.floor),
            ("sit", self.sit),
        ] {
            if !(10. ..=20000.).contains(&m.max_accel_dps2) {
                return Err(format!(
                    "safety {name}.max_accel_dps2 = {} outside 10..=20000",
                    m.max_accel_dps2
                ));
            }
        }
        if self.tilt_stand_deg > self.tilt_floor_deg {
            return Err("safety tilt_stand_deg must not exceed tilt_floor_deg".into());
        }
        if self.arm_min_v < self.load_min_v || self.arm_min_v < self.pi_min_v {
            return Err("safety arm_min_v must be at least load_min_v and pi_min_v".into());
        }
        if let Some(bad) = self.sit_on.iter().find(|s| !SITTABLE.contains(&s.as_str())) {
            return Err(format!(
                "{bad} cannot sit: only causes that leave the body under control may"
            ));
        }
        Ok(())
    }
    /// SHA-256 of the canonical JSON (recorded with a stand acceptance).
    pub fn digest(&self) -> String {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(self).unwrap_or_default();
        Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    /// May floor mode run under these settings, after a stand session that
    /// ran under `base`? Lists every loosened field.
    ///
    /// Settings the stand session exercised must be no looser than that
    /// session's. Settings only floor mode uses (the floor tilt limit, floor
    /// and sit motion, what sits and for how long) were never exercised on
    /// the stand, so the stand session cannot vouch for them: they must be
    /// no looser than the reviewed defaults, and those without a stricter
    /// direction must equal them.
    pub fn at_least_as_strict_as(&self, base: &SafetyConfig) -> Result<(), String> {
        let d = SafetyConfig::default();
        let mut loose = Vec::new();
        // Smaller is stricter: (name, now, bound, bound's source).
        let at_most = [
            ("dead_man_ms", self.dead_man_ms, base.dead_man_ms, "stand"),
            ("watchdog_ms", self.watchdog_ms, base.watchdog_ms, "stand"),
            (
                "imu_stale_ms",
                self.imu_stale_ms,
                base.imu_stale_ms,
                "stand",
            ),
            (
                "battery_stale_ms",
                self.battery_stale_ms,
                base.battery_stale_ms,
                "stand",
            ),
            (
                "battery_debounce_ms",
                self.battery_debounce_ms,
                base.battery_debounce_ms,
                "stand",
            ),
            (
                "tilt_stand_deg",
                self.tilt_stand_deg,
                base.tilt_stand_deg,
                "stand",
            ),
            (
                "free_fall_ms",
                self.free_fall_ms,
                base.free_fall_ms,
                "stand",
            ),
            (
                "out_of_range_margin_deg",
                self.out_of_range_margin_deg,
                base.out_of_range_margin_deg,
                "stand",
            ),
            (
                "out_of_range_ms",
                self.out_of_range_ms,
                base.out_of_range_ms,
                "stand",
            ),
            (
                "stand.max_velocity_dps",
                self.stand.max_velocity_dps,
                base.stand.max_velocity_dps,
                "stand",
            ),
            (
                "stand.max_accel_dps2",
                self.stand.max_accel_dps2,
                base.stand.max_accel_dps2,
                "stand",
            ),
            // Floor only: bounded by the defaults.
            (
                "tilt_floor_deg",
                self.tilt_floor_deg,
                d.tilt_floor_deg,
                "default",
            ),
            (
                "floor.max_velocity_dps",
                self.floor.max_velocity_dps,
                d.floor.max_velocity_dps,
                "default",
            ),
            (
                "floor.max_accel_dps2",
                self.floor.max_accel_dps2,
                d.floor.max_accel_dps2,
                "default",
            ),
            (
                "sit.max_velocity_dps",
                self.sit.max_velocity_dps,
                d.sit.max_velocity_dps,
                "default",
            ),
            (
                "sit.max_accel_dps2",
                self.sit.max_accel_dps2,
                d.sit.max_accel_dps2,
                "default",
            ),
        ];
        for (name, now, bound, source) in at_most {
            if now > bound || now.is_nan() || bound.is_nan() {
                loose.push(format!("{name} {now} > {source} {bound}"));
            }
        }
        // Larger is stricter (all exercised on the stand).
        let at_least = [
            ("load_min_v", self.load_min_v, base.load_min_v),
            ("pi_min_v", self.pi_min_v, base.pi_min_v),
            ("arm_min_v", self.arm_min_v, base.arm_min_v),
            ("free_fall_g", self.free_fall_g, base.free_fall_g),
            ("warn_s", self.warn_s, base.warn_s),
            ("stagger_s", self.stagger_s, base.stagger_s),
            ("hold_s", self.hold_s, base.hold_s),
            ("wake_s", self.wake_s, base.wake_s),
            ("min_stand_s", self.min_stand_s, base.min_stand_s),
        ];
        for (name, now, bound) in at_least {
            if now < bound || now.is_nan() || bound.is_nan() {
                loose.push(format!("{name} {now} < stand {bound}"));
            }
        }
        // No clear "stricter" direction: unchanged from the stand session
        // (exercised there) or from the defaults (floor only).
        if self.inactive_joint != base.inactive_joint {
            loose.push(format!(
                "inactive_joint {:?} != stand {:?}",
                self.inactive_joint, base.inactive_joint
            ));
        }
        if self.sit_s != d.sit_s {
            loose.push(format!("sit_s {} != default {}", self.sit_s, d.sit_s));
        }
        let (mut a, mut b) = (self.sit_on.clone(), d.sit_on.clone());
        a.sort();
        a.dedup();
        b.sort();
        b.dedup();
        if a != b {
            loose.push(format!("sit_on {a:?} != default {b:?}"));
        }
        if loose.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "safety settings floor mode may not use (looser than the accepted stand session or, for floor-only settings, the defaults): {}",
                loose.join(", ")
            ))
        }
    }
}

/// One control frame's view of the world.
#[derive(Debug, Clone)]
pub struct Frame {
    pub now: f64,
    /// Decoded network targets (rad, output order); `None` while the motor
    /// decoder has no live brain output.
    pub network: Option<[f64; JOINTS]>,
    pub active: [bool; JOINTS],
    pub link_ready: bool,
    /// Seconds since the last applied brain reply; `None` before the first.
    pub link_age_s: Option<f64>,
    pub link_fault: Option<String>,
    pub imu_age_s: Option<f64>,
    /// Roll and pitch (rad).
    pub tilt: Option<(f64, f64)>,
    pub accel_g: Option<f64>,
    pub battery: Option<(f64, f64)>,
    pub battery_age_s: Option<f64>,
    pub button: Option<bool>,
    pub hw_watchdog: bool,
    pub hw_fault: Option<String>,
    /// Time since the previous control frame (s).
    pub loop_gap_s: f64,
}
impl Frame {
    /// A healthy, idle frame (tests and tools start from it).
    pub fn nominal(now: f64) -> Self {
        Self {
            now,
            network: None,
            active: [true; JOINTS],
            link_ready: true,
            link_age_s: Some(0.),
            link_fault: None,
            imu_age_s: Some(0.),
            tilt: Some((0., 0.)),
            accel_g: Some(1.),
            battery: Some((8.0, 8.0)),
            battery_age_s: Some(0.),
            button: None,
            hw_watchdog: false,
            hw_fault: None,
            loop_gap_s: 0.002,
        }
    }
}

/// What the supervisor lets through this frame.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// Joint commands (rad); `None` = relaxed.
    pub commands: [Option<f64>; JOINTS],
    /// Shadow mode: what would have been commanded.
    pub shadow: Option<[f64; JOINTS]>,
    pub servo_power: bool,
    pub buzzer: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Arm { mode: Mode, confirm: String },
    Disarm,
    Estop,
    Reset,
    Shadow { on: bool },
    AcceptStand,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    State {
        from: &'static str,
        to: &'static str,
        at: f64,
    },
    Stop {
        trigger: Trigger,
        action: StopAction,
        at: f64,
    },
    /// Shadow mode: this trigger would have stopped an armed robot.
    WouldStop { trigger: Trigger, at: f64 },
    Refused {
        request: String,
        reason: String,
        at: f64,
    },
}

#[derive(Debug, Clone, Default)]
struct Gate {
    link_ok: bool,
    imu_ok: bool,
    battery: Option<(f64, f64)>,
    button: bool,
    hw_ok: bool,
}

pub struct Supervisor {
    cfg: SafetyConfig,
    names: Vec<String>,
    limits: [[f64; 2]; JOINTS],
    safe: [f64; JOINTS],
    state: State,
    pos: [f64; JOINTS],
    vel: [f64; JOINTS],
    energised: [bool; JOINTS],
    shadow_pos: [f64; JOINTS],
    shadow_vel: [f64; JOINTS],
    shadow_since: f64,
    oor_since: [Option<f64>; JOINTS],
    battery_low_since: Option<f64>,
    free_fall_since: Option<f64>,
    last_now: Option<f64>,
    stand_armed_s: f64,
    last_clean_stand_s: f64,
    stand_accepted: bool,
    floor_ready: Result<(), String>,
    gate: Gate,
    would: Vec<&'static str>,
    events: Vec<Event>,
}

/// Second-order command shaping: velocity and acceleration limited tracking
/// that can always stop at the target.
pub fn shape(pos: &mut f64, vel: &mut f64, target: f64, m: Motion, dt: f64) {
    let vmax = m.max_velocity_dps.to_radians();
    let amax = m.max_accel_dps2.to_radians();
    let e = target - *pos;
    if e == 0. && *vel == 0. {
        return;
    }
    let v_stop = (2. * amax * e.abs()).sqrt().min(vmax) * e.signum();
    *vel += (v_stop - *vel).clamp(-amax * dt, amax * dt);
    *vel = vel.clamp(-vmax, vmax);
    let next = *pos + *vel * dt;
    if (target - next) * e <= 0. {
        *pos = target;
        *vel = 0.;
    } else {
        *pos = next;
    }
}

impl Supervisor {
    pub fn new(
        cfg: SafetyConfig,
        names: Vec<String>,
        limits: [[f64; 2]; JOINTS],
        safe: [f64; JOINTS],
        stand_accepted: bool,
        floor_ready: Result<(), String>,
    ) -> Result<Self, String> {
        cfg.validate()?;
        if names.len() != JOINTS {
            return Err("supervisor needs the 18 joint names".into());
        }
        for (i, [lo, hi]) in limits.iter().enumerate() {
            // NaN-safe: anything but a strictly ordered pair is refused.
            if lo.partial_cmp(hi) != Some(std::cmp::Ordering::Less)
                || !(*lo..=*hi).contains(&safe[i])
            {
                return Err(format!("{}: safe pose outside limits", names[i]));
            }
        }
        Ok(Self {
            cfg,
            names,
            limits,
            safe,
            state: State::Disarmed,
            pos: safe,
            vel: [0.; JOINTS],
            energised: [false; JOINTS],
            shadow_pos: safe,
            shadow_vel: [0.; JOINTS],
            shadow_since: 0.,
            oor_since: [None; JOINTS],
            battery_low_since: None,
            free_fall_since: None,
            last_now: None,
            stand_armed_s: 0.,
            last_clean_stand_s: 0.,
            stand_accepted,
            floor_ready,
            gate: Gate::default(),
            would: Vec::new(),
            events: Vec::new(),
        })
    }
    pub fn state(&self) -> &State {
        &self.state
    }
    pub fn config(&self) -> &SafetyConfig {
        &self.cfg
    }
    pub fn stand_accepted(&self) -> bool {
        self.stand_accepted
    }
    pub fn clean_stand_s(&self) -> f64 {
        self.last_clean_stand_s.max(
            if matches!(
                self.state,
                State::Armed {
                    mode: Mode::Stand,
                    ..
                }
            ) {
                self.stand_armed_s
            } else {
                0.
            },
        )
    }
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
    fn set_state(&mut self, next: State, at: f64) {
        let from = self.state.name();
        let to = next.name();
        self.state = next;
        if from != to {
            self.events.push(Event::State { from, to, at });
        }
    }
    fn motion(&self, mode: Mode) -> Motion {
        match mode {
            Mode::Stand => self.cfg.stand,
            Mode::Floor => self.cfg.floor,
        }
    }
    fn tilt_limit(&self, mode: Option<Mode>) -> f64 {
        match mode {
            Some(Mode::Floor) => self.cfg.tilt_floor_deg,
            _ => self.cfg.tilt_stand_deg,
        }
        .to_radians()
    }
    /// Stop now. Sitting only happens from `Armed` in floor mode, for a cause
    /// listed in `sit_on`; anything else relaxes.
    pub fn stop(&mut self, trigger: Trigger, now: f64) {
        let sit = matches!(
            self.state,
            State::Armed {
                mode: Mode::Floor,
                ..
            }
        ) && trigger.sittable()
            && self.cfg.sit_on.iter().any(|s| s == trigger.name());
        let action = if sit {
            StopAction::Sit
        } else {
            StopAction::Relax
        };
        self.events.push(Event::Stop {
            trigger: trigger.clone(),
            action,
            at: now,
        });
        if matches!(
            self.state,
            State::Armed {
                mode: Mode::Stand,
                ..
            }
        ) {
            self.last_clean_stand_s = 0.;
        }
        if sit {
            self.set_state(
                State::Sitting {
                    mode: Mode::Floor,
                    since: now,
                    reason: Some(trigger),
                },
                now,
            );
        } else {
            self.energised = [false; JOINTS];
            self.vel = [0.; JOINTS];
            self.set_state(
                State::EStopped {
                    reason: trigger,
                    at: now,
                },
                now,
            );
        }
    }
    /// Automatic checks of one frame (`None` = nothing wrong).
    #[allow(clippy::needless_range_loop)]
    fn check(&mut self, f: &Frame, network_checks: bool) -> Option<Trigger> {
        let mode = self.state.mode();
        if f.button == Some(true) {
            return Some(Trigger::Button);
        }
        if f.hw_watchdog {
            return Some(Trigger::HardwareWatchdog);
        }
        if let Some(message) = &f.hw_fault {
            return Some(Trigger::HardwareFault {
                message: message.clone(),
            });
        }
        if f.loop_gap_s * 1e3 > self.cfg.watchdog_ms {
            return Some(Trigger::ControlWatchdog {
                gap_ms: f.loop_gap_s * 1e3,
            });
        }
        match f.imu_age_s {
            Some(age) if age * 1e3 <= self.cfg.imu_stale_ms => {}
            age => {
                return Some(Trigger::ImuStale {
                    age_ms: age.map(|a| a * 1e3),
                });
            }
        }
        if let Some((roll, pitch)) = f.tilt
            && roll.abs().max(pitch.abs()) > self.tilt_limit(mode)
        {
            return Some(Trigger::Tilt {
                roll_deg: roll.to_degrees(),
                pitch_deg: pitch.to_degrees(),
            });
        }
        match f.accel_g {
            Some(g) if g < self.cfg.free_fall_g => {
                let since = *self.free_fall_since.get_or_insert(f.now);
                if (f.now - since) * 1e3 >= self.cfg.free_fall_ms {
                    return Some(Trigger::FreeFall { accel_g: g });
                }
            }
            _ => self.free_fall_since = None,
        }
        if matches!(self.state, State::Sitting { .. }) {
            // A sit handles link, battery and command causes itself.
            return None;
        }
        if let Some(message) = &f.link_fault {
            return Some(Trigger::LinkFault {
                message: message.clone(),
            });
        }
        match f.link_age_s {
            Some(age) if f.link_ready && age * 1e3 <= self.cfg.dead_man_ms => {}
            age => {
                return Some(Trigger::LinkLoss {
                    age_ms: age.map(|a| a * 1e3),
                });
            }
        }
        match (f.battery, f.battery_age_s) {
            (Some((load, pi)), Some(age)) if age * 1e3 <= self.cfg.battery_stale_ms => {
                if load < self.cfg.load_min_v || pi < self.cfg.pi_min_v {
                    let since = *self.battery_low_since.get_or_insert(f.now);
                    if (f.now - since) * 1e3 >= self.cfg.battery_debounce_ms {
                        return Some(Trigger::BatteryLow {
                            load_v: load,
                            pi_v: pi,
                        });
                    }
                } else {
                    self.battery_low_since = None;
                }
            }
            _ => return Some(Trigger::BatteryStale),
        }
        if network_checks && let Some(net) = &f.network {
            let margin = self.cfg.out_of_range_margin_deg.to_radians();
            for i in 0..JOINTS {
                if !f.active[i] {
                    self.oor_since[i] = None;
                    continue;
                }
                let q = net[i];
                if !q.is_finite() {
                    return Some(Trigger::NonFinite {
                        joint: self.names[i].clone(),
                    });
                }
                let [lo, hi] = self.limits[i];
                if q < lo - margin || q > hi + margin {
                    let since = *self.oor_since[i].get_or_insert(f.now);
                    if (f.now - since) * 1e3 >= self.cfg.out_of_range_ms {
                        return Some(Trigger::OutOfRange {
                            joint: self.names[i].clone(),
                            value_deg: q.to_degrees(),
                        });
                    }
                } else {
                    self.oor_since[i] = None;
                }
            }
        }
        None
    }
    fn gate_from(&mut self, f: &Frame) {
        self.gate = Gate {
            link_ok: f.link_ready
                && f.link_fault.is_none()
                && f.link_age_s
                    .is_some_and(|a| a * 1e3 <= self.cfg.dead_man_ms),
            imu_ok: f
                .imu_age_s
                .is_some_and(|a| a * 1e3 <= self.cfg.imu_stale_ms)
                && f.tilt
                    .is_some_and(|(r, p)| r.abs().max(p.abs()) <= self.tilt_limit(None)),
            battery: f.battery.filter(|_| {
                f.battery_age_s
                    .is_some_and(|a| a * 1e3 <= self.cfg.battery_stale_ms)
            }),
            button: f.button == Some(true),
            hw_ok: !f.hw_watchdog && f.hw_fault.is_none(),
        };
    }
    /// The network's target for a joint with the wake blend and limits.
    fn target(
        &self,
        net: &[f64; JOINTS],
        active: &[bool; JOINTS],
        i: usize,
        blend: f64,
        hold: f64,
    ) -> f64 {
        let [lo, hi] = self.limits[i];
        let q = if active[i] && net[i].is_finite() {
            net[i]
        } else {
            hold
        };
        let q = self.safe[i] + blend * (q - self.safe[i]);
        q.clamp(lo, hi)
    }
    /// One control frame.
    pub fn step(&mut self, f: &Frame) -> Decision {
        let dt = self
            .last_now
            .map(|t| (f.now - t).clamp(0., 0.05))
            .unwrap_or(0.);
        self.last_now = Some(f.now);
        self.gate_from(f);
        if self.state.actuating() {
            let network_checks = matches!(self.state, State::Armed { .. });
            if let Some(t) = self.check(f, network_checks) {
                self.stop(t, f.now);
            }
        } else if self.state == State::Shadow
            && let Some(t) = self.check(f, true)
            && !self.would.contains(&t.name())
        {
            self.would.push(t.name());
            self.events.push(Event::WouldStop {
                trigger: t,
                at: f.now,
            });
        }
        let mut d = Decision {
            commands: [None; JOINTS],
            shadow: None,
            servo_power: false,
            buzzer: false,
        };
        match self.state.clone() {
            State::Disarmed | State::EStopped { .. } => {
                self.energised = [false; JOINTS];
            }
            State::Shadow => {
                let blend = ((f.now - self.shadow_since) / self.cfg.wake_s).clamp(0., 1.);
                let m = self.cfg.floor;
                for i in 0..JOINTS {
                    let hold = self.shadow_pos[i];
                    let t = match &f.network {
                        Some(net) => self.target(net, &f.active, i, blend, hold),
                        None => hold,
                    };
                    shape(&mut self.shadow_pos[i], &mut self.shadow_vel[i], t, m, dt);
                }
                d.shadow = Some(self.shadow_pos);
            }
            State::Arming { mode, since } => {
                let t = f.now - since;
                let w = self.cfg.warn_s;
                d.buzzer = t < w && (t * 4.).fract() < 0.5;
                d.servo_power = t >= w;
                let legs = if t < w {
                    0
                } else {
                    (((t - w) / self.cfg.stagger_s).floor() as usize + 1).min(6)
                };
                for (i, cmd) in d.commands.iter_mut().enumerate() {
                    if i / 3 < legs {
                        self.energised[i] = true;
                        self.pos[i] = self.safe[i];
                        self.vel[i] = 0.;
                        *cmd = Some(self.safe[i]);
                    }
                }
                if t >= w + 6. * self.cfg.stagger_s + self.cfg.hold_s {
                    self.oor_since = [None; JOINTS];
                    self.stand_armed_s = 0.;
                    self.set_state(State::Armed { mode, since: f.now }, f.now);
                }
            }
            State::Armed { mode, since } => {
                d.servo_power = true;
                let blend = ((f.now - since) / self.cfg.wake_s).clamp(0., 1.);
                let m = self.motion(mode);
                for (i, cmd) in d.commands.iter_mut().enumerate() {
                    let hold = self.pos[i];
                    if f.network.is_some()
                        && !f.active[i]
                        && self.cfg.inactive_joint == InactiveJoint::Relax
                    {
                        self.energised[i] = false;
                        continue;
                    }
                    let target = match &f.network {
                        Some(net) => self.target(net, &f.active, i, blend, hold),
                        None => hold,
                    };
                    shape(&mut self.pos[i], &mut self.vel[i], target, m, dt);
                    let [lo, hi] = self.limits[i];
                    if self.pos[i] <= lo || self.pos[i] >= hi {
                        self.pos[i] = self.pos[i].clamp(lo, hi);
                        self.vel[i] = 0.;
                    }
                    self.energised[i] = true;
                    *cmd = Some(self.pos[i]);
                }
                if mode == Mode::Stand {
                    self.stand_armed_s += dt;
                }
            }
            State::Sitting { since, reason, .. } => {
                d.servo_power = true;
                for (i, cmd) in d.commands.iter_mut().enumerate() {
                    if self.energised[i] {
                        shape(
                            &mut self.pos[i],
                            &mut self.vel[i],
                            self.safe[i],
                            self.cfg.sit,
                            dt,
                        );
                        *cmd = Some(self.pos[i]);
                    }
                }
                if f.now - since >= self.cfg.sit_s {
                    self.energised = [false; JOINTS];
                    d.commands = [None; JOINTS];
                    d.servo_power = false;
                    match reason {
                        Some(trigger) => self.set_state(
                            State::EStopped {
                                reason: trigger,
                                at: f.now,
                            },
                            f.now,
                        ),
                        None => self.set_state(State::Disarmed, f.now),
                    }
                }
            }
        }
        d
    }
    /// Every precondition of an arm request, without arming.
    pub fn check_arm(&self, mode: Mode, confirm: &str) -> Result<(), String> {
        if !matches!(self.state, State::Disarmed | State::Shadow) {
            return Err(format!("cannot arm from {}", self.state.name()));
        }
        if confirm != mode.phrase() {
            return Err(format!(
                "type the confirmation phrase exactly: {}",
                mode.phrase()
            ));
        }
        let g = &self.gate;
        if !g.hw_ok {
            return Err("hardware fault or watchdog latched".into());
        }
        if g.button {
            return Err("e-stop button pressed".into());
        }
        if !g.link_ok {
            return Err("no live engine link (dead-man)".into());
        }
        if !g.imu_ok {
            return Err("IMU not fresh or the body is not level".into());
        }
        match g.battery {
            Some((load, pi)) if load >= self.cfg.arm_min_v && pi >= self.cfg.arm_min_v => {}
            Some((load, pi)) => {
                return Err(format!(
                    "battery too low to start: load {load:.2} V, Pi {pi:.2} V (need {:.1} V)",
                    self.cfg.arm_min_v
                ));
            }
            None => return Err("no fresh battery reading".into()),
        }
        if mode == Mode::Floor {
            if !self.stand_accepted {
                return Err("floor mode needs a clean stand-mode session on this calibration first (accept-stand)".into());
            }
            self.floor_ready.clone()?;
        }
        Ok(())
    }
    /// An operator request (local control socket only). Returns a message.
    pub fn request(&mut self, r: &Request, now: f64) -> Result<String, String> {
        let result = self.apply(r, now);
        if let Err(reason) = &result {
            self.events.push(Event::Refused {
                request: format!("{r:?}"),
                reason: reason.clone(),
                at: now,
            });
        }
        result
    }
    fn apply(&mut self, r: &Request, now: f64) -> Result<String, String> {
        match r {
            Request::Arm { mode, confirm } => {
                self.check_arm(*mode, confirm)?;
                self.pos = self.safe;
                self.vel = [0.; JOINTS];
                self.set_state(
                    State::Arming {
                        mode: *mode,
                        since: now,
                    },
                    now,
                );
                Ok(format!(
                    "arming {:?}: warning beeps, then the legs energise one at a time",
                    mode
                ))
            }
            Request::Disarm => match self.state.clone() {
                State::Armed {
                    mode: Mode::Floor, ..
                } => {
                    self.set_state(
                        State::Sitting {
                            mode: Mode::Floor,
                            since: now,
                            reason: None,
                        },
                        now,
                    );
                    Ok("sitting down, then relaxing".into())
                }
                State::Armed {
                    mode: Mode::Stand, ..
                } => {
                    self.last_clean_stand_s = self.stand_armed_s;
                    self.energised = [false; JOINTS];
                    self.set_state(State::Disarmed, now);
                    Ok(format!(
                        "relaxed after {:.0} s of stand mode",
                        self.last_clean_stand_s
                    ))
                }
                State::Arming { .. } | State::Shadow => {
                    self.energised = [false; JOINTS];
                    self.set_state(State::Disarmed, now);
                    Ok("disarmed".into())
                }
                State::Sitting { .. } => Ok("already sitting".into()),
                s => Ok(format!("already {}", s.name())),
            },
            Request::Estop => {
                self.stop(Trigger::Operator, now);
                Ok("E-STOP: all servos relaxed".into())
            }
            Request::Reset => match &self.state {
                State::EStopped { .. } => {
                    if self.gate.button {
                        return Err("release the e-stop button first".into());
                    }
                    self.set_state(State::Disarmed, now);
                    Ok("reset to disarmed; arming is needed again".into())
                }
                s => Err(format!("nothing to reset in {}", s.name())),
            },
            Request::Shadow { on: true } => {
                if self.state != State::Disarmed {
                    return Err(format!(
                        "shadow mode starts from disarmed, not {}",
                        self.state.name()
                    ));
                }
                self.shadow_pos = self.safe;
                self.shadow_vel = [0.; JOINTS];
                self.shadow_since = now;
                self.would.clear();
                self.set_state(State::Shadow, now);
                Ok("shadow mode: actuators disabled, commands logged".into())
            }
            Request::Shadow { on: false } => {
                if self.state == State::Shadow {
                    self.set_state(State::Disarmed, now);
                }
                Ok("shadow mode off".into())
            }
            Request::AcceptStand => {
                if self.state != State::Disarmed {
                    return Err("accept the stand session after disarming".into());
                }
                if self.last_clean_stand_s < self.cfg.min_stand_s {
                    return Err(format!(
                        "need {:.0} s of stand mode ended by disarm without an e-stop (have {:.0} s)",
                        self.cfg.min_stand_s, self.last_clean_stand_s
                    ));
                }
                self.stand_accepted = true;
                Ok("stand session accepted for this calibration".into())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sup(stand_accepted: bool) -> Supervisor {
        let names = (0..JOINTS).map(|i| format!("j{i}")).collect();
        Supervisor::new(
            SafetyConfig::default(),
            names,
            [[-0.7, 0.7]; JOINTS],
            [0.1; JOINTS],
            stand_accepted,
            Ok(()),
        )
        .unwrap()
    }
    fn arm(s: &mut Supervisor, mode: Mode, t: &mut f64) {
        s.step(&Frame::nominal(*t));
        s.request(
            &Request::Arm {
                mode,
                confirm: mode.phrase().into(),
            },
            *t,
        )
        .unwrap();
        while !matches!(s.state(), State::Armed { .. }) {
            *t += 0.002;
            s.step(&Frame::nominal(*t));
            assert!(*t < 10., "arming never finished");
        }
    }
    #[test]
    fn starts_disarmed_and_relaxed_and_needs_the_phrase() {
        let mut s = sup(false);
        let d = s.step(&Frame::nominal(0.));
        assert_eq!(d.commands, [None; JOINTS]);
        assert!(!d.servo_power);
        assert!(
            s.request(
                &Request::Arm {
                    mode: Mode::Stand,
                    confirm: "arm".into()
                },
                0.
            )
            .is_err()
        );
        assert!(
            s.request(
                &Request::Arm {
                    mode: Mode::Stand,
                    confirm: "ARM FLOOR".into()
                },
                0.
            )
            .is_err()
        );
        assert_eq!(s.state(), &State::Disarmed);
        // Floor mode needs an accepted stand session first.
        assert!(
            s.request(
                &Request::Arm {
                    mode: Mode::Floor,
                    confirm: "ARM FLOOR".into()
                },
                0.
            )
            .is_err()
        );
    }
    #[test]
    fn arming_beeps_then_energises_one_leg_at_a_time() {
        let mut s = sup(false);
        s.step(&Frame::nominal(0.));
        s.request(
            &Request::Arm {
                mode: Mode::Stand,
                confirm: "ARM STAND".into(),
            },
            0.,
        )
        .unwrap();
        let d = s.step(&Frame::nominal(0.1));
        assert!(d.buzzer && d.commands == [None; JOINTS]);
        let d = s.step(&Frame::nominal(1.51));
        assert_eq!(d.commands.iter().filter(|c| c.is_some()).count(), 3);
        let d = s.step(&Frame::nominal(1.51 + 0.15));
        assert_eq!(d.commands.iter().filter(|c| c.is_some()).count(), 6);
        let d = s.step(&Frame::nominal(1.5 + 6. * 0.15 + 0.5));
        assert_eq!(d.commands, [Some(0.1); JOINTS]);
        s.step(&Frame::nominal(1.5 + 0.9 + 1.0 + 0.01));
        assert!(matches!(
            s.state(),
            State::Armed {
                mode: Mode::Stand,
                ..
            }
        ));
    }
    #[test]
    fn shaping_bounds_velocity_and_reaches_the_target() {
        let m = Motion {
            max_velocity_dps: 100.,
            max_accel_dps2: 1000.,
        };
        let (mut p, mut v) = (0., 0.);
        let target = 40f64.to_radians();
        let mut prev = p;
        for _ in 0..1000 {
            shape(&mut p, &mut v, target, m, 0.002);
            assert!((p - prev).abs() <= 100f64.to_radians() * 0.002 + 1e-12);
            prev = p;
        }
        assert_eq!(p, target);
        assert_eq!(v, 0.);
    }
    #[test]
    fn network_targets_are_clamped_blended_and_rate_limited() {
        let mut s = sup(false);
        let mut t = 0.;
        arm(&mut s, Mode::Stand, &mut t);
        let mut f = Frame::nominal(t);
        f.network = Some([0.75; JOINTS]); // beyond the 0.7 limit, inside the margin
        let mut prev = [0.1; JOINTS];
        for _ in 0..3000 {
            t += 0.002;
            f.now = t;
            let d = s.step(&f);
            for (p, c) in prev.iter_mut().zip(d.commands) {
                let q = c.unwrap();
                assert!(q <= 0.7 + 1e-12);
                assert!((q - *p).abs() <= 120f64.to_radians() * 0.002 + 1e-9);
                *p = q;
            }
        }
        assert!(matches!(s.state(), State::Armed { .. }));
        assert!((prev[0] - 0.7).abs() < 1e-9);
    }
    #[test]
    fn stand_session_unlocks_floor_mode_only_when_clean() {
        let mut s = sup(false);
        let mut t = 0.;
        arm(&mut s, Mode::Stand, &mut t);
        for _ in 0..(61. / 0.002) as usize {
            t += 0.002;
            s.step(&Frame::nominal(t));
        }
        s.request(&Request::Disarm, t).unwrap();
        s.request(&Request::AcceptStand, t).unwrap();
        assert!(s.stand_accepted());
        // A stand session ended by an e-stop does not count.
        let mut s = sup(false);
        let mut t = 0.;
        arm(&mut s, Mode::Stand, &mut t);
        for _ in 0..(61. / 0.002) as usize {
            t += 0.002;
            s.step(&Frame::nominal(t));
        }
        s.request(&Request::Estop, t).unwrap();
        s.request(&Request::Reset, t).unwrap();
        assert!(s.request(&Request::AcceptStand, t).is_err());
    }
    #[test]
    fn floor_disarm_sits_down_before_relaxing() {
        let mut s = sup(true);
        let mut t = 0.;
        arm(&mut s, Mode::Floor, &mut t);
        let mut f = Frame::nominal(t);
        f.network = Some([0.5; JOINTS]);
        for _ in 0..2000 {
            t += 0.002;
            f.now = t;
            s.step(&f);
        }
        s.request(&Request::Disarm, t).unwrap();
        assert!(matches!(s.state(), State::Sitting { reason: None, .. }));
        let mut last = None;
        while matches!(s.state(), State::Sitting { .. }) {
            t += 0.002;
            f.now = t;
            last = Some(s.step(&f));
        }
        assert_eq!(s.state(), &State::Disarmed);
        assert_eq!(last.unwrap().commands, [None; JOINTS]);
    }
    #[test]
    fn config_validation_refuses_unsafe_values() {
        let mut c = SafetyConfig::default();
        assert!(c.validate().is_ok());
        c.dead_man_ms = 5000.;
        assert!(c.validate().is_err());
        let mut c = SafetyConfig::default();
        c.sit_on.push("tilt".into());
        assert!(c.validate().is_err());
        let mut c = SafetyConfig::default();
        c.floor.max_velocity_dps = 1000.;
        assert!(c.validate().is_err());
    }
    #[test]
    fn every_safety_field_is_bounded() {
        // Each override alone must be refused (the review's examples first:
        // min_stand_s 0 unlocked floor mode, stagger_s 0 overflowed).
        let cases: &[(&str, serde_json::Value)] = &[
            ("min_stand_s", 0.into()),
            ("stagger_s", 0.into()),
            ("stagger_s", (-1.).into()),
            ("hold_s", 0.into()),
            ("warn_s", 0.into()),
            ("warn_s", 1e6.into()),
            ("free_fall_g", 0.into()),
            ("free_fall_g", 2.into()),
            ("free_fall_ms", 0.into()),
            ("free_fall_ms", 1e5.into()),
            ("battery_debounce_ms", (-5.).into()),
            ("battery_debounce_ms", 1e6.into()),
            ("battery_stale_ms", 1e9.into()),
            ("battery_stale_ms", 100.into()),
            ("out_of_range_margin_deg", 90.into()),
            ("out_of_range_margin_deg", (-1.).into()),
            ("out_of_range_ms", 1e5.into()),
            ("dead_man_ms", 1.into()),
            ("watchdog_ms", 1.into()),
            ("imu_stale_ms", 5000.into()),
            ("wake_s", 0.into()),
            ("sit_s", 1e4.into()),
            ("tilt_stand_deg", 0.5.into()),
            ("tilt_floor_deg", 90.into()),
            ("load_min_v", 3.into()),
            ("arm_min_v", 6.into()),
            ("min_stand_s", 1e9.into()),
        ];
        for (field, value) in cases {
            let c: SafetyConfig =
                serde_json::from_value(serde_json::json!({ *field: value.clone() })).unwrap();
            assert!(c.validate().is_err(), "{field} = {value} accepted");
        }
        for name in ["stand", "floor", "sit"] {
            for m in [
                serde_json::json!({"max_velocity_dps": 0.5, "max_accel_dps2": 100.}),
                serde_json::json!({"max_velocity_dps": 100., "max_accel_dps2": 1.}),
                serde_json::json!({"max_velocity_dps": 100., "max_accel_dps2": 1e6}),
            ] {
                let c: SafetyConfig =
                    serde_json::from_value(serde_json::json!({ name: m })).unwrap();
                assert!(c.validate().is_err(), "{name} {m}");
            }
        }
        let c = SafetyConfig {
            min_stand_s: f64::NAN,
            ..SafetyConfig::default()
        };
        assert!(c.validate().is_err());
    }
    #[test]
    fn strictness_compares_every_field() {
        let base = SafetyConfig::default();
        assert!(base.at_least_as_strict_as(&base).is_ok());
        let stricter = SafetyConfig {
            dead_man_ms: 150.,
            tilt_floor_deg: 30.,
            arm_min_v: 7.4,
            min_stand_s: 120.,
            ..SafetyConfig::default()
        };
        stricter.at_least_as_strict_as(&base).unwrap();
        assert!(base.at_least_as_strict_as(&stricter).is_err());
        for loose in [
            SafetyConfig {
                tilt_floor_deg: 40.,
                ..SafetyConfig::default()
            },
            SafetyConfig {
                free_fall_g: 0.3,
                ..SafetyConfig::default()
            },
            SafetyConfig {
                stagger_s: 0.1,
                ..SafetyConfig::default()
            },
            SafetyConfig {
                inactive_joint: InactiveJoint::Relax,
                ..SafetyConfig::default()
            },
            SafetyConfig {
                sit_on: vec!["link_loss".into()],
                ..SafetyConfig::default()
            },
        ] {
            assert!(loose.at_least_as_strict_as(&base).is_err(), "{loose:?}");
        }
        assert_ne!(base.digest(), stricter.digest());
        assert_eq!(base.digest(), SafetyConfig::default().digest());
    }
    #[test]
    fn floor_only_settings_are_bounded_by_the_defaults_not_the_stand_session() {
        // A stand session run with loose floor-only settings (which the
        // stand never uses) does not vouch for them.
        let d = SafetyConfig::default();
        let stand = SafetyConfig {
            tilt_floor_deg: 60.,
            floor: Motion {
                max_velocity_dps: 360.,
                max_accel_dps2: 20000.,
            },
            sit: Motion {
                max_velocity_dps: 300.,
                ..d.sit
            },
            sit_s: 0.5,
            sit_on: vec!["link_loss".into()],
            ..d
        };
        stand.validate().unwrap();
        assert!(stand.at_least_as_strict_as(&stand).is_err());
        for (field, value) in [
            ("tilt_floor_deg", serde_json::json!(36.)),
            (
                "floor",
                serde_json::json!({"max_velocity_dps": 241., "max_accel_dps2": 3000.}),
            ),
            (
                "floor",
                serde_json::json!({"max_velocity_dps": 240., "max_accel_dps2": 3001.}),
            ),
            (
                "sit",
                serde_json::json!({"max_velocity_dps": 46., "max_accel_dps2": 400.}),
            ),
            ("sit_s", serde_json::json!(2.)),
            ("sit_on", serde_json::json!(["link_loss"])),
        ] {
            let c: SafetyConfig =
                serde_json::from_value(serde_json::json!({ field: value.clone() })).unwrap();
            let e = c.at_least_as_strict_as(&stand).unwrap_err();
            assert!(e.contains("default"), "{field} {value}: {e}");
        }
        // Tightening a floor-only setting past the defaults is fine.
        let tight = SafetyConfig {
            tilt_floor_deg: 20.,
            floor: Motion {
                max_velocity_dps: 150.,
                max_accel_dps2: 2000.,
            },
            ..SafetyConfig::default()
        };
        tight
            .at_least_as_strict_as(&SafetyConfig::default())
            .unwrap();
    }
}
