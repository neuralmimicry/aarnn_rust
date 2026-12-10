// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Gap-junction coupling and volume-transmission field synthesis
//! (`ames kernel gap-junction-field`).
//!
//! The Runner adds an electrical-coupling current to every hidden cell
//! (`aarnn::dynamics::apply_local_gap_junction_coupling`, or the mean-field
//! fallback without geometry) and then multiplies the cell's current by a
//! volume-transmission factor from the neuromodulatory cells active at that
//! step (`aarnn::dynamics::volume_transmission_factors_from_positions`):
//!
//! ```text
//! gap_j    = g sum_i w_ij (v_i - v_j) / sum_i w_ij,   w_ij = 1 - d_ij / R  (d_ij <= R)
//! factor_j = clamp(1 + s tone/3 sum_src exp(-d^2 / 2 R_f^2), 0.5, 2.5)
//! ```
//!
//! Both are memoryless functions of the step's membrane potentials and
//! source spikes. The harness takes a cluster of three coupled cells in a
//! chain (the middle cell has two partners, the ends one each) and two
//! neuromodulatory sources, and compares:
//!
//! - **suminv**: the coupling as one SumInv stage per cell, the membrane
//!   potentials written by the host, the currents read back;
//! - **field-sections**: the biological field's clearance as one
//!   FilterBilinear section per cell (the engine's field has no time course
//!   and stays on the host);
//! - **full**: both on the chip.
//!
//! Every figure is SIMULATED. The two verdicts are never merged:
//!
//! - *Functional*: the coupling currents and field factors match the
//!   engine's functions at its step.
//! - *Biological*: against ohmic, reciprocal gap junctions
//!   (`I_j = sum_i G_ij (V_i - V_j)`, `G_ij = G_ji`) and a field that a
//!   release builds up and uptake clears (first order). Metrics PROPOSED.

use ndarray::Array1;
use serde::{Deserialize, Serialize};

use aarnn_rust::aarnn::dynamics::{
    SpatialPoint3, apply_gap_junction_mean_field, apply_local_gap_junction_coupling,
    volume_transmission_factors_from_positions,
};

use crate::error::{AmesError, Result};
use crate::fpaa_resource_model::{DeviceModel, best_ratio};
use crate::kernel_stp::{Live, block_len};
use crate::kernel_synaptic_filter::{
    self as sf, BranchDesign, FUNCTIONAL_FAIL_RANK, HOST_WRITE_LATENCY_US, MAX_STEPS, RailCount,
    SectionSpec, SfSimConfig,
};
use crate::stimulus::Split;
use crate::util;

pub const GJ_SCHEMA: u32 = 1;
/// Cells in the coupled cluster and neuromodulatory sources.
pub const CELLS: usize = 3;
pub const SOURCES: usize = 2;
const V_REST: f64 = -65.0;
const V_SPIKE: f64 = 30.0;
/// Clock of the static SumInv stage (Hz, before realisation).
const SUMINV_CLOCK_HZ: f64 = 250.0e3;

// ---------------------------------------------------------------- reference

/// The engine's parameters for one cluster.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjParams {
    /// `aarnn_gap_junction_strength` g.
    pub strength: f64,
    /// `aarnn_gap_junction_radius` R.
    pub radius: f64,
    /// `volume_transmission_strength` s.
    pub field_strength: f64,
    /// `volume_transmission_radius` R_f.
    pub field_radius: f64,
    /// Clearance time constant of the biological field (ms).
    pub clearance_ms: f64,
}

impl Default for GjParams {
    /// The human biomimicry profile (`src/config.rs:2019-2025`) and a
    /// first-order dopamine clearance of Km / Vmax = 0.2 uM / 4 uM/s.
    fn default() -> Self {
        Self {
            strength: 0.02,
            radius: 0.2,
            field_strength: 0.1,
            field_radius: 0.35,
            clearance_ms: 50.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjReference {
    pub dt_ms: f64,
    pub params: GjParams,
    pub clearance_decay: f64,
    pub cells: Vec<[f64; 3]>,
    pub sources: Vec<[f64; 3]>,
    /// The engine's distance weights `w_ij` (0 beyond R).
    pub weights: Vec<Vec<f64>>,
    /// Current into cell j per mV of `v_i` as the engine applies it (row j,
    /// read off the engine function by unit probes; diagonal included).
    pub engine_g: Vec<Vec<f64>>,
    /// Biological junction conductances (symmetric, diagonal = minus the
    /// row's sum): `g w_ij` over the cluster's mean summed weight, so that
    /// the mean total coupling per cell equals the engine's.
    pub bio_g: Vec<Vec<f64>>,
    /// `exp(-d^2 / 2 R_f^2)` within R_f, source m (row) to cell j.
    pub field_gain: Vec<Vec<f64>>,
}

fn point(p: [f64; 3]) -> SpatialPoint3 {
    SpatialPoint3 {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}

fn dist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// The engine's coupling currents for one step's membrane potentials.
fn engine_gap(p: &GjParams, pos: &[SpatialPoint3], v: &[f64]) -> Vec<f64> {
    let v = Array1::from(v.to_vec());
    let mut curr = Array1::zeros(v.len());
    if !apply_local_gap_junction_coupling(&mut curr, &v, p.strength, p.radius, None, |i| pos[i]) {
        apply_gap_junction_mean_field(&mut curr, &v, p.strength);
    }
    curr.to_vec()
}

impl GjReference {
    pub fn new(p: &GjParams, dt_ms: f64) -> Result<Self> {
        if !(dt_ms.is_finite() && dt_ms > 0.0 && dt_ms <= 10.0) {
            return Err(AmesError::invalid(format!("dt_ms {dt_ms} outside (0, 10]")));
        }
        if !(p.strength.is_finite() && p.strength > 0.0 && p.strength <= 1.0) {
            return Err(AmesError::invalid("gap strength outside (0, 1]"));
        }
        if !(p.field_strength.is_finite() && p.field_strength > 0.0 && p.field_strength <= 1.0) {
            return Err(AmesError::invalid("field strength outside (0, 1]"));
        }
        if !(p.radius.is_finite() && p.radius > 0.0 && p.field_radius.is_finite()) {
            return Err(AmesError::invalid("radii must be positive"));
        }
        if !(p.clearance_ms.is_finite() && (5.0..=2000.0).contains(&p.clearance_ms)) {
            return Err(AmesError::invalid("clearance_ms outside [5, 2000]"));
        }
        // A chain: cells 0-1 at 0.5 R, 1-2 at about 0.77 R, 0-2 beyond R.
        let r = p.radius;
        let cells = vec![
            [0.0, 0.0, 0.0],
            [0.5 * r, 0.0, 0.0],
            [1.25 * r, 0.15 * r, 0.0],
        ];
        // Sources within R_f of every cell (positions scale with R_f).
        let rf = p.field_radius.max(0.01);
        let sources = vec![
            [0.15 * rf, 0.35 * rf, 0.0],
            [0.85 * rf, -0.3 * rf, 0.15 * rf],
        ];
        let pos: Vec<SpatialPoint3> = cells.iter().map(|&c| point(c)).collect();
        let mut weights = vec![vec![0.0; CELLS]; CELLS];
        for j in 0..CELLS {
            for i in 0..CELLS {
                let d = dist(cells[i], cells[j]);
                if i != j && d <= r && d > 1e-9 {
                    weights[j][i] = (1.0 - d / r).max(0.0);
                }
            }
        }
        let mut engine_g = vec![vec![0.0; CELLS]; CELLS];
        for i in 0..CELLS {
            let mut v = vec![0.0; CELLS];
            v[i] = 1.0;
            let c = engine_gap(p, &pos, &v);
            for j in 0..CELLS {
                engine_g[j][i] = c[j];
            }
        }
        let sums: Vec<f64> = weights.iter().map(|w| w.iter().sum()).collect();
        let coupled: Vec<f64> = sums.iter().copied().filter(|&s| s > 0.0).collect();
        let mean_sum = coupled.iter().sum::<f64>() / coupled.len().max(1) as f64;
        let mut bio_g = vec![vec![0.0; CELLS]; CELLS];
        for j in 0..CELLS {
            for i in 0..CELLS {
                if i != j && mean_sum > 0.0 {
                    bio_g[j][i] = p.strength * weights[j][i] / mean_sum;
                }
            }
            bio_g[j][j] = -bio_g[j].iter().sum::<f64>();
        }
        let two_s2 = 2.0 * rf * rf;
        let field_gain = sources
            .iter()
            .map(|&s| {
                cells
                    .iter()
                    .map(|&c| {
                        let d = dist(s, c);
                        if d <= rf {
                            (-(d * d) / two_s2).exp()
                        } else {
                            0.0
                        }
                    })
                    .collect()
            })
            .collect();
        Ok(Self {
            dt_ms,
            params: p.clone(),
            clearance_decay: (-dt_ms / p.clearance_ms).exp(),
            cells,
            sources,
            weights,
            engine_g,
            bio_g,
            field_gain,
        })
    }

    fn positions(&self) -> Vec<SpatialPoint3> {
        self.cells.iter().map(|&c| point(c)).collect()
    }

    /// The conductance matrix a form applies (row j: current into cell j).
    pub fn matrix(&self, form: Form) -> &Vec<Vec<f64>> {
        match form {
            Form::Engine => &self.engine_g,
            Form::Biology => &self.bio_g,
        }
    }

    fn tone_scale(tone: f64) -> f64 {
        tone.clamp(0.0, 3.0) / 3.0
    }

    /// The field sum (before tone and clamp) for one step's sources.
    fn field_sum(&self, src: &[bool; SOURCES]) -> [f64; CELLS] {
        let mut e = [0.0; CELLS];
        for (m, &on) in src.iter().enumerate() {
            if on {
                for (j, x) in e.iter_mut().enumerate() {
                    *x += self.field_gain[m][j];
                }
            }
        }
        e
    }

    fn factor(&self, tone: f64, c: f64) -> f64 {
        (1.0 + self.params.field_strength * Self::tone_scale(tone) * c).clamp(0.5, 2.5)
    }
}

/// Which kernel a design realises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Form {
    Engine,
    Biology,
}

/// Per-step coupling currents and field factors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GjTrace {
    pub gap: Vec<[f64; CELLS]>,
    pub factor: Vec<[f64; CELLS]>,
}

/// The Runner's kernel step by step: the engine functions themselves.
pub fn engine(r: &GjReference, s: &GjStimulus) -> GjTrace {
    let pos = r.positions();
    let mut tr = GjTrace::default();
    for k in 0..s.len() {
        let gap = engine_gap(&r.params, &pos, &s.v[k]);
        let active: Vec<SpatialPoint3> = (0..SOURCES)
            .filter(|&m| s.src[k][m])
            .map(|m| point(r.sources[m]))
            .collect();
        let f = volume_transmission_factors_from_positions(
            r.params.field_radius,
            r.params.field_strength,
            s.tone,
            &active,
            &pos,
        );
        tr.gap.push([gap[0], gap[1], gap[2]]);
        tr.factor.push([f[0], f[1], f[2]]);
    }
    tr
}

/// The biological reference: ohmic reciprocal junctions, and the field
/// built by each release and cleared by first-order uptake. The clearance
/// kernel has unit area, so one release gives the same total exposure as
/// the engine's one-step field.
pub fn biology(r: &GjReference, s: &GjStimulus) -> GjTrace {
    let d = r.clearance_decay;
    let mut c = [0.0f64; CELLS];
    let mut tr = GjTrace::default();
    for k in 0..s.len() {
        let v = &s.v[k];
        let mut gap = [0.0; CELLS];
        for (j, gj) in gap.iter_mut().enumerate() {
            *gj = (0..CELLS).map(|i| r.bio_g[j][i] * v[i]).sum();
        }
        let e = r.field_sum(&s.src[k]);
        let mut f = [1.0; CELLS];
        for j in 0..CELLS {
            c[j] = d * c[j] + (1.0 - d) * e[j];
            f[j] = r.factor(s.tone, c[j]);
        }
        tr.gap.push(gap);
        tr.factor.push(f);
    }
    tr
}

impl Form {
    pub fn trace(self, r: &GjReference, s: &GjStimulus) -> GjTrace {
        match self {
            Form::Engine => engine(r, s),
            Form::Biology => biology(r, s),
        }
    }
}

// ---------------------------------------------------------------- stimuli

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum GjKind {
    /// Each cell in turn stepped by +-dv from rest, the others at rest: the
    /// junction conductances as a paired recording measures them.
    Probe { dv_mv: f64 },
    /// Membranes at rest and isolated source spikes: the field's kernel.
    FieldIsolated,
    /// Fluctuating membranes with spikes, oscillations and source activity.
    Drive,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjStimulus {
    pub name: String,
    pub split: Split,
    pub kind: GjKind,
    /// `(dopamine + ACh + serotonin) / 3`.
    pub tone: f64,
    pub v: Vec<[f64; CELLS]>,
    /// Sources active as the engine sees them at each step.
    pub src: Vec<[bool; SOURCES]>,
    /// Probe: (stepped cell, first step, end); field: (source, step, 0).
    pub events: Vec<(usize, usize, usize)>,
}

impl GjStimulus {
    pub fn len(&self) -> usize {
        self.v.len()
    }

    pub fn is_empty(&self) -> bool {
        self.v.is_empty()
    }
}

fn steps(ms: f64, dt: f64) -> usize {
    sf::steps_for(ms, dt)
}

fn probe(r: &GjReference, name: &str, split: Split, dv: f64) -> GjStimulus {
    let (hold, gap) = (steps(50.0, r.dt_ms), steps(100.0, r.dt_ms));
    let mut v = vec![[V_REST; CELLS]; gap];
    let mut events = Vec::new();
    for i in 0..CELLS {
        for sign in [1.0, -1.0] {
            let a = v.len();
            for _ in 0..hold {
                let mut x = [V_REST; CELLS];
                x[i] = V_REST + sign * dv;
                v.push(x);
            }
            events.push((i, a, a + hold));
            v.extend(std::iter::repeat_n([V_REST; CELLS], gap));
        }
    }
    let n = v.len();
    GjStimulus {
        name: name.into(),
        split,
        kind: GjKind::Probe { dv_mv: dv },
        tone: 1.0,
        v,
        src: vec![[false; SOURCES]; n],
        events,
    }
}

fn field_isolated(
    r: &GjReference,
    name: &str,
    split: Split,
    seed: u64,
    count: usize,
    tone: f64,
) -> GjStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let spacing = steps((10.0 * r.params.clearance_ms).max(200.0), r.dt_ms);
    let mut t = steps(200.0, r.dt_ms);
    let mut events = Vec::with_capacity(count);
    for i in 0..count {
        if i > 0 {
            t += spacing + rng.usize(0..=spacing / 8);
        }
        events.push((i % SOURCES, t, 0));
    }
    let n = t + spacing + 1;
    let mut src = vec![[false; SOURCES]; n];
    for &(m, k, _) in &events {
        src[k][m] = true;
    }
    GjStimulus {
        name: name.into(),
        split,
        kind: GjKind::FieldIsolated,
        tone,
        v: vec![[V_REST; CELLS]; n],
        src,
        events,
    }
}

/// Fluctuating membranes for a drive stimulus.
#[derive(Debug, Clone, Copy)]
struct DriveSpec {
    dur_ms: f64,
    mean_mv: f64,
    sigma_mv: f64,
    /// Shared fraction of the membrane noise.
    rho: f64,
    spike_hz: f64,
    /// Subthreshold oscillation (Hz, mV); cells 40 degrees apart.
    osc: Option<(f64, f64)>,
    src_hz: f64,
    /// Source bursts (Hz range) of 20-80 ms every 0.3-1.5 s.
    burst: Option<(f64, f64)>,
    tone: f64,
}

fn drive(r: &GjReference, name: &str, split: Split, seed: u64, d: DriveSpec) -> GjStimulus {
    let mut rng = fastrand::Rng::with_seed(seed);
    let dt = r.dt_ms;
    let n = steps(d.dur_ms, dt);
    let a = (-dt / 10.0f64).exp();
    let sd = d.sigma_mv * (1.0 - a * a).sqrt();
    let (mut x, mut refr) = ([0.0f64; CELLS], [0usize; CELLS]);
    let mut v = Vec::with_capacity(n);
    for k in 0..n {
        let common = util::normal(&mut rng);
        let mut vk = [0.0; CELLS];
        for j in 0..CELLS {
            let own = util::normal(&mut rng);
            x[j] = a * x[j] + sd * (d.rho.sqrt() * common + (1.0 - d.rho).sqrt() * own);
            let osc = d.osc.map_or(0.0, |(hz, amp)| {
                amp * (std::f64::consts::TAU * hz * k as f64 * dt / 1000.0
                    + (j as f64) * 40f64.to_radians())
                .sin()
            });
            vk[j] = (d.mean_mv + x[j] + osc).clamp(-85.0, 0.0);
            if refr[j] > 0 {
                refr[j] -= 1;
            } else if rng.f64() < d.spike_hz * dt / 1000.0 {
                vk[j] = V_SPIKE;
                x[j] -= 8.0;
                refr[j] = steps(2.0, dt);
            }
        }
        v.push(vk);
    }
    let mut rate = vec![d.src_hz; n];
    if let Some((lo, hi)) = d.burst {
        let mut t = steps(300.0, dt);
        while t < n {
            let len = steps(20.0 + 60.0 * rng.f64(), dt);
            let f = lo + (hi - lo) * rng.f64();
            for x in rate.iter_mut().skip(t).take(len) {
                *x = f;
            }
            t += len + steps(300.0 + 1200.0 * rng.f64(), dt);
        }
    }
    let src = rate
        .iter()
        .map(|&hz| {
            let p = (hz * dt / 1000.0).clamp(0.0, 1.0);
            [rng.f64() < p, rng.f64() < p]
        })
        .collect();
    GjStimulus {
        name: name.into(),
        split,
        kind: GjKind::Drive,
        tone: d.tone,
        v,
        src,
        events: vec![],
    }
}

/// Training and held-out suites, in disjoint seed namespaces and with
/// other probe steps, membrane statistics, rhythms, source rates and tones.
pub fn suite(r: &GjReference, split: Split, seed: u64) -> Vec<GjStimulus> {
    let s = |name: &str| util::mix(seed, util::tag(name));
    let base = DriveSpec {
        dur_ms: 8000.0,
        mean_mv: -62.0,
        sigma_mv: 4.0,
        rho: 0.3,
        spike_hz: 4.0,
        osc: None,
        src_hz: 4.0,
        burst: None,
        tone: 1.0,
    };
    match split {
        Split::Train => vec![
            probe(r, "probe-7mv", split, 7.0),
            drive(r, "ou-62mv", split, s("gj-train-ou"), base),
            drive(
                r,
                "osc-6hz",
                split,
                s("gj-train-osc"),
                DriveSpec {
                    dur_ms: 4000.0,
                    mean_mv: -60.0,
                    sigma_mv: 1.5,
                    spike_hz: 2.0,
                    osc: Some((6.0, 4.0)),
                    src_hz: 2.0,
                    tone: 1.5,
                    ..base
                },
            ),
            field_isolated(r, "field-isolated-6", split, s("gj-train-field"), 6, 3.0),
            drive(
                r,
                "burst-60-120hz",
                split,
                s("gj-train-burst"),
                DriveSpec {
                    dur_ms: 6000.0,
                    mean_mv: -58.0,
                    sigma_mv: 5.0,
                    spike_hz: 8.0,
                    src_hz: 1.0,
                    burst: Some((60.0, 120.0)),
                    tone: 2.0,
                    ..base
                },
            ),
        ],
        Split::HeldOut => vec![
            probe(r, "probe-10mv", split, 10.0),
            drive(
                r,
                "ou-65mv",
                split,
                s("gj-heldout-ou"),
                DriveSpec {
                    dur_ms: 10_000.0,
                    mean_mv: -65.0,
                    sigma_mv: 3.0,
                    rho: 0.5,
                    spike_hz: 6.0,
                    src_hz: 6.0,
                    tone: 0.8,
                    ..base
                },
            ),
            drive(
                r,
                "osc-10hz",
                split,
                s("gj-heldout-osc"),
                DriveSpec {
                    dur_ms: 4000.0,
                    mean_mv: -58.0,
                    sigma_mv: 1.0,
                    spike_hz: 1.0,
                    osc: Some((10.0, 6.0)),
                    src_hz: 3.0,
                    tone: 1.2,
                    ..base
                },
            ),
            field_isolated(r, "field-isolated-8", split, s("gj-heldout-field"), 8, 2.5),
            drive(
                r,
                "burst-80-160hz",
                split,
                s("gj-heldout-burst"),
                DriveSpec {
                    dur_ms: 6000.0,
                    mean_mv: -55.0,
                    sigma_mv: 6.0,
                    spike_hz: 10.0,
                    src_hz: 1.0,
                    burst: Some((80.0, 160.0)),
                    tone: 3.0,
                    ..base
                },
            ),
        ],
    }
}

// ---------------------------------------------------------------- design

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Site {
    Host,
    Chip,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjGenome {
    pub gap_site: Site,
    pub field_site: Site,
    /// The kernel realised (and tuned against).
    pub form: Form,
    /// The host writes each membrane potential minus the cluster mean (the
    /// coupling is blind to a common offset).
    pub centred: bool,
    /// Bilinear completion and between-tick prediction of the field
    /// sections (as in the STP harness).
    pub predict: bool,
    /// Clocks per step of the field sections; 1/K for a decimated one.
    pub field_m: f64,
    pub headroom: f64,
    pub dac_bits: u8,
    pub adc_bits: u8,
    /// Host writes phase-locked to the CAB clocks (ASSUMED).
    pub host_sync: bool,
}

impl GjGenome {
    pub fn validate(&self) -> Result<()> {
        let ok_bits = |b: u8| (4..=16).contains(&b);
        if !(self.headroom.is_finite() && (1.0..=64.0).contains(&self.headroom)) {
            return Err(AmesError::invalid("headroom outside [1, 64]"));
        }
        if !ok_bits(self.dac_bits) || !ok_bits(self.adc_bits) {
            return Err(AmesError::invalid("converter bits outside 4..=16"));
        }
        if self.field_site == Site::Chip && self.form == Form::Engine {
            return Err(AmesError::invalid(
                "the engine's field has no time course: it has no section to put on the chip",
            ));
        }
        let m = self.field_m;
        if !(m.is_finite() && m > 0.0 && m <= 4096.0) {
            return Err(AmesError::invalid("clocks per step outside (0, 4096]"));
        }
        if m < 1.0 && ((1.0 / m) - (1.0 / m).round()).abs() > 1e-6 {
            return Err(AmesError::invalid(
                "fewer than one clock per step must be 1/K for a whole K",
            ));
        }
        Ok(())
    }
}

const K_MAX: usize = 16;

/// Signal ranges on the training suite (engine units).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjScales {
    pub v_max: f64,
    /// Largest |v_i - cluster mean|.
    pub dv_max: f64,
    /// Largest |coupling current|, engine and biological forms.
    pub gap_max: [f64; 2],
    /// Largest decay-weighted block sum of the field deposits
    /// `(1 - d) E`, K = 1..=16.
    pub field_block_max: Vec<f64>,
    pub field_state_max: f64,
}

pub fn scales(r: &GjReference, train: &[GjStimulus]) -> GjScales {
    let mut sc = GjScales {
        v_max: 1e-9,
        dv_max: 1e-9,
        gap_max: [1e-9; 2],
        field_block_max: vec![1e-9; K_MAX],
        field_state_max: 1e-9,
    };
    let d = r.clearance_decay;
    for s in train {
        let (te, tb) = (engine(r, s), biology(r, s));
        let mut c = [0.0f64; CELLS];
        let mut acc = [[0.0f64; CELLS]; K_MAX];
        for k in 0..s.len() {
            let v = &s.v[k];
            let mean = v.iter().sum::<f64>() / CELLS as f64;
            for (j, &vj) in v.iter().enumerate() {
                sc.v_max = sc.v_max.max(vj.abs());
                sc.dv_max = sc.dv_max.max((vj - mean).abs());
                sc.gap_max[0] = sc.gap_max[0].max(te.gap[k][j].abs());
                sc.gap_max[1] = sc.gap_max[1].max(tb.gap[k][j].abs());
            }
            let e = r.field_sum(&s.src[k]);
            for j in 0..CELLS {
                let dep = (1.0 - d) * e[j];
                c[j] = d * c[j] + dep;
                sc.field_state_max = sc.field_state_max.max(c[j]);
                for (kk, a) in acc.iter_mut().enumerate() {
                    a[j] = d * a[j] + dep;
                    if (k + 1).is_multiple_of(kk + 1) {
                        sc.field_block_max[kk] = sc.field_block_max[kk].max(a[j].abs());
                        a[j] = 0.0;
                    }
                }
            }
        }
    }
    sc
}

/// The coupling as one SumInv stage per cell (capacitor-ratio weights).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SumInvDesign {
    pub f_clk_hz: f64,
    pub sys_div: u32,
    pub cab_div: u32,
    /// mV at a full-scale input, and current at a full-scale output.
    pub in_fs: f64,
    pub out_fs: f64,
    /// Nominal and realised weights, row j: output j from input i.
    pub coeff: Vec<Vec<f64>>,
    pub realised: Vec<Vec<f64>>,
    pub inputs_per_opamp: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjResources {
    pub opamps: u32,
    pub io_cells: u32,
    pub clock_domains: u32,
    /// Clusters one chip holds, and the resource that limits it.
    pub per_chip: u32,
    pub limited_by: String,
    pub host_writes_per_step: u32,
    pub host_reads_per_step: u32,
    pub host_digital: Vec<String>,
    pub decoded: Vec<String>,
    pub unseen: Vec<String>,
    pub assumed: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjDesign {
    pub genome: GjGenome,
    pub suminv: Option<SumInvDesign>,
    pub field: Vec<BranchDesign>,
    pub resources: GjResources,
    pub violations: Vec<String>,
}

pub fn synthesize(
    r: &GjReference,
    g: &GjGenome,
    sc: &GjScales,
    dev: &DeviceModel,
    host_jitter_us: f64,
) -> Result<GjDesign> {
    g.validate()?;
    let hold_ms = r.dt_ms - 6.0 * host_jitter_us.max(0.0) / 1000.0;
    let mut violations = Vec::new();
    let suminv = (g.gap_site == Site::Chip).then(|| {
        let (f, sys_div, cab_div) = sf::realise_clock(SUMINV_CLOCK_HZ, dev);
        let settle_ms = 1.5 * 1000.0 / f + HOST_WRITE_LATENCY_US / 1000.0;
        if settle_ms >= hold_ms {
            violations.push(format!(
                "gap: the SumInv output settles {settle_ms:.3} ms after the write, not before the read"
            ));
        }
        let in_fs = if g.centred { sc.dv_max } else { sc.v_max } * g.headroom;
        let out_fs = sc.gap_max[usize::from(g.form == Form::Biology)] * g.headroom;
        let m = r.matrix(g.form);
        let mut coeff = vec![vec![0.0; CELLS]; CELLS];
        let mut realised = vec![vec![0.0; CELLS]; CELLS];
        let mut inputs = vec![0u32; CELLS];
        for j in 0..CELLS {
            for i in 0..CELLS {
                let c = m[j][i] * in_fs / out_fs;
                coeff[j][i] = c;
                if c.abs() > 1e-12 {
                    let (q, clamped) = best_ratio(c.abs(), dev.cap_units_max);
                    if clamped {
                        violations.push(format!(
                            "gap: weight {c:.5} (cell {j} from {i}) needs a ratio outside 1/255..255"
                        ));
                    }
                    realised[j][i] = q.copysign(c);
                    inputs[j] += 1;
                }
            }
            if inputs[j] > dev.max_inputs_per_opamp {
                violations.push(format!(
                    "gap: cell {j} sums {} inputs; a SumInv takes {}",
                    inputs[j], dev.max_inputs_per_opamp
                ));
            }
        }
        SumInvDesign {
            f_clk_hz: f,
            sys_div,
            cab_div,
            in_fs,
            out_fs,
            coeff,
            realised,
            inputs_per_opamp: inputs,
        }
    });
    let field: Vec<BranchDesign> = if g.field_site == Site::Chip {
        let k = block_len(g.field_m, r.dt_ms, dev);
        let input_max = sc.field_block_max[k.clamp(1, K_MAX) - 1] / k.max(1) as f64;
        (0..CELLS)
            .map(|j| {
                sf::synth_section(
                    &SectionSpec {
                        name: &format!("field{j}"),
                        tau_ms: r.params.clearance_ms,
                        decay: r.clearance_decay,
                        input_max,
                        state_max: sc.field_state_max,
                        headroom: g.headroom,
                        f_want: g.field_m / (r.dt_ms / 1000.0),
                        host_sync: g.host_sync,
                        on_chip: false,
                        rail_at_input_ss: false,
                    },
                    r.dt_ms,
                    hold_ms,
                    dev,
                    &mut violations,
                )
            })
            .collect()
    } else {
        vec![]
    };
    // A section's violations repeat per cell: keep one of each.
    violations.dedup_by(|a, b| a.get(6..) == b.get(6..) && a.starts_with("field"));
    let gap_on = u32::from(suminv.is_some());
    let opamps = gap_on * CELLS as u32 + field.len() as u32;
    let io_cells = gap_on * 2 * CELLS as u32 + 2 * field.len() as u32;
    let clock_domains = gap_on + u32::from(!field.is_empty());
    let (per_chip, limited_by) = if opamps == 0 {
        (0, "no chip stage".to_string())
    } else {
        let mut lim = [
            (dev.opamps / opamps, "op-amps"),
            (dev.io_cells / io_cells, "analogue I/O cells"),
        ];
        lim.sort_by_key(|x| x.0);
        (lim[0].0, lim[0].1.to_string())
    };
    if opamps > 0 && per_chip == 0 {
        violations.push(format!(
            "a cluster needs {io_cells} analogue I/O cells and {opamps} op-amps; the chip has {} and {}",
            dev.io_cells, dev.opamps
        ));
    }
    let form = match g.form {
        Form::Engine => "the engine's",
        Form::Biology => "the biological",
    };
    let mut host_digital = Vec::new();
    match g.gap_site {
        Site::Host => host_digital.push(format!(
            "{form} coupling currents: {} multiply-adds per step",
            CELLS * CELLS
        )),
        Site::Chip if g.centred => {
            host_digital.push("the cluster mean, subtracted before the DACs (3 adds)".into())
        }
        Site::Chip => {}
    }
    match g.field_site {
        Site::Host => host_digital.push(format!(
            "{form} field: Gaussian source sums{}, tone and clamp",
            if g.form == Form::Biology {
                " and the clearance (one multiply-add per cell)"
            } else {
                ""
            }
        )),
        Site::Chip => {
            host_digital.push(
                "field deposits (1 - d) sum_src G(d) per cell; factor clamp(1 + s tone/3 c)".into(),
            );
            if g.predict {
                host_digital
                    .push("bilinear completion and between-tick prediction of each section".into());
            }
        }
    }
    let mut decoded = Vec::new();
    let mut unseen = Vec::new();
    let mut assumed = vec![
        format!("{}-bit external input DAC per analogue input", g.dac_bits),
        format!(
            "{}-bit external ADC per readout (the Pi.Ka has no ADC path)",
            g.adc_bits
        ),
    ];
    if suminv.is_some() {
        unseen.push("SumInv (summing stage) layout: in no decoded public design".into());
        assumed.push("SumInv weights as capacitor ratios (8-bit codes, 0.1 % mismatch)".into());
    }
    if !field.is_empty() {
        decoded.push(
            "FilterBilinear sections (measured on the Pi.Ka: tau up to 4.07 s at 62.7 Hz; leak 2 +- 2 Cout units x Hz)".into(),
        );
        if g.host_sync {
            assumed.push("host writes phase-locked to the CAB clocks".into());
        } else {
            decoded.push("free-running host writes (25 us measured latency)".into());
        }
    }
    let n_in = gap_on * CELLS as u32 + field.len() as u32;
    Ok(GjDesign {
        genome: g.clone(),
        suminv,
        field,
        resources: GjResources {
            opamps,
            io_cells,
            clock_domains,
            per_chip,
            limited_by,
            host_writes_per_step: n_in,
            host_reads_per_step: n_in,
            host_digital,
            decoded,
            unseen,
            assumed,
        },
        violations,
    })
}

// ---------------------------------------------------------------- simulator

/// Simulate a design. Host-side parts are the exact digital kernels
/// (`eng`, `bio`: the target traces of the same stimulus). Returns the
/// host's per-step currents and factors and the fraction of samples at a
/// rail.
pub fn simulate(
    d: &GjDesign,
    r: &GjReference,
    s: &GjStimulus,
    eng: &GjTrace,
    bio: &GjTrace,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(GjTrace, f64)> {
    let n = s.len();
    if n == 0 || n > MAX_STEPS {
        return Err(AmesError::invalid(format!(
            "stimulus {} has {n} steps; allowed 1..={MAX_STEPS}",
            s.name
        )));
    }
    let g = &d.genome;
    let host = match g.form {
        Form::Engine => eng,
        Form::Biology => bio,
    };
    let mut out = host.clone();
    let mut cnt = RailCount::default();
    let conv = cfg.converters;
    let mut rng = fastrand::Rng::with_seed(util::mix(cfg.mismatch_seed, util::tag("gj-device")));
    let mut trng = fastrand::Rng::with_seed(util::mix(
        cfg.mismatch_seed,
        util::tag(&format!("gj-timing:{}", s.name)),
    ));
    if let Some(si) = &d.suminv {
        let mut gain = vec![vec![0.0; CELLS]; CELLS];
        let mut os = [0.0; CELLS];
        for ((row, real), o) in gain.iter_mut().zip(&si.realised).zip(os.iter_mut()) {
            for (gi, &w) in row.iter_mut().zip(real) {
                if w != 0.0 {
                    *gi = w * sf::cap_mismatch(cfg, dev, &mut rng);
                }
            }
            // The op-amp's input offset, through the stage's noise gain.
            *o = sf::opamp_offset(cfg, dev, &mut rng)
                * (1.0 + real.iter().map(|x| x.abs()).sum::<f64>());
        }
        let noise = if cfg.noise {
            dev.noise_v_per_rthz * (si.f_clk_hz / 2.0).sqrt() / (dev.rail_v / 2.0)
        } else {
            0.0
        };
        for k in 0..n {
            let v = &s.v[k];
            let rf = if g.centred {
                v.iter().sum::<f64>() / CELLS as f64
            } else {
                0.0
            };
            let mut q = [0.0; CELLS];
            for i in 0..CELLS {
                let x = (v[i] - rf) / si.in_fs;
                cnt.samples += 1;
                if x.abs() > 1.0 {
                    cnt.railed += 1;
                }
                q[i] = sf::quantise(x, g.dac_bits, conv);
            }
            for j in 0..CELLS {
                let mut y = os[j] + (0..CELLS).map(|i| gain[j][i] * q[i]).sum::<f64>();
                if noise > 0.0 {
                    y += util::normal(&mut trng) * noise;
                }
                cnt.samples += 1;
                if y.abs() >= 1.0 {
                    cnt.railed += 1;
                }
                out.gap[k][j] = sf::quantise(y, g.adc_bits, conv) * si.out_fs;
            }
        }
    }
    if !d.field.is_empty() {
        let (write_t, read_t) = sf::host_times(n, r.dt_ms, cfg, &mut trng);
        let lat = sf::host_latency_ms(cfg);
        let dc = r.clearance_decay;
        let mut live: Vec<Live> = d
            .field
            .iter()
            .map(|bd| {
                let si = sf::section_instance(bd, dev, cfg, &mut rng);
                let t0 = sf::first_tick(bd, g.host_sync, lat, r.dt_ms, &mut trng);
                Live::new(bd, si, t0, dc, r.dt_ms, g.host_sync, g.adc_bits, conv)
            })
            .collect();
        let what: Vec<String> = (0..CELLS)
            .map(|j| format!("field{j} on {}", s.name))
            .collect();
        for k in 0..n {
            let e = r.field_sum(&s.src[k]);
            for (j, l) in live.iter_mut().enumerate() {
                l.deposit(k, (1.0 - dc) * e[j], write_t[k], g.dac_bits, &mut cnt);
                l.advance(read_t[k], &mut trng, &mut cnt, &what[j])?;
                out.factor[k][j] = r.factor(s.tone, l.estimate(g.predict));
            }
        }
    }
    Ok((out, cnt.railed as f64 / cnt.samples.max(1) as f64))
}

// ---------------------------------------------------------------- metrics

/// All PROPOSED (5 % each).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjThresholds {
    /// Coupling currents: RMS error over the target's range on each
    /// stimulus (floored at the current of a 10 mV difference), worst
    /// stimulus.
    pub max_gap_nrmse: f64,
    /// Field factors: RMS error over the target's range (floored at s/3,
    /// one source at zero distance at tone 1), worst stimulus.
    pub max_field_nrmse: f64,
    /// Junction conductances from the probes, relative; an absent junction
    /// against the mean conductance.
    pub max_conductance_err: f64,
    /// Reciprocity: (G_ij - G_ji) / mean, against the target's.
    pub max_asymmetry_err: f64,
    /// Fitted decay of the field after an isolated release, each system
    /// against its own fit (relative).
    pub max_field_tau_err: f64,
    /// Time-integrated field after an isolated release (relative).
    pub max_field_area_err: f64,
}

impl Default for GjThresholds {
    fn default() -> Self {
        Self {
            max_gap_nrmse: 0.05,
            max_field_nrmse: 0.05,
            max_conductance_err: 0.05,
            max_asymmetry_err: 0.05,
            max_field_tau_err: 0.05,
            max_field_area_err: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GjMetrics {
    pub gap_nrmse_max: f64,
    pub gap_nrmse_mean: f64,
    pub field_nrmse_max: f64,
    pub conductance_err: f64,
    pub asymmetry_err: f64,
    pub field_tau_err: f64,
    pub field_area_err: f64,
    pub saturation: f64,
    /// (stimulus, gap NRMSE, field NRMSE).
    pub per_stimulus: Vec<(String, f64, f64)>,
    /// (into cell j, from cell i, target, design) conductances (reported).
    pub conductance: Vec<(usize, usize, f64, f64)>,
    /// Field decay fits per cell (target, design), ms.
    pub field_tau_ms: Vec<(Option<f64>, Option<f64>)>,
}

impl GjMetrics {
    pub fn functional_ratio(&self, th: &GjThresholds) -> f64 {
        (self.gap_nrmse_max / th.max_gap_nrmse).max(self.field_nrmse_max / th.max_field_nrmse)
    }

    pub fn biological_ratio(&self, th: &GjThresholds) -> f64 {
        [
            self.gap_nrmse_max / th.max_gap_nrmse,
            self.conductance_err / th.max_conductance_err,
            self.asymmetry_err / th.max_asymmetry_err,
            self.field_tau_err / th.max_field_tau_err,
            self.field_area_err / th.max_field_area_err,
        ]
        .into_iter()
        .fold(0.0, f64::max)
    }

    pub fn worst_ratio(&self, th: &GjThresholds) -> f64 {
        self.functional_ratio(th).max(self.biological_ratio(th))
    }

    pub fn functional(&self, th: &GjThresholds) -> bool {
        self.functional_ratio(th) <= 1.0
    }

    pub fn biological(&self, th: &GjThresholds) -> bool {
        self.biological_ratio(th) <= 1.0
    }
}

fn rel_err(c: f64, e: f64) -> f64 {
    if e.abs() < 1e-15 {
        if c.abs() < 1e-15 { 0.0 } else { f64::INFINITY }
    } else {
        (c / e - 1.0).abs()
    }
}

fn fit_err(c: Option<f64>, e: Option<f64>) -> f64 {
    match (c, e) {
        (Some(tc), Some(te)) => (tc / te - 1.0).abs(),
        (None, None) => 0.0,
        _ => f64::INFINITY,
    }
}

/// Conductances measured by the probes: (into j, from i) -> mean of
/// current over the difference, over the stepped windows.
fn probe_conductance(s: &GjStimulus, t: &GjTrace) -> Vec<Vec<f64>> {
    let mut g = vec![vec![0.0; CELLS]; CELLS];
    let mut n = vec![vec![0usize; CELLS]; CELLS];
    for &(i, a, b) in &s.events {
        for k in (a + 1)..b {
            for j in 0..CELLS {
                let dv = s.v[k][i] - s.v[k][j];
                if j != i && dv.abs() > 1e-9 {
                    g[j][i] += t.gap[k][j] / dv;
                    n[j][i] += 1;
                }
            }
        }
    }
    for j in 0..CELLS {
        for i in 0..CELLS {
            g[j][i] /= n[j][i].max(1) as f64;
        }
    }
    g
}

/// Mean field kernel per cell after the isolated releases, against the
/// step before each release.
fn field_kernels(r: &GjReference, s: &GjStimulus, t: &GjTrace) -> Vec<Vec<f64>> {
    let w = steps(5.0 * r.params.clearance_ms, r.dt_ms).max(10);
    let mut ks = vec![vec![0.0; w]; CELLS];
    let mut c = 0usize;
    for &(_, e, _) in &s.events {
        if e == 0 || e + w > t.factor.len() {
            continue;
        }
        for (j, kj) in ks.iter_mut().enumerate() {
            let base = t.factor[e - 1][j];
            for (x, f) in kj.iter_mut().zip(&t.factor[e..e + w]) {
                *x += f[j] - base;
            }
        }
        c += 1;
    }
    for kj in &mut ks {
        for x in kj.iter_mut() {
            *x /= c.max(1) as f64;
        }
    }
    ks
}

fn range(x: impl Iterator<Item = f64> + Clone) -> f64 {
    x.clone().fold(f64::NEG_INFINITY, f64::max) - x.fold(f64::INFINITY, f64::min)
}

fn score(
    r: &GjReference,
    s: &GjStimulus,
    c: &GjTrace,
    t: &GjTrace,
    m: &mut GjMetrics,
    gaps: &mut Vec<f64>,
) {
    let flat = |x: &[[f64; CELLS]]| x.iter().flatten().copied().collect::<Vec<f64>>();
    let (cg, tg) = (flat(&c.gap), flat(&t.gap));
    let (cf, tf) = (flat(&c.factor), flat(&t.factor));
    let gap = sf::rms(&cg, &tg) / range(tg.iter().copied()).max(r.params.strength * 10.0);
    let fld = sf::rms(&cf, &tf) / range(tf.iter().copied()).max(r.params.field_strength / 3.0);
    m.gap_nrmse_max = m.gap_nrmse_max.max(gap);
    m.field_nrmse_max = m.field_nrmse_max.max(fld);
    gaps.push(gap);
    m.per_stimulus.push((s.name.clone(), gap, fld));
    match s.kind {
        GjKind::Probe { .. } => {
            let (gc, gt) = (probe_conductance(s, c), probe_conductance(s, t));
            let present: Vec<f64> = (0..CELLS)
                .flat_map(|j| (0..CELLS).map(move |i| (j, i)))
                .filter(|&(j, i)| i != j && gt[j][i].abs() > 1e-12)
                .map(|(j, i)| gt[j][i].abs())
                .collect();
            let mean_g = present.iter().sum::<f64>() / present.len().max(1) as f64;
            for j in 0..CELLS {
                for i in 0..CELLS {
                    if i == j {
                        continue;
                    }
                    let e = if gt[j][i].abs() > 1e-12 {
                        rel_err(gc[j][i], gt[j][i])
                    } else {
                        gc[j][i].abs() / mean_g.max(1e-15)
                    };
                    m.conductance_err = m.conductance_err.max(e);
                    m.conductance.push((j, i, gt[j][i], gc[j][i]));
                }
            }
            let asym = |g: &Vec<Vec<f64>>, i: usize, j: usize| {
                let mean = 0.5 * (g[j][i] + g[i][j]);
                if mean.abs() > 1e-15 {
                    (g[j][i] - g[i][j]) / mean
                } else {
                    0.0
                }
            };
            for j in 0..CELLS {
                for i in (j + 1)..CELLS {
                    if gt[j][i].abs() > 1e-12 || gt[i][j].abs() > 1e-12 {
                        let e = (asym(&gc, i, j) - asym(&gt, i, j)).abs();
                        m.asymmetry_err = m.asymmetry_err.max(e);
                    }
                }
            }
        }
        GjKind::FieldIsolated => {
            let (kc, kt) = (field_kernels(r, s, c), field_kernels(r, s, t));
            for j in 0..CELLS {
                let fit = |k: &[f64]| {
                    if sf::peak(k) < 1e-12 {
                        None
                    } else {
                        sf::fit_tau(k, r.dt_ms)
                    }
                };
                let (tc, tt) = (fit(&kc[j]), fit(&kt[j]));
                m.field_tau_err = m.field_tau_err.max(fit_err(tc, tt));
                m.field_tau_ms.push((tt, tc));
                let (ac, at): (f64, f64) = (kc[j].iter().sum(), kt[j].iter().sum());
                m.field_area_err = m.field_area_err.max(rel_err(ac, at));
            }
        }
        GjKind::Drive => {}
    }
}

/// A source of traces: (stimulus index, stimulus) to (trace, saturation).
pub type GjRun<'a> = dyn FnMut(usize, &GjStimulus) -> Result<(GjTrace, f64)> + 'a;

/// Score a source of traces against target traces (one per stimulus).
pub fn metrics_with(
    r: &GjReference,
    stims: &[GjStimulus],
    targets: &[GjTrace],
    run: &mut GjRun<'_>,
) -> Result<GjMetrics> {
    let mut m = GjMetrics::default();
    let mut gaps = Vec::new();
    for (i, (s, t)) in stims.iter().zip(targets).enumerate() {
        let (c, sat) = run(i, s)?;
        m.saturation = m.saturation.max(sat);
        score(r, s, &c, t, &mut m, &mut gaps);
    }
    m.gap_nrmse_mean = gaps.iter().sum::<f64>() / gaps.len().max(1) as f64;
    Ok(m)
}

/// The exact engine and biological traces of a suite.
pub struct Targets {
    pub engine: Vec<GjTrace>,
    pub biology: Vec<GjTrace>,
}

impl Targets {
    pub fn of(r: &GjReference, stims: &[GjStimulus]) -> Self {
        Self {
            engine: stims.iter().map(|s| engine(r, s)).collect(),
            biology: stims.iter().map(|s| biology(r, s)).collect(),
        }
    }

    pub fn get(&self, form: Form) -> &[GjTrace] {
        match form {
            Form::Engine => &self.engine,
            Form::Biology => &self.biology,
        }
    }
}

/// Score a design on a suite against the engine and against the biology
/// (one simulation per stimulus).
#[allow(clippy::too_many_arguments)]
pub fn evaluate(
    d: &GjDesign,
    r: &GjReference,
    stims: &[GjStimulus],
    tg: &Targets,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
) -> Result<(GjMetrics, GjMetrics)> {
    let mut runs = Vec::with_capacity(stims.len());
    for (i, s) in stims.iter().enumerate() {
        runs.push(simulate(d, r, s, &tg.engine[i], &tg.biology[i], dev, cfg)?);
    }
    let mut me = |i: usize, _: &GjStimulus| Ok(runs[i].clone());
    let e = metrics_with(r, stims, &tg.engine, &mut me)?;
    let b = metrics_with(r, stims, &tg.biology, &mut me)?;
    Ok((e, b))
}

// ---------------------------------------------------------------- experiment

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjCandidate {
    pub name: String,
    pub description: String,
    pub design: GjDesign,
    /// Against the kernel the class realises (training suite).
    pub train: GjMetrics,
    /// Held-out, against the engine (functional verdict).
    pub heldout_engine: Vec<GjMetrics>,
    /// Held-out, against the biology (biological verdict).
    pub heldout_biology: Vec<GjMetrics>,
    pub functional_pass: usize,
    pub biological_pass: usize,
    /// Functional verdict against the kernel the class realises.
    pub own_form_functional_pass: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjReport {
    pub schema: u32,
    pub status: String,
    pub reference: GjReference,
    pub device: String,
    pub thresholds: GjThresholds,
    pub assumptions: Vec<String>,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    pub device_seeds: Vec<u64>,
    pub scales: GjScales,
    /// The digital engine against the biology on the held-out suite.
    pub engine_vs_biology: GjMetrics,
    /// The digital biology against the engine.
    pub biology_vs_engine: GjMetrics,
    pub candidates: Vec<GjCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GjExperimentConfig {
    pub seed: u64,
    pub device_seeds: usize,
    pub threads: usize,
    pub host_jitter_us: f64,
}

impl Default for GjExperimentConfig {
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

fn classes() -> Vec<(&'static str, &'static str, GjGenome)> {
    let base = |gap_site, field_site, form, centred, dac, adc, sync| GjGenome {
        gap_site,
        field_site,
        form,
        centred,
        predict: true,
        field_m: if sync { 1.0 } else { 2.0 },
        headroom: 1.5,
        dac_bits: dac,
        adc_bits: adc,
        host_sync: sync,
    };
    use Form::*;
    use Site::*;
    vec![
        (
            "suminv/engine/16-bit",
            "the engine's normalised coupling as one SumInv stage per cell (capacitor-ratio weights), membrane potentials written by the host, currents read back; the engine's field on the host; 16-bit converters (ASSUMED external)",
            base(Chip, Host, Engine, false, 16, 16, true),
        ),
        (
            "suminv/engine/12-bit",
            "as above with 12-bit converters",
            base(Chip, Host, Engine, false, 12, 12, true),
        ),
        (
            "suminv/engine/10-bit",
            "as above with 10-bit converters",
            base(Chip, Host, Engine, false, 10, 10, true),
        ),
        (
            "suminv/engine/10-bit/centred",
            "10-bit, the host writes each membrane potential minus the cluster mean",
            base(Chip, Host, Engine, true, 10, 10, true),
        ),
        (
            "suminv/bio/16-bit",
            "ohmic reciprocal junction conductances as SumInv weights; the biological field on the host; 16-bit converters",
            base(Chip, Host, Biology, false, 16, 16, true),
        ),
        (
            "suminv/bio/12-bit/centred",
            "as above, 12-bit, membrane potentials written centred on the cluster mean",
            base(Chip, Host, Biology, true, 12, 12, true),
        ),
        (
            "field-sections/bio/16-bit/synced",
            "the biological field's clearance as one FilterBilinear section per cell, fed with the host's release deposits; ohmic coupling on the host; 16-bit converters, host writes phase-locked to the CAB clocks (ASSUMED)",
            base(Host, Chip, Biology, false, 16, 16, true),
        ),
        (
            "field-sections/bio/12-bit/synced",
            "as above with 12-bit converters",
            base(Host, Chip, Biology, false, 12, 12, true),
        ),
        (
            "field-sections/bio/16-bit/free",
            "field sections with free-running host writes (no phase lock)",
            base(Host, Chip, Biology, false, 16, 16, false),
        ),
        (
            "full/bio/16-bit/synced",
            "ohmic coupling SumInv stages and field sections both on the chip",
            base(Chip, Chip, Biology, true, 16, 16, true),
        ),
    ]
}

#[allow(clippy::too_many_arguments)]
fn tune(
    r: &GjReference,
    g0: &GjGenome,
    train: &[GjStimulus],
    tg: &Targets,
    sc: &GjScales,
    dev: &DeviceModel,
    cfg: &SfSimConfig,
    threads: usize,
) -> Result<GjGenome> {
    let th = GjThresholds::default();
    let cfgs: Vec<SfSimConfig> = (0..TUNE_INSTANCES)
        .map(|i| SfSimConfig {
            mismatch_seed: util::mix(cfg.mismatch_seed, util::tag("gj-tune") ^ i),
            ..*cfg
        })
        .collect();
    let worst = |g: &GjGenome| -> Result<f64> {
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
    let pick = |gs: Vec<GjGenome>, best: (f64, GjGenome)| -> Result<(f64, GjGenome)> {
        let scored = sf::par_map(&gs, threads, worst)?;
        let mut best = best;
        for (g, w) in gs.into_iter().zip(scored) {
            if w < best.0 - 1e-9 {
                best = (w, g);
            }
        }
        Ok(best)
    };
    let mut best = (worst(g0)?, g0.clone());
    for _ in 0..TUNE_PASSES {
        let before = best.0;
        if g0.field_site == Site::Chip {
            let b = best.1.clone();
            best = pick(
                sf::M_OPTIONS
                    .iter()
                    .filter(|&&m| m != b.field_m)
                    .map(|&m| GjGenome {
                        field_m: m,
                        ..b.clone()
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
                .map(|&h| GjGenome {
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
    p: &GjParams,
    dt_ms: f64,
    dev: &DeviceModel,
    cfg: &GjExperimentConfig,
    log: &mut dyn FnMut(&str),
) -> Result<GjReport> {
    if cfg.device_seeds == 0 || cfg.device_seeds > 64 {
        return Err(AmesError::invalid("device_seeds outside 1..=64"));
    }
    let r = GjReference::new(p, dt_ms)?;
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
    let th = GjThresholds::default();
    let (tg_train, tg_held) = (Targets::of(&r, &train), Targets::of(&r, &heldout));
    let tune_cfg = SfSimConfig {
        host_jitter_us: cfg.host_jitter_us,
        ..SfSimConfig::device(util::mix(cfg.seed, util::tag("gj-train-device")))
    };
    let seeds: Vec<u64> = (0..cfg.device_seeds as u64)
        .map(|i| util::mix(cfg.seed, util::tag("gj-heldout-device") ^ i))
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
        let held: Vec<(GjMetrics, GjMetrics)> = sf::par_map(&seeds, cfg.threads, |&s| {
            let c = SfSimConfig {
                host_jitter_us: cfg.host_jitter_us,
                ..SfSimConfig::device(s)
            };
            evaluate(&design, &r, &heldout, &tg_held, dev, &c)
        })?;
        let ok = design.violations.is_empty();
        let (he, hb): (Vec<GjMetrics>, Vec<GjMetrics>) = held.into_iter().unzip();
        let functional_pass = he.iter().filter(|m| ok && m.functional(&th)).count();
        let biological_pass = hb.iter().filter(|m| ok && m.biological(&th)).count();
        let own = if g.form == Form::Engine { &he } else { &hb };
        let own_form_functional_pass = own.iter().filter(|m| ok && m.functional(&th)).count();
        log(&format!(
            "{name}: held-out functional {functional_pass}/{n}, biological {biological_pass}/{n}, violations {v}",
            n = seeds.len(),
            v = design.violations.len()
        ));
        candidates.push(GjCandidate {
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
    Ok(GjReport {
        schema: GJ_SCHEMA,
        status: "SIMULATED".into(),
        reference: r,
        device: dev.name.clone(),
        thresholds: th,
        assumptions: vec![
            format!(
                "host write latency {HOST_WRITE_LATENCY_US} us (MEASURED, pika serve on crowpi2); jitter {} us 1-sigma (ASSUMED)",
                cfg.host_jitter_us
            ),
            "converters (8-16 bit) are ASSUMED external parts; the SumInv layout is unseen in any decoded design and is modelled as capacitor-ratio weights with 0.1 % mismatch, an auto-nulled offset through the noise gain and switched-capacitor noise".into(),
            "capacitor-ratio mismatch 0.1 % 1-sigma, auto-nulled offsets 250 uV (DS21 typical), 300 nV/rtHz noise; integrator leak 2 +- 2 Cout units x Hz per section (MEASURED bound)".into(),
            "the cluster is three inhibitory (fast-spiking) cells in a chain, all coupled (the human profile couples inhibitory cells only); the field's two sources are neuromodulatory cells active at the steps the stimulus marks".into(),
            "the reference is the engine's own functions (apply_local_gap_junction_coupling with the mean-field fallback, volume_transmission_factors_from_positions); the gap current is scored before the field factor multiplies the cell's current".into(),
            "biology: ohmic, non-rectifying, reciprocal junctions (Cx36-like) with conductances g w_ij over the cluster's mean summed weight; the field from one release spreads over a first-order clearance kernel of unit area (the engine's one-step field is taken as one release's total exposure), with the engine's spatial profile, tone and clamp".into(),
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

fn opt_ms(x: Option<f64>) -> String {
    x.map_or("none".into(), |v| format!("{v:.1}"))
}

fn matrix_rows(s: &mut String, name: &str, m: &[Vec<f64>]) {
    for (j, row) in m.iter().enumerate() {
        let cells: Vec<String> = row.iter().map(|x| format!("{x:.5}")).collect();
        s.push_str(&format!("| {name} | {j} | {} |\n", cells.join(" | ")));
    }
}

/// Markdown summary of a report.
pub fn summary(rep: &GjReport) -> String {
    let th = &rep.thresholds;
    let r = &rep.reference;
    let p = &r.params;
    let n = rep.device_seeds.len();
    let mut s = String::new();
    s.push_str("# Gap junctions and volume-transmission field on the AN231E04 (SIMULATED)\n\n");
    s.push_str(&format!(
        "Reference: `aarnn::dynamics::apply_local_gap_junction_coupling` and `volume_transmission_factors_from_positions` at dt = {} ms, g {}, R {}, field strength {}, R_f {}; a chain of {CELLS} coupled cells and {SOURCES} sources. Biology: ohmic reciprocal junctions and a field cleared with tau {} ms. Device: {}. Held-out verdicts over {n} device instances: functional against the engine, biological against the biology, never merged. All metrics are PROPOSED.\n\n",
        r.dt_ms, p.strength, p.radius, p.field_strength, p.field_radius, p.clearance_ms, rep.device
    ));
    s.push_str("| Design | Field clock (Hz) | Functional | Biological | Worst ratio, engine (functional) | Worst ratio, biology | Gap NRMSE vs engine | Field NRMSE vs engine | Gap NRMSE vs biology | Conductance | Asymmetry | Field tau | Field area | Saturation | Per chip | Violations |\n");
    s.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let we = |f: &dyn Fn(&GjMetrics) -> f64| c.heldout_engine.iter().map(f).fold(0.0, f64::max);
        let wb =
            |f: &dyn Fn(&GjMetrics) -> f64| c.heldout_biology.iter().map(f).fold(0.0, f64::max);
        let d = &c.design;
        let ok = d.violations.is_empty();
        let ratio = |x: f64| {
            if ok { format!("{x:.2}") } else { "n/a".into() }
        };
        s.push_str(&format!(
            "| {} | {} | {}/{n} | {}/{n} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.4} | {} ({}) | {} |\n",
            c.name,
            d.field.first().map_or("-".into(), |b| format!("{:.1}", b.f_clk_hz)),
            c.functional_pass,
            c.biological_pass,
            ratio(we(&|m| m.functional_ratio(th))),
            ratio(wb(&|m| m.biological_ratio(th))),
            pct(we(&|m| m.gap_nrmse_max)),
            pct(we(&|m| m.field_nrmse_max)),
            pct(wb(&|m| m.gap_nrmse_max)),
            pct(wb(&|m| m.conductance_err)),
            pct(wb(&|m| m.asymmetry_err)),
            pct(wb(&|m| m.field_tau_err)),
            pct(wb(&|m| m.field_area_err)),
            we(&|m| m.saturation),
            d.resources.per_chip,
            d.resources.limited_by,
            d.violations.len()
        ));
    }
    s.push_str(&format!(
        "\nThresholds (PROPOSED): functional coupling-current NRMSE and field-factor NRMSE <= {:.0} % each against the engine; biological coupling-current NRMSE, probe conductances, reciprocity, field decay tau and field area <= {:.0} % each against the biology. A design with a violation passes nothing.\n\n",
        100.0 * th.max_gap_nrmse,
        100.0 * th.max_conductance_err
    ));
    s.push_str("## The engine against the biology (digital, held-out)\n\n");
    let eb = &rep.engine_vs_biology;
    let be = &rep.biology_vs_engine;
    s.push_str(&format!(
        "The engine's kernel against the biology: coupling NRMSE {}, conductance {}, asymmetry {}, field tau {}, field area {} (biological worst ratio {:.2}). The biology against the engine: coupling NRMSE {}, field NRMSE {} (functional worst ratio {:.2}). These are the references' own departures, before any hardware.\n\n",
        pct(eb.gap_nrmse_max),
        pct(eb.conductance_err),
        pct(eb.asymmetry_err),
        pct(eb.field_tau_err),
        pct(eb.field_area_err),
        eb.biological_ratio(th),
        pct(be.gap_nrmse_max),
        pct(be.field_nrmse_max),
        be.functional_ratio(th)
    ));
    s.push_str("| Matrix | Into cell | From 0 | From 1 | From 2 |\n|---|---|---|---|---|\n");
    matrix_rows(&mut s, "engine (current per mV)", &r.engine_g);
    matrix_rows(&mut s, "biology (conductance)", &r.bio_g);
    let fits: Vec<String> = eb
        .field_tau_ms
        .iter()
        .map(|&(t, c)| format!("{} / {}", opt_ms(t), opt_ms(c)))
        .collect();
    s.push_str(&format!(
        "\nField decay after an isolated release, per cell (biology / engine, ms): {}.\n\n",
        fits.join(", ")
    ));
    s.push_str("## Codes\n\n| Design | Stage | f_clk (Hz) | SYS/CAB div | Steps per tick | Codes or weights (realised) | tau realised (ms) | headroom | input fs | output fs |\n|---|---|---|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let d = &c.design;
        if let Some(si) = &d.suminv {
            for j in 0..CELLS {
                let w: Vec<String> = si.realised[j].iter().map(|x| format!("{x:.4}")).collect();
                s.push_str(&format!(
                    "| {} | SumInv {j} | {:.0} | {}/{} | - | {} | - | {} | {:.2} mV | {:.4} |\n",
                    c.name,
                    si.f_clk_hz,
                    si.sys_div,
                    si.cab_div,
                    w.join(", "),
                    d.genome.headroom,
                    si.in_fs,
                    si.out_fs
                ));
            }
        }
        for b in &d.field {
            s.push_str(&format!(
                "| {} | {} | {:.2} | {}/{} | {} | Cin {}, Cint {}, Cout {} | {:.1} | {} | {:.5} | {:.4} |\n",
                c.name,
                b.branch,
                b.f_clk_hz,
                b.sys_div,
                b.cab_div,
                b.steps_per_update,
                b.codes.cin,
                b.codes.cint,
                b.codes.cout,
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
    s.push_str("\n## Parts\n\n| Design | Op-amps | I/O cells | Decoded or measured | Unseen | ASSUMED | Digital on the host |\n|---|---|---|---|---|---|---|\n");
    for c in &rep.candidates {
        let res = &c.design.resources;
        s.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            c.name,
            res.opamps,
            res.io_cells,
            if res.decoded.is_empty() {
                "-".into()
            } else {
                res.decoded.join("; ")
            },
            if res.unseen.is_empty() {
                "-".into()
            } else {
                res.unseen.join("; ")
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

    fn reference() -> GjReference {
        GjReference::new(&GjParams::default(), 1.0).unwrap()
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

    fn genome(gap: Site, field: Site, form: Form) -> GjGenome {
        GjGenome {
            gap_site: gap,
            field_site: field,
            form,
            centred: false,
            predict: true,
            field_m: 1.0,
            headroom: 1.5,
            dac_bits: 16,
            adc_bits: 16,
            host_sync: true,
        }
    }

    #[test]
    fn the_reference_is_the_engine_function() {
        let r = reference();
        let g = r.params.strength;
        // The chain: 0-1 and 1-2 coupled, 0-2 not.
        assert!(r.weights[0][1] > 0.0 && r.weights[1][2] > 0.0 && r.weights[0][2] == 0.0);
        // The engine normalises each row: an end cell gets the full g from
        // its one partner, the middle cell splits g between two.
        assert!((r.engine_g[0][1] - g).abs() < 1e-12);
        assert!((r.engine_g[2][1] - g).abs() < 1e-12);
        let w = &r.weights[1];
        assert!((r.engine_g[1][0] - g * w[0] / (w[0] + w[2])).abs() < 1e-12);
        // So it is not reciprocal; the biology is, and conserves charge.
        assert!((r.engine_g[0][1] - r.engine_g[1][0]).abs() > 1e-3);
        for j in 0..CELLS {
            for i in 0..CELLS {
                assert!((r.bio_g[j][i] - r.bio_g[i][j]).abs() < 1e-15);
            }
            assert!(r.bio_g[j].iter().sum::<f64>().abs() < 1e-15);
        }
        // The engine trace is the engine functions step by step.
        let s = &suite(&r, Split::HeldOut, 2)[1];
        let e = engine(&r, s);
        let pos = r.positions();
        for k in (0..s.len()).step_by(97) {
            let v = Array1::from(s.v[k].to_vec());
            let mut c = Array1::zeros(CELLS);
            assert!(apply_local_gap_junction_coupling(
                &mut c,
                &v,
                g,
                r.params.radius,
                None,
                |i| pos[i]
            ));
            for j in 0..CELLS {
                assert_eq!(e.gap[k][j], c[j]);
                // Linear: the probed matrix reproduces it.
                let lin: f64 = (0..CELLS).map(|i| r.engine_g[j][i] * s.v[k][i]).sum();
                assert!((lin - c[j]).abs() < 1e-9);
            }
        }
    }

    #[test]
    fn suites_are_disjoint_and_deterministic() {
        let r = reference();
        let a = suite(&r, Split::Train, 5);
        assert_eq!(a, suite(&r, Split::Train, 5));
        let h = suite(&r, Split::HeldOut, 5);
        for x in &a {
            assert!(h.iter().all(|y| y.name != x.name && y.v != x.v));
            assert!(x.len() <= MAX_STEPS);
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
        let th = GjThresholds::default();
        for (g, form) in [
            (genome(Site::Chip, Site::Host, Form::Engine), Form::Engine),
            (genome(Site::Chip, Site::Host, Form::Biology), Form::Biology),
            (genome(Site::Host, Site::Chip, Form::Biology), Form::Biology),
        ] {
            let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
            assert!(d.violations.is_empty(), "{g:?}: {:?}", d.violations);
            let (e, b) = evaluate(&d, &r, &held, &tg, &dev, &ideal()).unwrap();
            let own = if form == Form::Engine { e } else { b };
            assert!(own.worst_ratio(&th) < 0.5, "{g:?}: {own:?}");
        }
        // Both stages on one chip need 12 I/O cells.
        let mut g = genome(Site::Chip, Site::Chip, Form::Biology);
        g.centred = true;
        let d = synthesize(&r, &g, &sc, &dev, 20.0).unwrap();
        assert_eq!(d.resources.per_chip, 0);
        assert!(!d.violations.is_empty());
    }

    #[test]
    fn the_engine_departs_from_the_biology() {
        let r = reference();
        let held = suite(&r, Split::HeldOut, 3);
        let tg = Targets::of(&r, &held);
        let th = GjThresholds::default();
        let m = metrics_with(&r, &held, &tg.biology, &mut |i, _| {
            Ok((tg.engine[i].clone(), 0.0))
        })
        .unwrap();
        assert!(
            m.asymmetry_err > 0.05 && m.field_tau_err.is_infinite(),
            "{m:?}"
        );
        let m = metrics_with(&r, &held, &tg.engine, &mut |i, _| {
            Ok((tg.engine[i].clone(), 0.0))
        })
        .unwrap();
        assert_eq!(m.worst_ratio(&th), 0.0, "{m:?}");
    }
}
