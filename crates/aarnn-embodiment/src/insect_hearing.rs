// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Insect hearing receivers: Johnston's organ (flies, mosquitoes) and the
//! tympanal pressure-difference ear (crickets). Both run body-side, on the
//! microphone PCM, and emit receptor-neuron spike counts per frame. The
//! auditory interneurons (AMMC/WED, or the cricket's ON1/AN1/AN2 and the
//! brain's pattern recogniser) are network cells built by the pathway
//! fragments.
//!
//! # Johnston's organ
//!
//! The antenna's distal segment and arista turn with the air particles: the
//! receiver is driven by particle velocity, not pressure (Göpfert & Robert
//! 2002 J Exp Biol 205:1199). A robot measures particle velocity with a
//! pressure-gradient microphone pair along the antenna's push axis (Euler:
//! du/dt = -(1/rho) dp/dx). Near a small source the gradient includes the
//! 1/r^2 near field, as for a real antenna. The JO neuron zones follow the
//! fly-pair world's model (`tools/fly-pair-mujoco/fly_song_field.hpp`) so
//! the two worlds agree. Constants there are low-confidence; so are these.
//! * Zones A, B and D vibration-sensitive, with log-Gaussian frequency bands
//!   (A 350 Hz sigma 1.3 oct, B 150 Hz sigma 1.0, D 100 Hz sigma 1.2;
//!   Kamikouchi et al. 2009 Nature 458:165; Matsuo et al. 2014; Ishikawa
//!   et al. 2017). Drive x = 0.4 per mm/s of band particle velocity; rate
//!   200 hill(x / lo, 3) with lo 0.2 for the sensitive member and 0.6 for the
//!   other. That gives thresholds of about 0.5 and 1.5 mm/s at the best
//!   frequency. Each neuron phase-locks to one half-cycle of the antenna's
//!   movement (push or pull).
//! * Zones C and E respond to sustained deflection (gravity, wind; Kamikouchi
//!   et al. 2009; Yorozu et al. 2009 Nature 458:201), in opposite directions.
//!   Which of C and E takes which direction is medium-confidence.
//!
//! # Tympanal pressure-difference ear
//!
//! A cricket's tympanum is driven by the external sound on its outer face
//! minus the sound reaching its inner face through the tracheal tube from the
//! contralateral spiracle, delayed and attenuated (Michelsen, Popov & Lewis
//! 1994 J Comp Physiol A 175:153). Robots model it with two microphones
//! about a quarter wavelength of the carrier apart, the contralateral signal
//! subtracted after an internal delay (Webb 1995; Lund, Webb & Hallam 1997;
//! Reeve & Webb 2003). The sum of the two paths is strongly directional at
//! the carrier (about 4.7 kHz for Gryllus bimaculatus). The receptor neurons
//! are tonotopic, most tuned to the carrier, and range-fractionated in
//! threshold (Imaizumi & Pollack 1999; Oldfield, Kleindienst & Huber 1986).
//! Ultrasound receptors (AN2, bat avoidance) sit above the 16 kHz microphone
//! band; they are driven by the sonar module instead
//! ([`crate::sonar_echo::TympanalUltrasound`]).

use crate::cochlea::Gammatone;
use crate::spiking::{Rng, flush};

pub const AIR_DENSITY: f64 = 1.2;

/// Particle velocity (m/s) along a microphone pair's axis, from its two
/// pressure signals (Pa): front (axis +) and back, `spacing_m` apart.
/// A 3 Hz leak keeps the integral from drifting.
#[derive(Debug, Clone)]
pub struct GradientVelocity {
    spacing_m: f64,
    dt: f64,
    leak: f64,
    u: f64,
}

impl GradientVelocity {
    pub fn new(fs_hz: f64, spacing_m: f64) -> Self {
        let dt = 1.0 / fs_hz;
        Self {
            spacing_m,
            dt,
            leak: (-2.0 * std::f64::consts::PI * 3.0 * dt).exp(),
            u: 0.0,
        }
    }

    pub fn push(&mut self, p_front: f64, p_back: f64) -> f64 {
        self.u = self.leak * self.u - self.dt / AIR_DENSITY * (p_front - p_back) / self.spacing_m;
        flush(&mut self.u);
        self.u
    }
}

/// Second-order band-pass (RBJ cookbook, constant 0 dB peak gain).
#[derive(Debug, Clone)]
struct BandPass {
    b0: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl BandPass {
    fn new(fs: f64, f0: f64, q: f64) -> Self {
        let w = 2.0 * std::f64::consts::PI * f0 / fs;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: alpha / a0,
            b2: -alpha / a0,
            a1: -2.0 * w.cos() / a0,
            a2: (1.0 - alpha) / a0,
            x1: 0.0,
            x2: 0.0,
            y1: 0.0,
            y2: 0.0,
        }
    }

    /// Q whose half-amplitude points match those of a log-Gaussian band of
    /// `sigma_oct` octaves (+-1.177 sigma): |H| = 1/2 where Q (r - 1/r) = sqrt 3.
    fn q_for_sigma(sigma_oct: f64) -> f64 {
        let r = 2f64.powf(1.1774 * sigma_oct);
        3f64.sqrt() / (r - 1.0 / r)
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b2 * self.x2 - self.a1 * self.y1 - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        flush(&mut self.y1);
        flush(&mut self.y2);
        y
    }
}

fn hill(x: f64, n: f64) -> f64 {
    if x <= 0.0 {
        0.0
    } else {
        let a = x.powf(n);
        a / (1.0 + a)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoZone {
    A,
    B,
    C,
    D,
    E,
}

impl JoZone {
    pub fn label(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::C => "c",
            Self::D => "d",
            Self::E => "e",
        }
    }

    /// Centre (Hz) and width (octaves) of a vibration zone's band.
    pub fn band(self) -> Option<(f64, f64)> {
        match self {
            Self::A => Some((350.0, 1.3)),
            Self::B => Some((150.0, 1.0)),
            Self::D => Some((100.0, 1.2)),
            Self::C | Self::E => None,
        }
    }
}

/// One JO neuron: zone, member (0 = sensitive), half-cycle it locks to.
#[derive(Debug, Clone)]
pub struct JoNeuron {
    pub label: String,
    pub zone: JoZone,
    pub member: usize,
    pub push: bool,
}

/// One antenna's Johnston's organ.
#[derive(Debug, Clone)]
pub struct JohnstonsOrgan {
    pub device: String,
    pub neurons: Vec<JoNeuron>,
    dt: f64,
    gradient: GradientVelocity,
    bands: Vec<(JoZone, BandPass, f64)>,
    env_k: f64,
    deflection: f64,
    refractory: Vec<f64>,
    counts: Vec<u32>,
    frame_s: f64,
    rng: Rng,
}

/// Rest rate of JO neurons (sp/s). Low-confidence; the fly-pair model has none.
const JO_SPONT_HZ: f64 = 2.0;

impl JohnstonsOrgan {
    /// `members` neurons per vibration zone and per static zone (the fly-pair
    /// contract uses 2 for A, B, C and E and 1 for D).
    pub fn new(
        device: &str,
        fs_hz: f64,
        pair_spacing_m: f64,
        members: [usize; 5],
        seed: u64,
    ) -> Self {
        let zones = [JoZone::A, JoZone::B, JoZone::C, JoZone::D, JoZone::E];
        let mut neurons = Vec::new();
        for (z, &n) in zones.iter().zip(&members) {
            for m in 0..n {
                // vibration zones alternate push / pull; C pulls, E pushes
                let push = match z {
                    JoZone::C => false,
                    JoZone::E => true,
                    _ => m % 2 == 0,
                };
                neurons.push(JoNeuron {
                    label: format!("{device}.jo_{}.{m:04}", z.label()),
                    zone: *z,
                    member: m,
                    push,
                });
            }
        }
        let bands = zones
            .iter()
            .filter_map(|z| {
                z.band()
                    .map(|(f, s)| (*z, BandPass::new(fs_hz, f, BandPass::q_for_sigma(s)), 0.0))
            })
            .collect();
        let n = neurons.len();
        Self {
            device: device.into(),
            neurons,
            dt: 1.0 / fs_hz,
            gradient: GradientVelocity::new(fs_hz, pair_spacing_m),
            bands,
            // amplitude follower ~10 ms
            env_k: 1.0 - (-1.0 / (fs_hz * 0.010)).exp(),
            deflection: 0.0,
            refractory: vec![0.0; n],
            counts: vec![0; n],
            frame_s: 0.0,
            rng: Rng::new(seed),
        }
    }

    /// Sets the sustained deflection along the push axis, in units where 1
    /// is a strong deflection: gravity on the antenna (the push-axis
    /// component of g / 9.81 in the head frame) plus wind drag.
    pub fn set_static_deflection(&mut self, d: f64) {
        self.deflection = d;
    }

    /// Particle velocity drive for one sample (mm/s along push).
    fn sample_u(&mut self, u_mm_s: f64) {
        let mut zone_drive = [(0.0, 0.0); 3];
        for (k, (_z, bp, env)) in self.bands.iter_mut().enumerate() {
            let y = bp.process(u_mm_s);
            // peak amplitude follower (rectified x pi/2 = peak for a sinusoid)
            *env += self.env_k * (y.abs() * std::f64::consts::FRAC_PI_2 - *env);
            flush(env);
            zone_drive[k] = (y, *env);
        }
        self.frame_s += self.dt;
        for (i, n) in self.neurons.iter().enumerate() {
            let rate = match n.zone.band() {
                Some(_) => {
                    let k = self.bands.iter().position(|b| b.0 == n.zone).unwrap();
                    let (y, env) = zone_drive[k];
                    let lo = if n.member == 0 { 0.2 } else { 0.6 };
                    let mean = 200.0 * hill(0.4 * env / lo, 3.0);
                    // locks to one half-cycle; mean over a cycle is preserved
                    let lock = if env > 1e-9 {
                        let s = if n.push { y } else { -y } / env;
                        (1.0 + 1.6 * s).clamp(0.0, 2.6)
                    } else {
                        1.0
                    };
                    JO_SPONT_HZ + mean * lock
                }
                None => {
                    let d = if n.push {
                        self.deflection
                    } else {
                        -self.deflection
                    };
                    let lo = if n.member == 0 { 0.15 } else { 0.45 };
                    JO_SPONT_HZ + 150.0 * hill(d.max(0.0) / lo, 2.0)
                }
            };
            if self.refractory[i] > 0.0 {
                self.refractory[i] -= self.dt;
                continue;
            }
            if self.rng.uniform() < rate * self.dt {
                self.counts[i] += 1;
                self.refractory[i] = 1e-3;
            }
        }
    }

    /// Processes a block from the antenna's pressure-gradient pair (Pa).
    pub fn process_pair(&mut self, front: &[f32], back: &[f32]) {
        for (&f, &b) in front.iter().zip(back) {
            let u = self.gradient.push(f as f64, b as f64) * 1e3;
            self.sample_u(u);
        }
    }

    /// Processes a block of particle velocity (m/s) along the push axis.
    pub fn process_velocity(&mut self, u_m_s: &[f64]) {
        for &u in u_m_s {
            self.sample_u(u * 1e3);
        }
    }

    pub fn take_frame(&mut self) -> (Vec<u32>, f64) {
        let n = self.neurons.len();
        (
            std::mem::replace(&mut self.counts, vec![0; n]),
            std::mem::replace(&mut self.frame_s, 0.0),
        )
    }

    pub fn labels(&self) -> Vec<String> {
        self.neurons.iter().map(|n| n.label.clone()).collect()
    }
}

/// Windowed-sinc fractional delay line (16 taps, Hann), accurate to well
/// above a 4.7 kHz carrier at 16 kHz sampling.
#[derive(Debug, Clone)]
struct FracDelay {
    taps: Vec<f64>,
    hist: Vec<f64>,
    pos: usize,
    whole: usize,
}

impl FracDelay {
    fn new(delay_samples: f64) -> Self {
        const N: usize = 16;
        let whole = delay_samples.floor() as usize;
        let frac = delay_samples - whole as f64;
        // centre the kernel so the total delay is whole + N/2 - 1 + frac;
        // the extra latency is compensated by delaying the ipsilateral path
        let c = (N / 2 - 1) as f64 + frac;
        let mut taps: Vec<f64> = (0..N)
            .map(|k| {
                let x = k as f64 - c;
                let sinc = if x.abs() < 1e-12 {
                    1.0
                } else {
                    (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
                };
                let w = 0.5
                    - 0.5 * (2.0 * std::f64::consts::PI * (k as f64 + 0.5 - frac) / N as f64).cos();
                sinc * w
            })
            .collect();
        let s: f64 = taps.iter().sum();
        for t in &mut taps {
            *t /= s;
        }
        Self {
            taps,
            hist: vec![0.0; N + whole + 1],
            pos: 0,
            whole,
        }
    }

    fn latency(&self) -> usize {
        self.taps.len() / 2 - 1
    }

    fn process(&mut self, x: f64) -> f64 {
        let n = self.hist.len();
        self.hist[self.pos] = x;
        let mut y = 0.0;
        for (k, t) in self.taps.iter().enumerate() {
            let idx = (self.pos + n - self.whole - k) % n;
            y += t * self.hist[idx];
        }
        self.pos = (self.pos + 1) % n;
        y
    }
}

/// Cricket-like ear pair: pressure-difference receivers plus tonotopic,
/// range-fractionated receptor neurons.
#[derive(Debug, Clone)]
pub struct TympanalPair {
    pub device: String,
    pub carrier_hz: f64,
    /// Receptors per ear: (label, side, cf_hz, threshold_db).
    pub receptors: Vec<(String, usize, f64, f64)>,
    delay: [FracDelay; 2],
    ipsi_delay: [FracDelay; 2],
    gain: f64,
    filters: Vec<Gammatone>,
    env: Vec<f64>,
    adapt: Vec<f64>,
    refractory: Vec<f64>,
    counts: Vec<u32>,
    dt: f64,
    env_k: f64,
    frame_s: f64,
    rng: Rng,
}

impl TympanalPair {
    /// `per_ear` receptors; `internal_delay_s` and `internal_gain` of the
    /// tracheal path (Webb's robots: a quarter period of the carrier, gain 1).
    pub fn cricket(device: &str, fs_hz: f64, per_ear: usize, seed: u64) -> Self {
        let carrier = 4700.0;
        Self::new(device, fs_hz, carrier, 0.25 / carrier, 0.9, per_ear, seed)
    }

    pub fn new(
        device: &str,
        fs_hz: f64,
        carrier_hz: f64,
        internal_delay_s: f64,
        internal_gain: f64,
        per_ear: usize,
        seed: u64,
    ) -> Self {
        let d = internal_delay_s * fs_hz;
        let make = || FracDelay::new(d);
        let lat = make().latency() as f64;
        let ipsi = || FracDelay::new(lat);
        let mut receptors = Vec::new();
        let mut filters = Vec::new();
        // ~2/3 of receptors near the carrier, the rest spread 2-7.5 kHz
        // (Imaizumi & Pollack 1999); thresholds fractionated 40-75 dB SPL
        let nyq = 0.47 * fs_hz;
        for side in 0..2 {
            for k in 0..per_ear {
                let u = (k as f64 + 0.5) / per_ear as f64;
                let cf = if k % 3 != 2 {
                    carrier_hz * 2f64.powf(0.25 * (u - 0.5))
                } else {
                    (2000.0 * (7500.0f64 / 2000.0).powf(u)).min(nyq)
                };
                let thr = 40.0 + 35.0 * ((k * 7) % per_ear.max(1)) as f64 / per_ear.max(1) as f64;
                let s = if side == 0 { "left" } else { "right" };
                receptors.push((format!("{device}.tymp_{s}.{k:04}"), side, cf, thr));
                filters.push(Gammatone::new(fs_hz, cf));
            }
        }
        let n = receptors.len();
        Self {
            device: device.into(),
            carrier_hz,
            receptors,
            delay: [make(), make()],
            ipsi_delay: [ipsi(), ipsi()],
            gain: internal_gain,
            filters,
            env: vec![0.0; n],
            adapt: vec![0.0; n],
            refractory: vec![0.0; n],
            counts: vec![0; n],
            dt: 1.0 / fs_hz,
            env_k: 1.0 - (-1.0 / (fs_hz * 0.002)).exp(),
            frame_s: 0.0,
            rng: Rng::new(seed),
        }
    }

    /// Tympanum drive of each ear for one sample of the two microphones.
    fn eardrums(&mut self, l: f64, r: f64) -> [f64; 2] {
        let dl = self.delay[0].process(l);
        let dr = self.delay[1].process(r);
        let il = self.ipsi_delay[0].process(l);
        let ir = self.ipsi_delay[1].process(r);
        [il - self.gain * dr, ir - self.gain * dl]
    }

    /// Processes a block from the left and right microphones (Pa).
    pub fn process(&mut self, left: &[f32], right: &[f32]) {
        for (&l, &r) in left.iter().zip(right) {
            let ear = self.eardrums(l as f64, r as f64);
            for i in 0..self.receptors.len() {
                let side = self.receptors[i].1;
                let thr = self.receptors[i].3;
                let y = self.filters[i].process(ear[side]);
                // insect receptors follow the envelope (no phase locking at kHz)
                self.env[i] += self.env_k * (y.abs() * std::f64::consts::FRAC_PI_2 - self.env[i]);
                flush(&mut self.env[i]);
                let db = 20.0
                    * (self.env[i] / std::f64::consts::SQRT_2 / 20e-6)
                        .max(1e-3)
                        .log10();
                // rate-level over ~25 dB above threshold, adapting (tau 50 ms)
                let drive = ((db - thr) / 25.0).clamp(0.0, 1.0);
                self.adapt[i] += self.dt / 0.05 * (drive - self.adapt[i]);
                flush(&mut self.adapt[i]);
                let rate = 1.0 + 350.0 * (drive - 0.5 * self.adapt[i]).max(0.0);
                if self.refractory[i] > 0.0 {
                    self.refractory[i] -= self.dt;
                    continue;
                }
                if self.rng.uniform() < rate * self.dt {
                    self.counts[i] += 1;
                    self.refractory[i] = 1.5e-3;
                }
            }
            self.frame_s += self.dt;
        }
    }

    pub fn take_frame(&mut self) -> (Vec<u32>, f64) {
        let n = self.receptors.len();
        (
            std::mem::replace(&mut self.counts, vec![0; n]),
            std::mem::replace(&mut self.frame_s, 0.0),
        )
    }

    pub fn labels(&self) -> Vec<String> {
        self.receptors.iter().map(|r| r.0.clone()).collect()
    }

    /// Peak tympanum drive (Pa) of each ear for a carrier tone from azimuth
    /// `az_rad` (left positive) at the given mic spacing: the directional
    /// gain of the pressure-difference receiver.
    pub fn directional_gain(&self, az_rad: f64, mic_spacing_m: f64, fs_hz: f64) -> [f64; 2] {
        let mut me = self.clone();
        let dt_lr = mic_spacing_m * az_rad.sin() / 343.0; // left leads for az > 0
        let n = (0.05 * fs_hz) as usize;
        let mut peak = [0.0f64; 2];
        for k in 0..n {
            let t = k as f64 / fs_hz;
            let w = 2.0 * std::f64::consts::PI * self.carrier_hz;
            let l = (w * (t + dt_lr / 2.0)).sin();
            let r = (w * (t - dt_lr / 2.0)).sin();
            let e = me.eardrums(l, r);
            if k > n / 2 {
                peak[0] = peak[0].max(e[0].abs());
                peak[1] = peak[1].max(e[1].abs());
            }
        }
        peak
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(fs: f64, hz: f64, amp: f64, secs: f64, delay_s: f64) -> Vec<f32> {
        (0..(fs * secs) as usize)
            .map(|k| {
                let t = k as f64 / fs - delay_s;
                (amp * (2.0 * std::f64::consts::PI * hz * t).sin()) as f32
            })
            .collect()
    }

    #[test]
    fn gradient_pair_measures_particle_velocity() {
        // plane wave along the pair's axis: u = p / (rho c)
        let fs = 16000.0;
        let d = 0.01;
        let p = 0.2;
        let front = tone(fs, 200.0, p, 0.5, 0.0);
        let back = tone(fs, 200.0, p, 0.5, d / 343.0);
        let mut g = GradientVelocity::new(fs, d);
        let mut peak = 0.0f64;
        for (k, (&f, &b)) in front.iter().zip(&back).enumerate() {
            let u = g.push(f as f64, b as f64);
            if k > 4000 {
                peak = peak.max(u.abs());
            }
        }
        let expect = p / (AIR_DENSITY * 343.0);
        assert!((peak / expect - 1.0).abs() < 0.1, "u {peak} vs {expect}");
    }

    #[test]
    fn jo_zones_are_tuned_and_thresholded() {
        let fs = 16000.0;
        let rate = |hz: f64, mm_s: f64, zone: JoZone, member: usize| {
            let mut jo = JohnstonsOrgan::new("ant_l", fs, 0.01, [2, 2, 2, 1, 2], 3);
            let u: Vec<f64> = tone(fs, hz, mm_s * 1e-3, 1.0, 0.0)
                .iter()
                .map(|&x| x as f64)
                .collect();
            jo.process_velocity(&u);
            let (c, t) = jo.take_frame();
            let i = jo
                .neurons
                .iter()
                .position(|n| n.zone == zone && n.member == member)
                .unwrap();
            c[i] as f64 / t
        };
        // A prefers 400 Hz over 80 Hz; B the reverse (below saturation)
        let (a_hi, a_lo) = (
            rate(400.0, 0.8, JoZone::A, 0),
            rate(80.0, 0.8, JoZone::A, 0),
        );
        let (b_lo, b_hi) = (
            rate(100.0, 0.8, JoZone::B, 0),
            rate(600.0, 0.8, JoZone::B, 0),
        );
        assert!(a_hi > a_lo + 40.0, "A: 400 Hz {a_hi}, 80 Hz {a_lo}");
        assert!(b_lo > b_hi + 40.0, "B: 100 Hz {b_lo}, 600 Hz {b_hi}");
        // sensitive member responds at 1 mm/s, the other mostly does not
        let s = rate(350.0, 1.0, JoZone::A, 0);
        let i = rate(350.0, 1.0, JoZone::A, 1);
        assert!(s > 40.0 && s > 3.0 * i, "A0 {s} A1 {i}");
        // silence: only the rest rate
        assert!(rate(350.0, 0.0, JoZone::A, 0) < 8.0);
    }

    #[test]
    fn jo_static_zones_split_by_direction() {
        let mut jo = JohnstonsOrgan::new("ant_l", 16000.0, 0.01, [2, 2, 2, 1, 2], 3);
        jo.set_static_deflection(0.5);
        jo.process_velocity(&vec![0.0; 16000]);
        let (c, _) = jo.take_frame();
        let sum = |z: JoZone| -> u32 {
            jo.neurons
                .iter()
                .zip(&c)
                .filter(|(n, _)| n.zone == z)
                .map(|(_, &k)| k)
                .sum()
        };
        assert!(
            sum(JoZone::E) > 5 * sum(JoZone::C).max(1),
            "push: E {} C {}",
            sum(JoZone::E),
            sum(JoZone::C)
        );
    }

    #[test]
    fn jo_phase_locks_to_half_cycles() {
        let fs = 16000.0;
        let mut jo = JohnstonsOrgan::new("ant_l", fs, 0.01, [2, 0, 0, 0, 0], 5);
        let hz = 250.0;
        let u: Vec<f64> = tone(fs, hz, 5e-3, 2.0, 0.0)
            .iter()
            .map(|&x| x as f64)
            .collect();
        // vector strength of the push neuron's spikes against the stimulus
        let (mut sx, mut sy, mut n) = (0.0, 0.0, 0.0);
        for (k, &x) in u.iter().enumerate() {
            jo.process_velocity(&[x]);
            let (c, _) = jo.take_frame();
            if k > 4000 && c[0] > 0 {
                let ph = 2.0 * std::f64::consts::PI * hz * k as f64 / fs;
                sx += ph.cos();
                sy += ph.sin();
                n += 1.0;
            }
        }
        let vs = (sx * sx + sy * sy).sqrt() / n;
        assert!(n > 50.0 && vs > 0.3, "spikes {n} vector strength {vs}");
    }

    #[test]
    fn tympanal_pair_is_directional_at_the_carrier() {
        let fs = 16000.0;
        let ear = TympanalPair::cricket("hex_tymp", fs, 9, 1);
        let spacing = 0.018; // a quarter wavelength at 4.7 kHz
        let side = ear.directional_gain(60f64.to_radians(), spacing, fs);
        let front = ear.directional_gain(0.0, spacing, fs);
        // a source on the left drives the left drum more than the right
        assert!(
            side[0] > 1.8 * side[1],
            "left source: L {} R {}",
            side[0],
            side[1]
        );
        assert!(
            (front[0] - front[1]).abs() < 0.05 * front[0],
            "frontal: {front:?}"
        );
        // and the receptor neurons follow it
        let mut e = TympanalPair::cricket("hex_tymp", fs, 9, 1);
        let dt = spacing * 60f64.to_radians().sin() / 343.0;
        let l = tone(fs, 4700.0, 0.2, 0.5, -dt / 2.0);
        let r = tone(fs, 4700.0, 0.2, 0.5, dt / 2.0);
        e.process(&l, &r);
        let (c, _) = e.take_frame();
        let n = e.receptors.len() / 2;
        let (sl, sr): (u32, u32) = (c[..n].iter().sum(), c[n..].iter().sum());
        assert!(sl > sr + 20, "receptors L {sl} R {sr}");
    }
}
