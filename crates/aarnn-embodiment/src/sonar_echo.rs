// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Active ultrasonic ranging as echolocation.
//!
//! Physics. The engine casts a fan of rays across the emitter's beam (see
//! `beam_rays`) and reports what each ray hits. For each hit this module
//! computes the echo at every receiver:
//! * delay = (emitter-to-target + target-to-receiver path) / c;
//! * amplitude from the piston beam pattern of emitter and receiver, the
//!   ray's share of the beam energy, two-way spherical spreading, air
//!   absorption at the carrier (about 1.3 dB/m at 40 kHz, 20 C, 50 % RH;
//!   ISO 9613-1), surface reflectivity, and specular loss at oblique
//!   incidence;
//! * the burst envelope as the transducer rings up and down.
//!
//! The result is an echo envelope per receiver, not a scalar distance.
//!
//! Neural model (bat FM sonar: Suga 1990; O'Neill & Suga 1979):
//! * acoustic-fovea fibres per receiver, tuned to the carrier, with
//!   staggered thresholds (level coded by recruitment);
//! * echo-onset cells (fast, transient);
//! * FM-FM combination-sensitive, delay-tuned cells: each receives the
//!   emitted pulse through a delay line and the echo onset, and fires on
//!   their coincidence. Best delays span the sensor's range on a log scale,
//!   as in the chronotopic FM-FM area. Delay lines in the brachium of the
//!   inferior colliculus are one proposed origin (Kuwabara & Suga 1993).
//!   Coincidence windows widen with best delay, as tuning widths do;
//! * EI (LSO-like) cells per side compare the two receivers' echo levels,
//!   giving azimuth.
//!
//! Moth-like alternative (`TympanalUltrasound`): A1 and A2 receptor cells
//! with no frequency or range coding. Rate and latency follow intensity,
//! and A2 has a threshold about 20 dB higher (Roeder 1967; Fullard 1998).
//!
//! A real HC-SR04 reports only the first echo's time as a pulse width. Fed
//! that single echo, the same network still forms a one-target range map,
//! but without amplitude, multiple targets or azimuth.
#![allow(clippy::needless_range_loop)] // envelopes and wiring are indexed by sample, receiver and cell

use crate::spiking::{CellType, Net, Rng, Sign, weight_for_fraction};

pub const SPEED_OF_SOUND: f64 = 343.0;

/// Air absorption at 40 kHz (dB per metre), ISO 9613-1 at 20 C, 50 % RH.
pub const ABSORPTION_DB_PER_M_40K: f64 = 1.3;

/// Piston beam pattern, normalised to 1 on axis. A transducer of radius a
/// at wavenumber k has directivity 2 J1(ka sin t) / (ka sin t). `ka` is
/// set from the -6 dB half-angle.
#[derive(Debug, Clone, Copy)]
pub struct Beam {
    pub ka: f64,
}

fn bessel_j1(x: f64) -> f64 {
    // series, accurate for |x| < 12 (the main lobe and first side lobes)
    let mut sum = 0.0;
    let mut term = x / 2.0;
    let q = -(x * x) / 4.0;
    for k in 0..40 {
        sum += term;
        term *= q / ((k + 1) as f64 * (k + 2) as f64);
        if term.abs() < 1e-17 {
            break;
        }
    }
    sum
}

impl Beam {
    /// A piston whose response is -6 dB (0.5) at `half_angle_rad`.
    pub fn from_half_angle(half_angle_rad: f64) -> Self {
        // 2 J1(x)/x = 0.5 at x = 2.2152
        let s = half_angle_rad.sin().max(1e-3);
        Self { ka: 2.2152 / s }
    }

    pub fn gain(&self, off_axis_rad: f64) -> f64 {
        let x = self.ka * off_axis_rad.sin();
        if x.abs() < 1e-9 {
            1.0
        } else {
            (2.0 * bessel_j1(x) / x).abs()
        }
    }
}

/// A sonar head: one emitter and one or more receivers.
#[derive(Debug, Clone)]
pub struct SonarHead {
    pub name: String,
    pub carrier_hz: f64,
    pub burst_cycles: u32,
    /// Emitter position and axis in the body frame.
    pub emitter_pos: [f64; 3],
    pub emitter_axis: [f64; 3],
    pub beam: Beam,
    /// Receivers: (label, position, axis, beam).
    pub receivers: Vec<(String, [f64; 3], [f64; 3], Beam)>,
    /// Source level on axis at 1 m (dB SPL).
    pub source_db_spl: f64,
    pub min_range_m: f64,
    pub max_range_m: f64,
    /// Ping period (s).
    pub period_s: f64,
}

impl SonarHead {
    /// NAO V6 chest sonar (40 kHz, 0.25-2.55 m, about 60 degree cone).
    /// One emitter pings and both receivers listen, one of the NAO's sonar
    /// modes (left emitter to left and right receivers).
    pub fn nao() -> Self {
        // chest transducers about 25 degrees either side of straight ahead
        // (approximate NAO V6 torso-frame mounting)
        let a = 25f64.to_radians();
        let left = [a.cos(), a.sin(), 0.0];
        let right = [a.cos(), -a.sin(), 0.0];
        let beam = Beam::from_half_angle(30f64.to_radians());
        Self {
            name: "Sonar".into(),
            carrier_hz: 40_000.0,
            burst_cycles: 8,
            emitter_pos: [0.0477, 0.0416, 0.0504],
            emitter_axis: left,
            beam,
            receivers: vec![
                ("Sonar/Left".into(), [0.0477, 0.0416, 0.0504], left, beam),
                ("Sonar/Right".into(), [0.0477, -0.0416, 0.0504], right, beam),
            ],
            source_db_spl: 105.0,
            min_range_m: 0.25,
            max_range_m: 2.55,
            period_s: 0.1,
        }
    }

    /// Freenove hexapod front plate: HC-SR04-like 40 kHz head (about 15
    /// degree half-angle, 0.02-4 m). The simulated body carries the two
    /// transducers 48 mm apart as receivers, with the emitter between them.
    pub fn hexapod() -> Self {
        let axis = [1.0, 0.0, 0.0];
        let beam = Beam::from_half_angle(15f64.to_radians());
        Self {
            name: "hex_sonar".into(),
            carrier_hz: 40_000.0,
            burst_cycles: 8,
            emitter_pos: [0.165, 0.0, 0.050],
            emitter_axis: axis,
            beam,
            receivers: vec![
                (
                    "hex_s_27_ultrasonic_left".into(),
                    [0.165, 0.024, 0.050],
                    axis,
                    beam,
                ),
                (
                    "hex_s_28_ultrasonic_right".into(),
                    [0.165, -0.024, 0.050],
                    axis,
                    beam,
                ),
            ],
            source_db_spl: 110.0,
            min_range_m: 0.02,
            max_range_m: 4.0,
            period_s: 0.06,
        }
    }

    /// Echo window length (s): the round trip at maximum range.
    pub fn window_s(&self) -> f64 {
        2.0 * self.max_range_m / SPEED_OF_SOUND
    }
}

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}
fn unit(a: [f64; 3]) -> [f64; 3] {
    let n = norm(a).max(1e-12);
    [a[0] / n, a[1] / n, a[2] / n]
}
fn angle(a: [f64; 3], b: [f64; 3]) -> f64 {
    (dot(unit(a), unit(b))).clamp(-1.0, 1.0).acos()
}

/// Ray directions (body frame) sampling the emitter's beam out to
/// `cone_rad`: the axis plus `rings` rings of `per_ring` rays. Engines cast
/// these and report the hits.
pub fn beam_rays(axis: [f64; 3], cone_rad: f64, rings: usize, per_ring: usize) -> Vec<[f64; 3]> {
    let a = unit(axis);
    // an orthonormal basis around the axis
    let helper = if a[2].abs() < 0.9 {
        [0.0, 0.0, 1.0]
    } else {
        [1.0, 0.0, 0.0]
    };
    let u = unit([
        a[1] * helper[2] - a[2] * helper[1],
        a[2] * helper[0] - a[0] * helper[2],
        a[0] * helper[1] - a[1] * helper[0],
    ]);
    let v = [
        a[1] * u[2] - a[2] * u[1],
        a[2] * u[0] - a[0] * u[2],
        a[0] * u[1] - a[1] * u[0],
    ];
    let mut rays = vec![a];
    for r in 1..=rings {
        let t = cone_rad * r as f64 / rings as f64;
        for k in 0..per_ring {
            let p = 2.0 * std::f64::consts::PI * k as f64 / per_ring as f64;
            let (st, ct) = t.sin_cos();
            rays.push([
                ct * a[0] + st * (p.cos() * u[0] + p.sin() * v[0]),
                ct * a[1] + st * (p.cos() * u[1] + p.sin() * v[1]),
                ct * a[2] + st * (p.cos() * u[2] + p.sin() * v[2]),
            ]);
        }
    }
    rays
}

/// What one emitter ray hit (body frame).
#[derive(Debug, Clone, Copy)]
pub struct RayHit {
    /// Ray direction (unit, body frame) as cast.
    pub dir: [f64; 3],
    /// Distance from the emitter to the hit point (m).
    pub range_m: f64,
    /// Surface normal at the hit (unit, body frame).
    pub normal: [f64; 3],
    /// Fraction of incident energy reflected (0-1).
    pub reflectivity: f64,
}

/// One echo arriving at a receiver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Echo {
    pub delay_s: f64,
    /// Peak pressure at the receiver (Pa).
    pub pressure_pa: f64,
}

/// Echoes at each receiver for one ping, from the emitter's ray hits.
/// Rays must be the fan returned by `beam_rays` (or any fan). Each ray
/// carries its share of the beam energy.
pub fn echoes(head: &SonarHead, hits: &[RayHit], rays_cast: &[[f64; 3]]) -> Vec<Vec<Echo>> {
    let p0 =
        crate::cochlea::P_REF_PA * 10f64.powf(head.source_db_spl / 20.0) * std::f64::consts::SQRT_2;
    let energy: f64 = rays_cast
        .iter()
        .map(|&d| head.beam.gain(angle(d, head.emitter_axis)).powi(2))
        .sum::<f64>()
        .max(1e-12);
    let alpha = ABSORPTION_DB_PER_M_40K * head.carrier_hz / 40_000.0;
    let mut out = vec![Vec::new(); head.receivers.len()];
    for h in hits {
        if !(h.range_m.is_finite() && h.range_m > 0.0) {
            continue;
        }
        let point = [
            head.emitter_pos[0] + h.dir[0] * h.range_m,
            head.emitter_pos[1] + h.dir[1] * h.range_m,
            head.emitter_pos[2] + h.dir[2] * h.range_m,
        ];
        let g_tx = head.beam.gain(angle(h.dir, head.emitter_axis));
        let share = g_tx * g_tx / energy;
        // specular: echo strength falls with incidence (cos^4 on the
        // monostatic return; smooth surfaces beyond ~22 deg return little)
        let inc = angle([-h.dir[0], -h.dir[1], -h.dir[2]], h.normal);
        let spec = inc.cos().max(0.0).powi(4);
        for (ri, (_, rpos, raxis, rbeam)) in head.receivers.iter().enumerate() {
            let back = sub(*rpos, point);
            let r_rx = norm(back);
            let g_rx = rbeam.gain(angle([-back[0], -back[1], -back[2]], *raxis));
            let path = h.range_m + r_rx;
            // image-source spreading p0 / (path) for a plane, weighted by the
            // ray's energy share; absorption over the whole path
            let amp = p0 * (share * h.reflectivity * spec).sqrt() * g_rx / path.max(0.01)
                * 10f64.powf(-alpha * path / 20.0);
            if amp > 0.0 {
                out[ri].push(Echo {
                    delay_s: path / SPEED_OF_SOUND,
                    pressure_pa: amp,
                });
            }
        }
    }
    for e in &mut out {
        e.sort_by(|a, b| a.delay_s.total_cmp(&b.delay_s));
    }
    out
}

/// The receiver's envelope (Pa) sampled at `dt_s` over the echo window:
/// each echo rings up over the burst and decays with the transducer's
/// time constant (Q about 20 at 40 kHz). Echoes add in energy.
pub fn envelope(head: &SonarHead, echoes: &[Echo], dt_s: f64) -> Vec<f64> {
    let n = (head.window_s() / dt_s).ceil() as usize + 1;
    let burst = head.burst_cycles as f64 / head.carrier_hz;
    let tau = 20.0 / (std::f64::consts::PI * head.carrier_hz);
    let mut energy = vec![0.0; n];
    for e in echoes {
        let i0 = (e.delay_s / dt_s).floor() as usize;
        let span = ((burst + 6.0 * tau) / dt_s).ceil() as usize + 1;
        for i in i0..(i0 + span).min(n) {
            let t = i as f64 * dt_s - e.delay_s;
            if t < 0.0 {
                continue;
            }
            let shape = if t < burst {
                1.0 - (-t / tau).exp()
            } else {
                (1.0 - (-burst / tau).exp()) * (-(t - burst) / tau).exp()
            };
            energy[i] += (e.pressure_pa * shape).powi(2);
        }
    }
    energy.into_iter().map(f64::sqrt).collect()
}

/// Bat-style delay-tuned spiking network for one sonar head.
#[derive(Debug, Clone)]
pub struct EchoDelayNet {
    head: SonarHead,
    dt_s: f64,
    net: Net,
    rng: Rng,
    /// Per receiver: fovea fibre sources and their thresholds (dB SPL peak).
    fovea: Vec<Vec<(u32, f64)>>,
    fovea_refr: Vec<Vec<f64>>,
    fovea_adapt: Vec<Vec<f64>>,
    /// Self-heard call: fibres of the emitter's own pulse (the bat's FM1,
    /// heard in the call but weak in echoes; Suga 1990), envelope at the
    /// ear and fibre state.
    pulse_fibres: Vec<(u32, f64)>,
    pulse_refr: Vec<f64>,
    pulse_adapt: Vec<f64>,
    self_env: Vec<f64>,
    outputs: Vec<SonarOutput>,
    /// Spike times (output index, s) of the last traced ping.
    trace: Option<Vec<(usize, f64)>>,
}

/// Level of the emitter's own call at its receivers (direct path), Pa peak.
const SELF_HEARD_PA: f64 = 2.0;

#[derive(Debug, Clone, PartialEq)]
pub struct SonarOutput {
    /// Sensor label `{receiver}.{receptor}.{index:04}`.
    pub label: String,
    /// Descriptive name, e.g. `Sonar/Left.fm_fm.d04660us`.
    pub detail: String,
    pub cell_type: &'static str,
    pub receiver: usize,
    /// FM-FM cells: best echo delay (s) and the range it codes (m).
    pub best_delay_s: Option<f64>,
    pub best_range_m: Option<f64>,
    cell: u32,
}

impl EchoDelayNet {
    /// `delay_cells` delay-tuned cells per receiver (16 Core, 32 Standard,
    /// 64 Detailed); `fibres` fovea fibres per receiver (12, 24, 48).
    pub fn new(head: SonarHead, delay_cells: usize, fibres: usize, seed: u64) -> Self {
        let dt_s = 50e-6;
        let mut net = Net::new(dt_s);
        let onset_t = CellType::new("echo_onset", 0.3, 0.2, 2.0, -50.0).refractory(1.5);
        // an onset cell fires on about a third of its fovea fibres at once
        let ei_t = CellType::new("echo_ei", 1.0, 0.4, 1.0, -52.0).refractory(1.0);
        let w_on =
            weight_for_fraction(&onset_t, (3.0 / fibres.max(3) as f64).max(0.12) * 1.1, dt_s);
        let w_ei = weight_for_fraction(&ei_t, 0.55, dt_s);
        let onset_ty = net.add_type(onset_t);
        let ei_ty = net.add_type(ei_t);
        let nr = head.receivers.len();
        let fibre_thr = |k: usize| 30.0 + 40.0 * k as f64 / (fibres.max(2) - 1) as f64;
        // the pulse goes through the same kind of onset cell as the echo, so
        // both channels have the same latency
        let pulse_on = net.add_cell("pulse_onset", onset_ty);
        let mut pulse_fibres = Vec::new();
        for k in 0..fibres {
            let s = net.add_source();
            net.connect_src(s, pulse_on, w_on, 0.3e-3, Sign::Exc);
            pulse_fibres.push((s, fibre_thr(k)));
        }
        let mut fovea = Vec::new();
        let mut onsets = Vec::new();
        let mut outputs = vec![SonarOutput {
            label: format!("{}.pulse_onset", head.name),
            detail: String::new(),
            cell_type: "pulse_onset",
            receiver: 0,
            best_delay_s: None,
            best_range_m: None,
            cell: pulse_on,
        }];
        for (ri, (label, ..)) in head.receivers.iter().enumerate() {
            let on = net.add_cell(format!("{label}.echo_onset"), onset_ty);
            let mut fib = Vec::new();
            for k in 0..fibres {
                // thresholds 30-70 dB SPL peak, recruitment codes echo level
                let thr = fibre_thr(k);
                let s = net.add_source();
                net.connect_src(s, on, w_on, 0.3e-3, Sign::Exc);
                fib.push((s, thr));
            }
            fovea.push(fib);
            onsets.push(on);
            outputs.push(SonarOutput {
                label: format!("{label}.echo_onset"),
                detail: String::new(),
                cell_type: "echo_onset",
                receiver: ri,
                best_delay_s: None,
                best_range_m: None,
                cell: on,
            });
        }
        // FM-FM delay-tuned cells: pulse through a delay line + echo onset
        let (d_min, d_max) = (2.0 * head.min_range_m / SPEED_OF_SOUND, head.window_s());
        for ri in 0..nr {
            let label = head.receivers[ri].0.clone();
            for k in 0..delay_cells {
                let f = if delay_cells > 1 {
                    k as f64 / (delay_cells - 1) as f64
                } else {
                    0.5
                };
                let best = d_min * (d_max / d_min).powf(f);
                // delay tuning widens with best delay (O'Neill & Suga 1982):
                // about +-20 %, so neighbouring cells overlap at the log
                // spacing of the Core tier
                let tau_m = (0.4 * best * 1e3).clamp(0.3, 6.0);
                let t = CellType::new("fm_fm_delay_tuned", tau_m, 0.5 * tau_m, 2.0, -52.0)
                    .refractory(2.0);
                let w = weight_for_fraction(&t, 0.62, dt_s);
                let ty = net.add_type(t);
                let c = net.add_cell(format!("{label}.fm_fm.d{:05.0}us", best * 1e6), ty);
                // the pulse onset through a delay line of `best`, the echo
                // onset directly: they meet when the echo delay equals `best`
                net.connect(pulse_on, c, w, best + 0.3e-3, Sign::Exc);
                net.connect(onsets[ri], c, w, 0.3e-3, Sign::Exc);
                outputs.push(SonarOutput {
                    label: format!("{label}.fm_fm.d{:05.0}us", best * 1e6),
                    detail: String::new(),
                    cell_type: "fm_fm_delay_tuned",
                    receiver: ri,
                    best_delay_s: Some(best),
                    best_range_m: Some(best * SPEED_OF_SOUND / 2.0),
                    cell: c,
                });
            }
        }
        // EI azimuth cells (two receivers)
        if nr == 2 {
            for ri in 0..2 {
                let label = head.receivers[ri].0.clone();
                let c = net.add_cell(format!("{label}.echo_ei"), ei_ty);
                for &(s, _) in &fovea[ri] {
                    net.connect_src(s, c, w_ei, 0.3e-3, Sign::Exc);
                }
                for &(s, _) in &fovea[1 - ri] {
                    net.connect_src(s, c, 1.2 * w_ei, 0.35e-3, Sign::Inh);
                }
                outputs.push(SonarOutput {
                    label: format!("{label}.echo_ei"),
                    detail: String::new(),
                    cell_type: "echo_ei",
                    receiver: ri,
                    best_delay_s: None,
                    best_range_m: None,
                    cell: c,
                });
            }
        }
        net.finish();
        let mut next: std::collections::HashMap<(String, &'static str), usize> = Default::default();
        for o in outputs.iter_mut() {
            let dev = o.label.split('.').next().unwrap_or("").to_string();
            let k = next.entry((dev.clone(), o.cell_type)).or_default();
            o.detail = std::mem::replace(&mut o.label, format!("{dev}.{}.{:04}", o.cell_type, *k));
            *k += 1;
        }
        let fovea_refr = fovea.iter().map(|f| vec![1.0; f.len()]).collect();
        let fovea_adapt = fovea.iter().map(|f| vec![0.0; f.len()]).collect();
        let self_env = envelope(
            &head,
            &[Echo {
                delay_s: 0.0,
                pressure_pa: SELF_HEARD_PA,
            }],
            dt_s,
        );
        let nf = pulse_fibres.len();
        Self {
            head,
            dt_s,
            net,
            rng: Rng::new(seed),
            fovea,
            fovea_refr,
            fovea_adapt,
            pulse_fibres,
            pulse_refr: vec![1.0; nf],
            pulse_adapt: vec![0.0; nf],
            self_env,
            outputs,
            trace: None,
        }
    }

    pub fn head(&self) -> &SonarHead {
        &self.head
    }

    pub fn outputs(&self) -> &[SonarOutput] {
        &self.outputs
    }

    pub fn cell_count(&self) -> usize {
        self.net.len()
    }

    pub fn dt_s(&self) -> f64 {
        self.dt_s
    }

    /// Runs one ping: the emitted pulse at t = 0, then each receiver's echo
    /// envelope (Pa, sampled at `dt_s()`). Returns per-output spike counts.
    pub fn ping(&mut self, envelopes: &[Vec<f64>]) -> Vec<u32> {
        assert_eq!(envelopes.len(), self.head.receivers.len());
        let n = envelopes.iter().map(Vec::len).max().unwrap_or(0) + (5e-3 / self.dt_s) as usize;
        let cell_out: std::collections::HashMap<u32, usize> = self
            .outputs
            .iter()
            .enumerate()
            .map(|(i, o)| (o.cell, i))
            .collect();
        for i in 0..n {
            let p = self.self_env.get(i).copied().unwrap_or(0.0);
            fire_fibres(
                &mut self.net,
                &mut self.rng,
                p,
                self.dt_s,
                &self.pulse_fibres,
                &mut self.pulse_refr,
                &mut self.pulse_adapt,
            );
            for (ri, env) in envelopes.iter().enumerate() {
                let p = env.get(i).copied().unwrap_or(0.0);
                fire_fibres(
                    &mut self.net,
                    &mut self.rng,
                    p,
                    self.dt_s,
                    &self.fovea[ri],
                    &mut self.fovea_refr[ri],
                    &mut self.fovea_adapt[ri],
                );
            }
            self.net.step();
            if let Some(tr) = self.trace.as_mut() {
                for c in self.net.spiked() {
                    if let Some(&o) = cell_out.get(c) {
                        tr.push((o, i as f64 * self.dt_s));
                    }
                }
            }
        }
        let mut all = Vec::new();
        self.net.take_counts(&mut all);
        self.outputs.iter().map(|o| all[o.cell as usize]).collect()
    }

    /// Like [`Self::ping`], also returning the output spike times.
    pub fn ping_traced(&mut self, envelopes: &[Vec<f64>]) -> (Vec<u32>, Vec<(usize, f64)>) {
        self.trace = Some(Vec::new());
        let c = self.ping(envelopes);
        (c, self.trace.take().unwrap_or_default())
    }
}

/// Fovea fibres of one channel: recruitment by threshold, an onset peak of
/// ~2.5 kHz adapting within ~1 ms to a quarter of that, as auditory nerve
/// onset responses do; 0.4 ms refractory.
fn fire_fibres(
    net: &mut Net,
    rng: &mut Rng,
    p: f64,
    dt_s: f64,
    fibres: &[(u32, f64)],
    refr: &mut [f64],
    adapt: &mut [f64],
) {
    let db = 20.0 * (p / crate::cochlea::P_REF_PA + 1e-9).log10();
    for (k, &(src, thr)) in fibres.iter().enumerate() {
        refr[k] += dt_s;
        let drive = 1.0 / (1.0 + (-(db - thr) / 3.0).exp());
        let a = &mut adapt[k];
        let rate = 2.0 + 2500.0 * drive * (1.0 - 0.75 * *a);
        *a += dt_s / 1e-3 * (drive - *a);
        crate::spiking::flush(a);
        if refr[k] > 0.4e-3 && rng.uniform() < rate * dt_s {
            refr[k] = 0.0;
            net.inject(src);
        }
    }
}

/// Moth-like tympanal ultrasound detector: A1 (sensitive) and A2 (about
/// 20 dB less sensitive) receptor cells per side. No range, no frequency
/// coding. Rate rises and latency shortens with level.
#[derive(Debug, Clone)]
pub struct TympanalUltrasound {
    pub a1_threshold_db: f64,
    pub a2_threshold_db: f64,
}

impl Default for TympanalUltrasound {
    /// Thresholds set for robot-sonar echo levels (85-115 dB SPL peak);
    /// the 20 dB A1-A2 spacing is the moth's.
    fn default() -> Self {
        Self {
            a1_threshold_db: 70.0,
            a2_threshold_db: 90.0,
        }
    }
}

impl TympanalUltrasound {
    /// Spike counts (A1, A2) for one receiver's envelope over a ping.
    pub fn counts(&self, envelope: &[f64], dt_s: f64, rng: &mut Rng) -> (u32, u32) {
        let mut out = (0, 0);
        let mut refr = [1.0f64; 2];
        // receptor potential outlasts a brief pulse (~3 ms), so a loud click
        // gives a burst whose length grows with level (Roeder 1967)
        let mut drive = [0.0f64; 2];
        let k_rp = dt_s / 3e-3;
        for &p in envelope
            .iter()
            .chain(std::iter::repeat_n(&0.0, (15e-3 / dt_s) as usize))
        {
            let db = 20.0 * (p / crate::cochlea::P_REF_PA + 1e-9).log10();
            for (k, thr) in [self.a1_threshold_db, self.a2_threshold_db]
                .into_iter()
                .enumerate()
            {
                refr[k] += dt_s;
                let above = ((db - thr) / 10.0).max(0.0);
                drive[k] = (drive[k] + above * dt_s / 0.2e-3).min(8.0);
                drive[k] -= k_rp * drive[k];
                crate::spiking::flush(&mut drive[k]);
                let rate = 1.0 + 1200.0 * (drive[k] / (1.0 + drive[k]));
                if refr[k] > 0.7e-3 && rng.uniform() < rate * dt_s {
                    refr[k] = 0.0;
                    if k == 0 {
                        out.0 += 1;
                    } else {
                        out.1 += 1;
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat wall facing the head at `range` (m), optionally rotated so it
    /// lies more on one side (`az` positive = to the left).
    fn wall_hits(head: &SonarHead, rays: &[[f64; 3]], range: f64, az: f64) -> Vec<RayHit> {
        let n = [-az.cos(), -az.sin(), 0.0];
        let c = [
            head.emitter_pos[0] + range * az.cos(),
            head.emitter_pos[1] + range * az.sin(),
            head.emitter_pos[2],
        ];
        rays.iter()
            .filter_map(|&d| {
                // ray-plane intersection
                let denom = dot(d, n);
                if denom >= -1e-6 {
                    return None;
                }
                let t = dot(sub(c, head.emitter_pos), n) / denom;
                (t > 0.0).then_some(RayHit {
                    dir: d,
                    range_m: t,
                    normal: n,
                    reflectivity: 0.9,
                })
            })
            .collect()
    }

    /// A small post at (range, az): only rays within its angular half-width hit.
    fn post_hits(
        _head: &SonarHead,
        rays: &[[f64; 3]],
        range: f64,
        az: f64,
        half_width: f64,
    ) -> Vec<RayHit> {
        let dirn = [az.cos(), az.sin(), 0.0];
        rays.iter()
            .filter(|&&d| angle(d, dirn) < half_width)
            .map(|&d| RayHit {
                dir: d,
                range_m: range,
                normal: [-d[0], -d[1], -d[2]],
                reflectivity: 0.9,
            })
            .collect()
    }

    #[test]
    fn piston_beam_is_minus_six_db_at_its_half_angle() {
        let b = Beam::from_half_angle(15f64.to_radians());
        assert!((b.gain(0.0) - 1.0).abs() < 1e-9);
        assert!((b.gain(15f64.to_radians()) - 0.5).abs() < 0.01);
        assert!(b.gain(25f64.to_radians()) < 0.2);
    }

    #[test]
    fn echo_delay_and_level_follow_range() {
        let head = SonarHead::hexapod();
        let rays = beam_rays(head.emitter_axis, 30f64.to_radians(), 6, 12);
        let near = echoes(&head, &wall_hits(&head, &rays, 0.5, 0.0), &rays);
        let far = echoes(&head, &wall_hits(&head, &rays, 2.0, 0.0), &rays);
        let first = |e: &[Echo]| {
            e.iter()
                .cloned()
                .max_by(|a, b| a.pressure_pa.total_cmp(&b.pressure_pa))
                .unwrap()
        };
        let (n0, f0) = (first(&near[0]), first(&far[0]));
        assert!(
            (n0.delay_s - 1.0 / SPEED_OF_SOUND).abs() < 1e-4,
            "near delay {}",
            n0.delay_s
        );
        assert!(
            (f0.delay_s - 4.0 / SPEED_OF_SOUND).abs() < 2e-4,
            "far delay {}",
            f0.delay_s
        );
        // 4x range: about -12 dB spreading and -3.9 dB more absorption
        let drop = 20.0 * (n0.pressure_pa / f0.pressure_pa).log10();
        assert!((12.0..20.0).contains(&drop), "drop {drop} dB");
    }

    #[test]
    fn delay_tuned_cells_map_range() {
        let head = SonarHead::hexapod();
        let rays = beam_rays(head.emitter_axis, 30f64.to_radians(), 6, 12);
        let mut net = EchoDelayNet::new(head.clone(), 16, 12, 3);
        let fm: Vec<usize> = (0..net.outputs().len())
            .filter(|&i| {
                net.outputs()[i].cell_type == "fm_fm_delay_tuned" && net.outputs()[i].receiver == 0
            })
            .collect();
        let mut preferred = Vec::new();
        for &range in &[0.15, 0.4, 0.8, 1.6, 3.0] {
            let mut totals = vec![0u32; fm.len()];
            for _ in 0..10 {
                let e = echoes(
                    &head,
                    &post_hits(&head, &rays, range, 0.0, 8f64.to_radians()),
                    &rays,
                );
                let env: Vec<Vec<f64>> = e.iter().map(|x| envelope(&head, x, net.dt_s())).collect();
                let c = net.ping(&env);
                for (j, &i) in fm.iter().enumerate() {
                    totals[j] += c[i];
                }
            }
            let best = totals.iter().enumerate().max_by_key(|x| x.1).unwrap().0;
            let coded = net.outputs()[fm[best]].best_range_m.unwrap();
            assert!(
                totals[best] >= 5,
                "range {range}: no FM-FM response {totals:?}"
            );
            assert!(
                (coded / range).ln().abs() < 0.35,
                "range {range} m coded as {coded:.2} m: {totals:?}"
            );
            preferred.push(coded);
        }
        assert!(
            preferred.windows(2).all(|w| w[1] > w[0]),
            "range map not ordered: {preferred:?}"
        );
    }

    #[test]
    fn echo_ei_cells_point_to_the_nearer_side() {
        let head = SonarHead::nao();
        let rays = beam_rays(head.emitter_axis, 40f64.to_radians(), 6, 16);
        let mut net = EchoDelayNet::new(head.clone(), 16, 12, 5);
        let ei: Vec<usize> = (0..net.outputs().len())
            .filter(|&i| net.outputs()[i].cell_type == "echo_ei")
            .collect();
        let run = |net: &mut EchoDelayNet, az: f64| {
            let mut t = [0u32; 2];
            for _ in 0..10 {
                let e = echoes(
                    &head,
                    &post_hits(&head, &rays, 0.8, az, 6f64.to_radians()),
                    &rays,
                );
                let env: Vec<Vec<f64>> = e.iter().map(|x| envelope(&head, x, net.dt_s())).collect();
                let c = net.ping(&env);
                for &i in &ei {
                    t[net.outputs()[i].receiver] += c[i];
                }
            }
            t
        };
        let left = run(&mut net, 40f64.to_radians());
        let right = run(&mut net, -10f64.to_radians());
        assert!(left[0] > left[1], "object on the left: EI {left:?}");
        assert!(right[1] > right[0], "object on the right: EI {right:?}");
    }

    #[test]
    fn tympanal_detector_has_no_range_but_codes_level() {
        let head = SonarHead::hexapod();
        let rays = beam_rays(head.emitter_axis, 30f64.to_radians(), 6, 12);
        let det = TympanalUltrasound::default();
        let mut rng = Rng::new(1);
        let level = |range: f64, rng: &mut Rng| {
            let e = echoes(&head, &wall_hits(&head, &rays, range, 0.0), &rays);
            let env = envelope(&head, &e[0], 50e-6);
            (0..10).fold((0, 0), |a, _| {
                let c = det.counts(&env, 50e-6, rng);
                (a.0 + c.0, a.1 + c.1)
            })
        };
        let near = level(0.3, &mut rng);
        let far = level(3.5, &mut rng);
        // A2 is recruited only by loud (near) echoes; neither codes range
        assert!(near.0 >= far.0, "A1 near {near:?} far {far:?}");
        assert!(near.1 > far.1 + 5, "A2 near {near:?} far {far:?}");
    }
}

#[cfg(test)]
mod diag {
    use super::*;

    #[test]
    #[ignore]
    fn print_echo_levels_and_cells() {
        let head = SonarHead::hexapod();
        let rays = beam_rays(head.emitter_axis, 30f64.to_radians(), 6, 12);
        let mut net = EchoDelayNet::new(head.clone(), 16, 12, 3);
        for &range in &[0.15, 0.8, 3.0] {
            let dirn = [1.0, 0.0, 0.0];
            let hits: Vec<RayHit> = rays
                .iter()
                .filter(|&&d| angle(d, dirn) < 8f64.to_radians())
                .map(|&d| RayHit {
                    dir: d,
                    range_m: range,
                    normal: [-d[0], -d[1], -d[2]],
                    reflectivity: 0.9,
                })
                .collect();
            let e = echoes(&head, &hits, &rays);
            let env: Vec<Vec<f64>> = e.iter().map(|x| envelope(&head, x, net.dt_s())).collect();
            let peak = env[0].iter().cloned().fold(0.0, f64::max);
            println!(
                "range {range}: {} hits, peak {:.1} dB SPL",
                hits.len(),
                20.0 * (peak / 20e-6).log10()
            );
            let (c, tr) = net.ping_traced(&env);
            let times: Vec<String> = tr
                .iter()
                .filter(|(o, _)| {
                    net.outputs()[*o].cell_type != "fm_fm_delay_tuned"
                        || net.outputs()[*o].receiver == 0
                })
                .map(|(o, t)| format!("{}@{:.2}ms", net.outputs()[*o].label, t * 1e3))
                .collect();
            println!(
                "  echo delay {:.2} ms; spikes {times:?}",
                2.0 * range / SPEED_OF_SOUND * 1e3
            );
            let on: Vec<_> = net
                .outputs()
                .iter()
                .zip(&c)
                .filter(|(o, _)| o.cell_type == "echo_onset")
                .map(|(o, k)| (o.label.clone(), *k))
                .collect();
            let fm: Vec<_> = net
                .outputs()
                .iter()
                .zip(&c)
                .filter(|(o, _)| o.cell_type == "fm_fm_delay_tuned" && o.receiver == 0)
                .map(|(o, k)| (format!("{:.2}", o.best_range_m.unwrap()), *k))
                .collect();
            println!("  onset {on:?}\n  fm {fm:?}");
        }
    }
}
