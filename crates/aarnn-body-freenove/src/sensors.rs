// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Real measurements to the twin's 38 normalised sensory channels, with the
//! twin's normalisations (`adapters/mujoco/src/legacy.rs`,
//! `adapters/webots/src/legacy.rs`) applied term for term:
//!
//! - `legacy-angle`: efference-copy estimate on the -3.14..3.14 rad map;
//! - `legacy-contact`: kinematic estimate (floor mode) or 0;
//! - `legacy-accel` / `legacy-gyro`: MPU-6050 body-frame specific force and
//!   angular velocity on the +-20 m/s^2 and +-10 rad/s maps (the twin reads
//!   the same body-frame quantities);
//! - `legacy-camera`: the shared log-luminance event cell
//!   (`aarnn_embodiment::vision::Cell`) on the camera's centre patch;
//! - `legacy-range`: `1 - d / reach` with the record's minimum distance and
//!   reach; both twin sonar channels read the single HC-SR04;
//! - `needs-energy`: load-battery state-of-charge proxy; `needs-consume` 0;
//!   `needs-cue` unavailable (0).
use crate::contract::{ChannelInfo, Provenance, neutral};
use crate::hardware::map;
use crate::kinematics::{self, FOOT_RADIUS};
use aarnn_embodiment::{aer::Model, vision::Cell};
use serde::Serialize;

/// IMU sample in body axes (x forward, y left, z up).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct BodyImu {
    pub accel_mps2: [f64; 3],
    pub gyro_rps: [f64; 3],
}

/// Map a sensor-axes sample into body axes and remove the gyro bias.
pub fn to_body(axes: [[i8; 3]; 3], bias: [f64; 3], accel: [f64; 3], gyro: [f64; 3]) -> BodyImu {
    let m = |v: [f64; 3]| -> [f64; 3] {
        std::array::from_fn(|i| (0..3).map(|j| f64::from(axes[i][j]) * v[j]).sum())
    };
    let g = m(gyro);
    BodyImu {
        accel_mps2: m(accel),
        gyro_rps: std::array::from_fn(|i| g[i] - bias[i]),
    }
}

/// Complementary attitude filter: gyro integration corrected toward the
/// accelerometer's gravity direction. Yaw is gyro-only (it drifts) and is
/// used only for the replay pose, never for safety.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct Attitude {
    pub roll: f64,
    pub pitch: f64,
    pub yaw: f64,
    initialised: bool,
}
impl Attitude {
    pub fn update(&mut self, imu: &BodyImu, dt: f64) {
        let [ax, ay, az] = imu.accel_mps2;
        let roll_acc = ay.atan2(az);
        let pitch_acc = (-ax).atan2(ay.hypot(az));
        if !self.initialised {
            self.roll = roll_acc;
            self.pitch = pitch_acc;
            self.initialised = true;
            return;
        }
        let [gx, gy, gz] = imu.gyro_rps;
        // Trust the accelerometer only near 1 g (not while being shaken).
        let g = (ax * ax + ay * ay + az * az).sqrt() / 9.80665;
        let k = if (0.8..1.2).contains(&g) { 0.02 } else { 0. };
        self.roll = (1. - k) * (self.roll + gx * dt) + k * roll_acc;
        self.pitch = (1. - k) * (self.pitch + gy * dt) + k * pitch_acc;
        self.yaw += gz * dt;
    }
    pub fn tilt(&self) -> f64 {
        self.roll.abs().max(self.pitch.abs())
    }
    /// Body-to-world rotation (Z-Y-X yaw, pitch, roll).
    pub fn rotation(&self) -> [[f64; 3]; 3] {
        let (sr, cr) = self.roll.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let (sy, cy) = self.yaw.sin_cos();
        [
            [cy * cp, cy * sp * sr - sy * cr, cy * sp * cr + sy * sr],
            [sy * cp, sy * sp * sr + cy * cr, sy * sp * cr - cy * sr],
            [-sp, cp * sr, cp * cr],
        ]
    }
    /// The same rotation as a quaternion `[w, x, y, z]` (MuJoCo order).
    pub fn quaternion(&self) -> [f64; 4] {
        let (sr, cr) = (self.roll / 2.).sin_cos();
        let (sp, cp) = (self.pitch / 2.).sin_cos();
        let (sy, cy) = (self.yaw / 2.).sin_cos();
        [
            cr * cp * cy + sr * sp * sy,
            sr * cp * cy - cr * sp * sy,
            cr * sp * cy + sr * cp * sy,
            cr * cp * sy - sr * sp * cy,
        ]
    }
}

/// Six foot-contact estimates from joint angles and attitude on a flat
/// floor: a foot is down when it is within `band_m` of the lowest foot.
pub fn kinematic_contacts(q: &[f64; 18], attitude: &Attitude, band_m: f64) -> ([f64; 6], f64) {
    let r = attitude.rotation();
    let mut z = [0.; 6];
    for (leg, (side, row)) in kinematics::LEGS.iter().enumerate() {
        let p =
            kinematics::foot_position(*side, *row, [q[3 * leg], q[3 * leg + 1], q[3 * leg + 2]]);
        // Height in a level frame (yaw does not change height).
        z[leg] = r[2][0] * p[0] + r[2][1] * p[1] + r[2][2] * p[2];
    }
    let lowest = z.iter().copied().fold(f64::INFINITY, f64::min);
    let contacts = std::array::from_fn(|i| if z[i] - lowest <= band_m { 1. } else { 0. });
    (contacts, FOOT_RADIUS - lowest)
}

/// Everything the pipeline reads in one 2 ms frame.
#[derive(Debug, Clone, Default)]
pub struct Readings {
    pub imu: Option<BodyImu>,
    pub attitude: Attitude,
    /// `Some(Some(d))` echo, `Some(None)` no echo, `None` no sonar.
    pub sonar: Option<Option<f64>>,
    pub load_v: Option<f64>,
    pub luminance: Option<f64>,
    /// Efference-copy joint estimates (rad, output order).
    pub joints: [f64; 18],
    /// Feet on the floor are plausible (armed in floor mode).
    pub on_floor: bool,
}

/// Per-channel slot resolved once from the record.
#[derive(Debug, Clone)]
enum Slot {
    Angle(usize),
    Contact(usize),
    Accel(usize),
    Gyro(usize),
    Camera(bool),
    Range { reach: f64, min: f64 },
    Energy,
    Constant(f64),
}

/// Battery state-of-charge proxy range (2S Li-ion under load).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct EnergyMap {
    pub empty_v: f64,
    pub full_v: f64,
}

/// Hooks for sensors added later (foot switches, servo current, feedback
/// servos). A hook that is set replaces the estimate and its provenance.
#[derive(Default)]
pub struct UpgradeHooks {
    pub foot_contact: Option<Box<dyn FnMut() -> Option<[bool; 6]> + Send>>,
    pub joint_angle: Option<Box<dyn FnMut() -> Option<[f64; 18]> + Send>>,
    pub joint_load: Option<Box<dyn FnMut() -> Option<[f64; 6]> + Send>>,
}

pub struct SensorPipeline {
    slots: Vec<Slot>,
    channels: Vec<ChannelInfo>,
    cell: Cell,
    energy: EnergyMap,
    contact_band_m: f64,
    hooks: UpgradeHooks,
    /// Channels fed their neutral value in the last frame.
    pub stale: Vec<usize>,
    /// Last joint-load reading from a current-sensing hook (not in the record).
    pub joint_load: Option<[f64; 6]>,
}

impl SensorPipeline {
    pub fn new(model: &Model, camera: bool, energy: EnergyMap) -> Result<Self, String> {
        let m = map();
        let joints = &model.io.output_names;
        let mut slots = Vec::new();
        let mut channels = Vec::new();
        for (index, s) in model.io.sensors.iter().enumerate() {
            let slot = match s.kind.as_str() {
                "legacy-angle" => {
                    let joint = s.joint.as_deref().ok_or("angle sensor without a joint")?;
                    Slot::Angle(
                        joints
                            .iter()
                            .position(|j| j == joint)
                            .ok_or("angle joint not an output")?,
                    )
                }
                "legacy-contact" => {
                    let body = s.body.as_deref().unwrap_or("");
                    let leg = kinematics::LEGS
                        .iter()
                        .position(|(side, row)| body.contains(&format!("_{side}{row}_tibia")))
                        .ok_or_else(|| format!("foot sensor {} on body {body}", s.name))?;
                    Slot::Contact(leg)
                }
                "legacy-accel" => Slot::Accel(s.axis.filter(|a| *a < 3).ok_or("accel axis")?),
                "legacy-gyro" => Slot::Gyro(s.axis.filter(|a| *a < 3).ok_or("gyro axis")?),
                "legacy-camera" => {
                    if s.retina_shape != Some([1, 1]) || s.cell != Some([0, 0]) {
                        return Err(format!("camera channel {} is not the 1x1 retina", s.name));
                    }
                    match s.mode.as_deref() {
                        Some("on") => Slot::Camera(true),
                        Some("off") => Slot::Camera(false),
                        _ => return Err(format!("camera mode of {}", s.name)),
                    }
                }
                "legacy-range" => {
                    if s.lookup.is_some() {
                        return Err("range lookup tables are not used by the hexapod".into());
                    }
                    Slot::Range {
                        reach: s.angle_rad.filter(|r| *r > 0.).ok_or("range reach")?,
                        min: s.min_m.unwrap_or(0.),
                    }
                }
                "needs-energy" => Slot::Energy,
                "needs-consume" | "needs-cue" => Slot::Constant(0.),
                other => return Err(format!("sensor kind {other} has no real-robot source")),
            };
            let source = m
                .sensor_sources
                .get(&s.kind)
                .ok_or_else(|| format!("no documented source for {}", s.kind))?;
            let mut provenance = match source.provenance.as_str() {
                "measured" => Provenance::Measured,
                "estimated" => Provenance::Estimated,
                "constant" => Provenance::Constant,
                _ => Provenance::Unavailable,
            };
            if matches!(slot, Slot::Camera(_)) && !camera {
                provenance = Provenance::Unavailable;
            }
            let neutral = source
                .neutral
                .unwrap_or_else(|| neutral(&s.kind, s.axis, s.range));
            channels.push(ChannelInfo {
                index,
                name: s.name.clone(),
                kind: s.kind.clone(),
                provenance,
                neutral,
                source: if provenance == Provenance::Unavailable && matches!(slot, Slot::Camera(_))
                {
                    "camera disabled in the bridge configuration".into()
                } else {
                    source.source.clone()
                },
            });
            slots.push(slot);
        }
        Ok(Self {
            slots,
            channels,
            cell: Cell::default(),
            energy,
            contact_band_m: 0.012,
            hooks: UpgradeHooks::default(),
            stale: Vec::new(),
            joint_load: None,
        })
    }
    /// Provenance of every channel (the run header and `aarnn-freenove contract`).
    pub fn channels(&self) -> &[ChannelInfo] {
        &self.channels
    }
    /// Install six foot switches: the contact channels become measurements.
    pub fn set_foot_contact_source(&mut self, f: Box<dyn FnMut() -> Option<[bool; 6]> + Send>) {
        self.hooks.foot_contact = Some(f);
        self.relabel("legacy-contact", "foot switches (hardware upgrade)");
    }
    /// Install servos with position output: the angle channels become measurements.
    pub fn set_joint_angle_source(&mut self, f: Box<dyn FnMut() -> Option<[f64; 18]> + Send>) {
        self.hooks.joint_angle = Some(f);
        self.relabel("legacy-angle", "servo position feedback (hardware upgrade)");
    }
    /// Install per-leg servo current sensing (recorded; not a record channel).
    pub fn set_joint_load_source(&mut self, f: Box<dyn FnMut() -> Option<[f64; 6]> + Send>) {
        self.hooks.joint_load = Some(f);
    }
    fn relabel(&mut self, kind: &str, source: &str) {
        for c in self.channels.iter_mut().filter(|c| c.kind == kind) {
            c.provenance = Provenance::Measured;
            c.source = source.into();
        }
    }
    /// One frame of 38 normalised values in record order.
    pub fn frame(&mut self, r: &Readings, dt: f64) -> Result<Vec<f64>, String> {
        let norm = |v: f64, a: f64, b: f64| ((v - a) / (b - a)).clamp(0., 1.);
        let joints = match self.hooks.joint_angle.as_mut().and_then(|f| f()) {
            Some(measured) => measured,
            None => r.joints,
        };
        let switches = self.hooks.foot_contact.as_mut().and_then(|f| f());
        if let Some(f) = self.hooks.joint_load.as_mut() {
            self.joint_load = f();
        }
        let contacts = match switches {
            Some(s) => s.map(|b| if b { 1. } else { 0. }),
            None if r.on_floor => kinematic_contacts(&joints, &r.attitude, self.contact_band_m).0,
            None => [0.; 6],
        };
        // The event cell is advanced once per frame with the newest light
        // (a held value between camera frames produces no events).
        let camera = match r.luminance {
            Some(l) => Some(self.cell.sample(l.clamp(0., 1.), dt)?),
            None => None,
        };
        self.stale.clear();
        let mut out = Vec::with_capacity(self.slots.len());
        for (i, slot) in self.slots.iter().enumerate() {
            let value = match *slot {
                // The twin's legacy angle map is the literal +-3.14 rad.
                #[allow(clippy::approx_constant)]
                Slot::Angle(j) => Some(norm(joints[j], -3.14, 3.14)),
                Slot::Contact(leg) => Some(contacts[leg]),
                Slot::Accel(a) => r.imu.map(|imu| norm(imu.accel_mps2[a], -20., 20.)),
                Slot::Gyro(a) => r.imu.map(|imu| norm(imu.gyro_rps[a], -10., 10.)),
                Slot::Camera(on) => camera.map(|c| if on { c[0] } else { c[1] }),
                Slot::Range { reach, min } => r.sonar.map(|echo| {
                    let d = echo.unwrap_or(reach).clamp(min, reach);
                    1. - d / reach
                }),
                Slot::Energy => r
                    .load_v
                    .map(|v| norm(v, self.energy.empty_v, self.energy.full_v)),
                Slot::Constant(v) => Some(v),
            };
            let v = match value {
                Some(v) if v.is_finite() => v,
                _ => {
                    self.stale.push(i);
                    self.channels[i].neutral
                }
            };
            out.push(v.clamp(0., 1.));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::embedded_model;
    fn pipeline(camera: bool) -> SensorPipeline {
        SensorPipeline::new(
            &embedded_model().unwrap(),
            camera,
            EnergyMap {
                empty_v: 6.4,
                full_v: 8.4,
            },
        )
        .unwrap()
    }
    #[test]
    fn every_record_channel_has_a_labelled_source_and_none_is_dropped() {
        let p = pipeline(false);
        assert_eq!(p.channels().len(), 38);
        let count = |pr| p.channels().iter().filter(|c| c.provenance == pr).count();
        // 18 joint + 6 foot estimates; 3 accel + 3 gyro + 2 sonar + energy
        // measured; consume constant; 2 camera + 2 cue unavailable.
        assert_eq!(count(Provenance::Estimated), 24);
        assert_eq!(count(Provenance::Measured), 9);
        assert_eq!(count(Provenance::Constant), 1);
        assert_eq!(count(Provenance::Unavailable), 4);
        assert_eq!(
            pipeline(true)
                .channels()
                .iter()
                .filter(|c| c.provenance == Provenance::Unavailable)
                .count(),
            2
        );
    }
    #[test]
    fn values_follow_the_twin_normalisations() {
        let mut p = pipeline(true);
        let model = embedded_model().unwrap();
        let idx = |n: &str| model.io.sensors.iter().position(|s| s.name == n).unwrap();
        let mut r = Readings {
            imu: Some(BodyImu {
                accel_mps2: [0., 0., 9.81],
                gyro_rps: [0., 0., 5.],
            }),
            sonar: Some(Some(0.75)),
            load_v: Some(7.4),
            luminance: Some(0.5),
            ..Readings::default()
        };
        r.joints[0] = 0.7;
        let v = p.frame(&r, 0.002).unwrap();
        assert_eq!(v.len(), 38);
        #[allow(clippy::approx_constant)]
        let twin = (0.7 + 3.14) / 6.28;
        assert!((v[idx("hex_s_00_lf_coxa")] - twin).abs() < 1e-12);
        assert!((v[idx("hex_s_24_body_accel.z")] - (9.81 + 20.) / 40.).abs() < 1e-12);
        assert_eq!(v[idx("hex_s_25_body_gyro.z")], 0.75);
        // Reach 3 m: 1 - 0.75 / 3; both twin sonar channels read the HC-SR04.
        assert_eq!(v[idx("hex_s_27_ultrasonic_left")], 0.75);
        assert_eq!(v[idx("hex_s_28_ultrasonic_right")], 0.75);
        assert!((v[idx("needs_energy")] - 0.5).abs() < 1e-12);
        assert_eq!(v[idx("needs_consume")], 0.);
        // Off the floor no foot is down.
        assert_eq!(v[idx("hex_s_18_lf_foot")], 0.);
        assert!(p.stale.is_empty());
        // No echo reads as nothing in range; a lost IMU is flagged and neutral.
        r.sonar = Some(None);
        r.imu = None;
        let v = p.frame(&r, 0.002).unwrap();
        assert_eq!(v[idx("hex_s_27_ultrasonic_left")], 0.);
        assert_eq!(v[idx("hex_s_25_body_gyro.x")], 0.5);
        assert!((v[idx("hex_s_24_body_accel.z")] - (9.81 + 20.) / 40.).abs() < 1e-12);
        assert_eq!(p.stale.len(), 6);
    }
    #[test]
    fn kinematic_contacts_put_a_tripod_down_and_hooks_take_over() {
        let mut q = crate::kinematics::pose(&crate::kinematics::Stance {
            height: 0.10,
            ..Default::default()
        });
        // Lift lf, rm, lr (tripod A) by 4 cm.
        let lifted = crate::kinematics::pose(&crate::kinematics::Stance {
            height: 0.10,
            lift: 1.,
            ..Default::default()
        });
        for leg in [0, 2, 4] {
            q[3 * leg..3 * leg + 3].copy_from_slice(&lifted[3 * leg..3 * leg + 3]);
        }
        let (c, height) = kinematic_contacts(&q, &Attitude::default(), 0.012);
        assert_eq!(c, [0., 1., 0., 1., 0., 1.]);
        assert!((height - (0.10 + FOOT_RADIUS)).abs() < 1e-9);
        let mut p = pipeline(false);
        p.set_foot_contact_source(Box::new(|| Some([true; 6])));
        assert!(
            p.channels()
                .iter()
                .filter(|c| c.kind == "legacy-contact")
                .all(|c| c.provenance == Provenance::Measured)
        );
        let v = p.frame(&Readings::default(), 0.002).unwrap();
        assert_eq!(&v[18..24], &[1.; 6]);
    }
    #[test]
    fn attitude_tracks_tilt_from_gravity() {
        let mut a = Attitude::default();
        let pitch: f64 = 20f64.to_radians();
        // Nose up by 20 deg: +x reads g sin(pitch) (see the IMU-axes procedure).
        let imu = BodyImu {
            accel_mps2: [9.81 * pitch.sin(), 0., 9.81 * pitch.cos()],
            gyro_rps: [0.; 3],
        };
        for _ in 0..500 {
            a.update(&imu, 0.002);
        }
        assert!((a.pitch + pitch).abs() < 1e-6, "{}", a.pitch.to_degrees());
        assert!((a.tilt() - pitch).abs() < 1e-6);
    }
}
