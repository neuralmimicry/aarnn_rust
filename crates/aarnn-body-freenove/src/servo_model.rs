// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hobby-servo response model: command latency, electronic deadband, gear
//! backlash and no-load speed. The bridge runs it on every outgoing command
//! to produce the efference-copy joint estimate (the kit's servos report no
//! angle), and the same parameters are written into every recording so the
//! twin's actuators can be calibrated to the real servos later.
use crate::calibration::ServoModelParams;
use std::collections::VecDeque;

#[derive(Debug, Clone)]
pub struct ServoEstimate {
    params: ServoModelParams,
    /// (time s, commanded q rad); `None` = relaxed.
    history: VecDeque<(f64, Option<f64>)>,
    position: f64,
    valid: bool,
}
impl ServoEstimate {
    pub fn new(params: ServoModelParams, initial: f64) -> Self {
        Self {
            params,
            history: VecDeque::new(),
            position: initial,
            valid: false,
        }
    }
    pub fn params(&self) -> ServoModelParams {
        self.params
    }
    /// Estimated joint angle (rad).
    pub fn position(&self) -> f64 {
        self.position
    }
    /// False while the servo is relaxed (the leg is back-drivable and its
    /// angle is unknown) or before the first command reached it.
    pub fn valid(&self) -> bool {
        self.valid
    }
    /// Feed the command issued at `t` and advance the estimate by `dt`.
    pub fn update(&mut self, t: f64, dt: f64, command: Option<f64>) -> f64 {
        self.history.push_back((t, command));
        let latency = self.params.latency_ms * 1e-3;
        // The command in force at the servo is the newest one older than the
        // latency; drop everything before it.
        while self.history.len() > 1 && self.history[1].0 <= t - latency + 1e-12 {
            self.history.pop_front();
        }
        let effective = match self.history.front() {
            Some(&(at, c)) if at <= t - latency + 1e-12 => c,
            _ => return self.position,
        };
        let Some(target) = effective else {
            self.valid = false;
            return self.position;
        };
        if !self.valid {
            // A servo energised from relaxed drives at full speed to its
            // command from an unknown angle; the estimate restarts there.
            self.position = target;
            self.valid = true;
            return self.position;
        }
        let half = 0.5 * (self.params.deadband_deg + self.params.backlash_deg).to_radians();
        let goal = if target > self.position + half {
            target - half
        } else if target < self.position - half {
            target + half
        } else {
            self.position
        };
        let step = self.params.speed_dps.to_radians() * dt.max(0.);
        self.position += (goal - self.position).clamp(-step, step);
        self.position
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn params() -> ServoModelParams {
        ServoModelParams {
            latency_ms: 20.,
            deadband_deg: 0.5,
            backlash_deg: 1.0,
            speed_dps: 300.,
        }
    }
    #[test]
    fn latency_speed_and_play_shape_the_estimate() {
        let mut s = ServoEstimate::new(params(), 0.);
        let dt = 0.002;
        // Energised at 0: valid once the command has crossed the latency.
        for k in 0..10 {
            s.update(k as f64 * dt, dt, Some(0.));
        }
        assert!(!s.valid());
        s.update(10. * dt, dt, Some(0.));
        assert!(s.valid());
        // A 30 deg step starts moving only after 20 ms, then at <= 300 deg/s.
        let t0 = 11. * dt;
        let target = 30f64.to_radians();
        let mut t = t0;
        let mut prev = s.position();
        while t < t0 + 0.019 {
            s.update(t, dt, Some(target));
            t += dt;
        }
        assert_eq!(s.position(), 0.);
        for _ in 0..200 {
            let p = s.update(t, dt, Some(target));
            assert!((p - prev) <= 300f64.to_radians() * dt + 1e-12);
            prev = p;
            t += dt;
        }
        // Settles within the play (half of deadband + backlash) below target.
        assert!((target - s.position() - 0.75f64.to_radians()).abs() < 1e-9);
        // Relaxed: the estimate is flagged invalid after the latency.
        for _ in 0..12 {
            s.update(t, dt, None);
            t += dt;
        }
        assert!(!s.valid());
    }
}
