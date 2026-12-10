// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Triplet metaplasticity, synaptic scaling and Dale's principle
//! (`ames kernel triplet-scaling-dale`).
//!
//! The Runner's long-term plasticity for a site is pair STDP on activity
//! traces, with a network-wide metaplastic gain and a slow maintenance pass:
//!
//! ```text
//! traces   x_c <- x_c d + spike_c          rate_c <- rate_c d_h + (1 - d_h) spike_c
//! gain     G = clamp(1 + A_ltp <x_pre> <x_post> - A_ltd <rate>, 0.05, 5)     (triplet_eta_scale)
//! step     dw_i = eta G (post x_i - pre_i x_post)                            (weight_delta, Stdp)
//!          w_i  = apply_weight_delta(w_i, dw_i, w_min, w_max)
//! every 5 ms: row-sum scaling toward the target and the Dale blend           (slow_maintenance_rows)
//! ```
//!
//! The site is three cells: an excitatory input `a`, an inhibitory input
//! `b` and the postsynaptic cell `p`, so the row holds one synapse of each
//! sign and the network means run over the three cells. The analogue
//! candidates are the leaky traces (FilterBilinear sections, written with
//! the host's spikes and read back); the gain, the weights, the scaling and
//! the Dale blend are supervisory and stay on the host: the slowest pole the
//! codes reach forgets a held value within about 4 s.
//!
//! Every figure is SIMULATED. The verdicts are never merged:
//!
//! - *Functional*: the weights follow the engine's kernel.
//! - *Biological*: against the minimal triplet rule of Pfister & Gerstner
//!   (2006) fitted to the visual-cortex data of Sjostrom et al. (2001) for
//!   the excitatory synapse, multiplicative scaling on its own (hours)
//!   timescale and a strict Dale's principle. Metrics PROPOSED.

use ndarray::Array2;
use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::maintenance::{RowDale, RowScaling, slow_maintenance_rows};
use aarnn_rust::aarnn::plasticity::{
    PlasticityRule, apply_weight_delta, triplet_eta_scale, weight_delta,
};

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::DeviceModel;
use crate::kernel_stp::{Live, block_len};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, FUNCTIONAL_FAIL_RANK, HOST_WRITE_LATENCY_US, MAX_STEPS, RailCount,
    SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const TP_SCHEMA: u32 = 1;
/// Cells: excitatory input, inhibitory input, postsynaptic.
pub const CELLS: usize = 3;
const A: usize = 0;
const B: usize = 1;
const P: usize = 2;

/// Pfister & Gerstner (2006), Table 4, visual cortex, minimal all-to-all
/// model (A2+ = A3- = 0): tau_+ and tau_- from the pair window, tau_y the
/// post-post trace.
pub const PG_TAU_PLUS_MS: f64 = 16.8;
pub const PG_TAU_MINUS_MS: f64 = 33.7;
pub const PG_TAU_Y_MS: f64 = 114.0;
pub const PG_A3_PLUS: f64 = 6.5e-3;
pub const PG_A2_MINUS: f64 = 7.1e-3;

// ---------------------------------------------------------------- reference

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpParams {
    /// STDP trace time constant (the Runner's tau_pre = tau_post, 20 ms).
    pub tau_trace_ms: f64,
    /// Rate EMA time constant (`homeostasis_tau_ms`).
    pub tau_rate_ms: f64,
    pub eta: f64,
    pub w_max: f64,
    pub ltp_gain: f64,
    pub ltd_gain: f64,
    pub scaling_strength: f64,
    pub scaling_target: f64,
    pub dale_strictness: f64,
    pub maintenance_ms: f64,
}

impl Default for TpParams {
    /// The human biomimicry profile (`src/config.rs:2018-2028`), the STDP
    /// defaults (`src/config.rs:368-377`) and the Runner's 5 ms maintenance
    /// interval (`SLOW_MAINTENANCE_INTERVAL_MS_DEFAULT`).
    fn default() -> Self {
        Self {
            tau_trace_ms: 20.0,
            tau_rate_ms: 2000.0,
            eta: 0.002,
            w_max: 1.0,
            ltp_gain: 0.25,
            ltd_gain: 0.15,
            scaling_strength: 0.02,
            scaling_target: 1.0,
            dale_strictness: 0.75,
            maintenance_ms: 5.0,
        }
    }
}

/// One trace channel: a leaky integrator fed by one cell's spikes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chan {
    pub name: String,
    pub tau_ms: f64,
    pub decay: f64,
    /// Deposit per spike.
    pub gain: f64,
    pub cell: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpReference {
    pub dt_ms: f64,
    pub params: TpParams,
    pub maintenance_steps: usize,
    /// Every trace either kernel reads (indices: `X`, `RATE`, `R1`, `O1`,
    /// `O2`).
    pub chans: Vec<Chan>,
    /// The biology's amplitudes, scaled so its pair depression equals the
    /// engine's eta: (A3+, A2-).
    pub bio_a3_plus: f64,
    pub bio_a2_minus: f64,
}

/// Channel indices.
pub const X: [usize; CELLS] = [0, 1, 2];
pub const RATE: [usize; CELLS] = [3, 4, 5];
pub const R1: usize = 6;
pub const O1: usize = 7;
pub const O2: usize = 8;

impl TpReference {
    pub fn new(p: &TpParams, dt_ms: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        for (n, x) in [
            ("tau_trace_ms", p.tau_trace_ms),
            ("tau_rate_ms", p.tau_rate_ms),
            ("eta", p.eta),
            ("w_max", p.w_max),
            ("scaling_target", p.scaling_target),
            ("maintenance_ms", p.maintenance_ms),
        ] {
            if !(x.is_finite() && x > 0.0) {
                return Err(AmesError::invalid(format!("{n} must be positive")));
            }
        }
        if !(0.0..=1.0).contains(&p.dale_strictness) || !(0.0..=1.0).contains(&p.scaling_strength) {
            return Err(AmesError::invalid(
                "dale_strictness and scaling_strength outside [0, 1]",
            ));
        }
        let ch = |name: &str, tau: f64, gain: f64, cell: usize| {
            let decay = (-dt_ms / tau).exp();
            Chan {
                name: name.into(),
                tau_ms: tau,
                decay,
                gain: if gain < 0.0 { 1.0 - decay } else { gain },
                cell,
            }
        };
        let t = p.tau_trace_ms;
        let h = p.tau_rate_ms;
        let chans = vec![
            ch("x_a", t, 1.0, A),
            ch("x_b", t, 1.0, B),
            ch("x_p", t, 1.0, P),
            ch("rate_a", h, -1.0, A),
            ch("rate_b", h, -1.0, B),
            ch("rate_p", h, -1.0, P),
            ch("r1_a", PG_TAU_PLUS_MS, 1.0, A),
            ch("o1_p", PG_TAU_MINUS_MS, 1.0, P),
            ch("o2_p", PG_TAU_Y_MS, 1.0, P),
        ];
        let kappa = p.eta / PG_A2_MINUS;
        Ok(Self {
            dt_ms,
            params: p.clone(),
            maintenance_steps: ((p.maintenance_ms / dt_ms).round() as usize).max(1),
            chans,
            bio_a3_plus: PG_A3_PLUS * kappa,
            bio_a2_minus: PG_A2_MINUS * kappa,
        })
    }

    /// Exact digital traces after step k's spikes.
    fn step_traces(&self, tr: &mut [f64], spikes: [bool; CELLS]) {
        for (x, c) in tr.iter_mut().zip(&self.chans) {
            *x = *x * c.decay + if spikes[c.cell] { c.gain } else { 0.0 };
        }
    }
}

/// Which kernel a design realises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Form {
    Engine,
    Biology,
}

/// The kernel's state for one site.
#[derive(Debug, Clone, PartialEq)]
struct Site {
    w: [f64; 2],
    since: usize,
}

/// One step of the kernel from the traces after the step's spikes.
fn kernel_step(r: &TpReference, form: Form, st: &mut Site, tr: &[f64], spikes: [bool; CELLS]) {
    let p = &r.params;
    let f = |b: bool| if b { 1.0 } else { 0.0 };
    let post = f(spikes[P]);
    match form {
        Form::Engine => {
            let mean = |idx: &[usize; CELLS]| idx.iter().map(|&i| tr[i]).sum::<f64>() / 3.0;
            let x_mean = mean(&X);
            let gain = triplet_eta_scale(x_mean, x_mean, mean(&RATE), p.ltp_gain, p.ltd_gain);
            let eta = p.eta * gain;
            for (i, cell) in [A, B].into_iter().enumerate() {
                let dw = weight_delta(
                    PlasticityRule::Stdp,
                    eta,
                    f(spikes[cell]),
                    post,
                    tr[X[cell]],
                    tr[X[P]],
                    st.w[i],
                );
                st.w[i] = apply_weight_delta(st.w[i], dw, 0.0, p.w_max);
            }
            st.since += 1;
            if st.since >= r.maintenance_steps {
                let steps = std::mem::take(&mut st.since) as u32;
                let mut m = Array2::from_shape_vec((1, 2), st.w.to_vec()).expect("1x2");
                let mask = [false, true];
                slow_maintenance_rows(
                    &mut m,
                    Some(RowScaling {
                        strength: p.scaling_strength,
                        target: p.scaling_target,
                        budgets: None,
                        w_max: Some(p.w_max),
                    }),
                    Some(RowDale {
                        inhibitory_mask: &mask,
                        strictness: p.dale_strictness,
                        max_abs_w: p.w_max,
                    }),
                    steps,
                    false,
                );
                st.w = [m[(0, 0)], m[(0, 1)]];
            }
        }
        Form::Biology => {
            // Minimal triplet rule on the excitatory synapse; o2 is read
            // before this step's postsynaptic jump (t - epsilon).
            let o2_before = tr[O2] - post;
            let dw =
                r.bio_a3_plus * tr[R1] * o2_before * post - r.bio_a2_minus * tr[O1] * f(spikes[A]);
            st.w[0] = apply_weight_delta(st.w[0], dw, 0.0, p.w_max);
            // The inhibitory synapse keeps the engine's pair rule (no
            // network gain): inhibitory plasticity is not this reference's.
            let dw = weight_delta(
                PlasticityRule::Stdp,
                p.eta,
                f(spikes[B]),
                post,
                tr[X[B]],
                tr[X[P]],
                st.w[1],
            );
            st.w[1] = apply_weight_delta(st.w[1], dw, 0.0, p.w_max);
            // Scaling acts over hours (no change within the protocol) and
            // Dale's principle holds by construction (signs never change).
        }
    }
}

/// Per-step weights (after the step).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TpTrace {
    pub w: Vec<[f64; 2]>,
}

/// Run a kernel with traces from `traces(k, exact)` (the exact digital
/// traces after step k, which a design overrides for its sections).
fn run_kernel(
    r: &TpReference,
    form: Form,
    s: &TpStimulus,
    traces: &mut dyn FnMut(usize, &mut Vec<f64>) -> Result<()>,
) -> Result<TpTrace> {
    let mut st = Site { w: s.w0, since: 0 };
    let mut tr = vec![0.0; r.chans.len()];
    let mut view = tr.clone();
    let mut out = TpTrace {
        w: Vec::with_capacity(s.len()),
    };
    for k in 0..s.len() {
        r.step_traces(&mut tr, s.spikes[k]);
        view.clone_from(&tr);
        traces(k, &mut view)?;
        kernel_step(r, form, &mut st, &view, s.spikes[k]);
        out.w.push(st.w);
    }
    Ok(out)
}

/// The engine's kernel: the engine functions on exact traces.
pub fn engine(r: &TpReference, s: &TpStimulus) -> TpTrace {
    run_kernel(r, Form::Engine, s, &mut |_, _| Ok(())).expect("digital")
}

/// The biological reference on exact traces.
pub fn biology(r: &TpReference, s: &TpStimulus) -> TpTrace {
    run_kernel(r, Form::Biology, s, &mut |_, _| Ok(())).expect("digital")
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum TpKind {
    /// Pairings of a and p at each frequency, at +dt and -dt (Sjostrom et
    /// al. 2001); episodes (frequency, signed dt).
    Frequency,
    /// Low-frequency pairs at each dt: the STDP window.
    Window,
    /// Poisson a and b at 10 Hz, p at each rate: the rate dependence.
    Rates,
    /// Silence with the row's summed strength off its target.
    Scaling,
    Random,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpStimulus {
    pub name: String,
    pub split: Split,
    pub kind: TpKind,
    pub spikes: Vec<[bool; CELLS]>,
    /// Initial weights (excitatory, inhibitory).
    pub w0: [f64; 2],
    /// (protocol value, second value, first step, end step).
    pub episodes: Vec<(f64, f64, usize, usize)>,
}

impl TpStimulus {
    pub fn len(&self) -> usize {
        self.spikes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.spikes.is_empty()
    }
}

fn steps(ms: f64, dt: f64) -> usize {
    sf::steps_for(ms, dt)
}

const W0: [f64; 2] = [0.5, -0.5];
const REST_MS: f64 = 2000.0;

/// Pairings: n pre-post pairs of a and p at `hz`, p `dt` after a (before it
/// for dt < 0), one episode per (hz, dt), after a rest.
fn pairings(
    r: &TpReference,
    name: &str,
    split: Split,
    kind: TpKind,
    plan: &[(f64, f64)],
    n: usize,
) -> TpStimulus {
    let dt = r.dt_ms;
    let mut spikes = vec![[false; CELLS]; steps(500.0, dt)];
    let mut episodes = Vec::new();
    for &(hz, lag) in plan {
        let start = spikes.len();
        let period = steps(1000.0 / hz, dt);
        let lag_s = steps(lag.abs(), dt);
        let total = (n - 1) * period + lag_s + 1;
        spikes.extend(std::iter::repeat_n([false; CELLS], total));
        for i in 0..n {
            let t = start + i * period;
            let (ta, tp) = if lag >= 0.0 {
                (t, t + lag_s)
            } else {
                (t + lag_s, t)
            };
            spikes[ta][A] = true;
            spikes[tp][P] = true;
        }
        let end = spikes.len() + steps(100.0, dt);
        spikes.extend(std::iter::repeat_n([false; CELLS], steps(REST_MS, dt)));
        episodes.push((hz, lag, start, end));
    }
    TpStimulus {
        name: name.into(),
        split,
        kind,
        spikes,
        w0: W0,
        episodes,
    }
}

fn poisson(rng: &mut fastrand::Rng, hz: f64, dt: f64) -> bool {
    rng.f64() < (hz * dt / 1000.0).clamp(0.0, 1.0)
}

fn rates(
    r: &TpReference,
    name: &str,
    split: Split,
    seed: u64,
    pre_hz: f64,
    post_hz: &[f64],
) -> TpStimulus {
    let dt = r.dt_ms;
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut spikes = vec![[false; CELLS]; steps(500.0, dt)];
    let mut episodes = Vec::new();
    for &hz in post_hz {
        let start = spikes.len();
        for _ in 0..steps(10_000.0, dt) {
            spikes.push([
                poisson(&mut rng, pre_hz, dt),
                poisson(&mut rng, pre_hz, dt),
                poisson(&mut rng, hz, dt),
            ]);
        }
        episodes.push((hz, pre_hz, start, spikes.len()));
        spikes.extend(std::iter::repeat_n([false; CELLS], steps(REST_MS, dt)));
    }
    TpStimulus {
        name: name.into(),
        split,
        kind: TpKind::Rates,
        spikes,
        w0: W0,
        episodes,
    }
}

fn scaling_probe(r: &TpReference, name: &str, split: Split, w0: [f64; 2]) -> TpStimulus {
    let n = steps(3000.0, r.dt_ms);
    TpStimulus {
        name: name.into(),
        split,
        kind: TpKind::Scaling,
        spikes: vec![[false; CELLS]; n],
        w0,
        episodes: vec![(0.0, 0.0, 0, n)],
    }
}

/// Poisson a and b, p driven by a (a spike of a raises p's rate for
/// 5-15 ms) and bursting.
fn random(r: &TpReference, name: &str, split: Split, seed: u64, base_hz: f64) -> TpStimulus {
    let dt = r.dt_ms;
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = steps(20_000.0, dt);
    let mut spikes = Vec::with_capacity(n);
    let mut last_a = usize::MAX / 2;
    let mut burst = 0usize;
    for k in 0..n {
        if burst == 0 && rng.f64() < 0.5 * dt / 1000.0 {
            burst = steps(50.0 + 150.0 * rng.f64(), dt);
        }
        let boost = if burst > 0 {
            burst -= 1;
            4.0
        } else {
            1.0
        };
        let a = poisson(&mut rng, base_hz * boost, dt);
        if a {
            last_a = k;
        }
        let since = k.saturating_sub(last_a) as f64 * dt;
        let p_hz = base_hz * boost
            + if (5.0..15.0).contains(&since) {
                60.0
            } else {
                0.0
            };
        spikes.push([
            a,
            poisson(&mut rng, base_hz, dt),
            poisson(&mut rng, p_hz, dt),
        ]);
    }
    TpStimulus {
        name: name.into(),
        split,
        kind: TpKind::Random,
        spikes,
        w0: W0,
        episodes: vec![],
    }
}

/// Held-out pairing frequencies (Sjostrom et al. 2001 used 0.1-50 Hz; at
/// 1 Hz every trace has decayed between pairs as at 0.1 Hz).
pub const HELDOUT_FREQ_HZ: [f64; 5] = [1.0, 10.0, 20.0, 40.0, 50.0];
pub const HELDOUT_WINDOW_MS: [f64; 8] = [-50.0, -25.0, -10.0, -5.0, 5.0, 10.0, 25.0, 50.0];
pub const HELDOUT_POST_HZ: [f64; 4] = [2.0, 10.0, 20.0, 40.0];

pub fn suite(r: &TpReference, split: Split, seed: u64) -> Vec<TpStimulus> {
    let s = |name: &str| util::mix(seed, util::tag(name));
    let freq = |hzs: &[f64], lag: f64| -> Vec<(f64, f64)> {
        hzs.iter().flat_map(|&h| [(h, lag), (h, -lag)]).collect()
    };
    match split {
        Split::Train => vec![
            pairings(
                r,
                "frequency-7ms",
                split,
                TpKind::Frequency,
                &freq(&[2.0, 5.0, 15.0, 30.0], 7.0),
                15,
            ),
            pairings(
                r,
                "window-3hz",
                split,
                TpKind::Window,
                &[-40.0, -15.0, -7.0, 7.0, 15.0, 40.0].map(|d| (3.0, d)),
                10,
            ),
            rates(
                r,
                "rates-8hz",
                split,
                s("tp-train-rates"),
                8.0,
                &[5.0, 15.0, 30.0],
            ),
            scaling_probe(r, "scaling-1.4", split, [0.8, -0.6]),
            random(r, "random-6hz", split, s("tp-train-random"), 6.0),
        ],
        Split::HeldOut => vec![
            pairings(
                r,
                "frequency-10ms",
                split,
                TpKind::Frequency,
                &freq(&HELDOUT_FREQ_HZ, 10.0),
                15,
            ),
            pairings(
                r,
                "window-2hz",
                split,
                TpKind::Window,
                &HELDOUT_WINDOW_MS.map(|d| (2.0, d)),
                10,
            ),
            rates(
                r,
                "rates-10hz",
                split,
                s("tp-heldout-rates"),
                10.0,
                &HELDOUT_POST_HZ,
            ),
            scaling_probe(r, "scaling-1.6", split, [0.9, -0.7]),
            random(r, "random-4hz", split, s("tp-heldout-random"), 4.0),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpGenome {
    pub form: Form,
    /// Channels held in FilterBilinear sections (indices into the
    /// reference's channels).
    pub on_chip: Vec<usize>,
    pub predict: bool,
    /// Clocks per step of the fast (trace) and slow (rate) sections.
    pub fast_m: f64,
    pub slow_m: f64,
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    pub host_sync: bool,
}

impl TpGenome {
    pub fn validate(&self, r: &TpReference) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        if self.on_chip.iter().any(|&c| c >= r.chans.len()) {
            return Err(AmesError::invalid("unknown channel"));
        }
        for m in [self.fast_m, self.slow_m] {
            if !(m.is_finite() && m > 0.0 && m <= 4096.0) {
                return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
            }
            if m < 1.0 && ((1.0 / m) - (1.0 / m).round()).abs() > 1e-6 {
                return Err(AmesError::invalid(
                    "fewer than one clock per step must be 1/K for a whole K",
                ));
            }
        }
        Ok(())
    }

    fn m_of(&self, r: &TpReference, c: usize) -> f64 {
        if r.chans[c].tau_ms > 500.0 {
            self.slow_m
        } else {
            self.fast_m
        }
    }
}

const K_MAX: usize = 16;

/// Per channel: largest decay-weighted block sum of the deposits for
/// K = 1..=16, and the largest state, on the training suite.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpScales {
    pub block_max: Vec<Vec<f64>>,
    pub state_max: Vec<f64>,
}

pub fn scales(r: &TpReference, train: &[TpStimulus]) -> TpScales {
    let nc = r.chans.len();
    let mut sc = TpScales {
        block_max: vec![vec![1e-9; K_MAX]; nc],
        state_max: vec![1e-9; nc],
    };
    for s in train {
        let mut x = vec![0.0f64; nc];
        let mut acc = vec![[0.0f64; K_MAX]; nc];
        for (k, sp) in s.spikes.iter().enumerate() {
            for (c, ch) in r.chans.iter().enumerate() {
                let dep = if sp[ch.cell] { ch.gain } else { 0.0 };
                x[c] = x[c] * ch.decay + dep;
                sc.state_max[c] = sc.state_max[c].max(x[c]);
                for (kk, a) in acc[c].iter_mut().enumerate() {
                    *a = ch.decay * *a + dep;
                    if (k + 1).is_multiple_of(kk + 1) {
                        sc.block_max[c][kk] = sc.block_max[c][kk].max(*a);
                        *a = 0.0;
                    }
                }
            }
        }
    }
    sc
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpResources {
    pub opamps: u32,
    pub io_cells: u32,
    pub clock_domains: u32,
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    pub host_digital: Vec<String>,
    pub decoded: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpDesign {
    pub genome: TpGenome,
    /// (channel index, section).
    pub sections: Vec<(usize, BranchDesign)>,
    pub resources: TpResources,
    pub violations: Vec<String>,
}

pub fn synthesize(
    r: &TpReference,
    g: &TpGenome,
    sc: &TpScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<TpDesign> {
    g.validate(r)?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let mut violations = Vec::new();
    let sections: Vec<(usize, BranchDesign)> = g
        .on_chip
        .iter()
        .map(|&c| {
            let ch = &r.chans[c];
            let m = g.m_of(r, c);
            let k = block_len(m, r.dt_ms, dev).clamp(1, K_MAX);
            (
                c,
                sf::synth_section(
                    &SectionSpec {
                        name: &ch.name,
                        tau_ms: ch.tau_ms,
                        decay: ch.decay,
                        input_max: sc.block_max[c][k - 1] / k as f64,
                        state_max: sc.state_max[c],
                        headroom: g.headroom,
                        f_want: m / (r.dt_ms / 1000.0),
                        host_sync: g.host_sync,
                        on_chip: false,
                        rail_at_input_ss: false,
                    },
                    r.dt_ms,
                    hold_ms,
                    dev,
                    &mut violations,
                ),
            )
        })
        .collect();
    let n = sections.len() as u32;
    let mut f: Vec<f64> = sections.iter().map(|s| s.1.f_clk_hz).collect();
    f.sort_by(f64::total_cmp);
    f.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
    let clock_domains = f.len() as u32;
    let (per_chip, limited_by) = if n == 0 {
        (0, "no chip stage".to_string())
    } else {
        let mut lim = vec![
            (dev.opamps / n, "op-amps"),
            (dev.io_cells / (2 * n), "analogue I/O cells"),
        ];
        if clock_domains > dev.clock_domains {
            lim.push((0, "clock domains"));
        }
        lim.sort_by_key(|x| x.0);
        (lim[0].0, lim[0].1.to_string())
    };
    if n > 0 && per_chip == 0 {
        violations.push(format!(
            "{n} sections need {} analogue I/O cells; the chip has {}",
            2 * n,
            dev.io_cells
        ));
    }
    let names: Vec<&str> = g
        .on_chip
        .iter()
        .map(|&c| r.chans[c].name.as_str())
        .collect();
    let mut host_digital = vec![
        format!(
            "the traces not on the chip (one multiply-add per step each); on the chip: {}",
            names.join(", ")
        ),
        "the weights, held digitally (a FilterBilinear section forgets within about 256 ticks, 3.8 s at the 66.7 Hz floor)".into(),
    ];
    match g.form {
        Form::Engine => {
            host_digital.push(
                "the network gain clamp(1 + A_ltp <x>^2 - A_ltd <rate>), a reduction over every cell".into(),
            );
            host_digital.push("pair STDP updates at spikes and the weight bounds".into());
            host_digital.push(
                "every 5 ms the row-sum scaling and the Dale blend (slow_maintenance_rows)".into(),
            );
        }
        Form::Biology => {
            host_digital.push(
                "triplet updates at spikes (A3+ r1 o2 at a postsynaptic spike, A2- o1 at a presynaptic one) and the bounds".into(),
            );
        }
    }
    if g.predict && n > 0 {
        host_digital.push("bilinear completion and between-tick prediction of each section".into());
    }
    let mut decoded = vec![];
    let mut assumed = vec![
        format!("{}-bit external input DAC per section", g.dac_bits),
        format!(
            "{}-bit external ADC per readout (the Pi.Ka has no ADC path)",
            g.adc_bits
        ),
    ];
    if n > 0 {
        decoded.push(
            "FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz)".to_string(),
        );
        if g.host_sync {
            assumed.push("host writes phase-locked to the CAB clocks".into());
        } else {
            decoded.push("free-running host writes (25 us measured latency)".into());
        }
    }
    Ok(TpDesign {
        genome: g.clone(),
        sections,
        resources: TpResources {
            opamps: n,
            io_cells: 2 * n,
            clock_domains,
            per_chip,
            limited_by,
            host_writes_per_step: n,
            host_reads_per_step: n,
            host_digital,
            decoded,
            assumed,
        },
        violations,
    })
}

// ---------------------------------------------------------------- simulator

pub fn simulate(
    d: &TpDesign,
    r: &TpReference,
    s: &TpStimulus,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(TpTrace, f64)> {
    let n = s.len();
    if n == 0 || n > MAX_STEPS {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps; allowed 1..={MAX_STEPS}",
            s.name
        )));
    }
    let g = &d.genome;
    let conv = cfg.converters;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("tp-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("tp-timing:{}", s.name)),
    ));
    let (write_t, read_t) = sf::host_times(n, r.dt_ms, cfg, &mut trng);
    let lat = sf::host_latency_ms(cfg);
    let mut live: Vec<(usize, Live)> = d
        .sections
        .iter()
        .map(|(c, bd)| {
            let si = sf::section_instance(bd, dev, cfg, &mut rng);
            let t0 = sf::first_tick(bd, g.host_sync, lat, r.dt_ms, &mut trng);
            (
                *c,
                Live::new(
                    bd,
                    si,
                    t0,
                    r.chans[*c].decay,
                    r.dt_ms,
                    g.host_sync,
                    g.adc_bits,
                    conv,
                ),
            )
        })
        .collect();
    let what: Vec<String> = live
        .iter()
        .map(|(c, _)| format!("{} on {}", r.chans[*c].name, s.name))
        .collect();
    let mut cnt = RailCount::default();
    let out = run_kernel(r, g.form, s, &mut |k, view| {
        for (i, (c, l)) in live.iter_mut().enumerate() {
            let ch = &r.chans[*c];
            let dep = if s.spikes[k][ch.cell] { ch.gain } else { 0.0 };
            l.deposit(k, dep, write_t[k], g.dac_bits, &mut cnt);
            l.advance(read_t[k], &mut trng, &mut cnt, &what[i])?;
            view[*c] = l.estimate(g.predict);
        }
        Ok(())
    })?;
    Ok((out, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

/// All PROPOSED (5 % each).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpThresholds {
    /// Weights: RMS error over the target's range on each stimulus and
    /// synapse (floored at 1 % of w_max), worst.
    pub max_weight_nrmse: f64,
    /// Weight change per pairing episode against frequency, over the
    /// target's largest |change| on the curve.
    pub max_freq_err: f64,
    /// The same for the low-frequency STDP window.
    pub max_window_err: f64,
    /// The same for the change per rate episode (BCM-like dependence).
    pub max_rate_err: f64,
    /// Change of the row's summed strength over the scaling probe, over its
    /// initial sum, against the target's change.
    pub max_scaling_err: f64,
}

impl Default for TpThresholds {
    fn default() -> Self {
        Self {
            max_weight_nrmse: 0.05,
            max_freq_err: 0.05,
            max_window_err: 0.05,
            max_rate_err: 0.05,
            max_scaling_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TpMetrics {
    pub weight_nrmse_max: f64,
    pub weight_nrmse_mean: f64,
    pub freq_err: f64,
    pub window_err: f64,
    pub rate_err: f64,
    pub scaling_err: f64,
    /// Steps at which a synapse had the wrong sign (Dale), or exceeded the
    /// bound.
    pub dale_violations: usize,
    pub saturation: f64,
    pub per_stimulus: Vec<(String, f64)>,
    /// (frequency Hz, dt ms, target, design) excitatory weight change.
    pub freq: Vec<(f64, f64, f64, f64)>,
    /// (dt ms, target, design).
    pub window: Vec<(f64, f64, f64)>,
    /// (post rate Hz, target, design).
    pub rate: Vec<(f64, f64, f64)>,
    /// Relative change of the summed strength (target, design).
    pub scaling: (f64, f64),
}

impl TpMetrics {
    pub fn functional_ratio(&self, th: &TpThresholds) -> f64 {
        let dale = if self.dale_violations > 0 {
            f64::INFINITY
        } else {
            0.0
        };
        (self.weight_nrmse_max / th.max_weight_nrmse).max(dale)
    }

    pub fn biological_ratio(&self, th: &TpThresholds) -> f64 {
        [
            self.weight_nrmse_max / th.max_weight_nrmse,
            self.freq_err / th.max_freq_err,
            self.window_err / th.max_window_err,
            self.rate_err / th.max_rate_err,
            self.scaling_err / th.max_scaling_err,
            if self.dale_violations > 0 {
                f64::INFINITY
            } else {
                0.0
            },
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn worst_ratio(&self, th: &TpThresholds) -> f64 {
        self.functional_ratio(th).max(self.biological_ratio(th))
    }

    pub fn functional(&self, th: &TpThresholds) -> bool {
        self.functional_ratio(th) <= 1.0
    }

    pub fn biological(&self, th: &TpThresholds) -> bool {
        self.biological_ratio(th) <= 1.0
    }
}

fn range(x: &[f64]) -> f64 {
    x.iter().cloned().fold(f64::NEG_INFINITY, f64::max)
        - x.iter().cloned().fold(f64::INFINITY, f64::min)
}

/// Largest difference of two curves over the target's largest magnitude.
fn curve_err(pairs: &[(f64, f64)]) -> f64 {
    let scale = pairs.iter().map(|p| p.0.abs()).fold(0.0, f64::max);
    let diff = pairs.iter().map(|p| (p.1 - p.0).abs()).fold(0.0, f64::max);
    if scale < 1e-15 {
        if diff < 1e-15 { 0.0 } else { f64::INFINITY }
    } else {
        diff / scale
    }
}

fn score(
    r: &TpReference,
    s: &TpStimulus,
    c: &TpTrace,
    t: &TpTrace,
    m: &mut TpMetrics,
    nrmse: &mut Vec<f64>,
) {
    let floor = 0.01 * r.params.w_max;
    let mut worst = 0.0f64;
    for i in 0..2 {
        let cw: Vec<f64> = c.w.iter().map(|w| w[i]).collect();
        let tw: Vec<f64> = t.w.iter().map(|w| w[i]).collect();
        worst = worst.max(sf::rms(&cw, &tw) / range(&tw).max(floor));
    }
    m.weight_nrmse_max = m.weight_nrmse_max.max(worst);
    nrmse.push(worst);
    m.per_stimulus.push((s.name.clone(), worst));
    let lim = r.params.w_max * (1.0 + 1e-12);
    m.dale_violations +=
        c.w.iter()
            .filter(|w| w[0] < 0.0 || w[1] > 0.0 || w[0].abs() > lim || w[1].abs() > lim)
            .count();
    let change = |tr: &TpTrace, a: usize, b: usize| {
        let before = if a == 0 { s.w0[0] } else { tr.w[a - 1][0] };
        tr.w[(b - 1).min(tr.w.len() - 1)][0] - before
    };
    match s.kind {
        TpKind::Frequency => {
            let mut pairs = Vec::new();
            for &(hz, lag, a, b) in &s.episodes {
                let (dt_, dc) = (change(t, a, b), change(c, a, b));
                m.freq.push((hz, lag, dt_, dc));
                pairs.push((dt_, dc));
            }
            m.freq_err = m.freq_err.max(curve_err(&pairs));
        }
        TpKind::Window => {
            let mut pairs = Vec::new();
            for &(_, lag, a, b) in &s.episodes {
                let (dt_, dc) = (change(t, a, b), change(c, a, b));
                m.window.push((lag, dt_, dc));
                pairs.push((dt_, dc));
            }
            m.window_err = m.window_err.max(curve_err(&pairs));
        }
        TpKind::Rates => {
            let mut pairs = Vec::new();
            for &(hz, _, a, b) in &s.episodes {
                let (dt_, dc) = (change(t, a, b), change(c, a, b));
                m.rate.push((hz, dt_, dc));
                pairs.push((dt_, dc));
            }
            m.rate_err = m.rate_err.max(curve_err(&pairs));
        }
        TpKind::Scaling => {
            let sum0 = s.w0[0].abs() + s.w0[1].abs();
            let sum = |tr: &TpTrace| {
                let w = tr.w[tr.w.len() - 1];
                (w[0].abs() + w[1].abs()) / sum0 - 1.0
            };
            let (st, sc) = (sum(t), sum(c));
            m.scaling = (st, sc);
            m.scaling_err = m.scaling_err.max((sc - st).abs());
        }
        TpKind::Random => {}
    }
}

/// A source of traces: (stimulus index, stimulus) to (trace, saturation).
pub type TpRun<'a> = dyn FnMut(usize, &TpStimulus) -> Result<(TpTrace, f64)> + 'a;

pub fn metrics_with(
    r: &TpReference,
    stims: &[TpStimulus],
    targets: &[TpTrace],
    run: &mut TpRun<'_>,
) -> Result<TpMetrics> {
    let mut m = TpMetrics::default();
    let mut nrmse = Vec::new();
    for (i, (s, t)) in stims.iter().zip(targets).enumerate() {
        let (c, sat) = run(i, s)?;
        m.saturation = m.saturation.max(sat);
        score(r, s, &c, t, &mut m, &mut nrmse);
    }
    m.weight_nrmse_mean = nrmse.iter().sum::<f64>() / nrmse.len().max(1) as f64;
    Ok(m)
}

pub struct Targets {
    pub engine: Vec<TpTrace>,
    pub biology: Vec<TpTrace>,
}

impl Targets {
    pub fn of(r: &TpReference, stims: &[TpStimulus]) -> Self {
        Self {
            engine: stims.iter().map(|s| engine(r, s)).collect(),
            biology: stims.iter().map(|s| biology(r, s)).collect(),
        }
    }
}

/// Score a design against the engine and against the biology (one
/// simulation per stimulus).
pub fn evaluate(
    d: &TpDesign,
    r: &TpReference,
    stims: &[TpStimulus],
    tg: &Targets,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(TpMetrics, TpMetrics)> {
    let mut runs = Vec::with_capacity(stims.len());
    for s in stims {
        runs.push(simulate(d, r, s, dev, cfg)?);
    }
    let mut me = |i: usize, _: &TpStimulus| Ok(runs[i].clone());
    let e = metrics_with(r, stims, &tg.engine, &mut me)?;
    let b = metrics_with(r, stims, &tg.biology, &mut me)?;
    Ok((e, b))
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpCandidate {
    pub name: String,
    pub description: String,
    pub design: TpDesign,
    pub train: TpMetrics,
    pub heldout_engine: Vec<TpMetrics>,
    pub heldout_biology: Vec<TpMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
    pub own_form_functional_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpReport {
    pub schema: u32,
    pub status: String,
    pub reference: TpReference,
    pub device: String,
    pub thresholds: TpThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: TpScales,
    pub engine_vs_biology: TpMetrics,
    pub biology_vs_engine: TpMetrics,
    pub candidates: Vec<TpCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TpExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
}

impl Default for TpExperimentConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            device_seeds: 8,
            threads: 0,
            host_jitter_us: 20.0,
        }
    }
}

const HEADROOMS: [f64; 4] = [1.2, 1.5, 3.0, 6.0];
const TUNE_INSTANCES: u64 = 8;
const TUNE_PASSES: usize = 3;

fn classes() -> Vec<(&'static str, &'static str, TpGenome)> {
    let base = |form, on_chip: &[usize], dac, adc, sync| TpGenome {
        form,
        on_chip: on_chip.to_vec(),
        predict: true,
        fast_m: if sync { 1.0 } else { 2.0 },
        slow_m: if sync { 1.0 / 15.0 } else { 2.0 },
        headroom: 1.5,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: sync,
    };
    use Form::*;
    vec![
        (
            "traces/engine/16-bit/synced",
            "the three cells' STDP traces as FilterBilinear sections written with the host's spikes; rate EMAs, the network gain, the weights, the scaling and the Dale blend on the host; 16-bit converters (ASSUMED external), host writes phase-locked to the CAB clocks (ASSUMED)",
            base(Engine, &X, 16, 16, true),
        ),
        (
            "traces/engine/12-bit/synced",
            "as above with 12-bit converters",
            base(Engine, &X, 12, 12, true),
        ),
        (
            "traces/engine/16-bit/free",
            "trace sections with free-running host writes",
            base(Engine, &X, 16, 16, false),
        ),
        (
            "rates/engine/16-bit/synced",
            "the three 2 s rate EMAs as decimated sections; traces and the rest on the host",
            base(Engine, &RATE, 16, 16, true),
        ),
        (
            "traces+rates/engine/16-bit/synced",
            "traces and rate EMAs all on the chip",
            base(Engine, &[0, 1, 2, 3, 4, 5], 16, 16, true),
        ),
        (
            "triplet/bio/16-bit/synced",
            "the minimal triplet rule's r1 (16.8 ms), o1 (33.7 ms) and o2 (114 ms) traces as sections; the updates, weights and the inhibitory synapse's pair rule on the host; 16-bit converters",
            base(Biology, &[R1, O1, O2], 16, 16, true),
        ),
        (
            "triplet/bio/12-bit/synced",
            "as above with 12-bit converters",
            base(Biology, &[R1, O1, O2], 12, 12, true),
        ),
    ]
}

#[allow(clippy::too_many_arguments)]
fn tune(
    r: &TpReference,
    g0: &TpGenome,
    train: &[TpStimulus],
    tg: &Targets,
    sc: &TpScales,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<TpGenome> {
    let th = TpThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("tp-tune") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &TpGenome| -> Result<f64> {
        let d = synthesize(r, g, sc, dev, cfg.host_jitter_us)?;
        if !d.violations.is_empty() {
            return Ok(1.0e6 + d.violations.len() as f64);
        }
        let mut w = 0.0f64;
        let mut functional = true;
        for c in &cfgs {
            let (e, b) = evaluate(&d, r, train, tg, dev, c)?;
            let own = if g.form == Form::Engine { e } else { b };
            functional &= own.functional(&th);
            w = w.max(own.worst_ratio(&th));
        }
        Ok(if functional {
            w
        } else {
            FUNCTIONAL_FAIL_RANK + w
        })
    };
    let pick = |gs: Vec<TpGenome>, best: (f64, TpGenome)| -> Result<(f64, TpGenome)> {
        let scored = sf::par_map(&gs, threads, worst)?;
        let mut best = best;
        for (g, w) in gs.into_iter().zip(scored) {
            if w < best.0 - 1e-9 {
                best = (w, g);
            }
        }
        Ok(best)
    };
    let has = |slow: bool| {
        g0.on_chip
            .iter()
            .any(|&c| (r.chans[c].tau_ms > 500.0) == slow)
    };
    let mut best = (worst(g0)?, g0.clone());
    for _ in 0..TUNE_PASSES {
        let before = best.0;
        for slow in [false, true] {
            if !has(slow) {
                continue;
            }
            let b = best.1.clone();
            let cur = if slow { b.slow_m } else { b.fast_m };
            best = pick(
                sf::M_OPTIONS
                    .iter()
                    .filter(|&&m| m != cur)
                    .map(|&m| {
                        let mut g = b.clone();
                        if slow {
                            g.slow_m = m;
                        } else {
                            g.fast_m = m;
                        }
                        g
                    })
                    .collect(),
                best,
            )?;
        }
        let b = best.1.clone();
        best = pick(
            HEADROOMS
                .iter()
                .filter(|&&h| h != b.headroom)
                .map(|&h| TpGenome {
                    headroom: h,
                    ..b.clone()
                })
                .collect(),
            best,
        )?;
        if best.0 >= before - 1e-9 {
            break;
        }
    }
    Ok(best.1)
}

pub fn run(
    p: &TpParams,
    dt_ms: f64,
    dev: &DeviceModel,
    cfg: &TpExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<TpReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = TpReference::new(p, dt_ms)?;
    let train = suite(&r, Split::Train, cfg.seed);
    let heldout = suite(&r, Split::HeldOut, cfg.seed);
    for s in train.iter().chain(&heldout) {
        if s.len() > MAX_STEPS {
            return Err(AmesError::invalid(format!(
                "stimulus {} has {} steps (> {MAX_STEPS})",
                s.name,
                s.len()
            )));
        }
    }
    let th = TpThresholds::default();
    let (tg_train, tg_held) = (Targets::of(&r, &train), Targets::of(&r, &heldout));
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("tp-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("tp-heldout-device") ^ i))
        .collect();
    let sc = scales(&r, &train);
    let engine_vs_biology = metrics_with(&r, &heldout, &tg_held.biology, &mut |i, _| {
        Ok((tg_held.engine[i].clone(), 0.0))
    })?;
    let biology_vs_engine = metrics_with(&r, &heldout, &tg_held.engine, &mut |i, _| {
        Ok((tg_held.biology[i].clone(), 0.0))
    })?;
    log(&format!(
        "engine against the biology: biological worst ratio {:.2}; biology against the engine: functional worst ratio {:.2}",
        engine_vs_biology.biological_ratio(&th),
        biology_vs_engine.functional_ratio(&th)
    ));
    let mut candidates = Vec::new();
    for (name, description, g0) in classes() {
        log(&format!("tuning {name} on the training suite"));
        let g = tune(&r, &g0, &train, &tg_train, &sc, dev, &tune_cfg, cfg.threads)?;
        let design = synthesize(&r, &g, &sc, dev, cfg.host_jitter_us)?;
        let (te, tb) = evaluate(&design, &r, &train, &tg_train, dev, &tune_cfg)?;
        let train_m = if g.form == Form::Engine { te } else { tb };
        let held: Vec<(TpMetrics, TpMetrics)> = sf::par_map(&seeds, cfg.threads, |&s| {
            let c = SfSimConfig {
                host_jitter_us: cfg.host_jitter_us,
                ..SfSimConfig::device(s)
            };
            evaluate(&design, &r, &heldout, &tg_held, dev, &c)
        })?;
        let ok = design.violations.is_empty();
        let (he, hb): (Vec<TpMetrics>, Vec<TpMetrics>) = held.into_iter().unzip();
        let functional_pass = he.iter().filter(|m| ok && m.functional(&th)).count();
        let biological_pass = hb.iter().filter(|m| ok && m.biological(&th)).count();
        let own = if g.form == Form::Engine { &he } else { &hb };
        let own_form_functional_pass = own.iter().filter(|m| ok && m.functional(&th)).count();
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}, violations {v}",
            n = seeds.len(),
            v = design.violations.len()
        ));
        candidates.push(TpCandidate {
            name: name.into(),
            description: description.into(),
            design,
            train: train_m,
            heldout_engine: he,
            heldout_biology: hb,
            functional_pass,
            biological_pass,
            own_form_functional_pass,
        });
    }
    Ok(TpReport {
        schema: TP_SCHEMA,
        status: "SIMULATED".into(),
        reference: r,
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {HOST_WRITE_LATENCY_US} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED)",
                cfg.host_jitter_us
            ),
            "12- and 16-bit converters are ASSUMED external parts".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound)".into(),
            "the site is three cells (excitatory a, inhibitory b, postsynaptic p); the network means of the gain run over these three cells, the rate homeostat is on, neuromodulation gates eta at 1, the homeostat's per-row budget is 1".into(),
            "the reference is the engine's own functions (triplet_eta_scale, weight_delta, apply_weight_delta, slow_maintenance_rows every 5 ms) in the Runner's order: traces decay, spikes add, learning, maintenance".into(),
            "biology: the minimal all-to-all triplet rule of Pfister & Gerstner (2006, visual cortex: tau+ 16.8 ms, tau- 33.7 ms, tau_y 114 ms, A3+ 6.5e-3, A2- 7.1e-3), scaled so that A2- equals the engine's eta; synaptic scaling acts over hours (Turrigiano et al. 1998), so not within the protocols; Dale's principle strict; the inhibitory synapse keeps the engine's pair rule".into(),
        ],
        train_suite_hash: util::content_hash(&train)?,
        heldout_suite_hash: util::content_hash(&heldout)?,
        device_seeds: seeds,
        scales: sc,
        engine_vs_biology,
        biology_vs_engine,
        candidates,
    })
}

fn pct(x: f64) -> String {
    if x.is_finite() {
        format!("{:.2} %", 100.0 * x)
    } else {
        "inf".into()
    }
}

pub fn summary(rep: &TpReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let p = &r.params;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str(
        "# Triplet metaplasticity, scaling and Dale's principle on the AN231E04 (SIMULATED)\n\n",
    );
    s.push_str(&format!(
        "Reference: `triplet_eta_scale`, `weight_delta` (STDP), `apply_weight_delta` and `slow_maintenance_rows` every {} ms at dt = {} ms; traces {} ms, rate EMA {} ms, eta {}, A_ltp {}, A_ltd {}, scaling {} toward {}, Dale strictness {}. Biology: the minimal triplet rule (Pfister & Gerstner 2006, visual cortex), scaling over hours, strict Dale. Device: {}. Held-out verdicts over {n} device instances: functional against the engine, biological against the biology, never merged. All metrics are PROPOSED.\n\n",
        p.maintenance_ms, r.dt_ms, p.tau_trace_ms, p.tau_rate_ms, p.eta, p.ltp_gain, p.ltd_gain, p.scaling_strength, p.scaling_target, p.dale_strictness, rep.device
    ));
    s.push_str("| Design | Clocks (Hz) | Functional | Biological | Worst ratio, engine (functional) | Worst ratio, biology | Weight NRMSE vs engine | Weight NRMSE vs biology | Frequency | Window | Rate | Scaling | Dale | Saturation | Per chip | Violations |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let we = |f: &dyn Fn(&TpMetrics) -> f64| c.heldout_engine.iter().map(f).fold(0.0, f64::max);
        let wb =
            |f: &dyn Fn(&TpMetrics) -> f64| c.heldout_biology.iter().map(f).fold(0.0, f64::max);
        let d = &c.design;
        let ok = d.violations.is_empty();
        let ratio = |x: f64| {
            if ok { format!("{x:.2}") } else { "n/a".into() }
        };
        let mut clocks: Vec<String> = d
            .sections
            .iter()
            .map(|(_, b)| format!("{:.1}", b.f_clk_hz))
            .collect();
        clocks.dedup();
        s.push_str(&format!(
            "| {} | {} | {}/{n} | {}/{n} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.4} | {} ({}) | {} |\n",
            c.name,
            clocks.join(", "),
            c.functional_pass,
            c.biological_pass,
            ratio(we(&|m| m.functional_ratio(th))),
            ratio(wb(&|m| m.biological_ratio(th))),
            pct(we(&|m| m.weight_nrmse_max)),
            pct(wb(&|m| m.weight_nrmse_max)),
            pct(wb(&|m| m.freq_err)),
            pct(wb(&|m| m.window_err)),
            pct(wb(&|m| m.rate_err)),
            pct(wb(&|m| m.scaling_err)),
            c.heldout_biology.iter().map(|m| m.dale_violations).max().unwrap_or(0),
            we(&|m| m.saturation),
            d.resources.per_chip,
            d.resources.limited_by,
            d.violations.len()
        ));
    }
    s.push_str(&format!(
        "\nThresholds (PROPOSED): functional weight NRMSE <= {:.0} % against the engine (floored at 1 % of w_max) and no Dale violation; biological weight NRMSE, frequency curve, window, rate curve and scaling <= {:.0} % each against the biology, and no Dale violation. A design with a violation passes nothing.\n\n",
        100.0 * th.max_weight_nrmse,
        100.0 * th.max_freq_err
    ));
    let eb = &rep.engine_vs_biology;
    let be = &rep.biology_vs_engine;
    s.push_str("## The engine against the biology (digital, held-out)\n\n");
    s.push_str(&format!(
        "The engine's kernel against the biology: weight NRMSE {}, frequency {}, window {}, rate {}, scaling {} (biological worst ratio {:.2}). The biology against the engine: weight NRMSE {} (functional worst ratio {:.2}). These are the references' own departures, before any hardware.\n\n",
        pct(eb.weight_nrmse_max),
        pct(eb.freq_err),
        pct(eb.window_err),
        pct(eb.rate_err),
        pct(eb.scaling_err),
        eb.biological_ratio(th),
        pct(be.weight_nrmse_max),
        be.functional_ratio(th)
    ));
    s.push_str("| Pairing (Hz) | dt (ms) | Excitatory weight change, biology | engine |\n|---|---|---|---|\n");
    for &(hz, lag, t, c) in &eb.freq {
        s.push_str(&format!("| {hz} | {lag:+} | {t:+.5} | {c:+.5} |\n"));
    }
    s.push_str("\n| Window dt (ms, 2 Hz) | biology | engine |\n|---|---|---|\n");
    for &(lag, t, c) in &eb.window {
        s.push_str(&format!("| {lag:+} | {t:+.5} | {c:+.5} |\n"));
    }
    s.push_str("\n| Post rate (Hz, pre 10 Hz, 10 s) | biology | engine |\n|---|---|---|\n");
    for &(hz, t, c) in &eb.rate {
        s.push_str(&format!("| {hz} | {t:+.5} | {c:+.5} |\n"));
    }
    s.push_str(&format!(
        "\nScaling probe (3 s of silence, summed strength 1.6 against the target 1.0): relative change biology {:+.4}, engine {:+.4}.\n\n",
        eb.scaling.0, eb.scaling.1
    ));
    s.push_str("## Codes\n\n| Design | Section | f_clk (Hz) | SYS/CAB div | Steps per tick | Cin | Cint | Cout | step decay (engine / codes) | tau realised (ms) | headroom | input fs | state fs |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let d = &c.design;
        for (_, b) in &d.sections {
            s.push_str(&format!(
                "| {} | {} | {:.2} | {}/{} | {} | {} | {} | {} | {:.6} / {:.6} | {:.1} | {} | {:.4} | {:.4} |\n",
                c.name,
                b.branch,
                b.f_clk_hz,
                b.sys_div,
                b.cab_div,
                b.steps_per_update,
                b.codes.cin,
                b.codes.cint,
                b.codes.cout,
                b.step_decay_target,
                b.step_decay,
                b.tau_realised_ms,
                d.genome.headroom,
                b.input_fs,
                b.state_fs
            ));
        }
    }
    s.push_str("\n## Violations\n\n");
    let mut any = false;
    for c in &rep.candidates {
        for v in &c.design.violations {
            s.push_str(&format!("- {}: {v}\n", c.name));
            any = true;
        }
    }
    if !any {
        s.push_str("None.\n");
    }
    s.push_str("\n## Parts\n\n| Design | Op-amps | I/O cells | Decoded or measured | ASSUMED | Digital on the host |\n|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let res = &c.design.resources;
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            c.name,
            res.opamps,
            res.io_cells,
            if res.decoded.is_empty() {
                "-".into()
            } else {
                res.decoded.join("; ")
            },
            res.assumed.join("; "),
            res.host_digital.join("; ")
        ));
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

    fn reference() -> TpReference {
        TpReference::new(&TpParams::default(), 1.0).unwrap()
    }

    fn ideal() -> SfSimConfig {
        SfSimConfig {
            mismatch_seed: 1,
            mismatch: false,
            offsets: false,
            autonull: true,
            noise: false,
            converters: false,
            host_timing: false,
            host_latency_us: 0.0,
            host_jitter_us: 0.0,
        }
    }

    #[test]
    fn the_reference_is_the_engine_rule() {
        let r = reference();
        // One pair at +10 ms from rest: the post spike sees the pre trace
        // decayed 10 steps; the gain is the engine's network gain.
        let mut spikes = vec![[false; CELLS]; 40];
        spikes[5][A] = true;
        spikes[15][P] = true;
        let s = TpStimulus {
            name: "pair".into(),
            split: Split::HeldOut,
            kind: TpKind::Random,
            spikes,
            w0: [0.5, -0.5],
            episodes: vec![],
        };
        let e = engine(&r, &s);
        let d = (-1.0f64 / 20.0).exp();
        let x_a = d.powi(10);
        let x_mean = (x_a + 1.0) / 3.0;
        let h = (-1.0f64 / 2000.0).exp();
        let rate = ((1.0 - h) * h.powi(10) + (1.0 - h)) / 3.0;
        let gain = (1.0 + 0.25 * x_mean * x_mean - 0.15 * rate).clamp(0.05, 5.0);
        // Before the maintenance pass at step 19 (k + 1 = 20).
        assert!((e.w[15][0] - (0.5 + 0.002 * gain * x_a)).abs() < 1e-12);
        assert_eq!(e.w[15][1], -0.5);
        // The pass at step 19 scales the row toward a summed 1.0.
        let sum = e.w[19][0] - e.w[19][1];
        assert!(sum < e.w[18][0] - e.w[18][1]);
        // The biology: no LTP for an isolated pair (no earlier post spike
        // in o2), depression for post-before-pre.
        let b = biology(&r, &s);
        assert_eq!(b.w[39][0], 0.5);
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        assert_eq!(a, suite(&r, Split::Train, 5));
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(h.iter().all(|y| y.name != x.name));
            assert!(x.len() <= MAX_STEPS);
        }
        for y in &h {
            assert!(y.len() <= MAX_STEPS, "{}: {}", y.name, y.len());
        }
    }

    #[test]
    fn an_ideal_design_tracks_its_kernel() {
        let r = reference();
        let dev = An231e04::pika_measured().model;
        let train = suite(&r, Split::Train, 3);
        let sc = scales(&r, &train);
        let held = suite(&r, Split::HeldOut, 3);
        let tg = Targets::of(&r, &held);
        let th = TpThresholds::default();
        for (form, chans) in [
            (Form::Engine, X.to_vec()),
            (Form::Engine, RATE.to_vec()),
            (Form::Biology, vec![R1, O1, O2]),
        ] {
            let g = TpGenome {
                form,
                on_chip: chans,
                predict: true,
                fast_m: 1.0,
                slow_m: 1.0 / 15.0,
                headroom: 1.5,
                dac_bits: 16,
                adc_bits: 16,
                host_sync: true,
            };
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(d.violations.is_empty(), "{:?}", d.violations);
            let (e, b) = evaluate(&d, &r, &held, &tg, &dev, &ideal()).unwrap();
            let own = if form == Form::Engine { e } else { b };
            assert!(own.worst_ratio(&th) < 0.5, "{g:?}: {own:?}");
        }
    }

    #[test]
    fn the_engine_departs_from_the_biology() {
        let r = reference();
        let held = suite(&r, Split::HeldOut, 3);
        let tg = Targets::of(&r, &held);
        let m = metrics_with(&r, &held, &tg.biology, &mut |i, _| {
            Ok((tg.engine[i].clone(), 0.0))
        })
        .unwrap();
        assert!(m.freq_err > 0.05 && m.scaling_err > 0.05, "{m:?}");
        // The biology's frequency dependence: at -10 ms, depression at 1 Hz
        // and potentiation at 50 Hz (Sjostrom et al. 2001).
        let at = |hz: f64, lag: f64| {
            m.freq
                .iter()
                .find(|x| x.0 == hz && x.1 == lag)
                .map(|x| x.2)
                .unwrap()
        };
        assert!(at(1.0, -10.0) < 0.0 && at(50.0, -10.0) > 0.0);
        assert!(at(50.0, 10.0) > at(1.0, 10.0));
    }
}
