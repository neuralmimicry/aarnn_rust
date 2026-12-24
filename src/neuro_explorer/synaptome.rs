// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Synaptome (e): synapse inputs placed on a morphology and driven in the
//! single-neuron simulation.
//!
//! A group of synapses has a receptor kind, a count, a region (section
//! types) and a path-distance window from the soma; positions are drawn
//! with probability proportional to neurite length (uniform density per
//! µm), from a seed, so a placement is reproducible. Presynaptic trains are
//! Poisson (or a single jittered volley) and pass through Tsodyks-Markram
//! short-term plasticity with the cell's own STP parameters. Each synapse
//! is a dual-exponential conductance with its receptor's reversal
//! potential; NMDA carries the Mg2+ block (Jahr & Stevens 1990, the
//! network's default constants). Decay time constants are the cell's own
//! (`ampa_tau_ms`, `nmda_tau_ms`, `gaba_tau_ms`), so a synaptome run uses
//! the same kinetics the network does.

use serde::{Deserialize, Serialize};

use super::morph::{self, APICAL, AXON, BASAL, Morphology};
use crate::config::AarnnBioParams;

/// Receptor kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SynKind {
    Ampa,
    Nmda,
    /// AMPA with a co-localised NMDA component (`nmda_ratio`).
    AmpaNmda,
    GabaA,
    GabaB,
}

impl SynKind {
    pub fn from_name(s: &str) -> Option<SynKind> {
        Some(match s {
            "ampa" => SynKind::Ampa,
            "nmda" => SynKind::Nmda,
            "ampa_nmda" => SynKind::AmpaNmda,
            "gaba_a" => SynKind::GabaA,
            "gaba_b" => SynKind::GabaB,
            _ => return None,
        })
    }

    pub fn inhibitory(self) -> bool {
        matches!(self, SynKind::GabaA | SynKind::GabaB)
    }
}

/// Where on the cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Region {
    Dendrites,
    Basal,
    Apical,
    Soma,
    Axon,
    All,
}

impl Region {
    pub fn from_name(s: &str) -> Option<Region> {
        Some(match s {
            "dendrites" => Region::Dendrites,
            "basal" => Region::Basal,
            "apical" => Region::Apical,
            "soma" => Region::Soma,
            "axon" => Region::Axon,
            "all" => Region::All,
            _ => return None,
        })
    }

    fn accepts(self, section_type: i32) -> bool {
        match self {
            Region::Dendrites => section_type == BASAL || section_type == APICAL,
            Region::Basal => section_type == BASAL,
            Region::Apical => section_type == APICAL,
            Region::Axon => section_type == AXON,
            Region::Soma => false,
            Region::All => true,
        }
    }
}

/// Presynaptic activity.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "pattern", rename_all = "snake_case")]
pub enum Drive {
    /// Independent Poisson trains between `start_ms` and `stop_ms`.
    Poisson {
        rate_hz: f64,
        start_ms: f64,
        stop_ms: f64,
    },
    /// One spike per synapse at `time_ms` (Gaussian jitter, ms).
    Volley { time_ms: f64, jitter_ms: f64 },
}

/// A group of synapses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynapseGroup {
    pub name: String,
    pub kind: SynKind,
    pub count: usize,
    pub region: Region,
    /// Path-distance window from the soma (µm).
    pub min_um: f64,
    pub max_um: f64,
    /// Peak conductance of one synapse at its first release (nS).
    pub weight_ns: f64,
    /// NMDA/AMPA peak ratio for `AmpaNmda`.
    #[serde(default)]
    pub nmda_ratio: f64,
    pub drive: Drive,
}

/// Synapse inputs of a run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SynaptomeSpec {
    pub groups: Vec<SynapseGroup>,
    pub seed: u64,
    /// Tsodyks-Markram short-term plasticity with the cell's parameters.
    #[serde(default)]
    pub stp: bool,
}

/// Largest synapse count of one run.
pub const MAX_SYNAPSES: usize = 20_000;

/// A placed synapse.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub group: usize,
    /// Section index (`None`: on the soma).
    pub section: Option<usize>,
    pub position: f64,
    pub path_um: f64,
    pub xyz: [f64; 3],
}

/// Placement of a spec on a morphology, with notes (empty windows,
/// truncated counts).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PlacementReport {
    pub synapses: Vec<Placement>,
    pub notes: Vec<String>,
    /// Per group: (name, kind, placed, requested).
    pub groups: Vec<(String, SynKind, usize, usize)>,
}

fn soma_centre(m: &Morphology) -> [f64; 3] {
    let s = morph::soma_metrics(m);
    s.centre
}

/// Place every group's synapses.
pub fn place(m: &Morphology, spec: &SynaptomeSpec) -> PlacementReport {
    let mut out = PlacementReport::default();
    let mut rng = fastrand::Rng::with_seed(spec.seed);
    let total: usize = spec.groups.iter().map(|g| g.count).sum();
    let scale = if total > MAX_SYNAPSES {
        out.notes.push(format!(
            "{total} synapses requested; placed {MAX_SYNAPSES} (the limit), each group scaled down"
        ));
        MAX_SYNAPSES as f64 / total as f64
    } else {
        1.0
    };
    // Path distance at each section's start.
    let starts: Vec<f64> = (0..m.sections.len())
        .map(|i| m.path_distance(i, 0.0).unwrap_or(0.0))
        .collect();
    let centre = soma_centre(m);
    for (gi, g) in spec.groups.iter().enumerate() {
        let want = ((g.count as f64) * scale).round() as usize;
        let (lo, hi) = (g.min_um.min(g.max_um), g.max_um.max(g.min_um));
        if g.region == Region::Soma {
            for _ in 0..want {
                out.synapses.push(Placement {
                    group: gi,
                    section: None,
                    position: 0.5,
                    path_um: 0.0,
                    xyz: centre,
                });
            }
            out.groups.push((g.name.clone(), g.kind, want, g.count));
            continue;
        }
        // Candidate pieces: (section, pos0, pos1, length within window).
        let mut pieces: Vec<(usize, f64, f64, f64)> = Vec::new();
        for (si, s) in m.sections.iter().enumerate() {
            if !g.region.accepts(s.section_type) {
                continue;
            }
            let len = s.length();
            if len <= 0.0 {
                continue;
            }
            let a = starts[si];
            let b = a + len;
            let (x0, x1) = (a.max(lo), b.min(hi));
            if x1 <= x0 {
                continue;
            }
            pieces.push((si, (x0 - a) / len, (x1 - a) / len, x1 - x0));
        }
        let length: f64 = pieces.iter().map(|p| p.3).sum();
        if pieces.is_empty() || length <= 0.0 {
            out.notes.push(format!(
                "{}: no {:?} neurite between {lo:.0} and {hi:.0} µm from the soma",
                g.name, g.region
            ));
            out.groups.push((g.name.clone(), g.kind, 0, g.count));
            continue;
        }
        let mut cum = Vec::with_capacity(pieces.len());
        let mut acc = 0.0;
        for p in &pieces {
            acc += p.3;
            cum.push(acc);
        }
        for _ in 0..want {
            let r = rng.f64() * length;
            let k = cum.partition_point(|&c| c < r).min(pieces.len() - 1);
            let (si, p0, p1, _) = pieces[k];
            let pos = p0 + rng.f64() * (p1 - p0);
            out.synapses.push(Placement {
                group: gi,
                section: Some(si),
                position: pos,
                path_um: m.path_distance(si, pos).unwrap_or(0.0),
                xyz: morph::point_at(m, si, pos).unwrap_or(centre),
            });
        }
        out.groups.push((g.name.clone(), g.kind, want, g.count));
    }
    out
}

/// Kinetics of one receptor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Kinetics {
    pub tau_rise: f64,
    pub tau_decay: f64,
    pub e_rev: f64,
    /// Peak normalisation of the dual exponential.
    pub norm: f64,
    pub mg_block: bool,
}

impl Kinetics {
    fn new(tau_rise: f64, tau_decay: f64, e_rev: f64, mg_block: bool) -> Self {
        let tr = tau_rise.max(0.01);
        let td = tau_decay.max(tr * 1.01);
        let tp = tr * td / (td - tr) * libm::log(td / tr);
        let peak = libm::exp(-tp / td) - libm::exp(-tp / tr);
        Kinetics {
            tau_rise: tr,
            tau_decay: td,
            e_rev,
            norm: if peak > 0.0 { 1.0 / peak } else { 1.0 },
            mg_block,
        }
    }
}

/// Mg2+ block of NMDA receptors (Jahr & Stevens 1990), 1 mM.
pub(crate) fn mg_block(v_mv: f64) -> f64 {
    1.0 / (1.0 + (1.0 / 3.57) * libm::exp(-0.062 * v_mv))
}

/// Receptor components of a kind with the cell's decay constants:
/// (kinetics, weight factor).
fn components(kind: SynKind, nmda_ratio: f64, bio: &AarnnBioParams) -> Vec<(Kinetics, f64)> {
    // Rise times: AMPA 0.2 ms, NMDA 2 ms, GABA-A 0.5 ms, GABA-B 25 ms
    // (Destexhe, Mainen & Sejnowski 1994); decays are the cell's.
    let ampa = Kinetics::new(0.2, bio.ampa_tau_ms.max(0.5), 0.0, false);
    let nmda = Kinetics::new(2.0, bio.nmda_tau_ms.max(5.0), 0.0, true);
    let gaba_a = Kinetics::new(0.5, bio.gaba_tau_ms.max(1.0), -75.0, false);
    let gaba_b = Kinetics::new(25.0, 150.0, -95.0, false);
    match kind {
        SynKind::Ampa => vec![(ampa, 1.0)],
        SynKind::Nmda => vec![(nmda, 1.0)],
        SynKind::AmpaNmda => vec![(ampa, 1.0), (nmda, nmda_ratio.max(0.0))],
        SynKind::GabaA => vec![(gaba_a, 1.0)],
        SynKind::GabaB => vec![(gaba_b, 1.0)],
    }
}

/// One conductance slot: a compartment and a receptor component (all
/// synapses of the same component on a compartment sum linearly).
#[derive(Clone, Debug)]
pub(crate) struct Slot {
    pub comp: usize,
    pub kin: Kinetics,
}

/// The synaptic drive of a run, ready for the integrator.
#[derive(Clone, Debug, Default)]
pub(crate) struct SynDrive {
    pub slots: Vec<Slot>,
    /// (time ms, slot, conductance increment µS) sorted by time.
    pub events: Vec<(f64, u32, f64)>,
    pub presynaptic_spikes: usize,
}

/// State of the slots during a run.
pub(crate) struct SynState {
    rise: Vec<f64>,
    decay: Vec<f64>,
    f_rise: Vec<f64>,
    f_decay: Vec<f64>,
    next: usize,
}

impl SynDrive {
    /// Build the drive: `comps[i]` is the compartment of synapse `i`.
    pub fn build(
        spec: &SynaptomeSpec,
        placed: &PlacementReport,
        bio: &AarnnBioParams,
        total_ms: f64,
        comps: &[usize],
    ) -> SynDrive {
        let mut rng = fastrand::Rng::with_seed(spec.seed ^ 0x5eed_5eed);
        let mut slot_of: std::collections::HashMap<(usize, usize, u8), u32> = Default::default();
        let mut d = SynDrive::default();
        for (p, &comp) in placed.synapses.iter().zip(comps) {
            let g = &spec.groups[p.group];
            let comps = components(g.kind, g.nmda_ratio, bio);
            let train = train(&g.drive, total_ms, &mut rng);
            d.presynaptic_spikes += train.len();
            let efficacy = if spec.stp {
                tm_efficacy(&train, bio.stp_u, bio.stp_tau_rec_ms, bio.stp_tau_facil_ms)
            } else {
                vec![1.0; train.len()]
            };
            for (ci, (kin, factor)) in comps.into_iter().enumerate() {
                if factor <= 0.0 {
                    continue;
                }
                let key = (comp, p.group, ci as u8);
                let slot = *slot_of.entry(key).or_insert_with(|| {
                    d.slots.push(Slot { comp, kin });
                    (d.slots.len() - 1) as u32
                });
                let w_us = g.weight_ns * 1e-3 * factor * kin.norm;
                for (t, e) in train.iter().zip(&efficacy) {
                    d.events.push((*t, slot, w_us * e));
                }
            }
        }
        d.events
            .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        d
    }

    pub fn state(&self, dt: f64) -> SynState {
        SynState {
            rise: vec![0.0; self.slots.len()],
            decay: vec![0.0; self.slots.len()],
            f_rise: self
                .slots
                .iter()
                .map(|s| libm::exp(-dt / s.kin.tau_rise))
                .collect(),
            f_decay: self
                .slots
                .iter()
                .map(|s| libm::exp(-dt / s.kin.tau_decay))
                .collect(),
            next: 0,
        }
    }

    /// Advance to time `t` and add each slot's conductance `g` (µS) and
    /// `g * E` (nA at 0 mV) to its compartment, the NMDA block evaluated at
    /// the compartment's present voltage.
    pub fn step(&self, st: &mut SynState, t: f64, v: &[f64], g: &mut [f64], ge: &mut [f64]) {
        while st.next < self.events.len() && self.events[st.next].0 <= t {
            let (_, s, w) = self.events[st.next];
            st.rise[s as usize] += w;
            st.decay[s as usize] += w;
            st.next += 1;
        }
        for (i, s) in self.slots.iter().enumerate() {
            st.rise[i] *= st.f_rise[i];
            st.decay[i] *= st.f_decay[i];
            let mut gi = (st.decay[i] - st.rise[i]).max(0.0);
            if gi <= 0.0 {
                continue;
            }
            if s.kin.mg_block {
                gi *= mg_block(v.get(s.comp).copied().unwrap_or(-65.0));
            }
            g[s.comp] += gi;
            ge[s.comp] += gi * s.kin.e_rev;
        }
    }
}

fn train(drive: &Drive, total_ms: f64, rng: &mut fastrand::Rng) -> Vec<f64> {
    match *drive {
        Drive::Poisson {
            rate_hz,
            start_ms,
            stop_ms,
        } => {
            let mut out = Vec::new();
            if rate_hz <= 0.0 {
                return out;
            }
            let stop = stop_ms.min(total_ms);
            let mut t = start_ms.max(0.0);
            let mean_isi = 1000.0 / rate_hz;
            loop {
                t += -mean_isi * libm::log(1.0 - rng.f64());
                if t >= stop {
                    break;
                }
                out.push(t);
            }
            out
        }
        Drive::Volley { time_ms, jitter_ms } => {
            // Box-Muller.
            let z = (-2.0 * libm::log(1.0 - rng.f64())).sqrt()
                * libm::cos(2.0 * std::f64::consts::PI * rng.f64());
            let t = time_ms + jitter_ms.max(0.0) * z;
            if (0.0..total_ms).contains(&t) {
                vec![t]
            } else {
                Vec::new()
            }
        }
    }
}

/// Tsodyks-Markram release efficacy per spike, relative to a rested
/// synapse's first release (u R / U).
fn tm_efficacy(train: &[f64], u0: f64, tau_rec: f64, tau_fac: f64) -> Vec<f64> {
    let big_u = u0.clamp(0.01, 1.0);
    let mut u = big_u;
    let mut r = 1.0;
    let mut last: Option<f64> = None;
    let mut out = Vec::with_capacity(train.len());
    for &t in train {
        if let Some(l) = last {
            let dt = t - l;
            r = 1.0 - (1.0 - r) * libm::exp(-dt / tau_rec.max(1e-3));
            u = if tau_fac > 0.0 {
                big_u + (u - big_u) * libm::exp(-dt / tau_fac)
            } else {
                big_u
            };
        }
        // Facilitation raises u at the spike, then release uses u * R.
        if tau_fac > 0.0 && last.is_some() {
            u += big_u * (1.0 - u);
        }
        let release = u * r;
        out.push(release / big_u);
        r -= release;
        last = Some(t);
    }
    out
}
