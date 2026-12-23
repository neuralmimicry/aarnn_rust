// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Per-joint calibration: Freenove servo channel, direction, offset and the
//! joint limits, in the twin's joint convention, plus the servo, IMU and
//! battery parameters the bridge needs. Stored as JSON on the robot.
//!
//! `servo_deg = 90 + direction x q_deg + offset_deg`, and the pulse is
//! `pulse_us_at_0_deg + servo_deg / 180 x (pulse_us_at_180_deg -
//! pulse_us_at_0_deg)`. Twin `q = 0` is the calibration pose: coxa radial,
//! femur horizontal, tibia perpendicular to the femur.
use crate::hardware::{map, split_joint};
use crate::kinematics::{self, Stance};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const SCHEMA: &str = "aarnn-freenove-calibration-v1";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JointCalibration {
    /// Twin joint / output name, e.g. `hex_o_000_lf_coxa`.
    pub joint: String,
    /// Freenove servo number 0..31 (0..15 on 0x41, 16..31 on 0x40).
    pub channel: u8,
    /// +1 or -1: servo degrees per twin degree.
    pub direction: i8,
    /// Servo degrees added so that twin q = 0 is the calibration pose.
    pub offset_deg: f64,
    /// Joint limits in twin degrees.
    pub min_deg: f64,
    pub max_deg: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pwm {
    pub pwm_hz: f64,
    /// The PCA9685's internal oscillator is nominally 25 MHz; a measured
    /// value corrects the pulse scale.
    pub oscillator_hz: f64,
    pub pulse_us_at_0_deg: f64,
    pub pulse_us_at_180_deg: f64,
}

/// Servo response for the efference copy and the twin's calibration.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct ServoModelParams {
    /// Command-to-motion delay: one PWM frame plus the servo's own loop.
    pub latency_ms: f64,
    /// Electronic deadband (degrees of output).
    pub deadband_deg: f64,
    /// Gear backlash (degrees of output play).
    pub backlash_deg: f64,
    /// No-load speed (deg/s).
    pub speed_dps: f64,
}
impl Default for ServoModelParams {
    /// Standard metal-gear hobby servo class (model unverified; the twin uses
    /// 6.16 rad/s = 0.17 s / 60 deg): one 20 ms PWM frame of latency, a 5 us
    /// (0.45 deg) deadband, 1 deg of backlash.
    fn default() -> Self {
        Self {
            latency_ms: 20.,
            deadband_deg: 0.45,
            backlash_deg: 1.0,
            speed_dps: 6.16f64.to_degrees(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ImuCalibration {
    /// Body axes from sensor axes: `body[i] = sum_j axes[i][j] x sensor[j]`,
    /// a signed permutation (body x forward, y left, z up).
    pub axes: [[i8; 3]; 3],
    pub gyro_bias_rps: [f64; 3],
}
impl Default for ImuCalibration {
    fn default() -> Self {
        Self {
            axes: [[1, 0, 0], [0, 1, 0], [0, 0, 1]],
            gyro_bias_rps: [0.; 3],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BatteryCalibration {
    pub volts_per_count: f64,
    pub load_channel: u8,
    pub pi_channel: u8,
}

/// What the owner has checked on the robot. Floor mode needs all of the
/// joint and IMU checks; the defaults are unverified.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Verified {
    pub directions: bool,
    pub offsets: bool,
    pub limits: bool,
    pub imu_axes: bool,
    pub battery_scale: bool,
    pub servo_power_line: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Calibration {
    pub schema: String,
    pub joints: Vec<JointCalibration>,
    pub pwm: Pwm,
    pub servo_model: ServoModelParams,
    pub imu: ImuCalibration,
    pub battery: BatteryCalibration,
    /// Safe crouch pose (twin degrees, output order).
    pub safe_pose_deg: Vec<f64>,
    pub verified: Verified,
}

impl Calibration {
    /// Defaults from the documented hardware facts, for the given output
    /// order (the record's `io.output_names`).
    pub fn freenove_default(output_names: &[String]) -> Result<Self, String> {
        let m = map();
        let mut joints = Vec::with_capacity(output_names.len());
        for name in output_names {
            let (leg, kind) = split_joint(name).ok_or_else(|| format!("joint name {name}"))?;
            let (_, _, channel) = m
                .joint(name)
                .ok_or_else(|| format!("no channel for {name}"))?;
            let side = leg.chars().next().unwrap_or('l');
            let [min_deg, max_deg] = m
                .limits_deg(side, kind)
                .ok_or_else(|| format!("no limits for {name}"))?;
            joints.push(JointCalibration {
                joint: name.clone(),
                channel,
                direction: m.direction(kind).unwrap_or(1),
                offset_deg: 0.,
                min_deg,
                max_deg,
            });
        }
        let safe = kinematics::pose(&Stance {
            height: m.safe_pose.height_m,
            reach: m.safe_pose.reach_m,
            ..Stance::default()
        });
        let cal = Self {
            schema: SCHEMA.into(),
            joints,
            pwm: Pwm {
                pwm_hz: m.pca9685.pwm_hz,
                oscillator_hz: m.pca9685.oscillator_hz,
                pulse_us_at_0_deg: m.pca9685.pulse_us_at_0_deg,
                pulse_us_at_180_deg: m.pca9685.pulse_us_at_180_deg,
            },
            servo_model: ServoModelParams::default(),
            imu: ImuCalibration::default(),
            battery: BatteryCalibration {
                volts_per_count: m.adc.volts_per_count,
                load_channel: m.adc.load_channel,
                pi_channel: m.adc.pi_channel,
            },
            safe_pose_deg: safe
                .iter()
                .map(|q| (q.to_degrees() * 10.).round() / 10.)
                .collect(),
            verified: Verified::default(),
        };
        cal.validate(output_names)?;
        Ok(cal)
    }
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let cal: Self =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if cal.schema != SCHEMA {
            return Err(format!(
                "{}: calibration schema {}",
                path.display(),
                cal.schema
            ));
        }
        Ok(cal)
    }
    /// Atomic replace (write a sibling, then rename).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())? + "\n";
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
    }
    /// Content digest (the record digest encoding); stand acceptance and
    /// recordings name the calibration they ran with.
    pub fn digest(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| aarnn_embodiment::schema::digest(&v).ok())
            .unwrap_or_default()
    }
    pub fn servo_deg(&self, i: usize, q_rad: f64) -> f64 {
        let j = &self.joints[i];
        90. + f64::from(j.direction) * q_rad.to_degrees() + j.offset_deg
    }
    pub fn pulse_us_for_servo_deg(&self, servo_deg: f64) -> f64 {
        let p = &self.pwm;
        p.pulse_us_at_0_deg + servo_deg / 180. * (p.pulse_us_at_180_deg - p.pulse_us_at_0_deg)
    }
    pub fn pulse_us(&self, i: usize, q_rad: f64) -> f64 {
        self.pulse_us_for_servo_deg(self.servo_deg(i, q_rad))
    }
    /// Joint limits in radians.
    pub fn limits_rad(&self, i: usize) -> [f64; 2] {
        [
            self.joints[i].min_deg.to_radians(),
            self.joints[i].max_deg.to_radians(),
        ]
    }
    pub fn safe_pose_rad(&self) -> [f64; crate::JOINTS] {
        std::array::from_fn(|i| {
            self.safe_pose_deg
                .get(i)
                .copied()
                .unwrap_or(0.)
                .to_radians()
        })
    }
    /// Structural checks: the record's joint order, unique leg channels off
    /// the head servos, unit directions, limits inside the servo travel and
    /// the safe pose inside the limits.
    pub fn validate(&self, output_names: &[String]) -> Result<(), String> {
        let m = map();
        if self.joints.len() != output_names.len() || self.safe_pose_deg.len() != output_names.len()
        {
            return Err("calibration must list every record joint and a safe pose for each".into());
        }
        let p = &self.pwm;
        // Written so that NaN fails every check. The pulse ends must lie
        // inside the map's 0..180 deg pulses, which the PCA9685 driver
        // clamps every pulse to.
        let [lo, hi] = [m.pca9685.pulse_us_at_0_deg, m.pca9685.pulse_us_at_180_deg];
        // The servos run at 50 Hz; the PCA9685's internal oscillator is
        // 25 MHz and varies by a few per cent from chip to chip, so a
        // measured value outside 25 MHz +- 8 % is a typo, not a chip.
        if !((40. ..=60.).contains(&p.pwm_hz)
            && (23e6..=27e6).contains(&p.oscillator_hz)
            && (lo..=lo + 200.).contains(&p.pulse_us_at_0_deg)
            && (hi - 200. ..=hi).contains(&p.pulse_us_at_180_deg))
        {
            return Err("PWM calibration outside the servo envelope".into());
        }
        let s = &self.servo_model;
        if ![s.latency_ms, s.deadband_deg, s.backlash_deg, s.speed_dps]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.)
            || s.latency_ms > 500.
            || s.speed_dps <= 0.
        {
            return Err("servo model parameters".into());
        }
        let mut channels = std::collections::BTreeSet::new();
        for (i, (j, name)) in self.joints.iter().zip(output_names).enumerate() {
            if &j.joint != name {
                return Err(format!(
                    "calibration joint {i} is {}, record says {name}",
                    j.joint
                ));
            }
            if j.channel > 31
                || m.head_channels().contains(&j.channel)
                || !channels.insert(j.channel)
            {
                return Err(format!(
                    "{name}: channel {} reused, unknown or a head servo",
                    j.channel
                ));
            }
            if j.direction.abs() != 1 {
                return Err(format!("{name}: direction must be +1 or -1"));
            }
            if ![j.offset_deg, j.min_deg, j.max_deg]
                .iter()
                .all(|v| v.is_finite())
                || j.offset_deg.abs() > 30.
                || j.min_deg >= j.max_deg
                || j.min_deg < -90.
                || j.max_deg > 90.
            {
                return Err(format!("{name}: offset or limits"));
            }
            for q in [j.min_deg, j.max_deg] {
                let servo = self.servo_deg(i, q.to_radians());
                if !(0. ..=180.).contains(&servo) {
                    return Err(format!(
                        "{name}: limit {q} deg is servo {servo:.1} deg, outside 0..180"
                    ));
                }
            }
            let safe = self.safe_pose_deg[i];
            if !(j.min_deg..=j.max_deg).contains(&safe) {
                return Err(format!("{name}: safe pose {safe} deg outside its limits"));
            }
        }
        if self
            .imu
            .axes
            .iter()
            .any(|r| r.iter().map(|v| v.abs()).sum::<i8>() != 1)
            || (0..3).any(|c| self.imu.axes.iter().map(|r| r[c].abs()).sum::<i8>() != 1)
        {
            return Err("IMU axes must be a signed permutation".into());
        }
        if !(0.01..=0.2).contains(&self.battery.volts_per_count)
            || self.battery.load_channel > 7
            || self.battery.pi_channel > 7
        {
            return Err("battery scale or channels".into());
        }
        Ok(())
    }
    /// Floor mode needs the joint and IMU checks done on the robot.
    pub fn floor_ready(&self) -> Result<(), String> {
        let v = &self.verified;
        let missing: Vec<&str> = [
            ("directions", v.directions),
            ("offsets", v.offsets),
            ("limits", v.limits),
            ("imu_axes", v.imu_axes),
            ("battery_scale", v.battery_scale),
        ]
        .iter()
        .filter(|(_, ok)| !ok)
        .map(|(n, _)| *n)
        .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "calibration not verified on the robot: {missing:?}"
            ))
        }
    }
}

/// Body axes from two still poses: level (gravity reaction on body +z) and
/// nose up (reaction gains a +x component).
pub fn imu_axes_from_poses(level: [f64; 3], nose_up: [f64; 3]) -> Result<[[i8; 3]; 3], String> {
    let major = |v: [f64; 3]| -> (usize, i8) {
        let k = (0..3)
            .max_by(|&i, &j| v[i].abs().total_cmp(&v[j].abs()))
            .unwrap_or(2);
        (k, if v[k] >= 0. { 1 } else { -1 })
    };
    let (zk, zs) = major(level);
    let g = level[zk].abs();
    if !(7.0..=12.5).contains(&g) {
        return Err(format!(
            "level pose: gravity reads {g:.2} m/s^2; is the robot still?"
        ));
    }
    let mut d = [0.; 3];
    for k in 0..3 {
        d[k] = nose_up[k] - level[k];
    }
    d[zk] = 0.;
    let (xk, xs) = major(d);
    if d[xk].abs() < 2.0 {
        return Err("nose-up pose: too little tilt (lift the front 30 to 45 degrees)".into());
    }
    let mut z = [0i8; 3];
    z[zk] = zs;
    let mut x = [0i8; 3];
    x[xk] = xs;
    // y = z cross x (right-handed: x forward, y left, z up).
    let y = [
        z[1] * x[2] - z[2] * x[1],
        z[2] * x[0] - z[0] * x[2],
        z[0] * x[1] - z[1] * x[0],
    ];
    Ok([x, y, z])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imu_axes_follow_from_level_and_nose_up_poses() {
        // Sensor X lateral (to the right), Y forward, Z up.
        let g = 9.81;
        let level = [0.1, -0.05, g];
        let tilt = 35f64.to_radians();
        let nose_up = [0., g * tilt.sin(), g * tilt.cos()];
        let axes = imu_axes_from_poses(level, nose_up).unwrap();
        assert_eq!(axes, [[0, 1, 0], [-1, 0, 0], [0, 0, 1]]);
        // A body-left reading (sensor -X) maps to body +y.
        let b = crate::sensors::to_body(axes, [0.; 3], [-1., 0., 0.], [0.; 3]);
        assert_eq!(b.accel_mps2, [0., 1., 0.]);
        assert!(imu_axes_from_poses([0., 0., 2.], nose_up).is_err());
        assert!(imu_axes_from_poses(level, level).is_err());
    }
    fn names() -> Vec<String> {
        crate::contract::embedded_model().unwrap().io.output_names
    }
    #[test]
    fn defaults_cover_the_cpg_gait_and_map_q0_to_servo_centre() {
        let cal = Calibration::freenove_default(&names()).unwrap();
        assert_eq!(cal.joints[0].channel, 16);
        assert_eq!(cal.joints[17].channel, 31);
        for i in 0..18 {
            assert_eq!(cal.servo_deg(i, 0.), 90.);
            assert!((cal.pulse_us(i, 0.) - 1500.).abs() < 1e-9);
        }
        // Every CPG gait target (hexapod_kinematics.joint_targets, the
        // builder's stance) sits inside the default limits.
        for sx in [-0.5, -0.25, 0., 0.25, 0.5] {
            for lift in [0., 1.] {
                for turn in [-0.3, 0., 0.3] {
                    for stride in [0.06, -0.06, 0.04] {
                        let q = kinematics::pose(&Stance {
                            sx,
                            lift,
                            turn,
                            stride,
                            height: 0.10,
                            ..Stance::default()
                        });
                        for (i, q) in q.iter().enumerate() {
                            let [lo, hi] = cal.limits_rad(i);
                            assert!(
                                (lo..=hi).contains(q),
                                "{} {}",
                                cal.joints[i].joint,
                                q.to_degrees()
                            );
                        }
                    }
                }
            }
        }
        // Femur up: the right servo rises, the left falls (Freenove mirror).
        let lf_femur = 1;
        let rf_femur = 10;
        assert!(cal.servo_deg(lf_femur, 0.3) < 90.);
        assert!(cal.servo_deg(rf_femur, -0.3) > 90.);
    }
    #[test]
    fn validation_rejects_unsafe_files() {
        let n = names();
        let good = Calibration::freenove_default(&n).unwrap();
        let mut c = good.clone();
        c.joints[1].channel = 0; // head tilt servo
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.joints[2].channel = c.joints[3].channel;
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.joints[4].offset_deg = 40.;
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.joints[5].direction = 2;
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.safe_pose_deg[0] = 80.;
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.joints.swap(0, 1);
        assert!(c.validate(&n).is_err());
        let mut c = good.clone();
        c.imu.axes = [[1, 0, 0], [1, 0, 0], [0, 0, 1]];
        assert!(c.validate(&n).is_err());
        // A hand-edited PWM block: 30 MHz (pulses 20 % long on a 25 MHz
        // chip) or 400 Hz (2500 us = full duty) is refused.
        for (osc, hz) in [
            (30e6, 50.),
            (20e6, 50.),
            (22.9e6, 50.),
            (27.1e6, 50.),
            (25e6, 400.),
            (25e6, 100.),
            (25e6, 39.),
            (25e6, 61.),
            (f64::NAN, 50.),
        ] {
            let mut c = good.clone();
            c.pwm.oscillator_hz = osc;
            c.pwm.pwm_hz = hz;
            assert!(c.validate(&n).is_err(), "{osc} Hz oscillator, {hz} Hz PWM");
        }
        for (osc, hz) in [(23e6, 40.), (27e6, 60.), (26.3e6, 50.)] {
            let mut c = good.clone();
            c.pwm.oscillator_hz = osc;
            c.pwm.pwm_hz = hz;
            c.validate(&n).unwrap();
        }
        assert!(good.floor_ready().is_err());
    }
    #[test]
    fn save_and_load_round_trip_with_a_stable_digest() {
        let n = names();
        let cal = Calibration::freenove_default(&n).unwrap();
        let dir = std::env::temp_dir().join(format!("freenove-cal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cal.json");
        cal.save(&path).unwrap();
        let back = Calibration::load(&path).unwrap();
        assert_eq!(back, cal);
        assert_eq!(back.digest(), cal.digest());
        let mut moved = cal.clone();
        moved.joints[0].offset_deg = 1.;
        assert_ne!(moved.digest(), cal.digest());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
