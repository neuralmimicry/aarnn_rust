// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Hearing, smell and sonar probe: drives the biomimetic ear, nose and
//! ultrasound pathways of `aarnn-pathways` with synthetic stimuli and simple
//! analytic worlds, without a simulator, and closes the loop through simple
//! body models. Offline only: nothing here touches a live service.
//!
//! * NAO / NAO+ (primate): A1/MGB/IC tonotopy (tones), the IC auditory
//!   space map (noise from each azimuth), head orienting to a sound (closed
//!   loop through the SC -> HeadYaw), sonar range map, echo azimuth and
//!   orienting, glomerular odour maps, concentration and gradient responses,
//!   and odour-reward conditioning in the olfactory tubercle.
//! * Hexapod+ (insect): tympanal ears and phonotactic steering, Johnston's
//!   organ (option), antennal-lobe maps and Kenyon-cell sparseness, learning
//!   to find food by odour over trials (closed loop, plasticity on vs off),
//!   sonar range map and obstacle avoidance (sonar on vs ablated).
//!
//! Each 2 ms frame: the world renders microphone PCM (16 kHz), echo
//! envelopes (once per sonar ping) and the air at each odour sensor; the
//! periphery rig runs the body-side organs and writes one event per sensor;
//! the runner takes two `step_sync(1.0)` substeps, events on the first, as
//! the MuJoCo/Webots frame contract does.
//!
//! cargo run --release --example hearing_smell_probe -- \
//!   --template network.json --body nao_plus --depth core \
//!   --tests tonotopy,space,orient,sonar,smell,conditioning --out target/hearing-smell-probe
use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::PathBuf;
use std::time::Instant;

use aarnn_pathways::aarnn_embodiment::olfaction::{
    OdourField, OdourSource, empty_mix, odorant_index,
};
use aarnn_pathways::aarnn_embodiment::sonar_echo::{
    RayHit, SonarHead, beam_rays, echoes, envelope,
};
use aarnn_pathways::fragment::Fragment;
use aarnn_pathways::framework::{self, Biomimicry, BodySpec, PathwayDepth, PathwayKind, Selection};
use aarnn_pathways::periphery::Rig;
use aarnn_pathways::snapshot::{self, SnapshotSpec, joint_range_deg};
use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};
use serde_json::{Value, json};

const FRAME_S: f64 = 0.002;
const FS: f64 = 16_000.0;
const SPF: usize = 32; // samples per frame
const C: f64 = 343.0;

// ------------------------------------------------------------------ sound

/// A sound source: analytic signal of time (Pa at the head centre).
#[derive(Clone)]
enum Sound {
    Tone {
        hz: f64,
        pa: f64,
    },
    /// Band-limited noise: random-phase sinusoids, rms `pa`.
    Noise {
        comps: Vec<(f64, f64)>,
        pa: f64,
    },
    /// Cricket calling song: carrier gated in syllables.
    Song {
        carrier: f64,
        pa: f64,
        syllable_s: f64,
        period_s: f64,
    },
}

fn db_to_pa(db: f64) -> f64 {
    20e-6 * 10f64.powf(db / 20.0) * std::f64::consts::SQRT_2
}

fn noise(db: f64, lo: f64, hi: f64, seed: u64) -> Sound {
    let mut s = seed;
    let mut rnd = || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s % 1_000_000) as f64 / 1e6
    };
    let n = 64;
    let comps = (0..n)
        .map(|k| {
            (
                lo * (hi / lo).powf((k as f64 + rnd()) / n as f64),
                2.0 * PI * rnd(),
            )
        })
        .collect();
    Sound::Noise {
        comps,
        pa: db_to_pa(db) / std::f64::consts::SQRT_2,
    }
}

impl Sound {
    fn at(&self, t: f64) -> f64 {
        match self {
            Sound::Tone { hz, pa } => pa * (2.0 * PI * hz * t).sin(),
            Sound::Noise { comps, pa } => {
                let a = pa * (2.0 / comps.len() as f64).sqrt();
                comps
                    .iter()
                    .map(|(f, ph)| a * (2.0 * PI * f * t + ph).sin())
                    .sum()
            }
            Sound::Song {
                carrier,
                pa,
                syllable_s,
                period_s,
            } => {
                let ph = t.rem_euclid(*period_s);
                if ph < *syllable_s {
                    let ramp = (ph / 0.002).min(1.0).min((syllable_s - ph) / 0.002);
                    pa * ramp * (2.0 * PI * carrier * t).sin()
                } else {
                    0.0
                }
            }
        }
    }
}

/// Spherical-head shadow (Brown & Duda 1998): one-pole/one-zero filter
/// whose high-frequency gain alpha(theta) depends on the angle between the
/// microphone's outward axis and the source.
struct HeadShadow {
    b0: f64,
    b1: f64,
    a1: f64,
    x1: f64,
    y1: f64,
}

impl HeadShadow {
    fn new(theta_deg: f64, radius_m: f64) -> Self {
        let (a_min, th_min) = (0.1, 150.0);
        let alpha = (1.0 + a_min / 2.0)
            + (1.0 - a_min / 2.0) * (theta_deg / th_min * 180.0).to_radians().cos();
        let w0 = C / radius_m;
        let k = 2.0 * FS;
        // H(s) = (alpha s + 2 w0) / (s + 2 w0), bilinear
        let (n1, n0, d1, d0) = (alpha, 2.0 * w0, 1.0, 2.0 * w0);
        let a0 = d1 * k + d0;
        Self {
            b0: (n1 * k + n0) / a0,
            b1: (n0 - n1 * k) / a0,
            a1: (d0 - d1 * k) / a0,
            x1: 0.0,
            y1: 0.0,
        }
    }
    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.b1 * self.x1 - self.a1 * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

/// Renders one source to a set of microphones: plane wave from azimuth
/// `az_deg` (head frame, left positive), per-mic delay and head shadow.
struct Binaural {
    mics: Vec<(String, [f64; 3])>,
    shadow: Vec<HeadShadow>,
    az_deg: f64,
    head_radius: f64,
}

impl Binaural {
    fn new(mics: Vec<(String, [f64; 3])>, head_radius: f64) -> Self {
        let shadow = mics
            .iter()
            .map(|_| HeadShadow::new(90.0, head_radius))
            .collect();
        Self {
            mics,
            shadow,
            az_deg: 0.0,
            head_radius,
        }
    }
    fn set_az(&mut self, az_deg: f64) {
        if (az_deg - self.az_deg).abs() < 0.5 && !self.shadow.is_empty() {
            return;
        }
        self.az_deg = az_deg;
        let u = [az_deg.to_radians().cos(), az_deg.to_radians().sin(), 0.0];
        for (k, (_, p)) in self.mics.iter().enumerate() {
            let n = (p[0] * p[0] + p[1] * p[1]).sqrt().max(1e-6);
            let cos = (p[0] * u[0] + p[1] * u[1]) / n;
            let th = cos.clamp(-1.0, 1.0).acos().to_degrees();
            let mut h = HeadShadow::new(th, self.head_radius);
            h.x1 = self.shadow[k].x1;
            h.y1 = self.shadow[k].y1;
            self.shadow[k] = h;
        }
    }
    fn render(&mut self, src: &Sound, t0: f64, out: &mut HashMap<String, Vec<f32>>) {
        let u = [
            self.az_deg.to_radians().cos(),
            self.az_deg.to_radians().sin(),
            0.0,
        ];
        for (k, (name, p)) in self.mics.iter().enumerate() {
            let tau = -(p[0] * u[0] + p[1] * u[1] + p[2] * u[2]) / C;
            let buf = out.entry(name.clone()).or_default();
            buf.clear();
            for i in 0..SPF {
                let t = t0 + i as f64 / FS - tau;
                buf.push(self.shadow[k].process(src.at(t)) as f32);
            }
        }
    }
}

/// Point (monopole) source near the body: pressure at each mic with 1/r and
/// exact delay, for near-field gradient receivers.
fn render_point(
    src: &Sound,
    pos: [f64; 3],
    mics: &[(String, [f64; 3])],
    ref_r: f64,
    t0: f64,
    out: &mut HashMap<String, Vec<f32>>,
) {
    for (name, p) in mics {
        let r = ((p[0] - pos[0]).powi(2) + (p[1] - pos[1]).powi(2) + (p[2] - pos[2]).powi(2))
            .sqrt()
            .max(1e-3);
        let buf = out.entry(name.clone()).or_default();
        buf.clear();
        for i in 0..SPF {
            let t = t0 + i as f64 / FS - r / C;
            buf.push((src.at(t) * ref_r / r) as f32);
        }
    }
}

// ------------------------------------------------------------------ sonar world

#[derive(Clone, Copy)]
enum Obstacle {
    /// Vertical post: centre (x, y), radius.
    Post([f64; 2], f64),
    /// Wall plane: point and inward normal (2D).
    Wall([f64; 2], [f64; 2]),
}

fn rot(yaw: f64, v: [f64; 3]) -> [f64; 3] {
    let (c, s) = (yaw.cos(), yaw.sin());
    [c * v[0] - s * v[1], s * v[0] + c * v[1], v[2]]
}

/// Ray hits of a sonar head on a body at (pos, yaw).
fn sonar_hits(
    head: &SonarHead,
    rays: &[[f64; 3]],
    pos: [f64; 2],
    yaw: f64,
    obs: &[Obstacle],
) -> Vec<RayHit> {
    let o = rot(yaw, head.emitter_pos);
    let o = [o[0] + pos[0], o[1] + pos[1]];
    let mut out = Vec::new();
    for &d in rays {
        let dw = rot(yaw, d);
        let dxy = (dw[0] * dw[0] + dw[1] * dw[1]).sqrt();
        if dxy < 1e-6 {
            continue;
        }
        let mut best: Option<(f64, [f64; 2])> = None;
        for ob in obs {
            match *ob {
                Obstacle::Post(c, r) => {
                    let (fx, fy) = (o[0] - c[0], o[1] - c[1]);
                    let (ux, uy) = (dw[0] / dxy, dw[1] / dxy);
                    let b = fx * ux + fy * uy;
                    let cc = fx * fx + fy * fy - r * r;
                    let disc = b * b - cc;
                    if disc >= 0.0 {
                        let s = -b - disc.sqrt();
                        if s > 0.0 {
                            let hit = [o[0] + ux * s, o[1] + uy * s];
                            let n = [(hit[0] - c[0]) / r, (hit[1] - c[1]) / r];
                            if best.is_none_or(|bb| s < bb.0) {
                                best = Some((s, n));
                            }
                        }
                    }
                }
                Obstacle::Wall(p, n) => {
                    let (ux, uy) = (dw[0] / dxy, dw[1] / dxy);
                    let den = ux * n[0] + uy * n[1];
                    if den < -1e-6 {
                        let s = ((p[0] - o[0]) * n[0] + (p[1] - o[1]) * n[1]) / den;
                        if s > 0.0 && best.is_none_or(|bb| s < bb.0) {
                            best = Some((s, n));
                        }
                    }
                }
            }
        }
        if let Some((s_xy, n)) = best {
            let range = s_xy / dxy; // along the 3D ray
            let nb = rot(-yaw, [n[0], n[1], 0.0]);
            out.push(RayHit {
                dir: d,
                range_m: range,
                normal: nb,
                reflectivity: 0.9,
            });
        }
    }
    out
}

fn room(half: f64) -> Vec<Obstacle> {
    vec![
        Obstacle::Wall([half, 0.0], [-1.0, 0.0]),
        Obstacle::Wall([-half, 0.0], [1.0, 0.0]),
        Obstacle::Wall([0.0, half], [0.0, -1.0]),
        Obstacle::Wall([0.0, -half], [0.0, 1.0]),
    ]
}

fn clearance(p: [f64; 2], obs: &[Obstacle]) -> f64 {
    obs.iter()
        .map(|o| match *o {
            Obstacle::Post(c, r) => ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2)).sqrt() - r,
            Obstacle::Wall(q, n) => (p[0] - q[0]) * n[0] + (p[1] - q[1]) * n[1],
        })
        .fold(f64::INFINITY, f64::min)
}

// ------------------------------------------------------------------ simulation

struct Sim {
    runner: Runner,
    rig: Rig,
    index: HashMap<String, usize>,
    graded: Vec<bool>,
    spikes: Vec<i8>,
    zeros: Vec<i8>,
    counts: Vec<u32>,
    sensor_counts: Vec<u32>,
    release: Vec<f64>,
    frames: u32,
    net_ns: u128,
    total_frames: u64,
    pcm: HashMap<String, Vec<f32>>,
    silence: HashMap<String, Vec<f32>>,
    air: Vec<Vec<f64>>,
    t: f64,
    ablate: Vec<usize>,
}

impl Sim {
    fn new(runner: Runner, rig: Rig, frag: &Fragment) -> Self {
        let n = frag.cells.len();
        let graded = runner
            .graded_release_h(0)
            .iter()
            .take(n)
            .map(Option::is_some)
            .collect();
        let s = frag.sensors.len();
        let silence = rig
            .microphones()
            .into_iter()
            .map(|m| (m, vec![0.0f32; SPF]))
            .collect();
        Self {
            runner,
            rig,
            index: frag
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| (c.name.clone(), i))
                .collect(),
            graded,
            spikes: vec![0; s],
            zeros: vec![0; s],
            counts: vec![0; n],
            sensor_counts: vec![0; s],
            release: vec![0.0; n],
            frames: 0,
            net_ns: 0,
            total_frames: 0,
            pcm: HashMap::new(),
            silence,
            air: Vec::new(),
            t: 0.0,
            ablate: Vec::new(),
        }
    }

    /// One frame with the PCM already in `self.pcm` (or silence) and the air
    /// in `self.air`. Returns output activations.
    fn frame(&mut self, audio: bool) -> Vec<f64> {
        if audio {
            let pcm = std::mem::take(&mut self.pcm);
            self.rig.audio(&pcm);
            self.pcm = pcm;
        } else {
            let s = std::mem::take(&mut self.silence);
            self.rig.audio(&s);
            self.silence = s;
        }
        if !self.air.is_empty() {
            let air = std::mem::take(&mut self.air);
            self.rig.odour(&air, FRAME_S);
            self.air = air;
        }
        self.rig.frame(&mut self.spikes);
        for &i in &self.ablate {
            self.spikes[i] = 0;
        }
        for (c, s) in self.sensor_counts.iter_mut().zip(&self.spikes) {
            *c += *s as u32;
        }
        let t1 = Instant::now();
        self.runner.step_sync(1.0, Some(self.spikes.as_slice()));
        self.accumulate();
        self.runner.step_sync(1.0, Some(self.zeros.as_slice()));
        self.accumulate();
        for (j, r) in self
            .runner
            .graded_release_h(0)
            .iter()
            .enumerate()
            .take(self.release.len())
        {
            if let Some(x) = r {
                self.release[j] += x;
            }
        }
        self.net_ns += t1.elapsed().as_nanos();
        self.frames += 1;
        self.total_frames += 1;
        self.t += FRAME_S;
        self.runner
            .graded_activation_o()
            .iter()
            .map(|x| x.unwrap_or(0.0))
            .collect()
    }

    fn accumulate(&mut self) {
        for (j, s) in self.runner.last_spk_h[0]
            .iter()
            .enumerate()
            .take(self.counts.len())
        {
            if *s != 0 {
                self.counts[j] += 1;
            }
        }
    }

    fn reset(&mut self) {
        self.counts.fill(0);
        self.sensor_counts.fill(0);
        self.release.fill(0.0);
        self.frames = 0;
    }

    fn rate(&self, name: &str) -> f64 {
        let Some(&j) = self.index.get(name) else {
            return f64::NAN;
        };
        let f = self.frames.max(1) as f64;
        if self.graded[j] {
            self.release[j] / f
        } else {
            self.counts[j] as f64 / (f * FRAME_S)
        }
    }

    fn sensor_rate(&self, i: usize) -> f64 {
        self.sensor_counts[i] as f64 / (self.frames.max(1) as f64 * FRAME_S)
    }

    fn rates(&self, names: &[String]) -> Vec<f64> {
        names.iter().map(|n| self.rate(n)).collect()
    }

    /// Runs `ms` with a binaural renderer and source (head fixed).
    fn run_sound(&mut self, ms: f64, bin: &mut Binaural, src: &Sound) {
        let n = (ms / 2.0).round() as usize;
        for _ in 0..n {
            let mut pcm = std::mem::take(&mut self.pcm);
            bin.render(src, self.t, &mut pcm);
            self.pcm = pcm;
            self.frame(true);
        }
    }

    fn run_quiet(&mut self, ms: f64) {
        for _ in 0..(ms / 2.0).round() as usize {
            self.frame(false);
        }
    }
}

fn mean(xs: &[f64]) -> f64 {
    let v: Vec<f64> = xs.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        f64::NAN
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn names(frag: &Fragment, prefix: &str) -> Vec<String> {
    frag.cells_with_prefix(prefix)
        .map(|c| c.name.clone())
        .collect()
}

fn attr(frag: &Fragment, name: &str, k: &str) -> f64 {
    frag.cell_ref(name)
        .and_then(|c| c.attr_f64(k))
        .unwrap_or(f64::NAN)
}

fn argmax(v: &[f64]) -> usize {
    v.iter()
        .enumerate()
        .fold((0, f64::MIN), |a, (i, &x)| if x > a.1 { (i, x) } else { a })
        .0
}

/// Spearman rank correlation.
fn spearman(a: &[f64], b: &[f64]) -> f64 {
    let rank = |v: &[f64]| {
        let mut idx: Vec<usize> = (0..v.len()).collect();
        idx.sort_by(|&i, &j| v[i].partial_cmp(&v[j]).unwrap());
        let mut r = vec![0.0; v.len()];
        for (k, &i) in idx.iter().enumerate() {
            r[i] = k as f64;
        }
        r
    };
    pearson(&rank(a), &rank(b))
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (mean(a), mean(b));
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma).powi(2);
        sbb += (y - mb).powi(2);
    }
    sab / (saa * sbb).sqrt().max(1e-12)
}

fn head_mics(body: &BodySpec) -> Vec<(String, [f64; 3])> {
    body.mics
        .iter()
        .map(|m| (m.name.clone(), m.mount_m))
        .collect()
}

// ------------------------------------------------------------------ NAO tests

fn tonotopy(sim: &mut Sim, frag: &Fragment, body: &BodySpec) -> Value {
    let mut bin = Binaural::new(head_mics(body), 0.06);
    bin.set_az(0.0);
    let tones = [250.0, 500.0, 1000.0, 2000.0, 4000.0];
    let mut out = serde_json::Map::new();
    for stage in ["aud.icc.principal.l", "aud.mgb.ventral.l", "aud.a1.l4.l"] {
        let cells = names(frag, stage);
        if cells.is_empty() {
            continue;
        }
        let mut best = Vec::new();
        let mut rows = Vec::new();
        for &hz in &tones {
            sim.run_quiet(200.0);
            sim.reset();
            sim.run_sound(
                400.0,
                &mut bin,
                &Sound::Tone {
                    hz,
                    pa: db_to_pa(65.0),
                },
            );
            let r = sim.rates(&cells);
            let b = argmax(&r);
            best.push(attr(frag, &cells[b], "band"));
            rows.push(json!({"tone_hz": hz, "best_band": best.last(), "peak_hz": r[b], "mean_hz": mean(&r)}));
        }
        let rho = spearman(&tones, &best);
        println!("  {stage:<24} best band per tone {best:?}  Spearman rho {rho:.2}");
        out.insert(
            stage.trim_end_matches(".l").into(),
            json!({"rows": rows, "spearman": rho}),
        );
    }
    Value::Object(out)
}

fn space_map(sim: &mut Sim, frag: &Fragment, body: &BodySpec) -> Value {
    let mut bin = Binaural::new(head_mics(body), 0.06);
    let azs = [-90.0, -60.0, -30.0, 0.0, 30.0, 60.0, 90.0];
    let cells = names(frag, "aud.ic.space.");
    let mso: Vec<usize> = frag
        .sensors
        .iter()
        .enumerate()
        .filter(|(_, s)| s.label.contains(".mso."))
        .map(|(i, _)| i)
        .collect();
    let lso: Vec<usize> = frag
        .sensors
        .iter()
        .enumerate()
        .filter(|(_, s)| s.label.contains(".lso."))
        .map(|(i, _)| i)
        .collect();
    let mut table = Vec::new();
    let mut lso_lr = Vec::new();
    for &az in &azs {
        bin.set_az(az);
        sim.run_quiet(150.0);
        sim.reset();
        sim.run_sound(400.0, &mut bin, &noise(65.0, 200.0, 6000.0, 7));
        table.push(sim.rates(&cells));
        let side = |idx: &[usize], s: &str| {
            mean(
                &idx.iter()
                    .filter(|&&i| frag.sensors[i].spec["side"] == s)
                    .map(|&i| sim.sensor_rate(i))
                    .collect::<Vec<_>>(),
            )
        };
        lso_lr.push(
            json!({"az": az, "lso_left_hz": side(&lso, "left"), "lso_right_hz": side(&lso, "right"),
                           "mso_left_hz": side(&mso, "left"), "mso_right_hz": side(&mso, "right")}),
        );
    }
    let mut pref = Vec::new();
    let mut designed = Vec::new();
    let mut rows = Vec::new();
    for (k, c) in cells.iter().enumerate() {
        let r: Vec<f64> = table.iter().map(|row| row[k]).collect();
        let b = argmax(&r);
        // rate-weighted azimuth centroid
        let tot: f64 = r.iter().sum();
        let cen = if tot > 0.0 {
            azs.iter().zip(&r).map(|(a, x)| a * x).sum::<f64>() / tot
        } else {
            f64::NAN
        };
        let d = attr(frag, c, "az_deg");
        if tot > 0.0 {
            pref.push(cen);
            designed.push(d);
        }
        rows.push(
            json!({"cell": c, "designed_az": d, "best_az": azs[b], "centroid_az": cen, "rates": r}),
        );
    }
    let rho = pearson(&designed, &pref);
    let left = names(frag, "aud.ic.space.r");
    let right = names(frag, "aud.ic.space.l");
    let lat: Vec<f64> = table
        .iter()
        .map(|row| {
            let m = |ns: &[String]| {
                mean(
                    &ns.iter()
                        .map(|n| row[cells.iter().position(|c| c == n).unwrap()])
                        .collect::<Vec<_>>(),
                )
            };
            (m(&left) - m(&right)) / (m(&left) + m(&right)).max(1e-9)
        })
        .collect();
    println!(
        "  space cells responding {} / {}; designed vs centroid azimuth r = {rho:.2}",
        pref.len(),
        cells.len()
    );
    println!(
        "  right-IC (left-space) minus left-IC index by source az {azs:?}: {:?}",
        lat.iter().map(|x| format!("{x:.2}")).collect::<Vec<_>>()
    );
    json!({"azimuths": azs, "cells": rows, "designed_vs_centroid_r": rho, "hemifield_index": lat, "brainstem": lso_lr})
}

/// Dichotic tuning of the brainstem cells themselves: ITD alone (no level
/// difference) for the MSO, ILD alone (no time difference) for the LSO.
fn dichotic(sim: &mut Sim, frag: &Fragment, body: &BodySpec) -> Value {
    let mics = head_mics(body);
    let ears: Vec<String> = {
        let mut e: Vec<(String, f64)> = body
            .mics
            .iter()
            .filter(|m| m.role == framework::MicRole::Ear)
            .map(|m| (m.name.clone(), m.mount_m[1]))
            .collect();
        e.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
        e.into_iter().map(|x| x.0).collect()
    };
    let others: Vec<String> = mics
        .iter()
        .map(|m| m.0.clone())
        .filter(|m| !ears.contains(m))
        .collect();
    let src = noise(65.0, 150.0, 1500.0, 23);
    let hi = noise(65.0, 2000.0, 6000.0, 29);
    let pick = |key: &str| -> Vec<usize> {
        frag.sensors
            .iter()
            .enumerate()
            .filter(|(_, x)| x.label.contains(key))
            .map(|(i, _)| i)
            .collect()
    };
    let mso = pick(".mso.");
    let lso = pick(".lso.");
    let run = |sim: &mut Sim, s: &Sound, itd: f64, gain_l: f64, gain_r: f64| {
        sim.run_quiet(100.0);
        sim.reset();
        for _ in 0..200 {
            let mut pcm = std::mem::take(&mut sim.pcm);
            for (k, name) in ears.iter().enumerate() {
                let (d, g) = if k == 0 {
                    (-itd / 2.0, gain_l)
                } else {
                    (itd / 2.0, gain_r)
                };
                let b = pcm.entry(name.clone()).or_default();
                b.clear();
                for i in 0..SPF {
                    b.push((g * s.at(sim.t + i as f64 / FS - d)) as f32);
                }
            }
            for name in &others {
                let b = pcm.entry(name.clone()).or_default();
                b.clear();
                b.resize(SPF, 0.0);
            }
            sim.pcm = pcm;
            sim.frame(true);
        }
    };
    // ITD sweep (left ear leading = positive)
    let itds: Vec<f64> = (-6..=6).map(|k| k as f64 * 100e-6).collect();
    let mut tab = vec![Vec::new(); mso.len()];
    for &itd in &itds {
        run(sim, &src, itd, 1.0, 1.0);
        for (j, &i) in mso.iter().enumerate() {
            tab[j].push(sim.sensor_rate(i));
        }
    }
    let (mut des, mut meas) = (Vec::new(), Vec::new());
    for (j, &i) in mso.iter().enumerate() {
        let d = frag.sensors[i].spec["best_itd_us"]
            .as_f64()
            .unwrap_or(f64::NAN);
        let r = &tab[j];
        let tot: f64 = r.iter().sum();
        if tot > 0.0 && d.is_finite() {
            des.push(d);
            meas.push(itds.iter().zip(r).map(|(a, x)| a * 1e6 * x).sum::<f64>() / tot);
        }
    }
    let r_itd = pearson(&des, &meas);
    // ILD sweep at high frequency (left louder = positive dB)
    let ilds = [-20.0, -10.0, -5.0, 0.0, 5.0, 10.0, 20.0];
    let mut lrows = Vec::new();
    for &ild in &ilds {
        let g = 10f64.powf(ild / 40.0);
        run(sim, &hi, 0.0, g, 1.0 / g);
        let side = |s: &str| {
            mean(
                &lso.iter()
                    .filter(|&&i| {
                        frag.sensors[i].spec["side"] == s
                            && frag.sensors[i].spec["cf_hz"].as_f64().unwrap_or(0.0) >= 2000.0
                    })
                    .map(|&i| sim.sensor_rate(i))
                    .collect::<Vec<_>>(),
            )
        };
        lrows.push(
            json!({"ild_db": ild, "lso_left_hz": side("left"), "lso_right_hz": side("right")}),
        );
    }
    println!(
        "  MSO: {} cells; designed vs measured (rate-weighted) best ITD r = {r_itd:.2}",
        des.len()
    );
    println!(
        "  LSO (CF >= 2 kHz) mean rate L/R by ILD (left louder +): {}",
        lrows
            .iter()
            .map(|x| format!(
                "{:+.0} dB {:.0}/{:.0}",
                x["ild_db"].as_f64().unwrap(),
                x["lso_left_hz"].as_f64().unwrap(),
                x["lso_right_hz"].as_f64().unwrap()
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
    json!({"itd_us": itds.iter().map(|x| x * 1e6).collect::<Vec<_>>(), "mso_designed_best_itd_us": des, "mso_measured_best_itd_us": meas, "mso_r": r_itd, "lso_ild": lrows})
}

/// Spontaneous activity: mean rate per stage in silence, clean air, no echoes.
fn rest(sim: &mut Sim, frag: &Fragment) -> Value {
    sim.run_quiet(400.0);
    sim.reset();
    sim.run_quiet(2000.0);
    let mut out = serde_json::Map::new();
    let mut stages: Vec<String> = frag.stage_counts().keys().cloned().collect();
    stages.sort();
    let mut line = Vec::new();
    for st in stages {
        let cells = names(frag, &format!("{st}."));
        let rs = sim.rates(&cells);
        let m = mean(&rs);
        let max = rs.iter().copied().fold(0.0f64, f64::max);
        let active = rs.iter().filter(|&&r| r > 1.0).count() as f64 / rs.len().max(1) as f64;
        line.push(format!("{st} {m:.1}"));
        out.insert(format!("{st}.max_active"), json!([max, active]));
        out.insert(st, json!(m));
    }
    let sens = mean(
        &(0..frag.sensors.len())
            .map(|i| sim.sensor_rate(i))
            .collect::<Vec<_>>(),
    );
    println!(
        "  rest rates (Hz, graded: release): {}; sensor events {sens:.1}/s",
        line.join(", ")
    );
    // measured synaptic drive per post stage (mV/ms, linear E/I summation at
    // the runtime's step-sum), excitatory and inhibitory, from the measured
    // presynaptic rates (graded: release x 20 Hz)
    let k = aarnn_pathways::fragment::KERNEL_EXC;
    let stage = |n: &str| {
        n.rsplit_once('.')
            .map(|x| x.0.to_string())
            .unwrap_or_default()
    };
    let pre_hz = |sim: &Sim, n: &str| {
        let j = sim.index[n];
        if sim.graded[j] {
            sim.rate(n) * aarnn_pathways::fragment::RELEASE_HZ
        } else {
            sim.rate(n)
        }
    };
    let mut drive: std::collections::BTreeMap<String, (f64, f64)> = Default::default();
    for (pre, post, w) in frag.syn_edges() {
        let d = w * pre_hz(sim, pre) / 1000.0 * k;
        let e = drive.entry(stage(post)).or_default();
        if w >= 0.0 { e.0 += d } else { e.1 += d }
    }
    let idx: HashMap<&str, usize> = frag
        .sensors
        .iter()
        .enumerate()
        .map(|(i, x)| (x.label.as_str(), i))
        .collect();
    for (pre, post, w) in frag.sense_edges() {
        let d = w * sim.sensor_rate(idx[pre]) / 1000.0 * k;
        let e = drive.entry(stage(post)).or_default();
        if w >= 0.0 { e.0 += d } else { e.1 += d }
    }
    let counts = frag.stage_counts();
    let mut dl = Vec::new();
    for (st, (e, i)) in &drive {
        let n = counts.get(st).copied().unwrap_or(1).max(1) as f64;
        dl.push(format!("{st} E {:.1} I {:.1}", e / n, i / n));
        out.insert(format!("{st}.drive_mv_per_ms"), json!([e / n, i / n]));
    }
    println!("  mean drive per cell at rest (mV/ms): {}", dl.join(", "));
    out.insert("sensor_events_hz".into(), json!(sens));
    Value::Object(out)
}

/// Closed loop: sound from a world azimuth; the head servo follows HeadYaw.
fn orient(sim: &mut Sim, body: &BodySpec, frag: &Fragment, sonar_obj: bool) -> Value {
    let joints: Vec<[f64; 2]> = body
        .gaze_outputs
        .iter()
        .map(|j| joint_range_deg(j))
        .collect();
    let trials: Vec<(&str, Option<f64>)> = if sonar_obj {
        vec![
            ("echo_object_left_30", Some(30.0)),
            ("echo_object_right_30", Some(-30.0)),
            ("no_object", None),
        ]
    } else {
        vec![
            ("noise_left_50", Some(50.0)),
            ("noise_right_50", Some(-50.0)),
            ("noise_left_80", Some(80.0)),
            ("noise_right_30", Some(-30.0)),
            ("silence", None),
        ]
    };
    let head = SonarHead::nao();
    let rays = beam_rays(head.emitter_axis, 45f64.to_radians(), 6, 16);
    let rays_r = beam_rays(
        [
            head.emitter_axis[0],
            -head.emitter_axis[1],
            head.emitter_axis[2],
        ],
        45f64.to_radians(),
        6,
        16,
    );
    let all_rays: Vec<[f64; 3]> = rays.iter().chain(&rays_r).copied().collect();
    let mut out = Vec::new();
    let _ = frag;
    for (name, az) in trials {
        let (mut yaw, mut pitch) = (0.0f64, 0.0f64);
        let mut bin = Binaural::new(head_mics(body), 0.06);
        sim.run_quiet(400.0);
        let mut trace = Vec::new();
        let frames = 1500;
        let mut first_move = None;
        let src = noise(65.0, 200.0, 6000.0, 11);
        let obstacles: Vec<Obstacle> = az
            .map(|a: f64| {
                vec![Obstacle::Post(
                    [0.6 * a.to_radians().cos(), 0.6 * a.to_radians().sin()],
                    0.06,
                )]
            })
            .unwrap_or_default();
        let ping_every = (head.period_s / FRAME_S).round() as usize;
        for i in 0..frames {
            let t = i as f64 * FRAME_S;
            let on = t >= 0.2;
            let outs = if sonar_obj {
                if i % ping_every == 0 {
                    let hits = sonar_hits(&head, &all_rays, [0.0, 0.0], 0.0, &obstacles);
                    let e = echoes(&head, &hits, &all_rays);
                    let envs: Vec<Vec<f64>> = e
                        .iter()
                        .map(|x| envelope(&head, x, sim.rig.sonar_dt_s()))
                        .collect();
                    sim.rig.ping(&envs);
                }
                sim.frame(false)
            } else {
                match az {
                    Some(a) if on => {
                        bin.set_az(a - yaw);
                        let mut pcm = std::mem::take(&mut sim.pcm);
                        bin.render(&src, sim.t, &mut pcm);
                        sim.pcm = pcm;
                        sim.frame(true)
                    }
                    _ => sim.frame(false),
                }
            };
            let target: Vec<f64> = outs
                .iter()
                .zip(&joints)
                .map(|(r, [lo, hi])| lo + r * (hi - lo))
                .collect();
            let step = |a: &mut f64, tgt: f64| {
                let v = ((tgt - *a) / 0.05).clamp(-300.0, 300.0);
                *a += v * FRAME_S;
            };
            if !target.is_empty() {
                step(&mut yaw, target[0]);
            }
            if target.len() > 1 {
                step(&mut pitch, target[1]);
            }
            if first_move.is_none() && on && yaw.abs() > 2.0 {
                first_move = Some((t - 0.2) * 1000.0);
            }
            if i % 50 == 0 {
                trace.push(json!({"t_ms": t * 1000.0, "yaw_deg": yaw, "pitch_deg": pitch}));
            }
        }
        let toward = az.map(|a| a.signum() == yaw.signum() && yaw.abs() > 2.0);
        let err = az.map(|a| a - yaw);
        println!(
            "  {name:<22} final yaw {yaw:>6.1} deg; source-to-head-axis {} -> {} deg; turned toward: {}; latency {}",
            az.map_or("-".into(), |x| format!("{x:.0}")),
            err.map_or("-".into(), |x| format!("{x:.1}")),
            toward.map_or("-".into(), |x| x.to_string()),
            first_move.map_or("-".into(), |x| format!("{x:.0} ms"))
        );
        out.push(json!({"trial": name, "source_az": az, "final_yaw_deg": yaw, "final_error_deg": err, "turned_toward": toward, "latency_ms": first_move, "trace": trace}));
    }
    json!(out)
}

/// Sonar range map and echo azimuth (body fixed).
fn sonar_map(
    sim: &mut Sim,
    frag: &Fragment,
    head: SonarHead,
    range_prefix: &str,
    space_prefix: &str,
) -> Value {
    let rays_l = beam_rays(head.emitter_axis, 45f64.to_radians(), 6, 16);
    let rays: Vec<[f64; 3]> = if head.emitter_axis[1].abs() > 0.05 {
        rays_l
            .iter()
            .copied()
            .chain(beam_rays(
                [
                    head.emitter_axis[0],
                    -head.emitter_axis[1],
                    head.emitter_axis[2],
                ],
                45f64.to_radians(),
                6,
                16,
            ))
            .collect()
    } else {
        rays_l
    };
    let cells = names(frag, range_prefix);
    let ping_every = (head.period_s / FRAME_S).round() as usize;
    let run = |sim: &mut Sim, obs: &[Obstacle], pings: usize| {
        sim.reset();
        for i in 0..pings * ping_every {
            if i % ping_every == 0 {
                let hits = sonar_hits(&head, &rays, [0.0, 0.0], 0.0, obs);
                let e = echoes(&head, &hits, &rays);
                let envs: Vec<Vec<f64>> = e
                    .iter()
                    .map(|x| envelope(&head, x, sim.rig.sonar_dt_s()))
                    .collect();
                sim.rig.ping(&envs);
            }
            sim.frame(false);
        }
    };
    // objects within the head's working range; post centre beyond the
    // emitter by range + radius
    let ranges: Vec<f64> = if head.min_range_m >= 0.2 {
        vec![0.3, 0.5, 0.8, 1.2, 1.8, 2.4]
    } else {
        vec![0.1, 0.2, 0.4, 0.8, 1.5, 3.0]
    };
    let ex = head.emitter_pos[0];
    let az_test: f64 = if head.min_range_m >= 0.2 { 35.0 } else { 10.0 };
    let mut rows = Vec::new();
    let (mut coded, mut truth) = (Vec::new(), Vec::new());
    for &r in &ranges {
        run(sim, &[Obstacle::Post([r + ex + 0.05, 0.0], 0.05)], 1);
        run(sim, &[Obstacle::Post([r + ex + 0.05, 0.0], 0.05)], 12);
        let v = sim.rates(&cells);
        let tot: f64 = v.iter().sum();
        let best = if tot > 0.0 {
            // rate-weighted log-range centroid
            (cells
                .iter()
                .zip(&v)
                .map(|(c, x)| attr(frag, c, "best_range_m").ln() * x)
                .sum::<f64>()
                / tot)
                .exp()
        } else {
            f64::NAN
        };
        if best.is_finite() {
            coded.push(best.ln());
            truth.push(r.ln());
        }
        rows.push(json!({"range_m": r, "coded_range_m": best, "rates": v}));
        println!("  object at {r:.2} m: coded range {best:.2} m");
    }
    let rho = pearson(&truth, &coded);
    let space = names(frag, space_prefix);
    let mut az_rows = Vec::new();
    for &az in &[az_test, 0.0, -az_test] {
        let p = [
            ex + 0.55 * az.to_radians().cos(),
            0.55 * az.to_radians().sin(),
        ];
        run(sim, &[Obstacle::Post(p, 0.05)], 12);
        let v = sim.rates(&space);
        println!(
            "  object at az {az:+.0}: {}",
            space
                .iter()
                .zip(&v)
                .map(|(n, x)| format!("{n} {x:.1} Hz"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        az_rows.push(json!({"az": az, "cells": space, "rates": v}));
    }
    json!({"range": rows, "log_range_r": rho, "azimuth": az_rows})
}

fn smell_maps(
    sim: &mut Sim,
    frag: &Fragment,
    prefix: &str,
    odours: &[&str],
    devices: usize,
) -> Value {
    let cells = names(frag, prefix);
    let mut maps = Vec::new();
    let present = |sim: &mut Sim, name: &str, c: f64, ms: f64| {
        let mut air = empty_mix();
        if let Some(i) = odorant_index(name) {
            air[i] = c;
        }
        sim.air = vec![air; devices];
        sim.reset();
        for _ in 0..(ms / 2.0) as usize {
            sim.frame(false);
        }
        sim.air = vec![empty_mix(); devices];
        let r = sim.rates(&cells);
        for _ in 0..400 {
            sim.frame(false);
        }
        r
    };
    sim.air = vec![empty_mix(); devices];
    sim.reset();
    for _ in 0..500 {
        sim.frame(false);
    }
    let base = sim.rates(&cells);
    for o in odours {
        let r = present(sim, o, 0.1, 1000.0);
        let d: Vec<f64> = r.iter().zip(&base).map(|(a, b)| a - b).collect();
        maps.push(d);
    }
    let mut corr = Vec::new();
    let mut offdiag = Vec::new();
    for i in 0..maps.len() {
        let mut row = Vec::new();
        for j in 0..maps.len() {
            let c = pearson(&maps[i], &maps[j]);
            row.push(c);
            if i < j {
                offdiag.push(c);
            }
        }
        corr.push(row);
    }
    let active = |m: &Vec<f64>| m.iter().filter(|&&x| x > 5.0).count();
    println!(
        "  {prefix} odour maps: active cells per odour {:?}; mean off-diagonal map correlation {:.2}",
        maps.iter().map(active).collect::<Vec<_>>(),
        mean(&offdiag)
    );
    // concentration recruitment
    let mut conc = Vec::new();
    for &c in &[0.003, 0.01, 0.03, 0.1, 0.3] {
        let r = present(sim, odours[0], c, 800.0);
        let n = r.iter().zip(&base).filter(|(a, b)| *a - *b > 5.0).count();
        conc.push(json!({"conc": c, "active": n, "mean_hz": mean(&r)}));
    }
    println!(
        "  {} concentration -> active {prefix} cells: {:?}",
        odours[0],
        conc.iter()
            .map(|x| x["active"].as_u64().unwrap())
            .collect::<Vec<_>>()
    );
    json!({"odours": odours, "base": base, "maps": maps, "correlation": corr, "mean_offdiag_corr": mean(&offdiag), "concentration": conc})
}

fn odour_gradient(sim: &mut Sim, frag: &Fragment, prefix: &str, devices: usize) -> Value {
    let cells = names(frag, prefix);
    let field = OdourField {
        sources: vec![OdourSource::ripe_fruit([0.0, 0.0, 0.0])],
        ..Default::default()
    };
    let mut rows = Vec::new();
    for &d in &[2.0, 1.0, 0.5, 0.25] {
        sim.reset();
        for _ in 0..600 {
            let a = field.sample([d, 0.0, 0.0], sim.t);
            sim.air = vec![a; devices];
            sim.frame(false);
        }
        let m = mean(&sim.rates(&cells));
        println!("  {prefix} mean rate at {d:.2} m from ripe fruit: {m:.2} Hz");
        rows.push(json!({"distance_m": d, "mean_hz": m}));
        sim.air = vec![empty_mix(); devices];
        for _ in 0..400 {
            sim.frame(false);
        }
    }
    json!(rows)
}

/// Odour-reward conditioning (open loop): odour A paired with reward,
/// odour B unpaired; responses of `prefix` cells before and after.
fn conditioning(
    sim: &mut Sim,
    frag: &Fragment,
    prefix: &str,
    a: &str,
    b: &str,
    devices: usize,
    trials: usize,
    explicitly_unpaired: bool,
) -> Value {
    let cells = names(frag, prefix);
    let test = |sim: &mut Sim, name: &str| {
        let mut air = empty_mix();
        air[odorant_index(name).unwrap()] = 0.1;
        sim.air = vec![air; devices];
        sim.reset();
        for _ in 0..500 {
            sim.frame(false);
        }
        let r = mean(&sim.rates(&cells));
        sim.air = vec![empty_mix(); devices];
        for _ in 0..500 {
            sim.frame(false);
        }
        r
    };
    let pre = (test(sim, a), test(sim, b));
    for _ in 0..trials {
        for (name, reward) in [(a, true), (b, false)] {
            let mut air = empty_mix();
            air[odorant_index(name).unwrap()] = 0.1;
            sim.air = vec![air; devices];
            // paired: reward in the second half of odour A; explicitly
            // unpaired control: the same reward, in the odour-free interval
            // 1 s after odour A (no odour-reward contingency)
            for i in 0..500 {
                sim.rig
                    .set_reward(reward && !explicitly_unpaired && i >= 250);
                sim.frame(false);
            }
            sim.rig.set_reward(false);
            sim.air = vec![empty_mix(); devices];
            for i in 0..750 {
                sim.rig
                    .set_reward(reward && explicitly_unpaired && (500..750).contains(&i));
                sim.frame(false);
            }
            sim.rig.set_reward(false);
        }
    }
    let post = (test(sim, a), test(sim, b));
    println!(
        "  {prefix}: CS+ {a} {:.2} -> {:.2} Hz; CS- {b} {:.2} -> {:.2} Hz",
        pre.0, post.0, pre.1, post.1
    );
    json!({"cs_plus": a, "cs_minus": b, "explicitly_unpaired": explicitly_unpaired,
           "pre": [pre.0, pre.1], "post": [post.0, post.1]})
}

// ------------------------------------------------------------------ hexapod tests

fn tympanal(sim: &mut Sim, frag: &Fragment, body: &BodySpec) -> Value {
    let mics = head_mics(body);
    let mut rows = Vec::new();
    let song = Sound::Song {
        carrier: 4700.0,
        pa: db_to_pa(75.0),
        syllable_s: 0.02,
        period_s: 0.04,
    };
    for &az in &[60.0f64, 0.0, -60.0] {
        let mut bin = Binaural::new(mics.clone(), 0.02);
        bin.set_az(az);
        sim.run_quiet(200.0);
        sim.reset();
        sim.run_sound(800.0, &mut bin, &song);
        let g = |n: &str| sim.rate(n);
        let row = json!({"az": az, "AN1_l": g("aud.tg.AN1.l"), "AN1_r": g("aud.tg.AN1.r"), "ON1_l": g("aud.tg.ON1.l"), "ON1_r": g("aud.tg.ON1.r"),
                         "LN4_l": g("aud.brain.LN4.l"), "LN4_r": g("aud.brain.LN4.r"), "DNa02_l": g("loco.dn.DNa02.l"), "DNa02_r": g("loco.dn.DNa02.r")});
        println!(
            "  song from {az:+.0} deg: AN1 L/R {:.0}/{:.0} Hz, ON1 {:.0}/{:.0}, LN4 {:.0}/{:.0}, DNa02 {:.0}/{:.0}",
            row["AN1_l"].as_f64().unwrap(),
            row["AN1_r"].as_f64().unwrap(),
            row["ON1_l"].as_f64().unwrap(),
            row["ON1_r"].as_f64().unwrap(),
            row["LN4_l"].as_f64().unwrap(),
            row["LN4_r"].as_f64().unwrap(),
            row["DNa02_l"].as_f64().unwrap(),
            row["DNa02_r"].as_f64().unwrap()
        );
        rows.push(row);
    }
    let _ = frag;
    json!(rows)
}

fn jo_test(sim: &mut Sim, frag: &Fragment, body: &BodySpec) -> Value {
    let mics = head_mics(body);
    let mut rows = Vec::new();
    // a wing-beat-like 200 Hz source 3 cm from one antenna
    for &(name, y) in &[("left", 0.065f64), ("right", -0.065)] {
        let pos = [0.2, y, 0.07];
        let src = Sound::Tone {
            hz: 200.0,
            pa: db_to_pa(80.0),
        };
        sim.run_quiet(200.0);
        sim.reset();
        for _ in 0..400 {
            let mut pcm = std::mem::take(&mut sim.pcm);
            render_point(&src, pos, &mics, 0.03, sim.t, &mut pcm);
            sim.pcm = pcm;
            sim.frame(true);
        }
        let zone = |side: &str, z: &str| {
            mean(
                &frag
                    .sensors
                    .iter()
                    .enumerate()
                    .filter(|(_, s)| s.label.starts_with(&format!("hex_antenna_{side}.jo_{z}")))
                    .map(|(i, _)| sim.sensor_rate(i))
                    .collect::<Vec<_>>(),
            )
        };
        let b1 = |s: &str| mean(&sim.rates(&names(frag, &format!("aud.ammc.B1.{s}"))));
        let row = json!({"source": name, "JO_A_l": zone("l", "a"), "JO_A_r": zone("r", "a"), "JO_B_l": zone("l", "b"), "JO_B_r": zone("r", "b"),
                         "B1_l": b1("l"), "B1_r": b1("r"), "WED_l": sim.rate("aud.wed.WED.l"), "WED_r": sim.rate("aud.wed.WED.r")});
        println!(
            "  200 Hz near {name} antenna: JO-A L/R {:.0}/{:.0} Hz, JO-B {:.0}/{:.0}, B1 {:.0}/{:.0}, WED {:.0}/{:.0}",
            row["JO_A_l"].as_f64().unwrap(),
            row["JO_A_r"].as_f64().unwrap(),
            row["JO_B_l"].as_f64().unwrap(),
            row["JO_B_r"].as_f64().unwrap(),
            row["B1_l"].as_f64().unwrap(),
            row["B1_r"].as_f64().unwrap(),
            row["WED_l"].as_f64().unwrap(),
            row["WED_r"].as_f64().unwrap()
        );
        rows.push(row);
    }
    json!(rows)
}

fn kc_sparseness(sim: &mut Sim, frag: &Fragment, odours: &[&str]) -> Value {
    let kcs = names(frag, "olf.mb.KC.");
    let mut rows = Vec::new();
    for o in odours {
        let mut air = empty_mix();
        air[odorant_index(o).unwrap()] = 0.1;
        sim.air = vec![air; 2];
        sim.reset();
        for _ in 0..500 {
            sim.frame(false);
        }
        let r = sim.rates(&kcs);
        let frac = r.iter().filter(|&&x| x > 2.0).count() as f64 / kcs.len() as f64;
        rows.push(json!({"odour": o, "kc_active_fraction": frac}));
        sim.air = vec![empty_mix(); 2];
        for _ in 0..400 {
            sim.frame(false);
        }
    }
    println!(
        "  KC active fraction per odour: {:?}",
        rows.iter()
            .map(|r| format!("{:.2}", r["kc_active_fraction"].as_f64().unwrap()))
            .collect::<Vec<_>>()
    );
    json!(rows)
}

struct Hexapod {
    pos: [f64; 2],
    yaw: f64,
    ou: f64,
    rng: u64,
}

impl Hexapod {
    fn rand(&mut self) -> f64 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng % 1_000_000) as f64 / 1e6
    }
    fn gauss(&mut self) -> f64 {
        let (u1, u2) = (self.rand().max(1e-9), self.rand());
        (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
    }
    /// Leg-network stand-in: forward walking by default (spontaneous
    /// walking bouts), speed and turning from the descending outputs, plus
    /// spontaneous turning noise (Ornstein-Uhlenbeck).
    fn step(&mut self, out: &HashMap<String, f64>, dt: f64, obs: &[Obstacle]) {
        let g = |k: &str| out.get(k).copied().unwrap_or(0.0);
        let v = (0.06 + 0.1 * g("approach") - 0.25 * g("backup")).clamp(-0.08, 0.16);
        self.ou += -self.ou * dt / 1.0 + 0.8 * (2.0 * dt).sqrt() * self.gauss();
        let w = 3.0 * (g("steer.left") - g("steer.right")) + self.ou;
        self.yaw += w * dt;
        let np = [
            self.pos[0] + v * dt * self.yaw.cos(),
            self.pos[1] + v * dt * self.yaw.sin(),
        ];
        // bodies cannot pass through obstacles
        if clearance(np, obs) > 0.1 {
            self.pos = np;
        }
    }
}

fn outputs_map(labels: &[String], acts: &[f64]) -> HashMap<String, f64> {
    labels.iter().cloned().zip(acts.iter().copied()).collect()
}

/// Closed loop: find food by odour over trials.
fn odour_learning(
    sim: &mut Sim,
    body: &BodySpec,
    labels: &[String],
    trials: usize,
    timeout_s: f64,
    seed: u64,
) -> Value {
    let mounts = body.olfactory.as_ref().unwrap().mount_m.clone();
    let half = 0.8;
    let obs = room(half);
    let mut bot = Hexapod {
        pos: [0.0, 0.0],
        yaw: 0.0,
        ou: 0.0,
        rng: seed | 1,
    };
    let mut rows = Vec::new();
    for trial in 0..trials {
        let fx = -0.45 + 0.9 * bot.rand();
        let fy = -0.45 + 0.9 * bot.rand();
        let field = OdourField {
            sources: vec![OdourSource::ripe_fruit([fx, fy, 0.05])],
            wind: [0.0; 3],
            ..Default::default()
        };
        // start ~0.6-0.7 m away, random heading
        let a = 2.0 * PI * bot.rand();
        bot.pos = [
            (fx + 0.65 * a.cos()).clamp(-0.65, 0.65),
            (fy + 0.65 * a.sin()).clamp(-0.65, 0.65),
        ];
        bot.yaw = 2.0 * PI * bot.rand();
        let mut acts = vec![0.0; labels.len()];
        let mut t = 0.0;
        let mut found = None;
        let mut path = 0.0;
        while t < timeout_s {
            let air: Vec<Vec<f64>> = mounts
                .iter()
                .map(|m| {
                    let w = rot(bot.yaw, *m);
                    field.sample([bot.pos[0] + w[0], bot.pos[1] + w[1], w[2]], sim.t)
                })
                .collect();
            sim.air = air;
            let p0 = bot.pos;
            bot.step(&outputs_map(labels, &acts), FRAME_S, &obs);
            path += ((bot.pos[0] - p0[0]).powi(2) + (bot.pos[1] - p0[1]).powi(2)).sqrt();
            acts = sim.frame(false);
            t += FRAME_S;
            let head = rot(bot.yaw, [0.2, 0.0, 0.0]);
            let d =
                ((bot.pos[0] + head[0] - fx).powi(2) + (bot.pos[1] + head[1] - fy).powi(2)).sqrt();
            if d < 0.08 {
                found = Some(t);
                break;
            }
        }
        // feeding: energy gain for 1 s while at the food
        if found.is_some() {
            sim.rig.set_reward(true);
            for _ in 0..500 {
                sim.frame(false);
            }
            sim.rig.set_reward(false);
        }
        sim.air = vec![empty_mix(); mounts.len()];
        for _ in 0..500 {
            sim.frame(false);
        }
        println!(
            "    trial {trial:>2}: {}",
            found.map_or(format!("timeout ({timeout_s:.0} s)"), |x| format!(
                "food at {x:.1} s"
            ))
        );
        rows.push(json!({"trial": trial, "found_s": found, "path_m": path, "food": [fx, fy]}));
    }
    json!(rows)
}

/// Closed loop: walk in a room with posts; count contacts.
fn sonar_avoid(sim: &mut Sim, labels: &[String], seconds: f64, seed: u64) -> Value {
    let head = SonarHead::hexapod();
    let rays = beam_rays(head.emitter_axis, 40f64.to_radians(), 6, 16);
    let mut obs = room(0.75);
    obs.push(Obstacle::Post([0.3, 0.25], 0.08));
    obs.push(Obstacle::Post([-0.3, -0.2], 0.08));
    obs.push(Obstacle::Post([0.0, -0.45], 0.08));
    let mut bot = Hexapod {
        pos: [-0.4, 0.4],
        yaw: -0.3,
        ou: 0.0,
        rng: seed | 1,
    };
    let ping_every = (head.period_s / FRAME_S).round() as usize;
    let mut acts = vec![0.0; labels.len()];
    let (mut contact_frames, mut contacts, mut in_contact) = (0usize, 0usize, false);
    let mut min_clear = f64::INFINITY;
    let n = (seconds / FRAME_S) as usize;
    let mut track = Vec::new();
    let mut act_sum = vec![0.0; labels.len()];
    sim.reset();
    for i in 0..n {
        if i % ping_every == 0 {
            let hits = sonar_hits(&head, &rays, bot.pos, bot.yaw, &obs);
            let e = echoes(&head, &hits, &rays);
            let envs: Vec<Vec<f64>> = e
                .iter()
                .map(|x| envelope(&head, x, sim.rig.sonar_dt_s()))
                .collect();
            sim.rig.ping(&envs);
        }
        bot.step(&outputs_map(labels, &acts), FRAME_S, &obs);
        acts = sim.frame(false);
        for (s, a) in act_sum.iter_mut().zip(&acts) {
            *s += a / n as f64;
        }
        let nose = rot(bot.yaw, [0.2, 0.0, 0.0]);
        let c = clearance([bot.pos[0] + nose[0], bot.pos[1] + nose[1]], &obs)
            .min(clearance(bot.pos, &obs) - 0.1);
        min_clear = min_clear.min(c);
        let touching = c < 0.02;
        if touching {
            contact_frames += 1;
            if !in_contact {
                contacts += 1;
            }
        }
        in_contact = touching;
        if i % 250 == 0 {
            track.push([bot.pos[0], bot.pos[1], bot.yaw]);
        }
    }
    let frac = contact_frames as f64 / n as f64;
    println!(
        "    {seconds:.0} s: {contacts} contacts, {:.1} % of time touching",
        100.0 * frac
    );
    // chain diagnostics: mean rates over the run and mean output activation
    let stage = |p: &str| {
        let cells: Vec<String> = sim
            .index
            .keys()
            .filter(|k| k.starts_with(p))
            .cloned()
            .collect();
        mean(&sim.rates(&cells))
    };
    let chain: serde_json::Map<String, Value> = [
        "sonar.graft.range.",
        "sonar.graft.lal_avoid.l",
        "sonar.graft.lal_avoid.r",
        "loco.dn.DNa02.l",
        "loco.dn.DNa02.r",
        "loco.dn.MDN.",
        "loco.dn.DNp09.",
    ]
    .iter()
    .map(|p| (p.to_string(), json!(stage(p))))
    .collect();
    let outs: serde_json::Map<String, Value> = labels
        .iter()
        .cloned()
        .zip(act_sum.iter().map(|a| json!(a)))
        .collect();
    println!("    chain rates {chain:?}; mean outputs {outs:?}");
    json!({"seconds": seconds, "contacts": contacts, "touch_fraction": frac, "min_clearance_m": min_clear,
           "track": track, "chain_hz": chain, "mean_outputs": outs})
}

/// Diagnostic: one RS target cell, an excitatory and an inhibitory sensor
/// (Bernoulli events), swept over inhibitory rate and strength; also pulsed
/// inhibition alone (rebound). Reports the target's rate and its v / u range.
fn diag_inhibition(
    tpl: &Value,
    out: &std::path::Path,
    inh_reversal: Option<f64>,
    layer_depth: Option<u8>,
) -> Result<Value, String> {
    use aarnn_pathways::fragment::{exact, spiking, w_drive_hz};
    let mut rows = Vec::new();
    for &(e_mv, i_mv, i_hz, pulsed) in &[
        (6.0f64, 0.0f64, 0.0f64, false),
        (6.0, 2.0, 100.0, false),
        (6.0, 6.0, 100.0, false),
        (6.0, 12.0, 100.0, false),
        (6.0, 24.0, 100.0, false),
        (6.0, 12.0, 300.0, false),
        (0.0, 12.0, 100.0, false),
        (0.0, 24.0, 100.0, false),
        (0.0, 12.0, 300.0, true),
        (0.0, 24.0, 300.0, true),
        (3.0, 24.0, 300.0, true),
    ] {
        let mut f = Fragment::new();
        let mut ty = exact(spiking("RS", 0.0));
        if let Some(e) = inh_reversal {
            ty.insert("inhibitory_reversal_mv".into(), json!(e));
        }
        f.ty("DIAG:target", ty);
        let t = f.cell(
            "diag.t.0",
            "DIAG:target",
            "diag",
            [0.0, 0.0, 0.0],
            serde_json::Map::new(),
        );
        let se = f.sensor("diag_e.0000", "other", "diag", json!({}));
        let si = f.sensor("diag_i.0000", "other", "diag", json!({}));
        // calibrated: e_mv mV/ms at 100 Hz excitatory input; i_mv at i_hz
        f.sense(
            &se,
            &t,
            w_drive_hz(e_mv.max(1e-6), 1.0, 100.0) * if e_mv > 0.0 { 1.0 } else { 0.0 },
        );
        f.sense(
            &si,
            &t,
            w_drive_hz(-i_mv.max(1e-6), 1.0, i_hz.max(1.0)) * if i_mv > 0.0 { 1.0 } else { 0.0 },
        );
        let body = BodySpec::freenove_hexapod();
        let outputs = snapshot::body_outputs(&body, &mut f);
        let mut spec = SnapshotSpec::new(&body.profile, tpl.clone(), outputs);
        if let Some(d) = layer_depth {
            spec.depth = d;
        }
        let path = out.join("diag_inhibition.network.json");
        snapshot::write_snapshot(&f, &spec, &path)?;
        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        r.import_network_json(&raw).map_err(|e| e.to_string())?;
        fastrand::seed(3);
        r.set_dt(1.0);
        let j = f.cells.iter().position(|c| c.name == t).unwrap();
        let mut rng = 0x1234_5678u64;
        let mut rnd = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % 1_000_000) as f64 / 1e6
        };
        let (mut spikes, mut vmin, mut vmax, mut umin, mut after_release) =
            (0u32, f64::MAX, f64::MIN, f64::MAX, 0u32);
        let frames = 1500; // 3 s
        let zeros = vec![0i8; f.sensors.len()];
        for fr in 0..frames {
            let tms = fr as f64 * 2.0;
            let inh_on = !pulsed || (tms % 200.0) < 100.0;
            let mut ev = vec![0i8; f.sensors.len()];
            ev[0] = i8::from(e_mv > 0.0 && rnd() < 100.0 * 0.002);
            ev[1] = i8::from(i_mv > 0.0 && inh_on && rnd() < i_hz * 0.002);
            for (k, evs) in [ev.as_slice(), zeros.as_slice()].iter().enumerate() {
                r.step_sync(1.0, Some(evs));
                let sp = r.last_spk_h[0][j] != 0;
                if tms >= 500.0 {
                    spikes += u32::from(sp);
                    if pulsed && !inh_on && sp {
                        after_release += 1;
                    }
                    let v = r.v_h[0][j];
                    vmin = vmin.min(v);
                    vmax = vmax.max(v);
                    if let Some(u) = r.u_h.as_ref() {
                        umin = umin.min(u[0][j]);
                    }
                }
                let _ = k;
            }
        }
        let rate = spikes as f64 / 2.5;
        println!(
            "  E {e_mv:>4.1} mV/ms@100Hz  I {i_mv:>4.1} mV/ms@{i_hz:>3.0}Hz{}: target {rate:>6.1} Hz; v {vmin:>7.1}..{vmax:>6.1} mV; u_min {umin:>7.1}; spikes in the release half {after_release}",
            if pulsed { " pulsed 100/100 ms" } else { "" }
        );
        rows.push(json!({"e_mv": e_mv, "i_mv": i_mv, "i_hz": i_hz, "pulsed": pulsed, "rate_hz": rate, "v_min": vmin, "v_max": vmax, "u_min": umin, "release_spikes": after_release}));
    }
    Ok(json!(rows))
}

// ------------------------------------------------------------------ main

struct Built {
    /// Inhibitory reversal (mV) written into every fragment type (runtime
    /// `inhibitory_reversal_mv`); None leaves the types current-based.
    inh_reversal: Option<f64>,
    frag: Fragment,
    sel: Selection,
    labels: Vec<String>,
    spec: SnapshotSpec,
}

fn build(
    body: &BodySpec,
    depth: PathwayDepth,
    with_vision: bool,
    opts: &[(String, String)],
    tpl: &Value,
) -> Result<Built, String> {
    let mut sel =
        framework::select_pathways(body, None, depth).ok_or("no pathway for this body")?;
    if !with_vision {
        sel.pathways.retain(|k| *k != PathwayKind::Vision);
    }
    for (k, v) in opts {
        sel.options.insert(k.clone(), Value::String(v.clone()));
    }
    let mut frag = framework::build(body, &sel)?;
    let outputs = snapshot::body_outputs(body, &mut frag);
    let labels: Vec<String> = outputs.iter().map(|o| o.label.clone()).collect();
    let mut spec = SnapshotSpec::new(&body.profile, tpl.clone(), outputs);
    // framework default per biomimicry; --layer-depth overrides
    spec.depth = framework::runtime_depth(sel.biomimicry);
    Ok(Built {
        inh_reversal: None,
        frag,
        sel,
        labels,
        spec,
    })
}

/// Teacher-gated (three-factor) plasticity: synapses from `pre` cells onto
/// `plastic` cells (name prefixes) learn, gated by the `teacher` cells'
/// release; everything else keeps its built synapses.
fn learning_net(
    frag: &Fragment,
    plastic: &[&str],
    pre: &[&str],
    teacher: &str,
    on: bool,
) -> serde_json::Map<String, Value> {
    let p: Vec<bool> = frag
        .cells
        .iter()
        .map(|c| plastic.iter().any(|x| c.name.starts_with(x)))
        .collect();
    let q: Vec<bool> = frag
        .cells
        .iter()
        .map(|c| pre.iter().any(|x| c.name.starts_with(x)))
        .collect();
    let m: Vec<bool> = frag
        .cells
        .iter()
        .map(|c| c.name.starts_with(teacher))
        .collect();
    let v = json!({
        "aarnn_plasticity_enabled": on,
        "aarnn_graded_plasticity_enabled": on,
        "aarnn_matrix_plasticity_rule": "oja",
        "aarnn_plastic_cells": {"enabled": true, "hidden": [p], "outputs": [], "newborns": false, "pre_hidden": [q], "newborn_outputs": false},
        "aarnn_modulatory_cells": {"enabled": true, "hidden": [m], "outputs": [], "newborns": false, "pre_hidden": [], "newborn_outputs": false},
        "aarnn_modulator_tau_ms": 1000.0, "aarnn_modulator_ref_hz": 10.0,
        "aarnn_rate_homeostasis_gain": 0.0,
        "aarnn_plasticity_w_max": 0.8,
    });
    v.as_object().cloned().unwrap()
}

fn load(
    built: &Built,
    path: &std::path::Path,
    seed: u64,
) -> Result<(Runner, usize, usize, usize, usize), String> {
    let (n, s, o, syn) = snapshot::write_snapshot(&built.frag, &built.spec, path)?;
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let raw = match built.inh_reversal {
        Some(e) => {
            let mut v: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            if let Some(types) = v["net"]["neuron_types"].as_array_mut() {
                for t in types {
                    let name = t["name"].as_str().unwrap_or("").to_string();
                    if built.frag.types.contains_key(&name) || name.starts_with("Motor:") {
                        t["bio_params"]["inhibitory_reversal_mv"] = json!(e);
                    }
                }
            }
            v.to_string()
        }
        None => raw,
    };
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner
        .import_network_json(&raw)
        .map_err(|e| e.to_string())?;
    fastrand::seed(seed);
    runner.set_dt(1.0);
    Ok((runner, n, s, o, syn))
}

fn main() -> Result<(), String> {
    let mut template = PathBuf::from("network.json");
    let mut body_name = "nao_plus".to_string();
    let mut depth = PathwayDepth::Core;
    let mut tests: Vec<String> = Vec::new();
    let mut out = PathBuf::from("target/hearing-smell-probe");
    let mut seed = 7u64;
    let mut with_vision = false;
    let mut opts: Vec<(String, String)> = Vec::new();
    let mut trials = 12usize;
    let mut inh_reversal: Option<f64> = None;
    let mut silent_input = false;
    let mut layer_depth: Option<u8> = None;
    let mut no_growth = false;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--template" => template = it.next().map(PathBuf::from).ok_or("--template PATH")?,
            "--body" => {
                body_name = it
                    .next()
                    .ok_or("--body nao|nao_plus|hexapod|hexapod_plus")?
            }
            "--depth" => {
                let d = it.next().ok_or("--depth NAME")?;
                depth = *PathwayDepth::ALL
                    .iter()
                    .find(|x| x.name() == d)
                    .ok_or(format!("unknown depth {d}"))?;
            }
            "--tests" => {
                tests = it
                    .next()
                    .ok_or("--tests a,b")?
                    .split(',')
                    .map(String::from)
                    .collect()
            }
            "--out" => out = it.next().map(PathBuf::from).ok_or("--out DIR")?,
            "--seed" => seed = it.next().and_then(|x| x.parse().ok()).ok_or("--seed N")?,
            "--trials" => trials = it.next().and_then(|x| x.parse().ok()).ok_or("--trials N")?,
            "--with-vision" => with_vision = true,
            "--silent-input" => silent_input = true,
            // diagnostic only: growth stays on in every deployed network
            "--no-growth" => no_growth = true,
            "--inh-reversal" => {
                inh_reversal = Some(
                    it.next()
                        .and_then(|x| x.parse().ok())
                        .ok_or("--inh-reversal MV")?,
                )
            }
            "--layer-depth" => {
                layer_depth = Some(
                    it.next()
                        .and_then(|x| x.parse().ok())
                        .ok_or("--layer-depth N")?,
                )
            }
            "--option" => {
                let kv = it.next().ok_or("--option key=value")?;
                let (k, v) = kv.split_once('=').ok_or("--option key=value")?;
                opts.push((k.into(), v.into()));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let body = match body_name.as_str() {
        "nao" => BodySpec::nao_v6(),
        "nao_plus" => BodySpec::nao_plus(),
        "hexapod" => BodySpec::freenove_hexapod(),
        "hexapod_plus" => BodySpec::hexapod_plus(),
        b => return Err(format!("unknown body {b}")),
    };
    let primate = Biomimicry::for_profile(&body.profile) == Some(Biomimicry::Primate);
    if tests.is_empty() {
        tests = if primate {
            vec![
                "tonotopy",
                "dichotic",
                "space",
                "orient",
                "sonar",
                "sonar_orient",
                "smell",
                "conditioning",
            ]
        } else {
            vec![
                "tympanal",
                "antennal_lobe",
                "sonar",
                "sonar_avoid",
                "odour_learning",
            ]
        }
        .into_iter()
        .map(String::from)
        .collect();
    }
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let tpl: Value = serde_json::from_str(
        &std::fs::read_to_string(&template).map_err(|e| format!("{}: {e}", template.display()))?,
    )
    .map_err(|e| e.to_string())?;

    if tests.iter().any(|t| t == "diag_inhibition") {
        let v = diag_inhibition(&tpl, &out, inh_reversal, layer_depth)?;
        std::fs::write(
            out.join("diag_inhibition.json"),
            serde_json::to_string_pretty(&v).unwrap(),
        )
        .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let t0 = Instant::now();
    let mut built = build(&body, depth, with_vision, &opts, &tpl)?;
    built.inh_reversal = inh_reversal;
    if let Some(d) = layer_depth {
        built.spec.depth = d;
    }
    if no_growth {
        built.spec.growth = Some(false);
    }
    let build_s = t0.elapsed().as_secs_f64();
    let counts = built.frag.stage_counts();
    println!(
        "# {} {:?} depth={} pathways {:?} options {:?}",
        body.profile,
        built.sel.biomimicry,
        depth.name(),
        built.sel.pathways,
        built.sel.options
    );
    println!("# stage counts:");
    for (k, v) in &counts {
        println!("#   {k:<34} {v}");
    }
    let mut report = json!({"body": body_name, "depth": depth.name(), "pathways": built.sel.pathways, "options": built.sel.options,
                            "stage_counts": counts, "sensors": built.frag.sensors.len(), "hidden": built.frag.cells.len(),
                            "build_s": build_s, "meta": built.frag.meta});
    report["layer_depth"] = json!(built.spec.depth);
    report["inh_reversal_mv"] = json!(built.inh_reversal);
    let devices = body.olfactory.as_ref().map_or(0, |o| o.devices.len());
    let new_sim = |built: &Built,
                   extra: Option<serde_json::Map<String, Value>>,
                   tag: &str|
     -> Result<Sim, String> {
        let mut b = Built {
            inh_reversal: built.inh_reversal,
            frag: built.frag.clone(),
            sel: built.sel.clone(),
            labels: built.labels.clone(),
            spec: built.spec.clone(),
        };
        if let Some(e) = extra {
            b.spec.extra_net.extend(e);
        }
        let path = out.join(format!("{}_{}_{tag}.network.json", body_name, depth.name()));
        let (runner, n, s, o, syn) = load(&b, &path, seed)?;
        println!(
            "# {tag}: {s} sensors, {n} hidden, {o} outputs, {syn} synapses; growth {}",
            runner.net.growth_enabled
        );
        let rig = Rig::new(&body, &b.sel, &b.frag)?;
        let mut sim = Sim::new(runner, rig, &b.frag);
        sim.air = vec![empty_mix(); devices];
        sim.run_quiet(400.0);
        Ok(sim)
    };
    let mut sim = new_sim(&built, None, "probe")?;
    if silent_input {
        // diagnostic: no sensor event reaches the network
        sim.ablate = (0..built.frag.sensors.len()).collect();
    }
    let frag = built.frag.clone();
    let mut costs = Vec::new();
    for t in &tests {
        println!("## {t}");
        let v = match (primate, t.as_str()) {
            (true, "tonotopy") => tonotopy(&mut sim, &frag, &body),
            (true, "space") => space_map(&mut sim, &frag, &body),
            (true, "dichotic") => dichotic(&mut sim, &frag, &body),
            (_, "rest") => rest(&mut sim, &frag),
            (true, "orient") => orient(&mut sim, &body, &frag, false),
            (true, "sonar_orient") => orient(&mut sim, &body, &frag, true),
            (true, "sonar") => sonar_map(
                &mut sim,
                &frag,
                SonarHead::nao(),
                "sonar.ac.range.",
                "sonar.ic.echo_space.",
            ),
            (true, "smell") => {
                let m = smell_maps(
                    &mut sim,
                    &frag,
                    "olf.ob.mitral.",
                    &[
                        "isoamyl_acetate",
                        "ethyl_butyrate",
                        "2_heptanone",
                        "hexanal",
                        "geosmin",
                        "acetic_acid",
                    ],
                    devices,
                );
                let g = odour_gradient(&mut sim, &frag, "olf.ob.mitral.", devices);
                json!({"maps": m, "gradient": g})
            }
            (true, "conditioning") => {
                let mut res = serde_json::Map::new();
                for (tag, on, unpaired) in [
                    ("plastic_paired", true, false),
                    ("plastic_unpaired", true, true),
                    ("frozen_paired", false, false),
                ] {
                    println!("  {tag}:");
                    let mut s = new_sim(
                        &built,
                        Some(learning_net(
                            &frag,
                            &["olf.ot.msn."],
                            &["olf.piriform.l2_pyramidal.", "olf.ob.tufted."],
                            "olf.vta.",
                            on,
                        )),
                        tag,
                    )?;
                    res.insert(
                        tag.into(),
                        conditioning(
                            &mut s,
                            &frag,
                            "olf.ot.msn.",
                            "isoamyl_acetate",
                            "2_heptanone",
                            devices,
                            trials,
                            unpaired,
                        ),
                    );
                }
                Value::Object(res)
            }
            (false, "tympanal") => tympanal(&mut sim, &frag, &body),
            (false, "jo") => jo_test(&mut sim, &frag, &body),
            (false, "antennal_lobe") => {
                let m = smell_maps(
                    &mut sim,
                    &frag,
                    "olf.al.uPN.",
                    &[
                        "ethyl_acetate",
                        "cva",
                        "co2",
                        "geosmin",
                        "isoamyl_acetate",
                        "acetic_acid",
                    ],
                    devices,
                );
                let k = kc_sparseness(
                    &mut sim,
                    &frag,
                    &["ethyl_acetate", "isoamyl_acetate", "cva"],
                );
                let g = odour_gradient(&mut sim, &frag, "olf.al.uPN.", devices);
                json!({"maps": m, "kc": k, "gradient": g})
            }
            (false, "sonar") => sonar_map(
                &mut sim,
                &frag,
                SonarHead::hexapod(),
                "sonar.graft.range.",
                "sonar.graft.lal_avoid.",
            ),
            (false, "sonar_avoid") => {
                let mut res = serde_json::Map::new();
                for tag in ["sonar_on", "sonar_ablated"] {
                    let mut s = new_sim(&built, None, tag)?;
                    if tag == "sonar_ablated" {
                        s.ablate = frag
                            .sensors
                            .iter()
                            .enumerate()
                            .filter(|(_, x)| x.modality == "echolocation")
                            .map(|(i, _)| i)
                            .collect();
                    }
                    println!("  {tag}:");
                    res.insert(tag.into(), sonar_avoid(&mut s, &built.labels, 60.0, seed));
                }
                Value::Object(res)
            }
            (false, "odour_learning") => {
                let mut res = serde_json::Map::new();
                for (tag, on) in [("plastic", true), ("frozen", false)] {
                    let mut s = new_sim(
                        &built,
                        Some(learning_net(
                            &frag,
                            &["olf.mb.MBON."],
                            &["olf.mb.KC."],
                            "olf.mb.PAM",
                            on,
                        )),
                        tag,
                    )?;
                    println!("  {tag}:");
                    res.insert(
                        tag.into(),
                        odour_learning(&mut s, &body, &built.labels, trials, 30.0, seed),
                    );
                }
                Value::Object(res)
            }
            (_, t) => return Err(format!("no test {t} for {body_name}")),
        };
        report[t.as_str()] = v;
    }
    let f = sim.total_frames.max(1) as f64;
    let c = sim.rig.cost;
    let cost = json!({
        "network_ms_per_frame": sim.net_ns as f64 / f / 1e6,
        "periphery_audio_us_per_frame": c.audio_ns as f64 / c.frames.max(1) as f64 / 1e3,
        "periphery_odour_us_per_frame": c.odour_ns as f64 / c.frames.max(1) as f64 / 1e3,
        "periphery_sonar_us_per_ping": c.sonar_ns as f64 / c.pings.max(1) as f64 / 1e3,
        "frames": sim.total_frames, "pings": c.pings
    });
    println!(
        "# cost per 2 ms frame: network {:.3} ms; periphery audio {:.1} us, odour {:.1} us; sonar {:.1} us per ping",
        cost["network_ms_per_frame"].as_f64().unwrap(),
        cost["periphery_audio_us_per_frame"].as_f64().unwrap(),
        cost["periphery_odour_us_per_frame"].as_f64().unwrap(),
        cost["periphery_sonar_us_per_ping"].as_f64().unwrap()
    );
    costs.push(cost.clone());
    report["cost"] = cost;
    let rp = out.join(format!("probe_{body_name}_{}.json", depth.name()));
    std::fs::write(&rp, serde_json::to_string_pretty(&report).unwrap())
        .map_err(|e| e.to_string())?;
    println!("# wrote {}", rp.display());
    Ok(())
}
