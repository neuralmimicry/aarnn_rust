// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Soma membrane kernel synthesis (`ames kernel soma`), with a comparison
//! of the engine's Izhikevich soma against conductance-based biology.
//!
//! The Runner integrates each AARNN soma as an Izhikevich neuron
//! (`neuron_kernels::izh_transition`):
//!
//! ```text
//! dv/dt = 0.04 v^2 + 5 v + 140 - u + I - thr     forward Euler, sub-steps <= 0.5 ms
//! du/dt = a (b v - u)                            u from the new v
//! v >= 30 mV: v <- c, u <- u + d                  a crossing blocked by refractoriness still resets v
//! ```
//!
//! `thr` is the adaptive-threshold offset (see `kernel_adaptive_threshold`),
//! which the host computes exactly as the engine does and subtracts from the
//! current it writes. On the AN231E04 the membrane is a switched-capacitor
//! integrator for v, a lossy integrator for u, a comparator at the peak and
//! a reset, with the quadratic made one of five ways:
//!
//! - **lut-full**: the TransferFunction CAM (8-bit SAR + 256-entry LUT, one
//!   per chip) over the whole v range;
//! - **lut-split**: the LUT over the subthreshold range only, saturating
//!   above it (a gain stage zooms v onto the SAR);
//! - **lut-split-pwl**: as lut-split, with two rectifiers for the upstroke;
//! - **pwq**: a convex piecewise-linear quadratic from three rectifiers,
//!   one tangent at the saddle-node so the rheobase is kept;
//! - **pwl1**: one rectifier (a LIF-like reduced control).
//!
//! The reset is either on the chip (a comparator-controlled reset and
//! charge kick, ASSUMED) or a phase-locked host write. Host baselines
//! integrate the engine form (`host/engine`) or a 0.05 ms Euler
//! (`host/fine`).
//!
//! Every figure is SIMULATED. As everywhere in AMES there are two verdicts:
//!
//! - *Functional*: spikes match the engine at dt = 1 ms on held-out
//!   stimuli (F-I, latency, adaptation, bursts, rheobase, spike
//!   coincidence on noise, pulse responses, rebound).
//! - *Biological*: the same features match the engine's model integrated to
//!   convergence (0.005 ms, refractoriness in ms, the threshold offset
//!   decaying continuously).
//!
//! A separate section compares the engine and the converged Izhikevich
//! soma with the conductance-based Pospischil et al. (2008) RS and FS
//! models (F-I, adaptation, latency, spike width, PRC, subthreshold
//! resonance, rebound and spike timing on noise), and sizes and simulates
//! FPAA realisations of the conductance-based model. All metrics and
//! verdict thresholds are PROPOSED.

use serde::{Deserialize, Serialize};

use aarnn_rust::config::{AarnnBioParams, IzhikevichParams};

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::kernel_adaptive_threshold::{AtReference, Neuron, ThrState, izh_resting_state};
use crate::kernel_nmda_gate::{q_lut, sar_code, sar_level};
use crate::kernel_synaptic_filter::{self as sf, FUNCTIONAL_FAIL_RANK, SfSimConfig};
use crate::stimulus::Split;
use crate::util;

pub const SOMA_SCHEMA: u32 = 1;
/// Presets with a resting state (positive rheobase) used by the networks.
pub const PRESETS: [&str; 5] = ["RS", "FS", "IB", "CH", "LTS"];
/// Euler sub-step of the converged Izhikevich reference (ms).
pub const CONVERGED_H_MS: f64 = 0.005;
/// Euler sub-step of the `host/fine` design (ms).
pub const HOST_FINE_H_MS: f64 = 0.05;
/// Spike coincidence window (ms).
pub const COINCIDENCE_MS: f64 = 2.0;
/// Inter-spike intervals shorter than this count as burst ISIs (ms).
pub const BURST_ISI_MS: f64 = 8.0;
/// Top of the subthreshold LUT range of the split designs (mV).
pub const V_SPLIT_MV: f64 = -40.0;
/// Weight of upstroke errors (v above `V_SPLIT_MV`) in the PWL fits.
const UPSTROKE_WEIGHT: f64 = 0.05;

/// The quadratic of the Izhikevich membrane.
pub fn f_quad(v: f64) -> f64 {
    0.04 * v * v + 5.0 * v + 140.0
}

fn f_slope(v: f64) -> f64 {
    0.08 * v + 5.0
}

// ---------------------------------------------------------------- reference

/// The soma as the Runner configures it for one AARNN neuron.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaReference {
    pub preset: String,
    pub dt_ms: f64,
    /// The threshold offset's parameters and the Izhikevich parameters
    /// (`at.izh`), as the engine computes them.
    pub at: AtReference,
    /// Whether the Runner applies the threshold offset (when off, the
    /// offset is held at zero here).
    pub adaptive_threshold: bool,
    pub refractory_ms: f64,
    /// Rheobase of the bare quadratic model, (5 - b)^2 / 0.16 - 140: the
    /// unit of every stimulus.
    pub rheobase: f64,
    pub rest_v: f64,
    pub rest_u: f64,
}

impl SomaReference {
    pub fn from_bio(bio: &AarnnBioParams, dt_ms: f64) -> Result<Self> {
        let preset = bio.izh_preset.to_uppercase();
        if !PRESETS.contains(&preset.as_str()) {
            return Err(AmesError::invalid(format!(
                "preset {preset} is not supported (RS, FS, IB, CH, LTS)"
            )));
        }
        let mut b = bio.clone();
        b.izh_preset = preset.clone();
        let enabled = b.adaptive_threshold_enabled;
        if !enabled {
            b.adaptive_threshold_enabled = true;
            b.adaptive_threshold_increment = 0.0;
            b.homeostasis_gain = 0.0;
        }
        let at = AtReference::from_bio(&b, dt_ms)?;
        let p = at.izh;
        let rheobase = (5.0 - p.recovery_sensitivity_b).powi(2) / 0.16 - 140.0;
        if !(rheobase.is_finite() && rheobase > 0.0) {
            return Err(AmesError::invalid(format!(
                "preset {preset} has no resting state (rheobase {rheobase})"
            )));
        }
        let (rest_v, rest_u) = izh_resting_state(p);
        Ok(Self {
            preset,
            dt_ms,
            at,
            adaptive_threshold: enabled,
            refractory_ms: bio.izh_refractory_ms.max(0.0),
            rheobase,
            rest_v,
            rest_u,
        })
    }

    pub fn p(&self) -> IzhikevichParams {
        self.at.izh
    }

    /// Where F(v) - b v is smallest: the saddle-node at rheobase.
    pub fn v_star(&self) -> f64 {
        (self.p().recovery_sensitivity_b - 5.0) / 0.08
    }
}

/// Spike times and summary state of one run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SomaTrace {
    /// Spike times (ms). Engine-form runs put each spike at the middle of
    /// its step; chip runs at the comparator's detection tick.
    pub spikes: Vec<f64>,
    /// Membrane potential at the end of each engine step (references only).
    pub v: Vec<f64>,
    pub v_min: f64,
    pub u_min: f64,
    pub u_max: f64,
    /// Clock ticks with the recovery variable at a rail, and ticks in total.
    pub u_railed: usize,
    pub ticks: usize,
}

impl SomaTrace {
    fn new() -> Self {
        Self {
            v_min: f64::INFINITY,
            u_min: f64::INFINITY,
            u_max: f64::NEG_INFINITY,
            ..Default::default()
        }
    }

    fn track(&mut self, v: f64, u: f64) {
        self.v_min = self.v_min.min(v);
        self.u_min = self.u_min.min(u);
        self.u_max = self.u_max.max(u);
    }
}

/// The Runner's soma step by step, with the threshold offset.
pub fn engine(r: &SomaReference, current: &[f64]) -> SomaTrace {
    let mut st = ThrState::default();
    let mut n = Neuron::rest(&r.at);
    let mut tr = SomaTrace::new();
    tr.ticks = current.len();
    for (k, &i) in current.iter().enumerate() {
        let used = st.decay(&r.at);
        let fired = n.step(&r.at, i, used);
        st.commit(&r.at, fired);
        if fired {
            tr.spikes.push((k as f64 + 0.5) * r.dt_ms);
        }
        tr.track(n.v, n.u);
        tr.v.push(n.v);
    }
    tr
}

/// The engine's model integrated to convergence: forward Euler at `h_ms`,
/// u from the new v, reset at the peak, absolute refractoriness in ms (a
/// blocked crossing still resets v), and the threshold offset and rate EMA
/// decaying continuously with the engine's per-step decays and drive.
/// `fine` receives v after every sub-step.
pub fn converged(
    r: &SomaReference,
    current: &[f64],
    h_ms: f64,
    mut fine: Option<&mut Vec<f64>>,
) -> SomaTrace {
    let p = r.p();
    let at = &r.at;
    let dt = r.dt_ms;
    let n_sub = ((dt / h_ms).round() as usize).max(1);
    let h = dt / n_sub as f64;
    let frac = h / dt;
    let d_thr = at.thr_decay.powf(frac);
    let d_rate = at.homeo_decay.powf(frac);
    let (a, b, c, d) = (
        p.recovery_time_constant_a,
        p.recovery_sensitivity_b,
        p.membrane_reset_potential_c,
        p.recovery_increment_d,
    );
    let (mut v, mut u) = (r.rest_v, r.rest_u);
    let (mut thr, mut rate) = (0.0f64, 0.0f64);
    let mut last: Option<f64> = None;
    let mut tr = SomaTrace::new();
    tr.ticks = current.len() * n_sub;
    for (k, &i) in current.iter().enumerate() {
        for j in 0..n_sub {
            let t = k as f64 * dt + (j + 1) as f64 * h;
            thr *= d_thr;
            rate *= d_rate;
            if at.homeostasis() {
                thr += at.gain * (rate - at.target) * frac;
            }
            thr = at.clamp(thr);
            let nv = v + h * (f_quad(v) - u + i - thr);
            u += h * a * (b * nv - u);
            v = nv;
            if v >= p.v_th {
                let blocked = last.is_some_and(|tl| t - tl < r.refractory_ms - 1e-9);
                v = c;
                if !blocked {
                    u += d;
                    thr = at.clamp(thr + at.increment);
                    rate += 1.0 - at.homeo_decay;
                    last = Some(t);
                    tr.spikes.push(t);
                }
            }
            if !v.is_finite() {
                v = c;
            }
            tr.track(v, u);
            if let Some(f) = fine.as_deref_mut() {
                f.push(v);
            }
        }
        tr.v.push(v);
    }
    tr
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum SomaKind {
    /// A current step of `mult` rheobases: F-I, latency, adaptation, bursts.
    Step {
        onset_ms: f64,
        dur_ms: f64,
        mult: f64,
    },
    /// A ramp from 0 to `top_mult` rheobases: the rheobase.
    Ramp {
        onset_ms: f64,
        dur_ms: f64,
        top_mult: f64,
    },
    /// Ornstein-Uhlenbeck current (tau 20 ms): spike timing.
    Noise { mean_mult: f64, sd_mult: f64 },
    /// Brief pulses around threshold: the all-or-none threshold.
    Pulses {
        onsets_ms: Vec<f64>,
        width_ms: f64,
        mults: Vec<f64>,
    },
    /// A hyperpolarising step and its release: rebound.
    Hyper {
        onset_ms: f64,
        release_ms: f64,
        mult: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaStimulus {
    pub name: String,
    pub split: Split,
    pub kind: SomaKind,
    /// Per-step current (model units).
    pub current: Vec<f64>,
}

const PULSE_WINDOW_MS: f64 = 15.0;
const REBOUND_WINDOW_MS: f64 = 300.0;

/// Training and held-out stimuli (different amplitudes and seeds), in
/// rheobase units.
pub fn suite(r: &SomaReference, split: Split, seed: u64) -> Vec<SomaStimulus> {
    let dt = r.dt_ms;
    let rh = r.rheobase;
    let n_of = |ms: f64| sf::steps_for(ms, dt);
    let train = split == Split::Train;
    let mut out = Vec::new();
    let mults: &[f64] = if train {
        &[1.2, 1.6, 2.5, 4.0, 6.0]
    } else {
        &[1.1, 1.4, 2.0, 3.0, 5.0]
    };
    for &m in mults {
        let (pre, dur, post) = (100.0, 1000.0, 300.0);
        let mut c = vec![0.0; n_of(pre + dur + post)];
        for x in &mut c[n_of(pre)..n_of(pre + dur)] {
            *x = m * rh;
        }
        out.push(SomaStimulus {
            name: format!("step-{m}"),
            split,
            kind: SomaKind::Step {
                onset_ms: pre,
                dur_ms: dur,
                mult: m,
            },
            current: c,
        });
    }
    let (top, dur) = if train { (5.0, 2000.0) } else { (4.0, 1500.0) };
    let pre = 100.0;
    let mut c = vec![0.0; n_of(pre + dur + 100.0)];
    let (a, nd) = (n_of(pre), n_of(dur));
    for j in 0..nd {
        c[a + j] = top * rh * (j as f64 + 0.5) / nd as f64;
    }
    out.push(SomaStimulus {
        name: format!("ramp-{top}"),
        split,
        kind: SomaKind::Ramp {
            onset_ms: pre,
            dur_ms: dur,
            top_mult: top,
        },
        current: c,
    });
    let (mean, sd, tag) = if train {
        (1.0, 0.6, "soma-noise-train")
    } else {
        (1.3, 0.8, "soma-noise-heldout")
    };
    let mut rng = fastrand::Rng::with_seed(util::mix(seed, util::tag(tag)));
    out.push(SomaStimulus {
        name: format!("noise-{mean}-{sd}"),
        split,
        kind: SomaKind::Noise {
            mean_mult: mean,
            sd_mult: sd,
        },
        current: sf::ou(&mut rng, n_of(3000.0), dt, mean * rh, sd * rh),
    });
    let pm: &[f64] = if train {
        &[1.0, 2.0, 3.0, 4.0]
    } else {
        &[1.5, 2.5, 3.5]
    };
    let (period, width, count) = (250.0, 2.0, 12usize);
    let mut c = vec![0.0; n_of(100.0 + period * count as f64)];
    let mut onsets = Vec::new();
    let mut ms = Vec::new();
    for j in 0..count {
        let on = 100.0 + period * j as f64;
        let m = pm[j % pm.len()];
        for x in &mut c[n_of(on)..n_of(on + width)] {
            *x = m * rh;
        }
        onsets.push(on);
        ms.push(m);
    }
    out.push(SomaStimulus {
        name: "pulses".into(),
        split,
        kind: SomaKind::Pulses {
            onsets_ms: onsets,
            width_ms: width,
            mults: ms,
        },
        current: c,
    });
    let m = if train { -2.0 } else { -3.0 };
    let (on, rel) = (100.0, 500.0);
    let mut c = vec![0.0; n_of(rel + 400.0)];
    for x in &mut c[n_of(on)..n_of(rel)] {
        *x = m * rh;
    }
    out.push(SomaStimulus {
        name: format!("hyper-{m}"),
        split,
        kind: SomaKind::Hyper {
            onset_ms: on,
            release_ms: rel,
            mult: m,
        },
        current: c,
    });
    out
}

// ---------------------------------------------------------------- features

fn window(sp: &[f64], a: f64, b: f64) -> Vec<f64> {
    sp.iter().copied().filter(|&t| t >= a && t < b).collect()
}

/// Features of the response to a step.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct StepFeatures {
    /// Rate over the second half of the step (Hz).
    pub rate_ss: f64,
    /// 1 / first ISI (Hz), 0 with fewer than two spikes.
    pub rate_init: f64,
    /// First spike after onset (ms), the step's duration if none.
    pub latency: f64,
    /// (last ISI - first ISI) / (last ISI + first ISI).
    pub adapt: f64,
    /// Fraction of ISIs shorter than `BURST_ISI_MS`.
    pub burst: f64,
    /// ISIs in the step (adaptation and bursts are compared only with at
    /// least four on both sides).
    pub isis: usize,
    /// Spikes in the step and their mean rate (Hz).
    pub count: usize,
    pub rate_mean: f64,
    /// First ISI (ms), the step's duration with fewer than two spikes.
    pub isi_first: f64,
}

pub fn step_features(sp: &[f64], onset: f64, dur: f64) -> StepFeatures {
    let s = window(sp, onset, onset + dur);
    let half = onset + dur / 2.0;
    let rate_ss = s.iter().filter(|&&t| t >= half).count() as f64 / (dur / 2.0) * 1000.0;
    let latency = s.first().map_or(dur, |t| t - onset);
    let isi: Vec<f64> = s.windows(2).map(|w| w[1] - w[0]).collect();
    let rate_init = isi.first().map_or(0.0, |x| 1000.0 / x.max(1e-9));
    let adapt = match (isi.first(), isi.last()) {
        (Some(&f), Some(&l)) if isi.len() >= 2 => (l - f) / (l + f).max(1e-9),
        _ => 0.0,
    };
    let burst = if isi.is_empty() {
        0.0
    } else {
        isi.iter().filter(|&&x| x < BURST_ISI_MS).count() as f64 / isi.len() as f64
    };
    StepFeatures {
        rate_ss,
        rate_init,
        latency,
        adapt,
        burst,
        isis: isi.len(),
        count: s.len(),
        rate_mean: s.len() as f64 / dur * 1000.0,
        isi_first: isi.first().copied().unwrap_or(dur),
    }
}

/// Error of rates `c` against a target curve `t` over current multiples
/// `x`, over its allowance: per point the smaller of the relative error
/// (with a rate floor) over `rel` and the horizontal shift of the target
/// curve (in rheobases) that gives the candidate's rate over `shift`.
pub fn curve_err(
    x: &[f64],
    t: &[f64],
    c: &[f64],
    floor: f64,
    rel: f64,
    shift: f64,
    tol: f64,
) -> f64 {
    let mut idx: Vec<usize> = (0..x.len()).collect();
    idx.sort_by(|&a, &b| x[a].total_cmp(&x[b]));
    let xs: Vec<f64> = idx.iter().map(|&i| x[i]).collect();
    let mut ts: Vec<f64> = idx.iter().map(|&i| t[i]).collect();
    for i in 1..ts.len() {
        ts[i] = ts[i].max(ts[i - 1]);
    }
    let invert = |r: f64| -> f64 {
        if xs.len() < 2 {
            return xs.first().copied().unwrap_or(0.0);
        }
        let seg = (1..xs.len()).find(|&i| ts[i] >= r).unwrap_or(xs.len() - 1);
        let (x0, x1, t0, t1) = (xs[seg - 1], xs[seg], ts[seg - 1], ts[seg]);
        if (t1 - t0).abs() < 1e-12 {
            if r <= t0 { x0 } else { x1 }
        } else {
            x0 + (r - t0) * (x1 - x0) / (t1 - t0)
        }
    };
    let mut worst = 0.0f64;
    for i in 0..x.len() {
        if (c[i] - t[i]).abs() <= tol + 1e-9 {
            continue;
        }
        let r_rel = (c[i] - t[i]).abs() / t[i].max(floor) / rel;
        let r_shift = (invert(c[i]) - x[i]).abs() / shift;
        worst = worst.max(r_rel.min(r_shift));
    }
    worst
}

pub(crate) fn finish_steps(
    m: &mut SomaMetrics,
    steps: &[(f64, f64, StepFeatures, StepFeatures)],
    l: &Limits,
) {
    if steps.is_empty() {
        return;
    }
    let x: Vec<f64> = steps.iter().map(|s| s.0).collect();
    let t: Vec<f64> = steps.iter().map(|s| s.3.rate_mean).collect();
    let c: Vec<f64> = steps.iter().map(|s| s.2.rate_mean).collect();
    // One spike per step of tolerance.
    let tol = steps
        .iter()
        .map(|s| 1000.0 / s.1)
        .fold(f64::INFINITY, f64::min);
    m.fi_err = m
        .fi_err
        .max(curve_err(&x, &t, &c, 5.0, l.fi, l.fi_shift, tol));
    for s in steps {
        m.isi_err = m
            .isi_err
            .max((s.2.isi_first - s.3.isi_first).abs() / (l.isi_ms + l.isi_rel * s.3.isi_first));
    }
}

/// Fraction of spikes matched one to one within `w` ms (2 m / (n_a + n_b)).
pub fn coincidence(a: &[f64], b: &[f64], w: f64) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let (mut i, mut j, mut m) = (0usize, 0usize, 0usize);
    while i < a.len() && j < b.len() {
        let d = b[j] - a[i];
        if d.abs() <= w {
            m += 1;
            i += 1;
            j += 1;
        } else if d < 0.0 {
            j += 1;
        } else {
            i += 1;
        }
    }
    2.0 * m as f64 / (a.len() + b.len()) as f64
}

/// Spike times moved to the middle of the engine step that contains them.
pub fn to_steps(sp: &[f64], dt: f64) -> Vec<f64> {
    sp.iter()
        .map(|&t| (((t / dt) - 1e-9).ceil().max(1.0) - 0.5) * dt)
        .collect()
}

// ---------------------------------------------------------------- metrics

/// Per-verdict limits (PROPOSED).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Limits {
    /// Mean rate over each step, relative (floor 5 Hz) ...
    pub fi: f64,
    /// ... or as a shift of the target's F-I curve, in rheobases; a point
    /// passes if either holds or the counts differ by at most one spike.
    pub fi_shift: f64,
    /// First ISI: |error| <= isi_ms + isi_rel x first ISI.
    pub isi_ms: f64,
    pub isi_rel: f64,
    /// First-spike latency: |error| <= latency_ms + latency_rel x latency.
    pub latency_ms: f64,
    pub latency_rel: f64,
    pub adapt: f64,
    pub burst: f64,
    /// Current at the first spike of the ramp, in rheobases.
    pub rheo: f64,
    /// Smallest spike coincidence on noise.
    pub coincidence: f64,
    /// Fraction of pulses whose all-or-none response differs.
    pub pulse: f64,
    /// Rebound spikes.
    pub rebound: f64,
    /// Fraction of ticks with u at a rail.
    pub u_rail: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SomaThresholds {
    pub functional: Limits,
    pub biological: Limits,
}

impl Default for SomaThresholds {
    fn default() -> Self {
        Self {
            functional: Limits {
                fi: 0.05,
                fi_shift: 0.05,
                isi_ms: 1.0,
                isi_rel: 0.10,
                latency_ms: 2.0,
                latency_rel: 0.05,
                adapt: 0.05,
                burst: 0.10,
                rheo: 0.05,
                coincidence: 0.8,
                pulse: 0.1,
                rebound: 0.0,
                u_rail: 1e-3,
            },
            biological: Limits {
                fi: 0.10,
                fi_shift: 0.10,
                isi_ms: 1.0,
                isi_rel: 0.15,
                latency_ms: 3.0,
                latency_rel: 0.10,
                adapt: 0.10,
                burst: 0.15,
                rheo: 0.05,
                coincidence: 0.7,
                pulse: 0.1,
                rebound: 1.0,
                u_rail: 1e-3,
            },
        }
    }
}

/// Largest errors over a suite of one run against a target.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SomaMetrics {
    /// F-I and first-ISI errors over their allowance (<= 1 passes).
    pub fi_err: f64,
    pub isi_err: f64,
    /// Latency error over its allowance (<= 1 passes).
    pub latency_err: f64,
    pub adapt_err: f64,
    pub burst_err: f64,
    pub rheo_err: f64,
    pub coincidence: f64,
    pub pulse_err: f64,
    pub rebound_err: f64,
    pub u_rail: f64,
    pub spikes: usize,
    pub target_spikes: usize,
}

impl Default for SomaMetrics {
    fn default() -> Self {
        Self {
            fi_err: 0.0,
            isi_err: 0.0,
            latency_err: 0.0,
            adapt_err: 0.0,
            burst_err: 0.0,
            rheo_err: 0.0,
            coincidence: 1.0,
            pulse_err: 0.0,
            rebound_err: 0.0,
            u_rail: 0.0,
            spikes: 0,
            target_spikes: 0,
        }
    }
}

impl SomaMetrics {
    pub fn pass(&self, l: &Limits) -> bool {
        self.worst_ratio(l) <= 1.0
    }

    /// Largest metric over its limit (<= 1 passes).
    pub fn worst_ratio(&self, l: &Limits) -> f64 {
        [
            self.fi_err,
            self.isi_err,
            self.latency_err,
            self.adapt_err / l.adapt,
            self.burst_err / l.burst,
            self.rheo_err / l.rheo,
            (1.0 - self.coincidence) / (1.0 - l.coincidence).max(1e-9),
            self.pulse_err / l.pulse,
            self.rebound_err / (l.rebound + 0.5),
            self.u_rail / l.u_rail,
        ]
        .into_iter()
        .map(|x| if x.is_finite() { x } else { f64::INFINITY })
        .fold(0.0, f64::max)
    }
}

/// Score `cand` against `target` on one stimulus, folding into `m`; step
/// features go to `steps` for [`finish_steps`].
pub(crate) fn score_one(
    m: &mut SomaMetrics,
    steps: &mut Vec<(f64, f64, StepFeatures, StepFeatures)>,
    s: &SomaStimulus,
    cand: &[f64],
    target: &[f64],
    l: &Limits,
) {
    m.spikes += cand.len();
    m.target_spikes += target.len();
    match &s.kind {
        SomaKind::Step {
            onset_ms,
            dur_ms,
            mult,
        } => {
            let c = step_features(cand, *onset_ms, *dur_ms);
            let t = step_features(target, *onset_ms, *dur_ms);
            steps.push((*mult, *dur_ms, c, t));
            m.latency_err = m
                .latency_err
                .max((c.latency - t.latency).abs() / (l.latency_ms + l.latency_rel * t.latency));
            if c.isis >= 4 && t.isis >= 4 {
                m.adapt_err = m.adapt_err.max((c.adapt - t.adapt).abs());
                m.burst_err = m.burst_err.max((c.burst - t.burst).abs());
            }
        }
        SomaKind::Ramp {
            onset_ms,
            dur_ms,
            top_mult,
        } => {
            let first = |sp: &[f64]| {
                sp.iter()
                    .find(|&&t| t >= *onset_ms)
                    .map_or(*top_mult, |&t| {
                        (top_mult * (t - onset_ms) / dur_ms).clamp(0.0, *top_mult)
                    })
            };
            m.rheo_err = m.rheo_err.max((first(cand) - first(target)).abs());
        }
        SomaKind::Noise { .. } => {
            m.coincidence = m.coincidence.min(coincidence(target, cand, COINCIDENCE_MS));
        }
        SomaKind::Pulses { onsets_ms, .. } => {
            let resp =
                |sp: &[f64], on: f64| sp.iter().any(|&t| t >= on && t < on + PULSE_WINDOW_MS);
            let diff = onsets_ms
                .iter()
                .filter(|&&on| resp(cand, on) != resp(target, on))
                .count();
            m.pulse_err = m.pulse_err.max(diff as f64 / onsets_ms.len().max(1) as f64);
        }
        SomaKind::Hyper { release_ms, .. } => {
            let n = |sp: &[f64]| window(sp, *release_ms, release_ms + REBOUND_WINDOW_MS).len();
            m.rebound_err = m.rebound_err.max((n(cand) as f64 - n(target) as f64).abs());
        }
    }
}

// ---------------------------------------------------------------- designs

/// How the quadratic F(v) is made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FImpl {
    /// The host integrates the engine form (no chip).
    HostEngine,
    /// The host integrates the model at `HOST_FINE_H_MS` (no chip).
    HostFine,
    LutFull,
    LutSplit,
    LutSplitPwl,
    Pwq,
    Pwl1,
}

impl FImpl {
    pub fn on_chip(self) -> bool {
        !matches!(self, Self::HostEngine | Self::HostFine)
    }

    pub fn uses_lut(self) -> bool {
        matches!(self, Self::LutFull | Self::LutSplit | Self::LutSplitPwl)
    }

    pub fn split(self) -> bool {
        matches!(self, Self::LutSplit | Self::LutSplitPwl)
    }

    pub fn rectifiers(self) -> usize {
        match self {
            Self::LutSplitPwl => 2,
            Self::Pwq => 3,
            Self::Pwl1 => 1,
            _ => 0,
        }
    }

    /// Whether the integrator needs a constant input.
    fn constant(self) -> bool {
        matches!(self, Self::LutFull | Self::Pwq | Self::Pwl1)
    }

    /// Whether the integrator feeds back its own state (the PWL base slope).
    fn self_term(self) -> bool {
        matches!(self, Self::Pwq | Self::Pwl1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResetMode {
    /// The comparator resets v and kicks u on the chip (ASSUMED layout).
    Chip,
    /// The host sees the comparator and writes the reset (latency + jitter).
    Host,
}

/// What a candidate was tuned for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Target {
    Engine,
    Biology,
    /// Both rankings chose the same design.
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaGenome {
    pub fimpl: FImpl,
    /// Membrane (v integrator) clock wanted (Hz).
    pub f_hz: f64,
    pub reset: ResetMode,
    pub dac_bits: u8,
    /// u range over the training range.
    pub u_headroom: f64,
    /// Refractoriness timed in ms from the spike (the biology) instead of
    /// counted in engine steps (the engine).
    #[serde(default)]
    pub timed_refractory: bool,
}

impl SomaGenome {
    pub fn validate(&self) -> Result<()> {
        if !(self.f_hz.is_finite() && self.f_hz > 0.0) {
            return Err(AmesError::invalid("clock must be positive"));
        }
        if !(8..=16).contains(&self.dac_bits) {
            return Err(AmesError::invalid("dac_bits outside 8..=16"));
        }
        if !(self.u_headroom.is_finite() && self.u_headroom >= 1.0) {
            return Err(AmesError::invalid("u_headroom must be >= 1"));
        }
        Ok(())
    }
}

/// Ranges seen on the training suite (engine and converged).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaScales {
    pub v_lo: f64,
    pub v_hi: f64,
    pub u_lo: f64,
    pub u_hi: f64,
    /// Largest |I - thr| written to the DAC.
    pub i_max: f64,
}

pub fn scales(r: &SomaReference, traces: &[&SomaTrace], train: &[SomaStimulus]) -> SomaScales {
    let v_min = traces.iter().map(|t| t.v_min).fold(r.rest_v, f64::min);
    let u_lo = traces.iter().map(|t| t.u_min).fold(r.rest_u, f64::min);
    let u_hi = traces.iter().map(|t| t.u_max).fold(r.rest_u, f64::max);
    let i_abs = train
        .iter()
        .flat_map(|s| s.current.iter())
        .fold(0.0f64, |m, &x| m.max(x.abs()));
    let thr = r.at.thr_min.abs().max(r.at.thr_max.abs());
    SomaScales {
        v_lo: (v_min - 5.0).floor(),
        v_hi: r.p().v_th + 5.0,
        u_lo,
        u_hi,
        i_max: i_abs + thr,
    }
}

/// The F(v) stage: an 8-bit LUT on v (x = (v - x_mid) / x_half), a PWL
/// part `c0 + s0 v + sum k relu(v - x)`, or both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FStage {
    pub x_mid_mv: f64,
    pub x_half_mv: f64,
    /// Normalised entries (F = f_mid + f_half lut[code]); empty without a LUT.
    pub lut: Vec<f64>,
    pub f_mid: f64,
    pub f_half: f64,
    pub c0: f64,
    pub s0: f64,
    /// (kink mV, slope change).
    pub kinks: Vec<(f64, f64)>,
    /// Largest |stage - F| below and above `V_SPLIT_MV` (current units).
    pub sub_err: f64,
    pub up_err: f64,
    /// The rheobase the nominal stage implies, -min(F - b v).
    pub rheobase: f64,
}

impl FStage {
    pub fn nominal(&self, v: f64) -> f64 {
        let mut f = self.c0 + self.s0 * v;
        if !self.lut.is_empty() {
            f +=
                self.f_mid + self.f_half * self.lut[sar_code((v - self.x_mid_mv) / self.x_half_mv)];
        }
        for &(x, k) in &self.kinks {
            f += k * (v - x).max(0.0);
        }
        f
    }
}

fn tangents_pwl(ts: &[f64]) -> (f64, f64, Vec<(f64, f64)>) {
    let s0 = f_slope(ts[0]);
    let c0 = f_quad(ts[0]) - s0 * ts[0];
    let kinks = ts
        .windows(2)
        .map(|w| (0.5 * (w[0] + w[1]), f_slope(w[1]) - f_slope(w[0])))
        .collect();
    (c0, s0, kinks)
}

fn pwl_eval(c0: f64, s0: f64, kinks: &[(f64, f64)], v: f64) -> f64 {
    kinks
        .iter()
        .fold(c0 + s0 * v, |f, &(x, k)| f + k * (v - x).max(0.0))
}

/// Shift that puts min over [lo, hi] of (PWL - b v) at -rheobase (the
/// minimum of a PWL lies at a kink or an end).
fn rheo_offset(c0: f64, s0: f64, kinks: &[(f64, f64)], b: f64, rh: f64, lo: f64, hi: f64) -> f64 {
    let m = kinks
        .iter()
        .map(|k| k.0)
        .chain([lo, hi])
        .map(|v| pwl_eval(c0, s0, kinks, v) - b * v)
        .fold(f64::INFINITY, f64::min);
    -rh - m
}

fn grid(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    let n = ((hi - lo) / step).floor().max(0.0) as usize;
    (0..=n).map(|i| lo + step * i as f64).collect()
}

fn weight(v: f64) -> f64 {
    if v < V_SPLIT_MV { 1.0 } else { UPSTROKE_WEIGHT }
}

/// Tangent points of the convex PWL quadratic: `n` tangents, one at the
/// saddle-node `v_star`, minimising the weighted largest error (tangent
/// PWLs err most at kinks and ends, by 0.04 (gap / 2)^2).
fn fit_tangents(lo: f64, hi: f64, v_star: f64, n: usize) -> Vec<f64> {
    let e = |gap: f64| 0.04 * gap * gap;
    let below = grid(lo, v_star - 0.5, 0.5);
    let above = grid(v_star + 0.5, hi, 0.5);
    let cost = |ts: &[f64]| {
        let mut c = e(ts[0] - lo) * weight(lo);
        for w in ts.windows(2) {
            c = c.max(e(0.5 * (w[1] - w[0])) * weight(0.5 * (w[0] + w[1])));
        }
        c.max(e(hi - ts[ts.len() - 1]) * weight(hi))
    };
    let mut best = (f64::INFINITY, vec![v_star]);
    match n {
        4 => {
            for &t1 in &below {
                for (i, &t3) in above.iter().enumerate() {
                    for &t4 in &above[i + 1..] {
                        let ts = [t1, v_star, t3, t4];
                        let c = cost(&ts);
                        if c < best.0 {
                            best = (c, ts.to_vec());
                        }
                    }
                }
            }
        }
        _ => {
            for &t1 in &below {
                for &t2 in &above {
                    let ts = [t1, v_star, t2];
                    let c = cost(&ts);
                    if c < best.0 {
                        best = (c, ts.to_vec());
                    }
                }
            }
        }
    }
    best.1
}

fn stage_errors(st: &mut FStage, lo: f64, hi: f64, b: f64) {
    let (mut sub, mut up) = (0.0f64, 0.0f64);
    for v in grid(lo, hi, 0.05) {
        let e = (st.nominal(v) - f_quad(v)).abs();
        if v < V_SPLIT_MV {
            sub = sub.max(e);
        } else {
            up = up.max(e);
        }
    }
    st.sub_err = sub;
    st.up_err = up;
    st.rheobase = -grid(lo, hi, 0.01)
        .into_iter()
        .map(|v| st.nominal(v) - b * v)
        .fold(f64::INFINITY, f64::min);
}

fn lut_part(lo: f64, hi: f64, free_mid: bool) -> (f64, f64, Vec<f64>, f64, f64) {
    let (x_mid, x_half) = (0.5 * (lo + hi), 0.5 * (hi - lo));
    let vals: Vec<f64> = (0..256)
        .map(|i| f_quad(x_mid + x_half * sar_level(i)))
        .collect();
    let mx = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mn = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let (f_mid, f_half) = if free_mid {
        (0.5 * (mx + mn), 0.5 * (mx - mn))
    } else {
        (0.0, mx.abs().max(mn.abs()))
    };
    let lut = vals.iter().map(|&f| q_lut((f - f_mid) / f_half)).collect();
    (x_mid, x_half, lut, f_mid, f_half)
}

/// The nominal F stage of an on-chip design over [lo, hi] mV.
pub fn f_stage(r: &SomaReference, fimpl: FImpl, lo: f64, hi: f64) -> FStage {
    let p = r.p();
    let b = p.recovery_sensitivity_b;
    let mut st = FStage {
        x_mid_mv: 0.0,
        x_half_mv: 1.0,
        lut: vec![],
        f_mid: 0.0,
        f_half: 0.0,
        c0: 0.0,
        s0: 0.0,
        kinks: vec![],
        sub_err: 0.0,
        up_err: 0.0,
        rheobase: 0.0,
    };
    match fimpl {
        FImpl::LutFull => {
            (st.x_mid_mv, st.x_half_mv, st.lut, st.f_mid, st.f_half) = lut_part(lo, hi, true);
        }
        FImpl::LutSplit | FImpl::LutSplitPwl => {
            (st.x_mid_mv, st.x_half_mv, st.lut, st.f_mid, st.f_half) =
                lut_part(lo, V_SPLIT_MV, false);
            if fimpl == FImpl::LutSplitPwl {
                // Chords through F at V_SPLIT, b2 and the peak.
                let fs = f_quad(V_SPLIT_MV);
                let mut best = (f64::INFINITY, vec![]);
                for b2 in grid(V_SPLIT_MV + 1.0, p.v_th - 1.0, 0.5) {
                    let k1 = (f_quad(b2) - fs) / (b2 - V_SPLIT_MV);
                    let k2 = (f_quad(p.v_th) - f_quad(b2)) / (p.v_th - b2) - k1;
                    let kinks = vec![(V_SPLIT_MV, k1), (b2, k2)];
                    let e = grid(V_SPLIT_MV, p.v_th, 0.25)
                        .into_iter()
                        .map(|v| (fs + pwl_eval(0.0, 0.0, &kinks, v) - f_quad(v)).abs())
                        .fold(0.0, f64::max);
                    if e < best.0 {
                        best = (e, kinks);
                    }
                }
                st.kinks = best.1;
            }
        }
        FImpl::Pwq => {
            let ts = fit_tangents(lo, p.v_th, r.v_star(), 4);
            (st.c0, st.s0, st.kinks) = tangents_pwl(&ts);
            st.c0 += rheo_offset(st.c0, st.s0, &st.kinks, b, r.rheobase, lo, hi);
        }
        FImpl::Pwl1 => {
            // LIF-like: two tangents, one kink, shifted to keep the rheobase.
            let mut best = (f64::INFINITY, (0.0, 0.0, vec![]));
            for t1 in grid(lo, r.v_star() - 0.5, 0.5) {
                for t2 in grid(r.v_star() + 0.5, p.v_th, 0.5) {
                    let (mut c0, s0, kinks) = tangents_pwl(&[t1, t2]);
                    c0 += rheo_offset(c0, s0, &kinks, b, r.rheobase, lo, hi);
                    let e = grid(lo, p.v_th, 0.5)
                        .into_iter()
                        .map(|v| (pwl_eval(c0, s0, &kinks, v) - f_quad(v)).abs() * weight(v))
                        .fold(0.0, f64::max);
                    if e < best.0 {
                        best = (e, (c0, s0, kinks));
                    }
                }
            }
            (st.c0, st.s0, st.kinks) = best.1;
        }
        FImpl::HostEngine | FImpl::HostFine => {}
    }
    stage_errors(&mut st, lo, p.v_th, b);
    st
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RatioCode {
    pub name: String,
    pub want: f64,
    pub realised: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct UCodes {
    pub cin: u8,
    pub cint: u8,
    pub cout: u8,
}

/// An on-chip membrane as AN231E04 codes and clocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChipDesign {
    pub f_v_hz: f64,
    pub sys_div: u32,
    pub cab_div: u32,
    /// The u section's clock (slower than v when its pole needs it).
    pub f_u_hz: f64,
    pub u_sys_div: u32,
    pub u_cab_div: u32,
    pub v_mid: f64,
    pub v_half: f64,
    pub u_mid: f64,
    pub u_half: f64,
    pub i_half: f64,
    pub u_codes: UCodes,
    /// The u section's a and b as the codes realise them (p = 1 - a h).
    pub a_realised: f64,
    pub b_realised: f64,
    pub stage: FStage,
    /// Largest |F| over the v range (the integrator's input scale).
    pub f_scale: f64,
    pub ratios: Vec<RatioCode>,
    /// Realised / wanted for each integrator input.
    pub e_u: f64,
    pub e_f: f64,
    pub e_c: f64,
    pub e_s: f64,
    pub e_gain: f64,
    pub e_k: Vec<f64>,
    pub reset_mv: f64,
    pub kick: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaResources {
    pub opamps: u32,
    pub comparators: u32,
    pub sars: u32,
    pub luts: u32,
    pub analogue_inputs: u32,
    pub analogue_outputs: u32,
    pub clock_domains: u32,
    /// Instances per chip and the resource that limits it (0: no chip).
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    /// Integration sub-steps the host runs per engine step.
    pub host_substeps_per_step: u32,
    pub unseen_layouts: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaDesign {
    pub genome: SomaGenome,
    pub chip: Option<ChipDesign>,
    pub resources: SomaResources,
    pub violations: Vec<String>,
}

fn realise(
    name: &str,
    want: f64,
    dev: &DeviceModel,
    ratios: &mut Vec<RatioCode>,
    violations: &mut Vec<String>,
) -> f64 {
    let w = want.abs();
    if w < 1e-15 {
        return 1.0;
    }
    let mx = f64::from(dev.cap_units_max);
    let realised = if w < 0.5 / mx {
        0.0
    } else {
        let (q, clamped) = best_ratio(w, dev.cap_units_max);
        if clamped && w > mx {
            violations.push(format!("{name}: ratio {w:.4} above {mx}"));
        }
        q
    };
    ratios.push(RatioCode {
        name: name.into(),
        want: w,
        realised,
    });
    realised / w
}

fn resources(
    g: &SomaGenome,
    chip: Option<&ChipDesign>,
    r: &SomaReference,
    dev: &DeviceModel,
) -> SomaResources {
    let f = g.fimpl;
    if !f.on_chip() {
        let subs = match f {
            FImpl::HostFine => (r.dt_ms / HOST_FINE_H_MS).round() as u32,
            _ => (r.dt_ms / 0.5).ceil() as u32,
        };
        return SomaResources {
            opamps: 0,
            comparators: 0,
            sars: 0,
            luts: 0,
            analogue_inputs: 0,
            analogue_outputs: 0,
            clock_domains: 0,
            per_chip: 0,
            limited_by: "host CPU".into(),
            host_writes_per_step: 0,
            host_reads_per_step: 0,
            host_substeps_per_step: subs,
            unseen_layouts: vec![],
            assumed: vec![],
        };
    }
    let nrect = f.rectifiers() as u32;
    let lut = u32::from(f.uses_lut());
    let fpaths = nrect + lut + u32::from(f.constant()) + u32::from(f.self_term());
    let mut opamps = 2 + lut + u32::from(f.split()) + nrect;
    if 2 + fpaths > dev.max_inputs_per_opamp {
        opamps += 1;
    }
    let comparators = 1 + nrect;
    let (inputs, outputs) = (1u32, 1u32);
    let domains = 1 + u32::from(chip.is_some_and(|c| (c.f_u_hz - c.f_v_hz).abs() > 1e-6));
    let mut limits = vec![
        (dev.opamps / opamps, "op-amps"),
        (dev.comparators / comparators, "comparators"),
        (dev.io_cells / (inputs + outputs), "analogue I/O cells"),
        (dev.clock_domains / domains, "clock domains"),
    ];
    if lut > 0 {
        limits.push((dev.sars / lut, "SARs"));
        limits.push((dev.luts / lut, "the chip's one LUT"));
    }
    let (per_chip, by) = limits
        .into_iter()
        .min_by_key(|x| x.0)
        .unwrap_or((0, "op-amps"));
    let mut unseen = vec![
        "analogue input from the host (only the LUT path is measured)".to_string(),
        "spike comparator output to the host".to_string(),
        "lossy SC integrator (u) sampling the v integrator after its update (two-phase order)"
            .to_string(),
    ];
    if f.uses_lut() {
        unseen.push("TransferFunction CAM (8-bit SAR + LUT) inside an integrator loop".into());
    }
    if f.split() {
        unseen.push("gain-and-offset stage zooming v onto the SAR".into());
    }
    if nrect > 0 {
        unseen.push(format!("{nrect} rectifier CAM(s) on v as PWL segments"));
    }
    if g.reset == ResetMode::Chip {
        unseen.push("comparator-controlled integrator reset and charge kick on u".into());
    }
    let mut assumed = vec![
        format!("{}-bit external current DAC", g.dac_bits),
        "the v integrator uses Cint = 255 units (its leak is G / (f 255))".into(),
        "comparator and SAR conversion within one membrane tick".into(),
    ];
    if g.reset == ResetMode::Host {
        assumed.push("the host sees the comparator through an interrupt and writes the reset (latency + jitter)".into());
    } else {
        assumed.push(
            "the host disables the u kick during refractoriness (a phase-locked write)".into(),
        );
    }
    if g.timed_refractory {
        assumed.push("the host timestamps the comparator edge and lifts the refractory block by a timed write at the spike time plus the refractory period (jitter as the other writes)".into());
    }
    SomaResources {
        opamps,
        comparators,
        sars: lut,
        luts: lut,
        analogue_inputs: inputs,
        analogue_outputs: outputs,
        clock_domains: domains,
        per_chip,
        limited_by: by.into(),
        host_writes_per_step: 1,
        host_reads_per_step: 1,
        host_substeps_per_step: 0,
        unseen_layouts: unseen,
        assumed,
    }
}

pub fn synthesize(
    r: &SomaReference,
    g: &SomaGenome,
    sc: &SomaScales,
    dev: &DeviceModel,
) -> Result<SomaDesign> {
    g.validate()?;
    let mut violations = Vec::new();
    if !g.fimpl.on_chip() {
        return Ok(SomaDesign {
            genome: g.clone(),
            chip: None,
            resources: resources(g, None, r, dev),
            violations,
        });
    }
    let p = r.p();
    let (a, b) = (p.recovery_time_constant_a, p.recovery_sensitivity_b);
    let (f_v, sys_div, cab_div) = sf::realise_clock(g.f_hz, dev);
    if f_v < dev.cab_clock_min_hz || f_v > dev.cab_clock_max_hz {
        violations.push(format!("membrane clock {f_v:.1} Hz outside the CAB range"));
    }
    if f_v > dev.comparator_clock_max_hz {
        violations.push(format!("membrane clock {f_v:.1} Hz above the comparator's"));
    }
    let h_v = 1000.0 / f_v;
    let k_u = ((2.0 / 255.0) / (a * h_v)).ceil().max(1.0);
    let (f_u, u_sys_div, u_cab_div) = if k_u > 1.0 {
        sf::realise_clock(f_v / k_u, dev)
    } else {
        (f_v, sys_div, cab_div)
    };
    let h_u = 1000.0 / f_u;
    let leak_u = dev.integrator_leak_cout_hz.max(0.0) / f_u;
    let (cint, cout, clamped) = sf::pole_codes(1.0 - a * h_u, leak_u);
    if clamped {
        violations.push(format!(
            "u pole 1 - a h = {:.5} not realisable",
            1.0 - a * h_u
        ));
    }
    let den = f64::from(cint) + f64::from(cout) + leak_u;
    let p_nom = f64::from(cint) / den;
    let (v_lo, v_hi) = (sc.v_lo, sc.v_hi);
    let (v_mid, v_half) = (0.5 * (v_lo + v_hi), 0.5 * (v_hi - v_lo));
    let u_mid = b * v_mid;
    let u_need = g.u_headroom * (sc.u_hi - u_mid).max(u_mid - sc.u_lo).max(1.0);
    let g_want = (1.0 - p_nom) * b;
    let cin = (g_want * v_half * den / u_need).floor().clamp(1.0, 255.0);
    let u_half = g_want * v_half * den / cin;
    if u_half < u_need * (1.0 - 1e-9) {
        violations.push(format!("u range {u_half:.2} below the {u_need:.2} needed"));
    }
    let i_half = sc.i_max * 1.1;
    let stage = f_stage(r, g.fimpl, v_lo, v_hi);
    let f_scale = grid(v_lo, v_hi, 0.5)
        .into_iter()
        .map(|v| stage.nominal(v).abs())
        .fold(0.0, f64::max);
    let mut ratios = Vec::new();
    let mut rz =
        |name: &str, want: f64, v: &mut Vec<String>| realise(name, want, dev, &mut ratios, v);
    let e_u = rz("u into v", h_v * u_half / v_half, &mut violations);
    rz(
        "current into v (host-compensated)",
        h_v * i_half / v_half,
        &mut violations,
    );
    let e_f = if g.fimpl.uses_lut() {
        rz("LUT into v", h_v * stage.f_half / v_half, &mut violations)
    } else {
        1.0
    };
    let cst = stage.f_mid + stage.c0 + stage.s0 * v_mid;
    let e_c = if g.fimpl.constant() {
        rz("constant into v", h_v * cst / v_half, &mut violations)
    } else {
        1.0
    };
    let e_s = if g.fimpl.self_term() {
        rz("v into v (PWL base slope)", h_v * stage.s0, &mut violations)
    } else {
        1.0
    };
    let e_gain = if g.fimpl.split() {
        rz("LUT gain stage", v_half / stage.x_half_mv, &mut violations)
    } else {
        1.0
    };
    let e_k: Vec<f64> = stage
        .kinks
        .iter()
        .enumerate()
        .map(|(i, &(_, k))| rz(&format!("rectifier {i} into v"), h_v * k, &mut violations))
        .collect();
    let c = p.membrane_reset_potential_c;
    let e_kick = rz(
        "u kick (d)",
        p.recovery_increment_d / u_half,
        &mut violations,
    );
    let e_reset = rz("reset level (c)", (c - v_mid) / v_half, &mut violations);
    let chip = ChipDesign {
        f_v_hz: f_v,
        sys_div,
        cab_div,
        f_u_hz: f_u,
        u_sys_div,
        u_cab_div,
        v_mid,
        v_half,
        u_mid,
        u_half,
        i_half,
        u_codes: UCodes {
            cin: cin as u8,
            cint,
            cout,
        },
        a_realised: (1.0 - p_nom) / h_u,
        b_realised: (cin / den) * u_half / v_half / (1.0 - p_nom),
        stage,
        f_scale,
        ratios,
        e_u,
        e_f,
        e_c,
        e_s,
        e_gain,
        e_k,
        reset_mv: v_mid + (c - v_mid) * e_reset,
        kick: p.recovery_increment_d * e_kick,
    };
    let resources = resources(g, Some(&chip), r, dev);
    Ok(SomaDesign {
        genome: g.clone(),
        chip: Some(chip),
        resources,
        violations,
    })
}

// ---------------------------------------------------------------- simulator

/// One device instance of an on-chip membrane.
#[derive(Debug, Clone)]
pub(crate) struct Inst {
    pub(crate) g_u: f64,
    pub(crate) g_i: f64,
    pub(crate) g_f: f64,
    pub(crate) g_c: f64,
    pub(crate) g_s: f64,
    pub(crate) g_gain: f64,
    pub(crate) g_k: Vec<f64>,
    pub(crate) k_off: Vec<f64>,
    pub(crate) g_kick: f64,
    pub(crate) reset_mv: f64,
    pub(crate) lut_os: f64,
    pub(crate) sar_off: f64,
    pub(crate) gain_os: f64,
    /// Input-referred integrator offset (current units).
    pub(crate) i_os: f64,
    pub(crate) cmp_off_mv: f64,
    pub(crate) p_leak_v: f64,
    pub(crate) u_p: f64,
    pub(crate) u_g: f64,
    pub(crate) u_os: f64,
    pub(crate) noise_mv: f64,
}

fn leak_draw(dev: &DeviceModel, cfg: &SfSimConfig, tag: &str) -> f64 {
    let g = dev.integrator_leak_cout_hz.max(0.0);
    let sigma = dev.integrator_leak_sigma_cout_hz.max(0.0);
    if !cfg.mismatch || sigma == 0.0 {
        return g;
    }
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag(tag)));
    (g + util::truncated_normal(&mut rng, sigma, sigma)).max(0.0)
}

pub(crate) fn instance(cd: &ChipDesign, dev: &DeviceModel, cfg: &SfSimConfig) -> Inst {
    let mut rng =
        fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("soma-instance")));
    let half_rail = dev.rail_v / 2.0;
    let cmp = |rng: &mut fastrand::Rng| {
        if cfg.offsets {
            util::normal(rng) * dev.comparator_offset_sigma_v / half_rail
        } else {
            0.0
        }
    };
    let g_u = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_i = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_f = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_c = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_s = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_gain = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_kick = sf::cap_mismatch(cfg, dev, &mut rng);
    let g_reset = sf::cap_mismatch(cfg, dev, &mut rng);
    let lut_os = sf::opamp_offset(cfg, dev, &mut rng);
    let sar_off = cmp(&mut rng);
    let gain_os = sf::opamp_offset(cfg, dev, &mut rng);
    let int_os = sf::opamp_offset(cfg, dev, &mut rng);
    let cmp_off = cmp(&mut rng);
    let reset_os = sf::opamp_offset(cfg, dev, &mut rng);
    let mut g_k = Vec::new();
    let mut k_off = Vec::new();
    for _ in &cd.e_k {
        g_k.push(sf::cap_mismatch(cfg, dev, &mut rng));
        k_off.push((cmp(&mut rng) + sf::opamp_offset(cfg, dev, &mut rng)) * cd.v_half);
    }
    let uc = cd.u_codes;
    let leak_u = leak_draw(dev, cfg, "soma-leak-u") / cd.f_u_hz;
    let out_ratio =
        (f64::from(uc.cout) + leak_u) / f64::from(uc.cint) * sf::cap_mismatch(cfg, dev, &mut rng);
    let in_ratio = f64::from(uc.cin) / f64::from(uc.cint) * sf::cap_mismatch(cfg, dev, &mut rng);
    let u_os = sf::opamp_offset(cfg, dev, &mut rng);
    let u_p = 1.0 / (1.0 + out_ratio);
    let u_gn = in_ratio / (1.0 + out_ratio);
    let leak_v = leak_draw(dev, cfg, "soma-leak-v") / cd.f_v_hz;
    let noise_mv = if cfg.noise {
        dev.noise_v_per_rthz * (cd.f_v_hz / 2.0).sqrt() / half_rail * cd.v_half
    } else {
        0.0
    };
    Inst {
        g_u,
        g_i,
        g_f,
        g_c,
        g_s,
        g_gain,
        g_k,
        k_off,
        g_kick,
        reset_mv: cd.v_mid + (cd.reset_mv - cd.v_mid) * g_reset + reset_os * cd.v_half,
        lut_os,
        sar_off,
        gain_os,
        i_os: int_os * (cd.f_scale + cd.u_half + cd.i_half),
        cmp_off_mv: cmp_off * cd.v_half,
        p_leak_v: 1.0 / (1.0 + leak_v / 255.0),
        u_p,
        u_g: u_gn * cd.u_half / cd.v_half,
        u_os: u_os * u_gn * cd.u_half,
        noise_mv,
    }
}

/// F as one instance of the stage makes it.
pub(crate) fn f_chip(cd: &ChipDesign, inst: &Inst, v: f64) -> f64 {
    let st = &cd.stage;
    let mut f = (st.f_mid + st.c0 + st.s0 * cd.v_mid) * cd.e_c * inst.g_c
        + st.s0 * cd.e_s * inst.g_s * (v - cd.v_mid);
    if !st.lut.is_empty() {
        let x = (v - st.x_mid_mv) / st.x_half_mv * cd.e_gain * inst.g_gain
            + inst.gain_os
            + inst.sar_off;
        f += st.f_half * cd.e_f * inst.g_f * (st.lut[sar_code(x)] + inst.lut_os);
    }
    for (i, &(x, k)) in st.kinks.iter().enumerate() {
        f += k * cd.e_k[i] * inst.g_k[i] * (v - x - inst.k_off[i]).max(0.0);
    }
    f
}

fn simulate_chip(
    d: &SomaDesign,
    cd: &ChipDesign,
    r: &SomaReference,
    s: &SomaStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> SomaTrace {
    let inst = instance(cd, dev, cfg);
    let mut nrng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("soma-noise:{}", s.name)),
    ));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("soma-timing:{}", s.name)),
    ));
    let p = r.p();
    let dt = r.dt_ms;
    let (h_v, h_u) = (1000.0 / cd.f_v_hz, 1000.0 / cd.f_u_hz);
    let (v_lo, v_hi) = (cd.v_mid - cd.v_half, cd.v_mid + cd.v_half);
    let (u_lo, u_hi) = (cd.u_mid - cd.u_half, cd.u_mid + cd.u_half);
    let refr = r.at.refractory_steps.map(|x| x.max(0) as usize);
    let lat = sf::host_latency_ms(cfg);
    let (mut v, mut u) = (r.rest_v, r.rest_u);
    let mut st = ThrState::default();
    let mut i_prev = 0.0;
    let mut tick: u64 = 0;
    let mut next_u = h_u;
    let mut pending: Option<f64> = None;
    let mut pending_kick = false;
    let mut last: Option<usize> = None;
    let timed = d.genome.timed_refractory;
    let mut release = f64::NEG_INFINITY;
    let mut tr = SomaTrace::new();
    for (k, &i_k) in s.current.iter().enumerate() {
        let used = st.decay(&r.at);
        let val =
            sf::quantise((i_k - used) / cd.i_half, d.genome.dac_bits, cfg.converters) * cd.i_half;
        let t_w =
            (k as f64 * dt + lat + sf::host_jitter_ms(cfg, &mut trng)).max(k as f64 * dt + 1e-6);
        let end = (k + 1) as f64 * dt + 1e-9;
        let mut fired = false;
        loop {
            let t = (tick + 1) as f64 * h_v;
            if t > end {
                break;
            }
            tick += 1;
            let i_in = if t >= t_w { val } else { i_prev };
            if pending.is_some_and(|tp| t >= tp) {
                pending = None;
                v = inst.reset_mv;
                if pending_kick {
                    u += cd.kick * inst.g_kick;
                }
                tr.track(v, u);
                continue;
            }
            let f = f_chip(cd, &inst, v);
            let mut nv = v + h_v * (f - cd.e_u * inst.g_u * u + inst.g_i * i_in + inst.i_os);
            if inst.noise_mv > 0.0 {
                nv += inst.noise_mv * util::normal(&mut nrng);
            }
            v = (cd.v_mid + (nv - cd.v_mid) * inst.p_leak_v).clamp(v_lo, v_hi);
            while next_u <= t + 1e-9 {
                u = cd.u_mid + inst.u_p * (u - cd.u_mid) + inst.u_g * (v - cd.v_mid) + inst.u_os;
                if u < u_lo || u > u_hi {
                    u = u.clamp(u_lo, u_hi);
                    tr.u_railed += 1;
                }
                next_u += h_u;
            }
            if pending.is_none() && v >= p.v_th + inst.cmp_off_mv {
                let blocked = if timed {
                    t < release
                } else {
                    fired || last.is_some_and(|ks| refr.is_some_and(|n| k - ks <= n))
                };
                if !blocked {
                    fired = true;
                    last = Some(k);
                    if timed {
                        release = t + r.refractory_ms + sf::host_jitter_ms(cfg, &mut trng);
                    }
                    tr.spikes.push(t);
                }
                match d.genome.reset {
                    ResetMode::Chip => {
                        v = inst.reset_mv;
                        if !blocked {
                            u += cd.kick * inst.g_kick;
                        }
                    }
                    ResetMode::Host => {
                        pending =
                            Some(t + lat + sf::host_jitter_ms(cfg, &mut trng).max(-lat * 0.9));
                        pending_kick = !blocked;
                    }
                }
            }
            tr.track(v, u);
        }
        i_prev = val;
        st.commit(&r.at, fired);
    }
    tr.ticks = tick as usize;
    tr
}

/// Run a design (host or chip instance) on one stimulus.
pub fn run_design(
    d: &SomaDesign,
    r: &SomaReference,
    s: &SomaStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> SomaTrace {
    match (&d.chip, d.genome.fimpl) {
        (_, FImpl::HostEngine) => engine(r, &s.current),
        (_, FImpl::HostFine) => converged(r, &s.current, HOST_FINE_H_MS, None),
        (Some(cd), _) => simulate_chip(d, cd, r, s, dev, cfg),
        (None, _) => SomaTrace::new(),
    }
}

/// Functional (against the engine) and biological (against the converged
/// model) metrics of one instance over a suite.
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    d: &SomaDesign,
    r: &SomaReference,
    stims: &[SomaStimulus],
    eng: &[SomaTrace],
    conv: &[SomaTrace],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    th: &SomaThresholds,
) -> (SomaMetrics, SomaMetrics) {
    let mut mf = SomaMetrics::default();
    let mut mb = SomaMetrics::default();
    let (mut railed, mut ticks) = (0usize, 0usize);
    let (mut sf_, mut sb) = (Vec::new(), Vec::new());
    for (i, s) in stims.iter().enumerate() {
        let c = run_design(d, r, s, dev, cfg);
        railed += c.u_railed;
        ticks += c.ticks;
        let cq = to_steps(&c.spikes, r.dt_ms);
        score_one(&mut mf, &mut sf_, s, &cq, &eng[i].spikes, &th.functional);
        score_one(
            &mut mb,
            &mut sb,
            s,
            &c.spikes,
            &conv[i].spikes,
            &th.biological,
        );
    }
    finish_steps(&mut mf, &sf_, &th.functional);
    finish_steps(&mut mb, &sb, &th.biological);
    let rail = railed as f64 / ticks.max(1) as f64;
    mf.u_rail = rail;
    mb.u_rail = rail;
    (mf, mb)
}

// ---------------------------------------------------------------- biology

/// A single-compartment conductance-based neuron after Pospischil et al.
/// (2008): leak, Traub-Miles Na and delayed-rectifier K, and a slow
/// M-type K current. mS/cm2, mV, uF/cm2, ms, uA/cm2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HhParams {
    pub name: String,
    pub source: String,
    pub c_m: f64,
    pub g_leak: f64,
    pub e_leak: f64,
    pub g_na: f64,
    pub e_na: f64,
    pub g_kd: f64,
    pub e_k: f64,
    pub g_m: f64,
    pub tau_max: f64,
    pub v_t: f64,
}

impl HhParams {
    pub fn pospischil_rs() -> Self {
        Self {
            name: "Pospischil RS".into(),
            source: "Pospischil et al. (2008) Biol Cybern 99:427, regular-spiking cell (values as cited; verify against the paper's table)".into(),
            c_m: 1.0,
            g_leak: 0.1,
            e_leak: -70.0,
            g_na: 50.0,
            e_na: 50.0,
            g_kd: 5.0,
            e_k: -90.0,
            g_m: 0.07,
            tau_max: 1000.0,
            v_t: -56.2,
        }
    }

    pub fn pospischil_fs() -> Self {
        Self {
            name: "Pospischil FS".into(),
            source: "Pospischil et al. (2008) Biol Cybern 99:427, fast-spiking cell, no M current (values as cited; verify against the paper's table)".into(),
            c_m: 1.0,
            g_leak: 0.15,
            e_leak: -70.0,
            g_na: 50.0,
            e_na: 50.0,
            g_kd: 10.0,
            e_k: -90.0,
            g_m: 0.0,
            tau_max: 1000.0,
            v_t: -63.0,
        }
    }

    /// The conductance-based reference matched to a preset (RS and FS only).
    pub fn for_preset(preset: &str) -> Option<Self> {
        match preset {
            "RS" => Some(Self::pospischil_rs()),
            "FS" => Some(Self::pospischil_fs()),
            _ => None,
        }
    }
}

fn efun(x: f64) -> f64 {
    if x.abs() < 1e-6 {
        1.0 - x / 2.0
    } else {
        x / x.exp_m1()
    }
}

/// am, bm, ah, bh, an, bn, p_inf, 1 / tau_p at v.
fn hh_rates(p: &HhParams, v: f64) -> [f64; 8] {
    let vt = v - p.v_t;
    let w = v + 35.0;
    [
        1.28 * efun(-(vt - 13.0) / 4.0),
        1.4 * efun((vt - 40.0) / 5.0),
        0.128 * (-(vt - 17.0) / 18.0).exp(),
        4.0 / (1.0 + (-(vt - 40.0) / 5.0).exp()),
        0.16 * efun(-(vt - 15.0) / 5.0),
        0.5 * (-(vt - 10.0) / 40.0).exp(),
        1.0 / (1.0 + (-w / 10.0).exp()),
        (3.3 * (w / 20.0).exp() + (-w / 20.0).exp()) / p.tau_max,
    ]
}

fn hh_deriv(p: &HhParams, s: [f64; 5], i: f64) -> [f64; 5] {
    let [v, m, h, n, q] = s;
    let r = hh_rates(p, v);
    let ion = p.g_leak * (v - p.e_leak)
        + p.g_na * m * m * m * h * (v - p.e_na)
        + p.g_kd * n * n * n * n * (v - p.e_k)
        + p.g_m * q * (v - p.e_k);
    [
        (i - ion) / p.c_m,
        r[0] * (1.0 - m) - r[1] * m,
        r[2] * (1.0 - h) - r[3] * h,
        r[4] * (1.0 - n) - r[5] * n,
        (r[6] - q) * r[7],
    ]
}

/// RK4 sub-step of the conductance-based reference (ms).
pub const HH_H_MS: f64 = 0.01;
const HH_SPIKE_MV: f64 = -20.0;
const HH_REARM_MV: f64 = -40.0;

/// Integrate the conductance-based model (RK4 at `h`, current held per
/// engine step). Spikes are upward crossings of -20 mV.
pub fn hh_run(
    p: &HhParams,
    s0: [f64; 5],
    current: &[f64],
    dt: f64,
    h: f64,
    mut fine: Option<&mut Vec<f64>>,
) -> SomaTrace {
    let n_sub = ((dt / h).round() as usize).max(1);
    let h = dt / n_sub as f64;
    let mut s = s0;
    let mut armed = s[0] < HH_REARM_MV;
    let mut tr = SomaTrace::new();
    tr.ticks = current.len() * n_sub;
    for (k, &i) in current.iter().enumerate() {
        for j in 0..n_sub {
            let v0 = s[0];
            s = hh_rk4(p, s, i, h);
            let t = k as f64 * dt + (j + 1) as f64 * h;
            if armed && v0 < HH_SPIKE_MV && s[0] >= HH_SPIKE_MV {
                tr.spikes
                    .push(t - h * (s[0] - HH_SPIKE_MV) / (s[0] - v0).max(1e-12));
                armed = false;
            }
            if s[0] < HH_REARM_MV {
                armed = true;
            }
            tr.track(s[0], 0.0);
            if let Some(f) = fine.as_deref_mut() {
                f.push(s[0]);
            }
        }
        tr.v.push(s[0]);
    }
    tr
}

/// The resting state: 3 s at zero current from the leak reversal.
pub fn hh_rest(p: &HhParams) -> [f64; 5] {
    let v = p.e_leak;
    let r = hh_rates(p, v);
    let mut s = [
        v,
        r[0] / (r[0] + r[1]),
        r[2] / (r[2] + r[3]),
        r[4] / (r[4] + r[5]),
        r[6],
    ];
    for _ in 0..(3000 * 40) {
        s = hh_rk4(p, s, 0.0, 0.025);
    }
    s
}

fn hh_rk4(p: &HhParams, s: [f64; 5], i: f64, h: f64) -> [f64; 5] {
    let add = |a: [f64; 5], k: [f64; 5], f: f64| {
        let mut o = a;
        for (x, d) in o.iter_mut().zip(k) {
            *x += f * d;
        }
        o
    };
    let k1 = hh_deriv(p, s, i);
    let k2 = hh_deriv(p, add(s, k1, h / 2.0), i);
    let k3 = hh_deriv(p, add(s, k2, h / 2.0), i);
    let k4 = hh_deriv(p, add(s, k3, h), i);
    let mut o = s;
    for q in 0..5 {
        o[q] += h / 6.0 * (k1[q] + 2.0 * k2[q] + 2.0 * k3[q] + k4[q]);
    }
    o
}

type RunFn<'a> = dyn Fn(&[f64], Option<&mut Vec<f64>>) -> SomaTrace + Sync + 'a;

/// Electrophysiology of one model (PROPOSED protocol).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelProfile {
    pub model: String,
    pub units: String,
    pub rheobase: f64,
    /// The current unit of the protocols (the model's own rheobase, or the
    /// reference's for a verdict).
    pub unit: f64,
    /// (multiple of unit, steady-state rate Hz).
    pub fi: Vec<(f64, f64)>,
    pub init_rate_2x: f64,
    pub adapt_2x: f64,
    pub burst_2x: f64,
    /// (multiple, first-spike latency ms).
    pub latency_ms: Vec<(f64, f64)>,
    pub half_width_ms: Option<f64>,
    pub noise_rate_hz: f64,
    #[serde(skip)]
    pub noise_spikes: Vec<f64>,
    /// (phase, phase advance) for a 1 ms pulse of one unit at 1.5 units.
    pub prc: Vec<(f64, f64)>,
    pub prc_min: f64,
    pub prc_max: f64,
    pub prc_type: String,
    /// (Hz, mV per unit of sinusoidal current at rest).
    pub impedance: Vec<(f64, f64)>,
    pub resonance_hz: f64,
    pub resonance_q: f64,
    /// (multiple, spikes within 300 ms of release of a 500 ms step).
    pub rebound: Vec<(f64, usize)>,
}

pub const FI_MULTS: [f64; 5] = [1.1, 1.5, 2.0, 3.0, 4.0];
const RES_FREQS: [f64; 10] = [0.5, 1.0, 2.0, 3.0, 5.0, 8.0, 12.0, 20.0, 30.0, 50.0];
const STEP_PRE_MS: f64 = 100.0;
const STEP_MS: f64 = 1000.0;

fn step_current(dt: f64, amp: f64, pre: f64, dur: f64, post: f64) -> Vec<f64> {
    let n = |ms: f64| sf::steps_for(ms, dt);
    let mut c = vec![0.0; n(pre + dur + post)];
    for x in &mut c[n(pre)..n(pre + dur)] {
        *x = amp;
    }
    c
}

fn fires(run: &RunFn, dt: f64, amp: f64) -> bool {
    let tr = run(&step_current(dt, amp, STEP_PRE_MS, STEP_MS, 0.0), None);
    tr.spikes.iter().any(|&t| t >= STEP_PRE_MS)
}

/// Smallest 1 s step that fires, by bisection.
pub fn find_rheobase(run: &RunFn, dt: f64, guess: f64) -> f64 {
    let mut hi = guess.max(1e-3);
    let mut n = 0;
    while !fires(run, dt, hi) && n < 20 {
        hi *= 2.0;
        n += 1;
    }
    let mut lo = 0.0;
    for _ in 0..18 {
        let mid = 0.5 * (lo + hi);
        if fires(run, dt, mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

/// Spike half-width from a fine trace (step `h` ms): from the first
/// crossing of half amplitude (between the AP threshold, dV/dt = 20 mV/ms,
/// and the peak) to the next fall below it.
pub fn half_width(f: &[f64], h: f64, from_ms: f64) -> Option<f64> {
    let start = ((from_ms / h) as usize).max(1);
    let i_thr = (start..f.len()).find(|&i| (f[i] - f[i - 1]) / h >= 20.0)?;
    let span = ((5.0 / h) as usize).max(2);
    let end = (i_thr + span).min(f.len());
    let (i_pk, &pk) = f[i_thr..end]
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, x)| (i + i_thr, x))?;
    let base = f[i_thr - 1];
    let half = 0.5 * (base + pk);
    let i_up = (i_thr..=i_pk).find(|&i| f[i] >= half)?;
    let t_up = if i_up > 0 && f[i_up] > f[i_up - 1] {
        (i_up - 1) as f64 + (half - f[i_up - 1]) / (f[i_up] - f[i_up - 1])
    } else {
        i_up as f64
    };
    let i_dn = (i_pk + 1..f.len()).find(|&i| f[i] < half)?;
    let t_dn = (i_dn - 1) as f64 + (f[i_dn - 1] - half) / (f[i_dn - 1] - f[i_dn]).max(1e-12);
    Some((t_dn - t_up) * h)
}

/// The PROPOSED electrophysiology protocol. `full` adds the PRC,
/// resonance and rebound.
#[allow(clippy::too_many_arguments)]
pub fn profile(
    name: &str,
    units: &str,
    run: &RunFn,
    dt: f64,
    guess: f64,
    unit: Option<f64>,
    fine_h: Option<f64>,
    noise_seed: u64,
    full: bool,
) -> ModelProfile {
    let rheobase = find_rheobase(run, dt, guess);
    let unit = unit.unwrap_or(rheobase);
    let mut pr = ModelProfile {
        model: name.into(),
        units: units.into(),
        rheobase,
        unit,
        ..Default::default()
    };
    for &m in &FI_MULTS {
        let mut fine = Vec::new();
        let want_fine = fine_h.is_some() && (m - 2.0).abs() < 1e-9;
        let tr = run(
            &step_current(dt, m * unit, STEP_PRE_MS, STEP_MS, 100.0),
            if want_fine { Some(&mut fine) } else { None },
        );
        let f = step_features(&tr.spikes, STEP_PRE_MS, STEP_MS);
        pr.fi.push((m, f.rate_ss));
        if (m - 2.0).abs() < 1e-9 {
            pr.init_rate_2x = f.rate_init;
            pr.adapt_2x = f.adapt;
            pr.burst_2x = f.burst;
            if let Some(h) = fine_h {
                pr.half_width_ms = half_width(&fine, h, STEP_PRE_MS);
            }
        }
        pr.latency_ms.push((m, f.latency));
    }
    let mut rng = fastrand::Rng::with_seed(noise_seed);
    let z = sf::ou(&mut rng, sf::steps_for(5000.0, dt), dt, 0.0, 1.0);
    let noise: Vec<f64> = z.iter().map(|x| unit * (1.2 + 0.6 * x)).collect();
    let tr = run(&noise, None);
    pr.noise_rate_hz = tr.spikes.len() as f64 / 5.0;
    pr.noise_spikes = tr.spikes;
    if !full {
        return pr;
    }
    // PRC at 1.5 units: 1 ms pulses of one unit at phases of the first ISI
    // after 1 s of firing.
    let base_c = step_current(dt, 1.5 * unit, STEP_PRE_MS, 1700.0, 0.0);
    let base = run(&base_c, None);
    let t_ref = STEP_PRE_MS + 1000.0;
    if let Some(i0) = base.spikes.iter().position(|&t| t >= t_ref)
        && i0 + 1 < base.spikes.len()
    {
        let (t0, t1) = (base.spikes[i0], base.spikes[i0 + 1]);
        let period = t1 - t0;
        for j in 0..10 {
            let ph = 0.05 + 0.1 * j as f64;
            let kp = ((t0 + ph * period) / dt).floor() as usize;
            let mut c = base_c.clone();
            if kp < c.len() {
                c[kp] += unit;
            }
            let tp = run(&c, None);
            if let Some(&t1p) = tp.spikes.iter().find(|&&t| t > t0 + 1e-6) {
                pr.prc.push((ph, (period - (t1p - t0)) / period));
            }
        }
    }
    pr.prc_min = pr.prc.iter().map(|x| x.1).fold(f64::INFINITY, f64::min);
    pr.prc_max = pr.prc.iter().map(|x| x.1).fold(f64::NEG_INFINITY, f64::max);
    pr.prc_type = if pr.prc.is_empty() {
        "no steady firing".into()
    } else if pr.prc_min < -0.02 {
        "type II (early pulses delay the next spike)".into()
    } else {
        "type I (advances only)".into()
    };
    for &f in &RES_FREQS {
        let cyc = 1000.0 / f;
        let settle = (2.0 * cyc).max(500.0);
        let meas = (3.0 * cyc).max(1000.0);
        let meas = (meas / cyc).ceil() * cyc;
        let n_s = sf::steps_for(settle, dt);
        let n_m = sf::steps_for(meas, dt);
        let c: Vec<f64> = (0..n_s + n_m)
            .map(|k| {
                0.1 * unit * (std::f64::consts::TAU * f * (k as f64 + 1.0) * dt / 1000.0).sin()
            })
            .collect();
        let tr = run(&c, None);
        let v = &tr.v[n_s..];
        let mean = v.iter().sum::<f64>() / v.len().max(1) as f64;
        let amp = {
            let (mut x, mut y) = (0.0, 0.0);
            for (k, s) in v.iter().map(|x| x - mean).enumerate() {
                let ph = std::f64::consts::TAU * f * ((n_s + k) as f64 + 1.0) * dt / 1000.0;
                x += s * ph.cos();
                y += s * ph.sin();
            }
            2.0 * (x * x + y * y).sqrt() / v.len().max(1) as f64
        };
        pr.impedance.push((f, amp / 0.1));
    }
    let (fr, zmax) = pr
        .impedance
        .iter()
        .copied()
        .fold((0.0, 0.0), |b, x| if x.1 > b.1 { x } else { b });
    pr.resonance_hz = fr;
    pr.resonance_q = zmax / pr.impedance.first().map_or(1.0, |x| x.1).max(1e-12);
    for &m in &[-1.0, -3.0] {
        let c = step_current(dt, m * unit, 200.0, 500.0, 400.0);
        let tr = run(&c, None);
        pr.rebound.push((
            m,
            window(&tr.spikes, 700.0, 700.0 + REBOUND_WINDOW_MS).len(),
        ));
    }
    pr
}

// ------------------------------------------------- conductance model on the FPAA

/// How the conductance-based model is laid onto AN231E04s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HhForm {
    /// Every rate function alpha_x, beta_x in its own 8-bit LUT.
    Dynamic,
    /// Na activation instantaneous: m_inf^3 in one LUT.
    MInstant,
    /// As MInstant with four functions per LUT (64 entries, 6-bit V),
    /// refreshed round-robin.
    Mux4,
    /// Control: exact functions and products, forward Euler at the chip's
    /// clock, no device errors (separates the integration error from the
    /// quantisation and mismatch).
    IdealEuler,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HhFpaaDesign {
    pub name: String,
    pub description: String,
    pub form: HhForm,
    pub v_bits: u8,
    pub f_clk_hz: f64,
    pub functions: Vec<String>,
    pub integrators: u32,
    pub multipliers: u32,
    pub opamps: u32,
    pub sars: u32,
    pub luts: u32,
    pub chips: u32,
    pub limited_by: String,
    pub inter_chip_links: u32,
    pub assumed: Vec<String>,
}

const HH_V_LO: f64 = -100.0;
const HH_V_HI: f64 = 60.0;
const HH_VE_FS: f64 = 150.0;
const HH_I_FS: f64 = 500.0;
const HH_F_CLK: f64 = 100_000.0;

fn hh_functions(p: &HhParams, form: HhForm) -> Vec<&'static str> {
    let mut f = match form {
        HhForm::Dynamic | HhForm::IdealEuler => vec!["alpha_m", "beta_m"],
        _ => vec!["m_inf^3"],
    };
    f.extend(["alpha_h", "beta_h", "alpha_n", "beta_n"]);
    if p.g_m > 0.0 {
        f.extend(["p_inf", "1/tau_p"]);
    }
    f
}

fn hh_fn_value(p: &HhParams, name: &str, v: f64) -> f64 {
    let r = hh_rates(p, v);
    match name {
        "alpha_m" => r[0],
        "beta_m" => r[1],
        "m_inf^3" => (r[0] / (r[0] + r[1])).powi(3),
        "alpha_h" => r[2],
        "beta_h" => r[3],
        "alpha_n" => r[4],
        "beta_n" => r[5],
        "p_inf" => r[6],
        _ => r[7],
    }
}

pub fn hh_design(p: &HhParams, form: HhForm, dev: &DeviceModel) -> HhFpaaDesign {
    let fns = hh_functions(p, form);
    let nf = fns.len() as u32;
    let has_m = u32::from(p.g_m > 0.0);
    let dynamic = matches!(form, HhForm::Dynamic | HhForm::IdealEuler);
    let gates_dyn = if dynamic { 3 } else { 2 } + has_m;
    let integrators = 1 + gates_dyn;
    // Gate updates: (alpha + beta) x per alpha/beta gate, (p_inf - p) / tau_p.
    let gate_mults = gates_dyn;
    let na = if dynamic { 4 } else { 2 };
    let multipliers = gate_mults + na + 3 + has_m;
    let sums = gates_dyn - has_m + 2;
    let mux = form == HhForm::Mux4;
    let luts = if mux { nf.div_ceil(4) } else { nf };
    let opamps = integrators + nf + multipliers + sums + if mux { nf } else { 0 };
    let sars = luts + multipliers;
    let by_op = opamps.div_ceil(dev.opamps);
    let by_sar = sars.div_ceil(dev.sars);
    let by_lut = luts.div_ceil(dev.luts);
    let (chips, by) = [
        (by_lut, "one LUT per chip"),
        (by_sar, "SARs (one per LUT and per multiplier)"),
        (by_op, "op-amps"),
    ]
    .into_iter()
    .max_by_key(|x| x.0)
    .unwrap_or((1, "op-amps"));
    let mut assumed = vec![
        format!(
            "membrane and gates clocked at {:.0} kHz (forward Euler, h = {} ms)",
            HH_F_CLK / 1000.0,
            1000.0 / HH_F_CLK
        ),
        "SAR conversion and LUT lookup within one tick".into(),
        format!("currents scaled to +-{HH_I_FS} uA/cm2 and V - E to +-{HH_VE_FS} mV at full scale"),
        "Multiplier CAM: one operand through an 8-bit SAR".into(),
        "V distributed to every chip through I/O cells (one link per chip, buffered)".into(),
    ];
    if mux {
        assumed.push("one LUT addressed as four 64-entry tables (function select in the top two address bits), each function refreshed every fourth tick and held".into());
    }
    HhFpaaDesign {
        name: match form {
            HhForm::Dynamic => "hh/dynamic/8-bit".into(),
            HhForm::MInstant => "hh/m-instant/8-bit".into(),
            HhForm::Mux4 => "hh/m-instant/mux4-6-bit".into(),
            HhForm::IdealEuler => "hh/control/ideal-euler".into(),
        },
        description: match form {
            HhForm::Dynamic => "every alpha and beta in its own LUT (one function per chip)".into(),
            HhForm::MInstant => "Na activation made instantaneous: m_inf^3 in one LUT".into(),
            HhForm::Mux4 => "as m-instant with four 6-bit tables time-multiplexed through each LUT".into(),
            HhForm::IdealEuler => "control, not a design: exact functions and products, Euler at the chip clock, no device errors".into(),
        },
        form,
        v_bits: if mux { 6 } else { 8 },
        f_clk_hz: HH_F_CLK,
        functions: fns.iter().map(|s| s.to_string()).collect(),
        integrators,
        multipliers,
        opamps,
        sars,
        luts,
        chips,
        limited_by: by.into(),
        inter_chip_links: 2 * chips.saturating_sub(1),
        assumed,
    }
}

struct HhChip {
    tables: Vec<(Vec<f64>, f64)>,
    names: Vec<&'static str>,
    g_fn: Vec<f64>,
    os_fn: Vec<f64>,
    sar_off: Vec<f64>,
    g_mul: Vec<f64>,
    g_leak: f64,
    g_cap: f64,
    i_os: f64,
}

fn hh_chip(p: &HhParams, d: &HhFpaaDesign, dev: &DeviceModel, cfg: &SfSimConfig) -> HhChip {
    let names = hh_functions(p, d.form);
    let n = 1usize << d.v_bits;
    let tables = names
        .iter()
        .map(|name| {
            let vals: Vec<f64> = (0..n)
                .map(|i| {
                    hh_fn_value(
                        p,
                        name,
                        HH_V_LO + (HH_V_HI - HH_V_LO) * i as f64 / (n - 1) as f64,
                    )
                })
                .collect();
            let fs = vals.iter().fold(1e-12f64, |m, x| m.max(x.abs()));
            (vals.iter().map(|x| q_lut(x / fs)).collect(), fs)
        })
        .collect();
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("soma-hh-chip")));
    let half_rail = dev.rail_v / 2.0;
    let mut g_fn = Vec::new();
    let mut os_fn = Vec::new();
    let mut sar_off = Vec::new();
    for _ in &names {
        g_fn.push(sf::cap_mismatch(cfg, dev, &mut rng));
        os_fn.push(sf::opamp_offset(cfg, dev, &mut rng));
        let c = if cfg.offsets {
            util::normal(&mut rng) * dev.comparator_offset_sigma_v / half_rail
        } else {
            0.0
        };
        sar_off.push(c * (n - 1) as f64 / 2.0);
    }
    let g_mul = (0..d.multipliers)
        .map(|_| sf::cap_mismatch(cfg, dev, &mut rng))
        .collect();
    HhChip {
        tables,
        names,
        g_fn,
        os_fn,
        sar_off,
        g_mul,
        g_leak: sf::cap_mismatch(cfg, dev, &mut rng),
        g_cap: sf::cap_mismatch(cfg, dev, &mut rng),
        i_os: sf::opamp_offset(cfg, dev, &mut rng) * HH_I_FS,
    }
}

fn q8(x: f64, fs: f64) -> f64 {
    q_lut(x / fs) * fs
}

fn hh_chip_run(
    p: &HhParams,
    d: &HhFpaaDesign,
    c: &HhChip,
    s0: [f64; 5],
    current: &[f64],
    dt: f64,
    mut fine: Option<&mut Vec<f64>>,
) -> SomaTrace {
    let h = 1000.0 / d.f_clk_hz;
    let n_sub = ((dt / h).round() as usize).max(1);
    let h = dt / n_sub as f64;
    let n_codes = (1usize << d.v_bits) as f64;
    let mux = d.form == HhForm::Mux4;
    let exact = d.form == HhForm::IdealEuler;
    let [mut v, mut m, mut hg, mut n, mut q] = s0;
    let mut held: Vec<f64> = vec![0.0; c.names.len()];
    let mut first = true;
    let mut armed = v < HH_REARM_MV;
    let mut tr = SomaTrace::new();
    tr.ticks = current.len() * n_sub;
    let mut tick = 0usize;
    let get = |held: &[f64], nm: &str| -> f64 {
        c.names
            .iter()
            .position(|x| *x == nm)
            .map_or(0.0, |i| held[i])
    };
    for (k, &i_in) in current.iter().enumerate() {
        for j in 0..n_sub {
            for (fi, (tab, fs)) in c.tables.iter().enumerate() {
                if mux && !first && tick % 4 != fi % 4 {
                    continue;
                }
                if exact {
                    held[fi] = hh_fn_value(p, c.names[fi], v);
                    continue;
                }
                let x = (v - HH_V_LO) / (HH_V_HI - HH_V_LO) * (n_codes - 1.0) + c.sar_off[fi];
                let code = (x.round().max(0.0) as usize).min(tab.len() - 1);
                held[fi] = fs * (tab[code] + c.os_fn[fi]) * c.g_fn[fi];
            }
            first = false;
            let mut gm = c.g_mul.iter().copied();
            let mut mul = |a: f64, b: f64, fs: f64| {
                let g = gm.next().unwrap_or(1.0);
                if exact { a * b } else { a * q8(b, fs) * g }
            };
            let (ah, bh, an, bn) = (
                get(&held, "alpha_h"),
                get(&held, "beta_h"),
                get(&held, "alpha_n"),
                get(&held, "beta_n"),
            );
            let mh = if matches!(d.form, HhForm::Dynamic | HhForm::IdealEuler) {
                let (am, bm) = (get(&held, "alpha_m"), get(&held, "beta_m"));
                let dm = am - mul(am + bm, m, 1.0);
                let m2 = mul(m, m, 1.0);
                let m3 = mul(m2, m, 1.0);
                m = (m + h * dm).clamp(0.0, 1.0);
                mul(m3, hg, 1.0)
            } else {
                mul(get(&held, "m_inf^3"), hg, 1.0)
            };
            let i_na = p.g_na * mul(mh, v - p.e_na, HH_VE_FS);
            let n2 = mul(n, n, 1.0);
            let n4 = mul(n2, n2, 1.0);
            let i_kd = p.g_kd * mul(n4, v - p.e_k, HH_VE_FS);
            let dh = ah - mul(ah + bh, hg, 1.0);
            let dn = an - mul(an + bn, n, 1.0);
            let (i_m, dq) = if p.g_m > 0.0 {
                (
                    p.g_m * mul(q, v - p.e_k, HH_VE_FS),
                    mul(get(&held, "p_inf") - q, get(&held, "1/tau_p"), 1.0).max(-1e9),
                )
            } else {
                (0.0, 0.0)
            };
            let (g_leak, i_os, g_cap) = if exact {
                (1.0, 0.0, 1.0)
            } else {
                (c.g_leak, c.i_os, c.g_cap)
            };
            let ion = p.g_leak * g_leak * (v - p.e_leak) + i_na + i_kd + i_m;
            let v0 = v;
            v += h / p.c_m * (i_in - ion + i_os) * g_cap;
            v = v.clamp(HH_V_LO - 20.0, HH_V_HI + 20.0);
            hg = (hg + h * dh).clamp(0.0, 1.0);
            n = (n + h * dn).clamp(0.0, 1.0);
            q = (q + h * dq).clamp(0.0, 1.0);
            let t = k as f64 * dt + (j + 1) as f64 * h;
            if armed && v0 < HH_SPIKE_MV && v >= HH_SPIKE_MV {
                tr.spikes
                    .push(t - h * (v - HH_SPIKE_MV) / (v - v0).max(1e-12));
                armed = false;
            }
            if v < HH_REARM_MV {
                armed = true;
            }
            if let Some(f) = fine.as_deref_mut() {
                f.push(v);
            }
            tick += 1;
        }
        tr.v.push(v);
    }
    tr
}

/// A conductance-based FPAA candidate against the converged model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HhMetrics {
    pub fi_err: f64,
    pub isi_err: f64,
    pub latency_err: f64,
    pub adapt_err: f64,
    pub rheo_err: f64,
    pub width_err: f64,
    pub coincidence: f64,
}

/// Spike half-width, relative (PROPOSED).
pub const WIDTH_LIMIT: f64 = 0.15;

impl HhMetrics {
    pub fn pass(&self, l: &Limits) -> bool {
        self.fi_err <= 1.0
            && self.isi_err <= 1.0
            && self.latency_err <= 1.0
            && self.adapt_err <= l.adapt
            && self.rheo_err <= l.rheo
            && self.width_err <= WIDTH_LIMIT
            && self.coincidence >= l.coincidence
    }
}

fn compare_profiles(c: &ModelProfile, t: &ModelProfile, l: &Limits) -> HhMetrics {
    let mut m = HhMetrics {
        coincidence: coincidence(&t.noise_spikes, &c.noise_spikes, COINCIDENCE_MS),
        rheo_err: (c.rheobase - t.rheobase).abs() / t.rheobase.max(1e-12),
        adapt_err: (c.adapt_2x - t.adapt_2x).abs(),
        isi_err: {
            let isi = |r: f64| if r > 0.0 { 1000.0 / r } else { STEP_MS };
            let ti = isi(t.init_rate_2x);
            (isi(c.init_rate_2x) - ti).abs() / (l.isi_ms + l.isi_rel * ti)
        },
        width_err: match (c.half_width_ms, t.half_width_ms) {
            (Some(a), Some(b)) => (a - b).abs() / b.max(1e-9),
            (None, None) => 0.0,
            _ => f64::INFINITY,
        },
        ..Default::default()
    };
    let x: Vec<f64> = t.fi.iter().map(|p| p.0).collect();
    let rt: Vec<f64> = t.fi.iter().map(|p| p.1).collect();
    let rc: Vec<f64> = c.fi.iter().map(|p| p.1).collect();
    m.fi_err = curve_err(&x, &rt, &rc, 5.0, l.fi, l.fi_shift, 2.0);
    for ((_, lc), (_, lt)) in c.latency_ms.iter().zip(&t.latency_ms) {
        m.latency_err = m
            .latency_err
            .max((lc - lt).abs() / (l.latency_ms + l.latency_rel * lt));
    }
    m
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HhFpaaCandidate {
    pub design: HhFpaaDesign,
    pub metrics: Vec<HhMetrics>,
    pub biological_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BioComparison {
    pub hh: Option<HhParams>,
    /// Engine, converged Izhikevich and (when matched) conductance-based.
    pub profiles: Vec<ModelProfile>,
    /// Spike coincidence on the same rheobase-scaled noise, pairwise.
    pub noise_coincidence: Vec<(String, f64)>,
    pub hh_fpaa: Vec<HhFpaaCandidate>,
    pub notes: Vec<String>,
}

pub fn biology(
    r: &SomaReference,
    dev: &DeviceModel,
    seed: u64,
    seeds: &[u64],
    threads: usize,
    host_jitter_us: f64,
    log: &mut dyn FnMut(&str),
) -> Result<BioComparison> {
    let dt = r.dt_ms;
    let nseed = util::mix(seed, util::tag("soma-bio-noise"));
    let eng_run = |c: &[f64], _f: Option<&mut Vec<f64>>| engine(r, c);
    let conv_run = |c: &[f64], f: Option<&mut Vec<f64>>| converged(r, c, CONVERGED_H_MS, f);
    let hh = HhParams::for_preset(&r.preset);
    let hh_s0 = hh.as_ref().map(hh_rest);
    log("biology: engine and converged Izhikevich profiles");
    let mut jobs: Vec<u8> = vec![0, 1];
    if hh.is_some() {
        jobs.push(2);
    }
    let profiles = sf::par_map(&jobs, threads, |&j| {
        Ok(match j {
            0 => profile(
                "engine Izhikevich (dt 1 ms)",
                "model units",
                &eng_run,
                dt,
                r.rheobase,
                None,
                None,
                nseed,
                true,
            ),
            1 => profile(
                "converged Izhikevich (0.005 ms)",
                "model units",
                &conv_run,
                dt,
                r.rheobase,
                None,
                Some(CONVERGED_H_MS),
                nseed,
                true,
            ),
            _ => {
                let (p, s0) = (hh.as_ref().expect("hh"), hh_s0.expect("hh rest"));
                let run = |c: &[f64], f: Option<&mut Vec<f64>>| hh_run(p, s0, c, dt, HH_H_MS, f);
                profile(
                    &p.name,
                    "uA/cm2",
                    &run,
                    dt,
                    1.0,
                    None,
                    Some(HH_H_MS),
                    nseed,
                    true,
                )
            }
        })
    })?;
    let mut noise_coincidence = Vec::new();
    for i in 0..profiles.len() {
        for j in i + 1..profiles.len() {
            noise_coincidence.push((
                format!("{} vs {}", profiles[i].model, profiles[j].model),
                coincidence(
                    &profiles[i].noise_spikes,
                    &profiles[j].noise_spikes,
                    COINCIDENCE_MS,
                ),
            ));
        }
    }
    let mut hh_fpaa = Vec::new();
    let mut notes = vec![
        "Currents are compared in units of each model's own rheobase (1 s steps); the conductance model is in uA/cm2, the Izhikevich model in its own units.".to_string(),
        "The engine and converged Izhikevich runs include the engine's adaptive threshold and homeostasis; the conductance model adapts only through its M current.".into(),
        "The Izhikevich spike is a reset at 30 mV: its half-width covers the upstroke only, and the engine at dt = 1 ms has no spike shape at all.".into(),
    ];
    if let (Some(p), Some(s0)) = (&hh, hh_s0) {
        let t = &profiles[2];
        let th = SomaThresholds::default();
        for form in [
            HhForm::IdealEuler,
            HhForm::Dynamic,
            HhForm::MInstant,
            HhForm::Mux4,
        ] {
            let d = hh_design(p, form, dev);
            log(&format!(
                "biology: {} on {} device instances",
                d.name,
                seeds.len()
            ));
            let metrics = sf::par_map(seeds, threads, |&s| {
                let cfg = SfSimConfig {
                    host_jitter_us,
                    ..SfSimConfig::device(s)
                };
                let chip = hh_chip(p, &d, dev, &cfg);
                let run =
                    |c: &[f64], f: Option<&mut Vec<f64>>| hh_chip_run(p, &d, &chip, s0, c, dt, f);
                let pr = profile(
                    &d.name,
                    "uA/cm2",
                    &run,
                    dt,
                    t.rheobase,
                    Some(t.unit),
                    Some(1000.0 / d.f_clk_hz),
                    nseed,
                    false,
                );
                Ok(compare_profiles(&pr, t, &th.biological))
            })?;
            let biological_pass = metrics.iter().filter(|m| m.pass(&th.biological)).count();
            hh_fpaa.push(HhFpaaCandidate {
                design: d,
                metrics,
                biological_pass,
            });
        }
    } else {
        notes.push(format!(
            "No conductance-based reference is matched to the {} preset in this harness (RS and FS only); the biological verdict there is against the converged Izhikevich model alone.",
            r.preset
        ));
    }
    Ok(BioComparison {
        hh,
        profiles,
        noise_coincidence,
        hh_fpaa,
        notes,
    })
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaCandidate {
    pub name: String,
    pub description: String,
    pub target: Target,
    pub design: SomaDesign,
    /// On the training suite (tuning instance): against the engine, and
    /// against the converged model.
    pub train_functional: SomaMetrics,
    pub train_biological: SomaMetrics,
    pub heldout_functional: Vec<SomaMetrics>,
    pub heldout_biological: Vec<SomaMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaReport {
    pub schema: u32,
    pub status: String,
    pub reference: SomaReference,
    pub device: String,
    pub thresholds: SomaThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: SomaScales,
    pub candidates: Vec<SomaCandidate>,
    pub recommended: Option<String>,
    pub recommendation: String,
    pub biology: BioComparison,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
    /// Host write latency (MEASURED default, see `sf::HOST_WRITE_LATENCY_US`).
    pub host_latency_us: f64,
    /// Skip the engine-against-biology comparison and the conductance-based
    /// chip designs (the time-multiplex sweep needs only the candidates).
    pub skip_biology: bool,
}

impl Default for SomaExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            host_jitter_us: 20.0,
            host_latency_us: sf::HOST_WRITE_LATENCY_US,
            skip_biology: false,
        }
    }
}

const F_OPTIONS: [f64; 3] = [2000.0, 8000.0, 32000.0];
const U_HEADROOMS: [f64; 2] = [1.25, 2.0];
const TUNE_INSTANCES: u64 = 8;

/// The candidate classes compared, each tuned on the training suite only.
fn classes() -> Vec<(&'static str, &'static str, SomaGenome)> {
    use FImpl::*;
    let g = |fimpl, reset, dac_bits| SomaGenome {
        fimpl,
        f_hz: 2000.0,
        reset,
        dac_bits,
        u_headroom: 1.25,
        timed_refractory: false,
    };
    vec![
        (
            "host/engine",
            "baseline: the host integrates the engine form (two 0.5 ms Euler sub-steps per step); no chip",
            g(HostEngine, ResetMode::Chip, 16),
        ),
        (
            "host/fine",
            "the host integrates the same model at 0.05 ms (20 sub-steps per step); no chip",
            g(HostFine, ResetMode::Chip, 16),
        ),
        (
            "lut-full/chip-reset",
            "TransferFunction LUT over the whole v range plus a constant input; on-chip reset",
            g(LutFull, ResetMode::Chip, 16),
        ),
        (
            "lut-full/host-reset",
            "as lut-full/chip-reset with the reset written by the host",
            g(LutFull, ResetMode::Host, 16),
        ),
        (
            "lut-split/chip-reset",
            "LUT over v < -40 mV through a gain stage, saturating above; on-chip reset",
            g(LutSplit, ResetMode::Chip, 16),
        ),
        (
            "lut-split-pwl/chip-reset",
            "as lut-split with two rectifiers (chords) making the upstroke",
            g(LutSplitPwl, ResetMode::Chip, 16),
        ),
        (
            "lut-split-pwl/host-reset",
            "as lut-split-pwl/chip-reset with the reset written by the host",
            g(LutSplitPwl, ResetMode::Host, 16),
        ),
        (
            "lut-split-pwl/chip-reset/12-bit",
            "as lut-split-pwl/chip-reset with a 12-bit current DAC",
            g(LutSplitPwl, ResetMode::Chip, 12),
        ),
        (
            "lut-split-pwl/chip-reset/timed-refractory",
            "as lut-split-pwl/chip-reset with the refractory period timed in ms from the spike, as in the biology, instead of counted in engine steps",
            SomaGenome {
                timed_refractory: true,
                ..g(LutSplitPwl, ResetMode::Chip, 16)
            },
        ),
        (
            "pwq/chip-reset",
            "convex PWL quadratic: four tangents (three rectifiers), one at the saddle-node",
            g(Pwq, ResetMode::Chip, 16),
        ),
        (
            "pwl1/chip-reset",
            "LIF-like reduced control: two tangents (one rectifier) shifted to keep the rheobase",
            g(Pwl1, ResetMode::Chip, 16),
        ),
    ]
}

/// Tune a class on the training suite: every membrane clock and u
/// headroom, over tuning instances. Returns the engine-first pick (designs
/// failing the functional verdict on any instance ranked below every
/// design passing it, then by the functional worst ratio) and the
/// biology-first pick (the same with the biological verdict). The engine
/// and the converged model differ by more than the biological limits, so a
/// worst ratio over both verdicts would rank by the gap between the two
/// targets rather than by fidelity to either.
#[allow(clippy::too_many_arguments)]
fn tune(
    r: &SomaReference,
    g0: &SomaGenome,
    sc: &SomaScales,
    train: &[SomaStimulus],
    eng: &[SomaTrace],
    conv: &[SomaTrace],
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
    th: &SomaThresholds,
) -> Result<(SomaGenome, SomaGenome)> {
    if !g0.fimpl.on_chip() {
        return Ok((g0.clone(), g0.clone()));
    }
    let gs: Vec<SomaGenome> = F_OPTIONS
        .iter()
        .flat_map(|&f| {
            U_HEADROOMS.iter().map(move |&h| SomaGenome {
                f_hz: f,
                u_headroom: h,
                ..g0.clone()
            })
        })
        .collect();
    let designs = sf::par_map(&gs, threads, |g| synthesize(r, g, sc, dev))?;
    let jobs: Vec<(usize, u64)> = (0..gs.len())
        .flat_map(|i| (0..TUNE_INSTANCES).map(move |k| (i, k)))
        .collect();
    let res = sf::par_map(&jobs, threads, |&(i, k)| {
        let d = &designs[i];
        if !d.violations.is_empty() {
            return Ok((false, false, f64::INFINITY, f64::INFINITY));
        }
        let c = SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("soma-tune") ^ k),
            ..*cfg
        };
        let (mf, mb) = evaluate(d, r, train, eng, conv, dev, &c, th);
        Ok((
            mf.pass(&th.functional),
            mb.pass(&th.biological),
            mf.worst_ratio(&th.functional),
            mb.worst_ratio(&th.biological),
        ))
    })?;
    let mut best_e = (f64::INFINITY, g0.clone());
    let mut best_b = (f64::INFINITY, g0.clone());
    for (i, g) in gs.iter().enumerate() {
        let rs: Vec<&(bool, bool, f64, f64)> = res
            .iter()
            .zip(&jobs)
            .filter(|(_, j)| j.0 == i)
            .map(|(x, _)| x)
            .collect();
        let wf = rs.iter().map(|x| x.2).fold(0.0, f64::max);
        let wb = rs.iter().map(|x| x.3).fold(0.0, f64::max);
        let fa = rs.iter().all(|x| x.0);
        let ba = rs.iter().all(|x| x.1);
        let ke = if fa { wf } else { FUNCTIONAL_FAIL_RANK + wf };
        let kb = if ba { wb } else { FUNCTIONAL_FAIL_RANK + wb };
        if ke < best_e.0 - 1e-12 {
            best_e = (ke, g.clone());
        }
        if kb < best_b.0 - 1e-12 {
            best_b = (kb, g.clone());
        }
    }
    Ok((best_e.1, best_b.1))
}

pub fn run(
    bio: &AarnnBioParams,
    dt_ms: f64,
    dev: &DeviceModel,
    cfg: &SomaExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<SomaReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = SomaReference::from_bio(bio, dt_ms)?;
    let th = SomaThresholds::default();
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    let eng = |st: &[SomaStimulus]| -> Vec<SomaTrace> {
        st.iter().map(|s| engine(&r, &s.current)).collect()
    };
    let conv = |st: &[SomaStimulus]| {
        sf::par_map(st, cfg.threads, |s| {
            Ok(converged(&r, &s.current, CONVERGED_H_MS, None))
        })
    };
    let (train_e, held_e) = (eng(&train), eng(&heldout));
    let (train_c, held_c) = (conv(&train)?, conv(&heldout)?);
    let all: Vec<&SomaTrace> = train_e.iter().chain(&train_c).collect();
    let sc = scales(&r, &all, &train);
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        host_latency_us: cfg.host_latency_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("soma-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("soma-heldout-device") ^ i))
        .collect();
    let n = seeds.len();
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let (ge, gb) = tune(
            &r,
            &g0,
            &sc,
            &train,
            &train_e,
            &train_c,
            dev,
            &tune_cfg,
            cfg.threads,
            &th,
        )?;
        let picks = if ge == gb {
            vec![(name.to_string(), Target::Both, ge)]
        } else {
            vec![
                (format!("{name}/engine-tuned"), Target::Engine, ge),
                (format!("{name}/bio-tuned"), Target::Biology, gb),
            ]
        };
        for (nm, target, g) in picks {
            let design = synthesize(&r, &g, &sc, dev)?;
            let (tf, tb) = evaluate(&design, &r, &train, &train_e, &train_c, dev, &tune_cfg, &th);
            let held = sf::par_map(&seeds, cfg.threads, |&s| {
                let c = SfSimConfig {
                    host_jitter_us: cfg.host_jitter_us,
                    host_latency_us: cfg.host_latency_us,
                    ..SfSimConfig::device(s)
                };
                Ok(evaluate(
                    &design, &r, &heldout, &held_e, &held_c, dev, &c, &th,
                ))
            })?;
            let (hf, hb): (Vec<SomaMetrics>, Vec<SomaMetrics>) = held.into_iter().unzip();
            let functional_pass = hf.iter().filter(|m| m.pass(&th.functional)).count();
            let biological_pass = hb.iter().filter(|m| m.pass(&th.biological)).count();
            log(&format!(
                "{nm}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}"
            ));
            candidates.push(SomaCandidate {
                name: nm,
                description: description.into(),
                target,
                design,
                train_functional: tf,
                train_biological: tb,
                heldout_functional: hf,
                heldout_biological: hb,
                functional_pass,
                biological_pass,
            });
        }
    }
    let (recommended, recommendation) = recommend(&candidates, n);
    let biology = if cfg.skip_biology {
        BioComparison {
            hh: None,
            profiles: Vec::new(),
            noise_coincidence: Vec::new(),
            hh_fpaa: Vec::new(),
            notes: vec!["skipped".into()],
        }
    } else {
        biology(
            &r,
            dev,
            cfg.seed,
            &seeds,
            cfg.threads,
            cfg.host_jitter_us,
            log,
        )?
    };
    Ok(SomaReport {
        schema: SOMA_SCHEMA,
        status: "SIMULATED".into(),
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED)",
                cfg.host_latency_us,
                cfg.host_jitter_us
            ),
            "the host computes the adaptive-threshold offset exactly as the engine does, from the chip's spikes, and writes I - thr through the current DAC once per step (phase-locked)".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV, comparator offset 0.78 mV, 300 nV/rtHz noise, the measured integrator leak per section".into(),
            "the TransferFunction CAM: 8-bit SAR code round((x + 1) / 2 x 255), output round(x 127) / 127; one LUT per chip".into(),
            "the u section samples v after the v integrator's update in the same tick (u from the new v, as the engine)".into(),
            "on-chip reset: a comparator-controlled switch resets the v integrator to c and kicks u by d in the detecting tick (ASSUMED layout)".into(),
            format!("converged reference: forward Euler at {CONVERGED_H_MS} ms, refractoriness {} ms, threshold offset decaying continuously", r.refractory_ms),
            "biology: Pospischil et al. (2008) parameters as cited from the paper (RS: gL 0.1, EL -70, gNa 50, gKd 5, gM 0.07 mS/cm2, tau_max 1000 ms, VT -56.2 mV; FS: gL 0.15, gKd 10, gM 0, VT -63 mV); PROPOSED references, to be checked against the paper's table".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        reference: r,
        candidates,
        recommended,
        recommendation,
        biology,
    })
}

/// Pick the recommended on-chip design: biological verdict on every
/// instance first (never recommend a design that fails it), then the
/// functional verdict, then instances per chip, op-amps and clock.
fn recommend(cands: &[SomaCandidate], n: usize) -> (Option<String>, String) {
    let faithful: Vec<&SomaCandidate> = cands
        .iter()
        .filter(|c| c.design.chip.is_some() && c.biological_pass == n)
        .collect();
    let best = faithful.iter().min_by(|a, b| {
        let key = |c: &SomaCandidate| {
            (
                usize::from(c.functional_pass != n),
                u32::MAX - c.design.resources.per_chip,
                c.design.resources.opamps,
                c.design.chip.as_ref().map_or(0, |x| x.f_v_hz as u64),
            )
        };
        key(a).cmp(&key(b))
    });
    match best {
        Some(c) => {
            let cd = c.design.chip.as_ref().expect("chip");
            (
                Some(c.name.clone()),
                format!(
                    "{} passes the biological verdict on {n}/{n} held-out instances and the functional verdict on {}/{n}, at {:.0} Hz with {} op-amps, {} comparators, {} SAR(s) and {} LUT(s): {} per chip (limited by {}).{}",
                    c.name,
                    c.functional_pass,
                    cd.f_v_hz,
                    c.design.resources.opamps,
                    c.design.resources.comparators,
                    c.design.resources.sars,
                    c.design.resources.luts,
                    c.design.resources.per_chip,
                    c.design.resources.limited_by,
                    if c.design.resources.luts > 0 {
                        " A LUT-based soma takes the chip's one LUT, so no second one fits on the chip whatever else is free."
                    } else {
                        ""
                    }
                ),
            )
        }
        None => {
            let best = cands
                .iter()
                .filter(|c| c.design.chip.is_some())
                .max_by_key(|c| (c.biological_pass, c.functional_pass));
            (
                None,
                format!(
                    "No on-chip design passes the biological verdict on every held-out instance, so none is recommended; the soma stays on the host. The closest is {}.",
                    best.map_or("none".to_string(), |c| format!(
                        "{} (biological {}/{n}, functional {}/{n})",
                        c.name, c.biological_pass, c.functional_pass
                    ))
                ),
            )
        }
    }
}

fn worst(ms: &[SomaMetrics], f: impl Fn(&SomaMetrics) -> f64) -> f64 {
    ms.iter().map(f).fold(0.0, f64::max)
}

fn least(ms: &[SomaMetrics], f: impl Fn(&SomaMetrics) -> f64) -> f64 {
    ms.iter().map(f).fold(1.0, f64::min)
}

fn ratio_s(x: f64) -> String {
    if x.is_finite() {
        format!("{x:.2}")
    } else {
        "inf".into()
    }
}

fn opt(x: Option<f64>, digits: usize) -> String {
    x.map_or("n/a".into(), |v| format!("{v:.digits$}"))
}

/// Markdown summary of a report.
pub fn summary(rep: &SomaReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let p = r.p();
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str(&format!(
        "# Soma membrane on the AN231E04, preset {} (SIMULATED)\n\n",
        r.preset
    ));
    s.push_str(&format!(
        "Reference: the Runner's Izhikevich soma at dt = {} ms (a {}, b {}, c {} mV, d {}, peak {} mV, refractory {} ms, two Euler sub-steps, u from the new v) with the adaptive-threshold offset (tau {} ms, increment {}, clamp [{}, {}], homeostasis gain {}). Rheobase of the bare model {:.3}; stimuli are in rheobase units. Biological reference: the same model converged ({} ms). Device: {}. Held-out verdicts over {n} device instances. All metrics are PROPOSED.\n\n",
        r.dt_ms,
        p.recovery_time_constant_a,
        p.recovery_sensitivity_b,
        p.membrane_reset_potential_c,
        p.recovery_increment_d,
        p.v_th,
        r.refractory_ms,
        r.at.thr_tau_ms,
        r.at.increment,
        r.at.thr_min,
        r.at.thr_max,
        r.at.gain,
        r.rheobase,
        CONVERGED_H_MS,
        rep.device
    ));
    s.push_str("| Design | Tuned for | Clock (Hz) | Functional | Biological | Worst ratio func / bio | F-I func / bio | First ISI func / bio | Rheobase err bio | Coincidence func / bio | Latency func / bio | Adaptation err bio | Per chip |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let (hf, hb) = (&c.heldout_functional, &c.heldout_biological);
        let clock = c
            .design
            .chip
            .as_ref()
            .map_or("host".to_string(), |cd| format!("{:.0}", cd.f_v_hz));
        let per_chip = if c.design.chip.is_some() {
            format!(
                "{} ({})",
                c.design.resources.per_chip, c.design.resources.limited_by
            )
        } else {
            format!(
                "host, {} sub-steps per step",
                c.design.resources.host_substeps_per_step
            )
        };
        s.push_str(&format!(
            "| {} | {} | {} | {}/{n} | {}/{n} | {} / {} | {:.2} / {:.2} | {:.2} / {:.2} | {:.3} | {:.2} / {:.2} | {:.2} / {:.2} | {:.3} | {} |\n",
            c.name,
            match c.target {
                Target::Engine => "engine",
                Target::Biology => "biology",
                Target::Both => "both",
            },
            clock,
            c.functional_pass,
            c.biological_pass,
            ratio_s(worst(hf, |m| m.worst_ratio(&th.functional))),
            ratio_s(worst(hb, |m| m.worst_ratio(&th.biological))),
            worst(hf, |m| m.fi_err),
            worst(hb, |m| m.fi_err),
            worst(hf, |m| m.isi_err),
            worst(hb, |m| m.isi_err),
            worst(hb, |m| m.rheo_err),
            least(hf, |m| m.coincidence),
            least(hb, |m| m.coincidence),
            worst(hf, |m| m.latency_err),
            worst(hb, |m| m.latency_err),
            worst(hb, |m| m.adapt_err),
            per_chip
        ));
    }
    let (f, b) = (&th.functional, &th.biological);
    s.push_str(&format!(
        "\nThresholds (functional / biological): mean rate over each step within one spike, {:.0} / {:.0} % (floor 5 Hz) or a shift of the target F-I curve of at most {:.2} / {:.2} rheobase; first ISI within {} ms + {:.0} % / {} ms + {:.0} %; latency within {} ms + {:.0} % / {} ms + {:.0} % (F-I, first-ISI and latency columns show the error over its allowance), adaptation index {:.2} / {:.2} and burst fraction {:.2} / {:.2} (steps with at least four ISIs on both sides), ramp rheobase {:.2} / {:.2} rheobases, coincidence on noise (+-{COINCIDENCE_MS} ms) at least {:.2} / {:.2}, pulse responses differing {:.0} / {:.0} %, rebound spikes {} / {}, u at a rail {:.1} / {:.1} per mille of ticks. The worst ratio is the largest metric over its threshold (below 1 passes).\n\n",
        100.0 * f.fi, 100.0 * b.fi, f.fi_shift, b.fi_shift, f.isi_ms, 100.0 * f.isi_rel, b.isi_ms, 100.0 * b.isi_rel, f.latency_ms, 100.0 * f.latency_rel, b.latency_ms, 100.0 * b.latency_rel, f.adapt, b.adapt, f.burst, b.burst, f.rheo, b.rheo, f.coincidence, b.coincidence, 100.0 * f.pulse, 100.0 * b.pulse, f.rebound, b.rebound, 1000.0 * f.u_rail, 1000.0 * b.u_rail
    ));
    s.push_str("## Recommendation\n\n");
    s.push_str(&rep.recommendation);
    s.push_str("\n\n");
    let bc = &rep.biology;
    s.push_str("## Engine against biology (references only, no device)\n\n");
    if let Some(hh) = &bc.hh {
        s.push_str(&format!(
            "Conductance-based reference: {}. {}.\n\n",
            hh.name, hh.source
        ));
    }
    let hdr: Vec<&str> = bc.profiles.iter().map(|p| p.model.as_str()).collect();
    s.push_str(&format!(
        "| Measure | {} |\n|---|{}\n",
        hdr.join(" | "),
        "---|".repeat(hdr.len())
    ));
    let row = |s: &mut String, name: &str, f: &dyn Fn(&ModelProfile) -> String| {
        let cells: Vec<String> = bc.profiles.iter().map(f).collect();
        s.push_str(&format!("| {name} | {} |\n", cells.join(" | ")));
    };
    row(&mut s, "rheobase (own units)", &|p| {
        format!("{:.3} {}", p.rheobase, p.units)
    });
    for (i, m) in FI_MULTS.iter().enumerate() {
        row(
            &mut s,
            &format!("steady rate at {m}x rheobase (Hz)"),
            &|p| p.fi.get(i).map_or("n/a".into(), |x| format!("{:.1}", x.1)),
        );
    }
    row(&mut s, "initial rate at 2x (Hz)", &|p| {
        format!("{:.1}", p.init_rate_2x)
    });
    row(&mut s, "adaptation index at 2x", &|p| {
        format!("{:.2}", p.adapt_2x)
    });
    row(&mut s, "burst ISI fraction at 2x", &|p| {
        format!("{:.2}", p.burst_2x)
    });
    for (i, m) in FI_MULTS.iter().enumerate() {
        if (m - 1.5).abs() < 1e-9 || (m - 3.0).abs() < 1e-9 {
            row(&mut s, &format!("first-spike latency at {m}x (ms)"), &|p| {
                p.latency_ms
                    .get(i)
                    .map_or("n/a".into(), |x| format!("{:.1}", x.1))
            });
        }
    }
    row(&mut s, "spike half-width (ms)", &|p| {
        opt(p.half_width_ms, 3)
    });
    row(&mut s, "PRC at 1.5x: min / max advance", &|p| {
        if p.prc.is_empty() {
            "n/a".into()
        } else {
            format!("{:.3} / {:.3}", p.prc_min, p.prc_max)
        }
    });
    row(&mut s, "PRC type", &|p| p.prc_type.clone());
    row(&mut s, "subthreshold resonance (Hz), Q", &|p| {
        format!("{:.1}, {:.2}", p.resonance_hz, p.resonance_q)
    });
    row(&mut s, "rebound spikes after -1x / -3x for 500 ms", &|p| {
        let g = |m: f64| {
            p.rebound
                .iter()
                .find(|x| (x.0 - m).abs() < 1e-9)
                .map_or(0, |x| x.1)
        };
        format!("{} / {}", g(-1.0), g(-3.0))
    });
    row(&mut s, "rate on noise (1.2 +- 0.6 rheobase, Hz)", &|p| {
        format!("{:.1}", p.noise_rate_hz)
    });
    s.push('\n');
    for (pair, c) in &bc.noise_coincidence {
        s.push_str(&format!(
            "- Spike coincidence on the same noise, {pair}: {c:.2}.\n"
        ));
    }
    s.push_str("\nImpedance at rest (mV per rheobase of sinusoidal current):\n\n");
    s.push_str(&format!(
        "| Hz | {} |\n|---|{}\n",
        hdr.join(" | "),
        "---|".repeat(hdr.len())
    ));
    for (i, &fz) in RES_FREQS.iter().enumerate() {
        let cells: Vec<String> = bc
            .profiles
            .iter()
            .map(|p| {
                p.impedance
                    .get(i)
                    .map_or("n/a".into(), |x| format!("{:.2}", x.1))
            })
            .collect();
        s.push_str(&format!("| {fz} | {} |\n", cells.join(" | ")));
    }
    for nt in &bc.notes {
        s.push_str(&format!("\n- {nt}"));
    }
    s.push_str("\n\n");
    if !bc.hh_fpaa.is_empty() {
        s.push_str("## Conductance-based model on AN231E04s\n\n");
        s.push_str(&format!("Biological verdict against the converged conductance model on {n} device instances: F-I (steady rate at multiples of the reference rheobase, two-spike tolerance), first ISI at 2x, latency, adaptation and rheobase with the biological limits above, spike half-width within {:.0} %, coincidence on noise at least {:.2}.\n\n", 100.0 * WIDTH_LIMIT, b.coincidence));
        s.push_str("| Design | Functions (LUTs) | V bits | Multipliers | Integrators | Op-amps | SARs | Chips per neuron (limited by) | Inter-chip links | Biological | F-I (over allowance) | Rheobase err | Half-width err | Coincidence |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
        for c in &bc.hh_fpaa {
            let d = &c.design;
            let w = |f: &dyn Fn(&HhMetrics) -> f64| c.metrics.iter().map(f).fold(0.0, f64::max);
            let lc = c.metrics.iter().map(|m| m.coincidence).fold(1.0, f64::min);
            s.push_str(&format!(
                "| {} | {} ({}) | {} | {} | {} | {} | {} | {} ({}) | {} | {}/{n} | {:.2} | {:.1} % | {} | {:.2} |\n",
                d.name,
                d.functions.len(),
                d.luts,
                d.v_bits,
                d.multipliers,
                d.integrators,
                d.opamps,
                d.sars,
                d.chips,
                d.limited_by,
                d.inter_chip_links,
                c.biological_pass,
                w(&|m| m.fi_err),
                100.0 * w(&|m| m.rheo_err),
                {
                    let x = w(&|m| m.width_err);
                    if x.is_finite() { format!("{:.1} %", 100.0 * x) } else { "no spike".into() }
                },
                lc
            ));
        }
        s.push_str("\nAssumed for these designs:\n\n");
        if let Some(c) = bc.hh_fpaa.first() {
            for a in &c.design.assumed {
                s.push_str(&format!("- {a}\n"));
            }
        }
        if let Some(c) = bc.hh_fpaa.iter().find(|c| c.design.form == HhForm::Mux4) {
            for a in c.design.assumed.iter().skip(5) {
                s.push_str(&format!("- {a}\n"));
            }
        }
        s.push('\n');
    }
    s.push_str("## Codes\n\n| Design | f_v (Hz) | SYS/CAB div | f_u (Hz) | u Cin/Cint/Cout | a, b realised | v range (mV) | u range | F stage | F error sub / up | stage rheobase | violations |\n|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let Some(cd) = &c.design.chip else { continue };
        let st = &cd.stage;
        let kind = if !st.lut.is_empty() {
            let mut k = format!(
                "LUT {:.1}..{:.1} mV, F {:.2} +- {:.2}",
                st.x_mid_mv - st.x_half_mv,
                st.x_mid_mv + st.x_half_mv,
                st.f_mid,
                st.f_half
            );
            for (x, kk) in &st.kinks {
                k.push_str(&format!("; relu({x:.1} mV) x {kk:.3}"));
            }
            k
        } else {
            let mut k = format!("{:.3} + {:.3} v", st.c0, st.s0);
            for (x, kk) in &st.kinks {
                k.push_str(&format!(" + {kk:.3} relu(v - {x:.1})"));
            }
            k
        };
        s.push_str(&format!(
            "| {} | {:.1} | {}/{} | {:.1} | {}/{}/{} | {:.5}, {:.5} | {:.1}..{:.1} | {:.2} +- {:.2} | {} | {:.3} / {:.2} | {:.3} | {} |\n",
            c.name,
            cd.f_v_hz,
            cd.sys_div,
            cd.cab_div,
            cd.f_u_hz,
            cd.u_codes.cin,
            cd.u_codes.cint,
            cd.u_codes.cout,
            cd.a_realised,
            cd.b_realised,
            cd.v_mid - cd.v_half,
            cd.v_mid + cd.v_half,
            cd.u_mid,
            cd.u_half,
            kind,
            st.sub_err,
            st.up_err,
            st.rheobase,
            if c.design.violations.is_empty() {
                "0".to_string()
            } else {
                c.design.violations.join("; ")
            }
        ));
    }
    s.push_str("\n## Layouts not in any decoded design\n\n");
    let mut seen: Vec<String> = Vec::new();
    for c in &rep.candidates {
        for u in &c.design.resources.unseen_layouts {
            if !seen.contains(u) {
                seen.push(u.clone());
            }
        }
    }
    for u in &seen {
        s.push_str(&format!("- {u}\n"));
    }
    s.push_str("\n## Assumptions\n\n");
    for a in &rep.assumptions {
        s.push_str(&format!("- {a}\n"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fpaa_resource_model::An231e04;

    fn reference(preset: &str) -> SomaReference {
        let bio = AarnnBioParams {
            izh_preset: preset.into(),
            ..Default::default()
        };
        SomaReference::from_bio(&bio, 1.0).expect("reference")
    }

    #[test]
    fn rheobase_matches_the_saddle_node() {
        let r = reference("RS");
        assert!((r.rheobase - 4.0).abs() < 1e-9);
        assert!((r.v_star() + 60.0).abs() < 1e-9);
        assert!(
            SomaReference::from_bio(
                &AarnnBioParams {
                    izh_preset: "P".into(),
                    ..AarnnBioParams::default()
                },
                1.0
            )
            .is_err()
        );
    }

    #[test]
    fn engine_matches_the_runner_neuron() {
        let r = reference("RS");
        let c = vec![10.0; 500];
        let tr = engine(&r, &c);
        let mut st = ThrState::default();
        let mut n = Neuron::rest(&r.at);
        let mut sp = Vec::new();
        for (k, &i) in c.iter().enumerate() {
            let used = st.decay(&r.at);
            let f = n.step(&r.at, i, used);
            st.commit(&r.at, f);
            if f {
                sp.push((k as f64 + 0.5) * r.dt_ms);
            }
        }
        assert_eq!(tr.spikes, sp);
        assert!(tr.spikes.len() > 3);
    }

    #[test]
    fn converged_reference_is_converged() {
        let r = reference("RS");
        let c = step_current(1.0, 2.0 * r.rheobase, 100.0, 600.0, 0.0);
        let a = converged(&r, &c, CONVERGED_H_MS, None);
        let b = converged(&r, &c, CONVERGED_H_MS / 2.0, None);
        assert_eq!(a.spikes.len(), b.spikes.len());
        for (x, y) in a.spikes.iter().zip(&b.spikes) {
            assert!((x - y).abs() < 0.25, "{x} vs {y}");
        }
    }

    #[test]
    fn hh_reference_is_converged_and_spikes() {
        let p = HhParams::pospischil_rs();
        let s0 = hh_rest(&p);
        assert!(s0[0] < -60.0 && s0[0] > -80.0, "rest {}", s0[0]);
        let c = step_current(1.0, 3.0, 50.0, 300.0, 0.0);
        let a = hh_run(&p, s0, &c, 1.0, HH_H_MS, None);
        let b = hh_run(&p, s0, &c, 1.0, HH_H_MS / 2.0, None);
        assert!(!a.spikes.is_empty());
        assert_eq!(a.spikes.len(), b.spikes.len());
        for (x, y) in a.spikes.iter().zip(&b.spikes) {
            assert!((x - y).abs() < 0.05, "{x} vs {y}");
        }
    }

    #[test]
    fn coincidence_and_steps() {
        assert_eq!(coincidence(&[], &[], 2.0), 1.0);
        assert!((coincidence(&[10.0, 50.0], &[11.0, 90.0], 2.0) - 0.5).abs() < 1e-12);
        assert_eq!(to_steps(&[3.5, 4.0, 4.01], 1.0), vec![3.5, 3.5, 4.5]);
    }

    #[test]
    fn pwq_keeps_the_rheobase_and_split_lut_is_finer() {
        let r = reference("RS");
        let q = f_stage(&r, FImpl::Pwq, -85.0, 35.0);
        assert!((q.rheobase - r.rheobase).abs() < 0.05, "{}", q.rheobase);
        let full = f_stage(&r, FImpl::LutFull, -85.0, 35.0);
        let split = f_stage(&r, FImpl::LutSplit, -85.0, 35.0);
        assert!(
            split.sub_err < full.sub_err / 3.0,
            "{} vs {}",
            split.sub_err,
            full.sub_err
        );
        let l1 = f_stage(&r, FImpl::Pwl1, -85.0, 35.0);
        assert!((l1.rheobase - r.rheobase).abs() < 0.05, "{}", l1.rheobase);
    }

    #[test]
    fn ideal_chip_at_the_engine_clock_tracks_the_engine() {
        let r = reference("RS");
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 1);
        let e: Vec<SomaTrace> = train.iter().map(|s| engine(&r, &s.current)).collect();
        let all: Vec<&SomaTrace> = e.iter().collect();
        let sc = scales(&r, &all, &train);
        let g = SomaGenome {
            fimpl: FImpl::LutSplitPwl,
            f_hz: 2000.0,
            reset: ResetMode::Chip,
            dac_bits: 16,
            u_headroom: 1.25,
            timed_refractory: false,
        };
        let d = synthesize(&r, &g, &sc, &dev).expect("design");
        assert!(d.violations.is_empty(), "{:?}", d.violations);
        let cfg = SfSimConfig {
            mismatch: false,
            offsets: false,
            noise: false,
            host_timing: false,
            ..SfSimConfig::device(1)
        };
        let s = &train[2];
        let c = run_design(&d, &r, s, &dev, &cfg);
        let ce = to_steps(&c.spikes, r.dt_ms);
        let rate = |x: &[f64]| x.len() as f64;
        assert!((rate(&ce) - rate(&e[2].spikes)).abs() <= 0.1 * rate(&e[2].spikes) + 1.0);
    }

    #[test]
    fn host_engine_is_exact() {
        let r = reference("FS");
        let dev = An231e04::pika_measured().model;
        let st = suite(&r, Split::HeldOut, 3);
        let e: Vec<SomaTrace> = st.iter().map(|s| engine(&r, &s.current)).collect();
        let c: Vec<SomaTrace> = st
            .iter()
            .map(|s| converged(&r, &s.current, CONVERGED_H_MS, None))
            .collect();
        let all: Vec<&SomaTrace> = e.iter().collect();
        let sc = scales(&r, &all, &st);
        let g = SomaGenome {
            fimpl: FImpl::HostEngine,
            f_hz: 2000.0,
            reset: ResetMode::Chip,
            dac_bits: 16,
            u_headroom: 1.25,
            timed_refractory: false,
        };
        let d = synthesize(&r, &g, &sc, &dev).expect("design");
        let th = SomaThresholds::default();
        let (mf, _) = evaluate(&d, &r, &st, &e, &c, &dev, &SfSimConfig::device(2), &th);
        assert_eq!(mf.worst_ratio(&th.functional), 0.0);
    }

    #[test]
    fn half_width_of_a_triangle() {
        let f: Vec<f64> = (0..400)
            .map(|i| {
                let t = i as f64 * 0.01;
                if t < 1.0 {
                    -70.0
                } else if t < 1.5 {
                    -70.0 + 200.0 * (t - 1.0)
                } else if t < 2.0 {
                    30.0 - 200.0 * (t - 1.5)
                } else {
                    -70.0
                }
            })
            .collect();
        let w = half_width(&f, 0.01, 0.0).expect("width");
        assert!((w - 0.5).abs() < 0.03, "{w}");
    }
}
