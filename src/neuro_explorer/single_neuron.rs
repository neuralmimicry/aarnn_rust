// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Single-neuron simulation ("patch one cell").
//!
//! A cell is copied out of a network (or built from an imported
//! morphology) into a [`CellSpec`] and simulated on a worker, so the
//! running network is never touched after the copy.
//!
//! Compartments follow the cell's morphology and topology class:
//!
//! * multipolar: dendrites and axon leave the soma; the spike-initiation
//!   zone (SIZ) is the axon initial segment next to the soma, so the soma is
//!   on the signal path;
//! * unipolar (insect): the soma hangs off a cell-body fibre; dendritic and
//!   axonal arbours branch past the junction and the SIZ lies on the
//!   neurite, so the soma is off the path and sees attenuated spikes.
//!
//! The SIZ uses the network's AARNN kernel (Izhikevich preset of the cell
//! type, LIF, or the graded membrane); other compartments are passive
//! cable. Depth tiers:
//!
//! * tier 0: point neuron, exactly the runner's kernel at the network `dt`;
//! * tier 1: compartmental cable (backward-Euler tree solve), dt 0.1 ms;
//! * tier 2: tier 1 at dt 0.025 ms, finer compartments, active dendrites
//!   (the runner's Ca/plateau compartment) and adaptive threshold.
//!
//! `TierRequest::Auto` takes the tier from the network depth and lowers it
//! only when the run would exceed the compute budget after spreading
//! sweeps across worker threads and coarsening compartments.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use super::morph::{
    APICAL, AXON, BASAL, Morphology, NeuronTopology, TopologyHints, TopologyInference, canonical,
    infer,
};
use super::network::{NodeTable, Population};
use super::synaptome::{PlacementReport, SynDrive, SynaptomeSpec, place};
use crate::config::{AarnnBioParams, IzhikevichParams, LIFParams};
use crate::neuron_kernels::{
    GradedParams, graded_release, graded_transition, izh_resting_state, izh_transition,
    lif_transition,
};

/// The membrane kernel at the SIZ.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "model", rename_all = "snake_case")]
pub enum Kernel {
    Izhikevich {
        preset: String,
        params: IzhikevichParams,
    },
    Lif {
        params: LIFParams,
    },
    /// Non-spiking graded membrane (release rate is recorded).
    Graded,
}

/// Passive membrane constants.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Passive {
    /// Specific membrane resistance (Ω·cm²).
    pub rm_ohm_cm2: f64,
    /// Specific capacitance (µF/cm²).
    pub cm_uf_cm2: f64,
    /// Axial resistivity (Ω·cm).
    pub ra_ohm_cm: f64,
}

impl Passive {
    /// Mammalian cortex defaults.
    pub const VERTEBRATE: Passive = Passive {
        rm_ohm_cm2: 20_000.0,
        cm_uf_cm2: 1.0,
        ra_ohm_cm: 150.0,
    };
    /// Drosophila central neuron (Gouwens & Wilson 2009).
    pub const INSECT: Passive = Passive {
        rm_ohm_cm2: 20_800.0,
        cm_uf_cm2: 0.79,
        ra_ohm_cm: 266.1,
    };
}

/// Everything needed to simulate one cell, copied out of its network.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellSpec {
    pub name: String,
    pub species: Option<String>,
    pub kernel: Kernel,
    pub bio: AarnnBioParams,
    pub morphology: Morphology,
    /// `file`, `circuit`, `canonical`.
    pub morphology_origin: String,
    pub topology: TopologyInference,
    pub passive: Passive,
    /// Network AARNN depth (drives `TierRequest::Auto`).
    pub network_depth: usize,
    /// Network time step (tier 0 uses it).
    pub network_dt_ms: f64,
}

/// Choose the passive constants of a topology/species.
pub fn passive_for(topology: NeuronTopology, species: Option<&str>) -> Passive {
    let insect = species.is_some_and(|s| {
        let s = s.to_ascii_lowercase();
        s.contains("drosophila") || s.contains("insect") || s.contains("hexapod")
    });
    if insect || matches!(topology, NeuronTopology::Unipolar) {
        Passive::INSECT
    } else {
        Passive::VERTEBRATE
    }
}

fn kernel_for(model: &str, bio: &AarnnBioParams, dt: f64, lif: LIFParams) -> Kernel {
    if bio.graded_enabled {
        return Kernel::Graded;
    }
    match model.to_ascii_lowercase().as_str() {
        "lif" => Kernel::Lif { params: lif },
        _ => Kernel::Izhikevich {
            preset: bio.izh_preset.clone(),
            params: IzhikevichParams::from_preset(&bio.izh_preset, dt),
        },
    }
}

impl CellSpec {
    /// A cell from a morphology alone (imported file), with a chosen preset.
    pub fn from_morphology(
        name: &str,
        morphology: Morphology,
        origin: &str,
        hints: &TopologyHints,
        model: &str,
        izh_preset: &str,
    ) -> Self {
        let topology = infer(&morphology, hints);
        let bio = AarnnBioParams {
            izh_preset: izh_preset.to_string(),
            ..AarnnBioParams::default()
        };
        let kernel = kernel_for(model, &bio, 1.0, LIFParams::default());
        CellSpec {
            name: name.into(),
            species: hints.species.clone(),
            passive: passive_for(topology.class, hints.species.as_deref()),
            kernel,
            bio,
            morphology,
            morphology_origin: origin.into(),
            topology,
            network_depth: 2,
            network_dt_ms: 1.0,
        }
    }

    /// A network cell. `bio` is the cell's own biology (per-cell when the
    /// runner keeps it, else its type's, else the network default);
    /// `morphology` is its reconstruction when one exists, otherwise the
    /// canonical cell of its topology class is used and labelled so.
    #[allow(clippy::too_many_arguments)]
    pub fn from_network_cell(
        table: &NodeTable,
        global: usize,
        bio: AarnnBioParams,
        model: &str,
        dt_ms: f64,
        lif: LIFParams,
        morphology: Option<(Morphology, String)>,
    ) -> Self {
        let node = table.nodes.get(global).cloned().unwrap_or_default();
        let class = node
            .topology
            .as_deref()
            .map(super::morph::topology_from_name)
            .unwrap_or(NeuronTopology::Multipolar);
        let (morphology, origin) = morphology.unwrap_or_else(|| {
            let class = if class == NeuronTopology::Unknown {
                NeuronTopology::Multipolar
            } else {
                class
            };
            (canonical(class), "canonical".to_string())
        });
        let hints = TopologyHints {
            cell_type: node.cell_type().map(str::to_string),
            species: table.meta.species.clone(),
            ..Default::default()
        };
        let topology = infer(&morphology, &hints);
        CellSpec {
            name: super::analytics::node_label(&node),
            species: table.meta.species.clone(),
            passive: passive_for(topology.class, table.meta.species.as_deref()),
            kernel: kernel_for(model, &bio, dt_ms, lif),
            bio,
            morphology,
            morphology_origin: origin,
            topology,
            network_depth: table.meta.depth,
            network_dt_ms: dt_ms,
        }
    }
}

/// Biology of a network cell from a snapshot: its type's parameters, else
/// the network default.
pub fn bio_for_node(
    net: &crate::config::NetworkConfig,
    table: &NodeTable,
    g: usize,
) -> AarnnBioParams {
    let t = table.nodes.get(g).and_then(|n| n.type_name.as_deref());
    t.and_then(|t| net.neuron_types.iter().find(|nt| nt.name == t))
        .map(|nt| nt.bio_params.clone())
        .unwrap_or_else(|| net.aarnn_bio.clone())
}

/// Biology of a live runner cell (per-cell copy when kept).
pub fn bio_for_runner_cell(r: &crate::runner::Runner, pop: Population, i: usize) -> AarnnBioParams {
    #[cfg(feature = "growth3d")]
    {
        let b = match pop {
            Population::Sensory => r.bio_s.get(i),
            Population::Hidden(l) => r.bio_h.get(l).and_then(|v| v.get(i)),
            Population::Output => r.bio_o.get(i),
        };
        if let Some(b) = b {
            return b.clone();
        }
    }
    let _ = (pop, i);
    r.net.aarnn_bio.clone()
}

/// Neuron-model name of a live runner (`aarnn`, `izh`, `lif`).
pub fn runner_model_name(r: &crate::runner::Runner) -> &'static str {
    match r.neuron_model {
        crate::sim::NeuronModel::Lif => "lif",
        crate::sim::NeuronModel::Izh(_) => "izh",
        crate::sim::NeuronModel::Aarnn => "aarnn",
    }
}

/// Where to inject or record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "site", rename_all = "snake_case")]
pub enum Site {
    Soma,
    Siz,
    /// A point on a section (index into `Morphology::sections`, 0-1).
    Section {
        section: usize,
        position: f64,
    },
}

impl Site {
    pub fn label(&self) -> String {
        match self {
            Site::Soma => "soma".into(),
            Site::Siz => "SIZ".into(),
            Site::Section { section, position } => format!("sec {section} @{position:.2}"),
        }
    }
}

/// e-code style protocol families.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Family {
    /// Long steps, 50-300 % of rheobase: firing frequency vs current.
    IdRest,
    /// Short strong steps: action-potential shape.
    ApWaveform,
    /// Hyperpolarising to slightly depolarising steps: I-V, input
    /// resistance, sag.
    Iv,
    /// Very long steps at 200/300 %: adaptation pattern.
    FirePattern,
}

impl Family {
    pub const ALL: [Family; 4] = [
        Family::IdRest,
        Family::ApWaveform,
        Family::Iv,
        Family::FirePattern,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Family::IdRest => "IDRest",
            Family::ApWaveform => "APWaveform",
            Family::Iv => "IV",
            Family::FirePattern => "FirePattern",
        }
    }

    /// `(delay, duration, total)` ms and default amplitudes in % of
    /// rheobase. Timings match the published single-cell e-code waveforms
    /// (step on at 250 ms; IDRest 1350 ms of 1850, APWaveform 50 of 550,
    /// IV 3000 of 3500, FirePattern 3600 of 4100).
    pub fn design(self) -> (f64, f64, f64, Vec<f64>) {
        match self {
            Family::IdRest => (
                250.0,
                1350.0,
                1850.0,
                (2..=12).map(|k| 25.0 * k as f64).collect(),
            ),
            Family::ApWaveform => (
                250.0,
                50.0,
                550.0,
                vec![200.0, 230.0, 260.0, 290.0, 320.0, 350.0],
            ),
            Family::Iv => (
                250.0,
                3000.0,
                3500.0,
                (0..=9).map(|k| -140.0 + 20.0 * k as f64).collect(),
            ),
            Family::FirePattern => (250.0, 3600.0, 4100.0, vec![200.0, 300.0]),
        }
    }

    /// Stable key (`idrest`, `ap_waveform`, `iv`, `fire_pattern`).
    pub fn key(self) -> &'static str {
        match self {
            Family::IdRest => "idrest",
            Family::ApWaveform => "ap_waveform",
            Family::Iv => "iv",
            Family::FirePattern => "fire_pattern",
        }
    }

    /// Upper-case trace prefix (`IDREST_0.478`).
    pub fn trace_prefix(self) -> &'static str {
        match self {
            Family::IdRest => "IDREST",
            Family::ApWaveform => "AP_WAVEFORM",
            Family::Iv => "IV",
            Family::FirePattern => "FIRE_PATTERN",
        }
    }

    /// Parse `idrest`, `ap_waveform`, `iv`, `fire_pattern` (any case).
    pub fn from_name(s: &str) -> Option<Family> {
        match s
            .trim()
            .to_ascii_lowercase()
            .replace(['-', ' '], "_")
            .as_str()
        {
            "idrest" | "id_rest" => Some(Family::IdRest),
            "apwaveform" | "ap_waveform" => Some(Family::ApWaveform),
            "iv" => Some(Family::Iv),
            "firepattern" | "fire_pattern" => Some(Family::FirePattern),
            _ => None,
        }
    }
}

/// Stimulus protocol.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "protocol", rename_all = "snake_case")]
pub enum Protocol {
    Step {
        amp_na: f64,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
    },
    Ramp {
        from_na: f64,
        to_na: f64,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
    },
    /// Ornstein-Uhlenbeck current noise.
    Noise {
        mean_na: f64,
        sd_na: f64,
        tau_ms: f64,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
        seed: u64,
    },
    /// An e-code family: absolute amplitudes `amps_na` when given,
    /// otherwise the family's % of rheobase (estimated when not given).
    Family {
        family: Family,
        rheobase_na: Option<f64>,
        #[serde(default)]
        amps_na: Vec<f64>,
    },
    /// Explicit step amplitudes (one sweep each).
    Steps {
        amps_na: Vec<f64>,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
    },
    /// Square current pulses of `width_ms` at `frequency_hz`.
    Pulses {
        amp_na: f64,
        width_ms: f64,
        frequency_hz: f64,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
    },
    /// Sinusoidal current of peak `amp_na`.
    Sinusoid {
        amp_na: f64,
        frequency_hz: f64,
        delay_ms: f64,
        duration_ms: f64,
        total_ms: f64,
    },
}

impl Default for Protocol {
    fn default() -> Self {
        Protocol::Step {
            amp_na: 0.5,
            delay_ms: 250.0,
            duration_ms: 1350.0,
            total_ms: 1850.0,
        }
    }
}

impl Protocol {
    /// Number of sweeps and sweep length (ms).
    pub fn shape(&self) -> (usize, f64) {
        match self {
            Protocol::Family {
                family, amps_na, ..
            } => {
                let (_, _, total, pcts) = family.design();
                (
                    if amps_na.is_empty() {
                        pcts.len()
                    } else {
                        amps_na.len()
                    },
                    total,
                )
            }
            Protocol::Steps {
                amps_na, total_ms, ..
            } => (amps_na.len(), *total_ms),
            Protocol::Step { total_ms, .. }
            | Protocol::Ramp { total_ms, .. }
            | Protocol::Noise { total_ms, .. }
            | Protocol::Pulses { total_ms, .. }
            | Protocol::Sinusoid { total_ms, .. } => (1, *total_ms),
        }
    }

    /// The protocol with every amplitude multiplied by `k` (relative
    /// amplitudes in % of threshold -> nA).
    pub fn scaled(&self, k: f64) -> Protocol {
        let mut p = self.clone();
        match &mut p {
            Protocol::Step { amp_na, .. }
            | Protocol::Pulses { amp_na, .. }
            | Protocol::Sinusoid { amp_na, .. } => *amp_na *= k,
            Protocol::Ramp { from_na, to_na, .. } => {
                *from_na *= k;
                *to_na *= k;
            }
            Protocol::Noise { mean_na, sd_na, .. } => {
                *mean_na *= k;
                *sd_na *= k;
            }
            Protocol::Steps { amps_na, .. } => amps_na.iter_mut().for_each(|a| *a *= k),
            Protocol::Family { amps_na, .. } => amps_na.iter_mut().for_each(|a| *a *= k),
        }
        p
    }
}

/// Depth tier request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tier", content = "level", rename_all = "snake_case")]
pub enum TierRequest {
    #[default]
    Auto,
    Fixed(u8),
}

/// A simulation request.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimRequest {
    pub protocol: Protocol,
    #[serde(default = "default_inject")]
    pub inject_at: Site,
    #[serde(default)]
    pub record: Vec<Site>,
    #[serde(default)]
    pub tier: TierRequest,
    /// Compartment-steps one worker may run (resource policy); default 4e8.
    #[serde(default)]
    pub budget: Option<f64>,
    /// Holding current (nA) for the whole sweep, e.g. the e-model's
    /// hyperpolarising holding current.
    #[serde(default)]
    pub holding_na: f64,
    /// Protocol amplitudes are % of the cell's threshold current
    /// (rheobase, estimated) instead of nA.
    #[serde(default)]
    pub relative_to_threshold: bool,
    /// Synapse inputs placed on the morphology (synaptome).
    #[serde(default)]
    pub synapses: Option<SynaptomeSpec>,
}

impl Default for SimRequest {
    fn default() -> Self {
        SimRequest {
            protocol: Protocol::default(),
            inject_at: Site::Soma,
            record: Vec::new(),
            tier: TierRequest::Auto,
            budget: None,
            holding_na: 0.0,
            relative_to_threshold: false,
            synapses: None,
        }
    }
}

fn default_inject() -> Site {
    Site::Soma
}

/// One recorded trace.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    pub site: String,
    pub dt_ms: f64,
    /// mV (release rate 0-1 for the graded `release` trace).
    pub values: Vec<f32>,
}

/// e-feature subset per sweep.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Features {
    pub spike_count: usize,
    pub first_spike_latency_ms: Option<f64>,
    pub mean_frequency_hz: Option<f64>,
    pub isi_cv: Option<f64>,
    pub voltage_base_mv: f64,
    pub steady_state_mv: f64,
    pub voltage_deflection_mv: f64,
    pub input_resistance_mohm: Option<f64>,
    pub ap_peak_siz_mv: Option<f64>,
    pub ap_peak_soma_mv: Option<f64>,
    /// Soma spike amplitude / SIZ spike amplitude (attenuation; small for
    /// unipolar cells whose soma is off the path).
    pub soma_siz_amplitude_ratio: Option<f64>,
    pub ahp_min_mv: Option<f64>,
    pub time_to_63pct_ms: Option<f64>,
    /// Electrophysiology features under their standard (eFEL) names, from
    /// the soma trace: see [`efeatures`].
    #[serde(default)]
    pub efel: std::collections::BTreeMap<String, f64>,
}

/// One sweep.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sweep {
    pub label: String,
    pub amplitude_na: Option<f64>,
    pub stimulus_na: Trace,
    pub traces: Vec<Trace>,
    pub spikes_ms: Vec<f64>,
    pub features: Features,
}

/// The cell as simulated.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellSummary {
    pub name: String,
    pub topology: String,
    pub topology_confidence: f64,
    pub soma_on_path: Option<bool>,
    pub kernel: String,
    pub tier: u8,
    pub tier_reason: String,
    pub dt_ms: f64,
    pub compartments: usize,
    pub siz_compartment: usize,
    pub siz_path_um: f64,
    pub morphology_origin: String,
    pub membrane_area_um2: f64,
    pub capacitance_nf: f64,
    pub passive: Option<Passive>,
    pub rest_mv: f64,
}

/// Result of a run.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SimResult {
    pub cell: CellSummary,
    pub sweeps: Vec<Sweep>,
    pub rheobase_na: Option<f64>,
    pub wall_ms: f64,
    pub compartment_steps: f64,
    pub notes: Vec<String>,
    /// Where the synapse inputs sit (synaptome runs).
    #[serde(default)]
    pub synapses: Option<PlacementReport>,
}

/// A compartment.
#[derive(Clone, Debug, PartialEq)]
struct Comp {
    parent: Option<usize>,
    /// Membrane area (cm²) and capacitance (nF), leak (µS), axial
    /// conductance to the parent (µS).
    area_cm2: f64,
    c_nf: f64,
    g_l_us: f64,
    g_a_us: f64,
    section: Option<usize>,
    /// Position range along the section.
    span: (f64, f64),
    section_type: i32,
    path_um: f64,
    len_um: f64,
    diam_um: f64,
}

/// Compartment tree built for a tier.
#[derive(Clone, Debug)]
struct Cable {
    comps: Vec<Comp>,
    siz: usize,
    soma: usize,
}

fn mean_diam(points: &[[f64; 4]]) -> f64 {
    let v: Vec<f64> = points.iter().map(|p| p[3]).filter(|d| *d > 0.0).collect();
    if v.is_empty() {
        1.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn build_cable(cell: &CellSpec, target_len_um: f64, max_comps: usize) -> Cable {
    let m = &cell.morphology;
    let p = cell.passive;
    let soma = super::morph::soma_metrics(m);
    let r_soma = if soma.radius_um > 0.0 {
        soma.radius_um
    } else {
        5.0
    };
    let soma_area = 4.0 * std::f64::consts::PI * libm::pow(r_soma * 1e-4, 2.0);
    #[allow(clippy::too_many_arguments)]
    let mk = |area: f64,
              parent: Option<usize>,
              g_a: f64,
              sec: Option<usize>,
              span: (f64, f64),
              t: i32,
              path: f64,
              len_um: f64,
              diam_um: f64| Comp {
        parent,
        area_cm2: area,
        c_nf: p.cm_uf_cm2 * area * 1e3,
        g_l_us: area / p.rm_ohm_cm2 * 1e6,
        g_a_us: g_a,
        section: sec,
        span,
        section_type: t,
        path_um: path,
        len_um,
        diam_um,
    };
    let mut comps = vec![mk(
        soma_area,
        None,
        0.0,
        None,
        (0.0, 1.0),
        1,
        0.0,
        2.0 * r_soma,
        2.0 * r_soma,
    )];
    // Sections in parent-first order.
    let n = m.sections.len();
    let mut order: Vec<usize> = Vec::with_capacity(n);
    let mut placed = vec![false; n];
    let mut guard = 0;
    while order.len() < n && guard <= n {
        for (i, s) in m.sections.iter().enumerate() {
            if placed[i] {
                continue;
            }
            if s.parent.is_none_or(|pp| pp >= n || placed[pp]) {
                placed[i] = true;
                order.push(i);
            }
        }
        guard += 1;
    }
    let total_len: f64 = m.sections.iter().map(|s| s.length()).sum();
    let mut target = target_len_um.max(1.0);
    if max_comps > 1 {
        let est = (total_len / target) as usize + n;
        if est > max_comps {
            target = total_len / (max_comps.saturating_sub(n).max(1)) as f64;
        }
    }
    let mut last_comp_of = vec![0usize; n];
    for &i in &order {
        let s = &m.sections[i];
        let len = s.length().max(0.1);
        let d = mean_diam(&s.points);
        let nseg = ((len / target).ceil() as usize).max(1);
        let seg_len = len / nseg as f64;
        let mut parent = s.parent.map(|pp| last_comp_of[pp]).unwrap_or(0);
        let base_path = s
            .parent
            .and_then(|pp| m.path_distance(pp, 1.0))
            .unwrap_or(0.0);
        for k in 0..nseg {
            let r_cm = d / 2.0 * 1e-4;
            let l_cm = seg_len * 1e-4;
            let area = std::f64::consts::PI * d * 1e-4 * l_cm;
            // Axial: half of this compartment plus half of the parent (the
            // soma's own axial resistance is negligible).
            let half_self = p.ra_ohm_cm * (l_cm / 2.0) / (std::f64::consts::PI * r_cm * r_cm);
            let half_parent = if comps[parent].section.is_some() {
                let pr = (comps[parent].diam_um / 2.0 * 1e-4).max(1e-8);
                let pl = comps[parent].len_um * 1e-4;
                p.ra_ohm_cm * (pl / 2.0) / (std::f64::consts::PI * pr * pr)
            } else {
                0.0
            };
            let g_a = 1e6 / (half_self + half_parent).max(1e-3);
            let span = (k as f64 / nseg as f64, (k + 1) as f64 / nseg as f64);
            let path = base_path + seg_len * (k as f64 + 0.5);
            comps.push(mk(
                area,
                Some(parent),
                g_a,
                Some(i),
                span,
                s.section_type,
                path,
                seg_len,
                d,
            ));
            parent = comps.len() - 1;
        }
        last_comp_of[i] = comps.len() - 1;
    }
    let siz = cell
        .topology
        .initiation_site
        .as_ref()
        .and_then(|site| {
            let sec = site.section?;
            comps.iter().position(|c| {
                c.section == Some(sec) && site.position >= c.span.0 && site.position <= c.span.1
            })
        })
        .unwrap_or(0);
    Cable {
        comps,
        siz,
        soma: 0,
    }
}

fn site_comp(cable: &Cable, site: &Site) -> usize {
    match site {
        Site::Soma => cable.soma,
        Site::Siz => cable.siz,
        Site::Section { section, position } => cable
            .comps
            .iter()
            .position(|c| {
                c.section == Some(*section) && *position >= c.span.0 && *position <= c.span.1
            })
            .unwrap_or(cable.soma),
    }
}

/// Stimulus current (nA) at time `t`.
struct Stim {
    delay: f64,
    dur: f64,
    kind: StimKind,
    /// Holding current, on for the whole sweep.
    hold: f64,
}

enum StimKind {
    Step(f64),
    Ramp(f64, f64),
    Noise {
        mean: f64,
        sd: f64,
        tau: f64,
        x: f64,
        rng: u64,
    },
    Pulses {
        amp: f64,
        width: f64,
        period: f64,
    },
    Sine {
        amp: f64,
        freq_hz: f64,
    },
}

impl Stim {
    fn new(delay: f64, dur: f64, kind: StimKind, hold: f64) -> Self {
        Stim {
            delay,
            dur,
            kind,
            hold,
        }
    }

    fn at(&mut self, t: f64, dt: f64) -> f64 {
        self.hold + self.drive(t, dt)
    }

    fn drive(&mut self, t: f64, dt: f64) -> f64 {
        if t < self.delay || t >= self.delay + self.dur {
            return 0.0;
        }
        match &mut self.kind {
            StimKind::Step(a) => *a,
            StimKind::Ramp(a, b) => *a + (*b - *a) * (t - self.delay) / self.dur.max(1e-9),
            StimKind::Pulses { amp, width, period } => {
                if (t - self.delay).rem_euclid(period.max(1e-9)) < *width {
                    *amp
                } else {
                    0.0
                }
            }
            StimKind::Sine { amp, freq_hz } => {
                *amp * libm::sin(2.0 * std::f64::consts::PI * *freq_hz * (t - self.delay) / 1000.0)
            }
            StimKind::Noise {
                mean,
                sd,
                tau,
                x,
                rng,
            } => {
                // OU process, exact update; Box-Muller from xorshift.
                let mut next = || {
                    *rng ^= *rng << 13;
                    *rng ^= *rng >> 7;
                    *rng ^= *rng << 17;
                    ((*rng >> 11) as f64 + 0.5) / (1u64 << 53) as f64
                };
                let (u1, u2) = (next(), next());
                let z = (-2.0 * libm::log(u1)).sqrt() * libm::cos(2.0 * std::f64::consts::PI * u2);
                let a = libm::exp(-dt / tau.max(1e-6));
                *x = *x * a + (1.0 - a * a).sqrt() * z;
                *mean + *sd * *x
            }
        }
    }
}

/// The resolved run plan.
#[derive(Clone, Debug)]
struct Plan {
    tier: u8,
    reason: String,
    dt: f64,
    target_len: f64,
    max_comps: usize,
}

fn workers() -> usize {
    #[cfg(feature = "parallel")]
    {
        rayon::current_num_threads().max(1)
    }
    #[cfg(not(feature = "parallel"))]
    {
        1
    }
}

fn plan_tier(cell: &CellSpec, req: &SimRequest, total_ms: f64, sweeps: usize) -> Plan {
    let base = |tier: u8| -> (f64, f64, usize) {
        match tier {
            0 => (cell.network_dt_ms.clamp(0.025, 1.0), f64::INFINITY, 1),
            1 => (0.1, 40.0, 256),
            _ => (0.025, 10.0, 2048),
        }
    };
    let (mut tier, mut reason) = match req.tier {
        TierRequest::Fixed(t) => (t.min(2), format!("fixed at tier {}", t.min(2))),
        TierRequest::Auto => {
            let t = cell.network_depth.min(2) as u8;
            (
                t,
                format!("network depth {} -> tier {t}", cell.network_depth),
            )
        }
    };
    let budget = req.budget.unwrap_or(4.0e8);
    let par = workers().min(sweeps.max(1)) as f64;
    let total_len: f64 = cell.morphology.sections.iter().map(|s| s.length()).sum();
    let sections = cell.morphology.sections.len();
    loop {
        let (dt, target, maxc) = base(tier);
        let comps = if tier == 0 {
            1.0
        } else {
            (1 + sections + (total_len / target) as usize).min(maxc) as f64
        };
        let cost = comps * (total_ms / dt) * sweeps as f64 / par;
        if cost <= budget || tier == 0 {
            if matches!(req.tier, TierRequest::Auto) && cost > budget {
                reason.push_str("; over budget even at tier 0");
            }
            return Plan {
                tier,
                reason,
                dt,
                target_len: target,
                max_comps: maxc,
            };
        }
        if matches!(req.tier, TierRequest::Fixed(_)) {
            reason.push_str(&format!(
                "; estimated {:.1e} compartment-steps per worker exceeds the {:.1e} budget",
                cost, budget
            ));
            return Plan {
                tier,
                reason,
                dt,
                target_len: target,
                max_comps: maxc,
            };
        }
        // Coarsen before cutting depth: try a quarter of the compartments.
        let coarse = (comps / 4.0).max(1.0);
        if tier > 0 && coarse * (total_ms / dt) * sweeps as f64 / par <= budget {
            return Plan {
                tier,
                reason: format!(
                    "{reason}; sweeps spread over {par:.0} worker(s), compartments coarsened to fit the budget"
                ),
                dt,
                target_len: target * 4.0,
                max_comps: (maxc / 4).max(8),
            };
        }
        tier -= 1;
        reason =
            format!("{reason}; lowered to tier {tier} (budget {budget:.1e} compartment-steps)");
    }
}

/// Raw output of one sweep.
struct Run {
    traces: Vec<Vec<f32>>,
    release: Option<Vec<f32>>,
    stim: Vec<f32>,
    spikes: Vec<f64>,
    record_dt: f64,
    steps: f64,
}

#[allow(clippy::too_many_arguments)]
fn run_sweep(
    cell: &CellSpec,
    cable: &Cable,
    plan: &Plan,
    mut stim: Stim,
    inject: usize,
    record: &[usize],
    total_ms: f64,
    syn: Option<&SynDrive>,
    cancel: &AtomicBool,
) -> Option<Run> {
    let dt = plan.dt;
    let steps = (total_ms / dt).ceil() as usize;
    let record_every = ((total_ms / 8000.0) / dt).ceil().max(1.0) as usize;
    let bio = &cell.bio;
    let graded = GradedParams::from_bio(bio);
    let mut spikes = Vec::new();
    let mut traces: Vec<Vec<f32>> =
        vec![Vec::with_capacity(steps / record_every + 1); record.len()];
    let mut stim_rec = Vec::with_capacity(steps / record_every + 1);
    let mut release = graded.map(|_| Vec::with_capacity(steps / record_every + 1));
    // Rest and kernel parameters.
    let (rest, izh) = match &cell.kernel {
        Kernel::Izhikevich { params, .. } => {
            let mut p = *params;
            p.dt = dt;
            (izh_resting_state(p).0, Some(p))
        }
        Kernel::Lif { .. } => (-70.0, None),
        Kernel::Graded => (graded.map_or(-70.0, |g| g.v_rest), None),
    };
    let mut u = izh.map_or(0.0, |p| izh_resting_state(p).1);
    let mut thr_offset = 0.0;
    let adaptive = plan.tier >= 2 && bio.adaptive_threshold_enabled;
    let thr_decay = libm::exp(-dt / bio.adaptive_threshold_tau_ms.max(1.0));
    let refr_steps = (bio.izh_refractory_ms / dt).round().max(0.0) as i32;
    let mut refr = 0i32;
    let tonic = bio.tonic_current;
    // LIF in millivolts: v_th 1.0 = 20 mV above rest.
    let lif_scale = 20.0;
    if plan.tier == 0 {
        // Point neuron: the runner's kernel, unchanged.
        let c_total: f64 = cable.comps.iter().map(|c| c.c_nf).sum::<f64>().max(1e-6);
        let mut v = rest;
        let mut v_lif = 0.0;
        let mut syn_state = syn.map(|s| s.state(dt));
        let (mut g_syn, mut ge_syn) = ([0.0f64], [0.0f64]);
        for k in 0..steps {
            if k % 1000 == 0 && cancel.load(Ordering::Relaxed) {
                return None;
            }
            let t = k as f64 * dt;
            let mut i_na = stim.at(t, dt);
            if let (Some(s), Some(st)) = (syn, syn_state.as_mut()) {
                g_syn[0] = 0.0;
                ge_syn[0] = 0.0;
                s.step(st, t, &[v], &mut g_syn, &mut ge_syn);
                // Synaptic current g (E - v), nA.
                i_na += ge_syn[0] - g_syn[0] * v;
            }
            let i_units = i_na / c_total;
            match &cell.kernel {
                Kernel::Izhikevich { .. } => {
                    let p = izh.expect("izh params");
                    thr_offset *= thr_decay;
                    let tr = izh_transition(
                        v,
                        u,
                        i_units + tonic,
                        p,
                        thr_offset,
                        bio.adaptive_threshold_enabled,
                        bio.adaptive_threshold_increment,
                        bio.adaptive_threshold_min,
                        bio.adaptive_threshold_max,
                        Some(refr),
                        refr_steps,
                    );
                    v = tr.voltage;
                    u = tr.recovery;
                    thr_offset = tr.threshold_offset;
                    refr = tr.refractory;
                    if tr.fired {
                        spikes.push(t);
                    }
                }
                Kernel::Lif { params } => {
                    let mut p = *params;
                    p.dt = dt;
                    let decay = libm::exp(-dt / p.tau_m.max(1e-6));
                    let tr = lif_transition(v_lif, refr, i_units * dt / lif_scale, decay, p);
                    v_lif = tr.voltage;
                    refr = tr.refractory;
                    if tr.fired {
                        spikes.push(t);
                    }
                    v = rest + lif_scale * v_lif;
                }
                Kernel::Graded => {
                    if let Some(g) = graded {
                        v = graded_transition(v, i_units + tonic, dt, g);
                    }
                }
            }
            if k % record_every == 0 {
                for tr in traces.iter_mut() {
                    tr.push(v as f32);
                }
                stim_rec.push(i_na as f32);
                if let (Some(r), Some(g)) = (release.as_mut(), graded) {
                    r.push(graded_release(v, g) as f32);
                }
            }
        }
        return Some(Run {
            traces,
            release,
            stim: stim_rec,
            spikes,
            record_dt: dt * record_every as f64,
            steps: steps as f64,
        });
    }
    // Compartmental: backward-Euler tree solve with the SIZ kernel's
    // nonlinearity as an explicit current.
    let n = cable.comps.len();
    let mut v = vec![rest; n];
    let mut d = vec![0.0; n];
    let mut b = vec![0.0; n];
    let siz = cable.siz;
    let c_siz = cable.comps[siz].c_nf.max(1e-9);
    // The SIZ action potential: the Izhikevich kernel marks the spike
    // instantly; in a cable the spike has a width, so the SIZ is clamped
    // to the spike peak for AP_WIDTH_MS (strong conductance to the peak)
    // and its current spreads to the neighbouring compartments.
    let ap_steps = (AP_WIDTH_MS / dt).round().max(1.0) as i32;
    let g_clamp = 100.0 * c_siz / dt;
    let mut ap_left = 0i32;
    // Vertebrate somata carry voltage-gated Na channels: the AIS spike
    // invades the soma as a second, somatic-dendritic spike once the soma
    // passes its own (higher) threshold. Insect unipolar somata are
    // passive and only see the spike filtered through the cell-body fibre.
    let soma_sd = izh.is_some() && siz != cable.soma && soma_excitable(cell.topology.class);
    let soma_th = izh.map_or(f64::INFINITY, |p| {
        let u_rest = izh_resting_state(p).1;
        let disc = 25.0 - 0.16 * (140.0 - u_rest);
        let v_t = if disc >= 0.0 {
            (-5.0 + disc.sqrt()) / 0.08
        } else {
            rest + 15.0
        };
        v_t + SOMA_THRESHOLD_OFFSET_MV
    });
    let g_clamp_soma = 100.0 * cable.comps[cable.soma].c_nf.max(1e-9) / dt;
    let mut soma_left = 0i32;
    let mut soma_refr = 0i32;
    let spec = crate::aarnn::dynamics::ActiveDendriteSpec::from_bio(bio);
    let active = plan.tier >= 2 && spec.enabled;
    let mut ca = vec![0.0; n];
    let mut plateau = vec![0.0; n];
    let lif_params = match &cell.kernel {
        Kernel::Lif { params } => Some(*params),
        _ => None,
    };
    let lif_th = lif_params.map(|p| rest + lif_scale * p.v_th);
    let lif_reset = lif_params.map(|p| rest + lif_scale * p.v_reset);
    let lif_refr = lif_params.map_or(0, |p| {
        ((p.refractory as f64 * cell.network_dt_ms) / dt).round() as i32
    });
    let graded_g = graded.map(|g| {
        // Graded membrane time constant at the SIZ: leak = C / tau.
        c_siz / g.tau_ms.max(0.1)
    });
    let mut syn_state = syn.map(|s| s.state(dt));
    let mut g_syn = vec![0.0; if syn.is_some() { n } else { 0 }];
    let mut ge_syn = g_syn.clone();
    for k in 0..steps {
        if k % 1000 == 0 && cancel.load(Ordering::Relaxed) {
            return None;
        }
        let t = k as f64 * dt;
        let i_na = stim.at(t, dt);
        if let (Some(s), Some(st)) = (syn, syn_state.as_mut()) {
            g_syn.iter_mut().for_each(|x| *x = 0.0);
            ge_syn.iter_mut().for_each(|x| *x = 0.0);
            s.step(st, t, &v, &mut g_syn, &mut ge_syn);
        }
        for i in 0..n {
            let c = &cable.comps[i];
            let mut g_l = c.g_l_us;
            let mut e_l = rest;
            let mut i_ext = if i == inject { i_na } else { 0.0 };
            if i == siz && ap_left > 0 {
                g_l = g_clamp;
                e_l = izh.map_or(30.0, |p| p.v_th);
            } else if soma_sd && i == cable.soma && soma_left > 0 {
                g_l = g_clamp_soma;
                e_l = izh.map_or(30.0, |p| p.v_th);
            } else if i == siz {
                match &cell.kernel {
                    Kernel::Izhikevich { .. } => {
                        // The Izhikevich quadratic replaces the leak at the
                        // SIZ; tonic and adaptive-threshold currents act in
                        // kernel units (mV/ms) scaled by the SIZ capacitance.
                        g_l = 0.0;
                        let vv = v[i];
                        let f = 0.04 * vv * vv + 5.0 * vv + 140.0 - u;
                        i_ext += c_siz * (f + tonic - if adaptive { thr_offset } else { 0.0 });
                    }
                    Kernel::Graded => {
                        if let (Some(gl), Some(gp)) = (graded_g, graded) {
                            g_l = gl;
                            e_l = gp.v_rest;
                            i_ext += c_siz * tonic;
                        }
                    }
                    Kernel::Lif { .. } => {}
                }
            }
            if active && matches!(c.section_type, BASAL | APICAL) {
                // Runner's active dendrite: Ca/plateau gain on the local
                // depolarising current.
                let mut drive = c.g_a_us * (v[c.parent.unwrap_or(0)] - v[i]).max(0.0) + i_ext;
                crate::aarnn::dynamics::apply_active_dendritic_compartment(
                    &mut drive,
                    &mut ca[i],
                    &mut plateau[i],
                    dt,
                    spec,
                    crate::aarnn::dynamics::DendriteStructureSignal {
                        local_stimulus: 0.0,
                        branching_gain: 1.0,
                    },
                );
                let base = c.g_a_us * (v[c.parent.unwrap_or(0)] - v[i]).max(0.0) + i_ext;
                i_ext += drive - base;
            }
            d[i] = c.c_nf / dt + g_l;
            b[i] = c.c_nf / dt * v[i] + g_l * e_l + i_ext;
            if let (Some(gs), Some(gse)) = (g_syn.get(i), ge_syn.get(i)) {
                // Synaptic conductance, implicit: g (E - v_new).
                d[i] += gs;
                b[i] += gse;
            }
        }
        for i in 1..n {
            let ga = cable.comps[i].g_a_us;
            d[i] += ga;
            let p = cable.comps[i].parent.unwrap_or(0);
            d[p] += ga;
        }
        // Hines elimination (parents precede children).
        for i in (1..n).rev() {
            let p = cable.comps[i].parent.unwrap_or(0);
            let ga = cable.comps[i].g_a_us;
            let f = -ga / d[i];
            d[p] -= f * -ga;
            b[p] -= f * b[i];
        }
        v[0] = b[0] / d[0];
        for i in 1..n {
            let p = cable.comps[i].parent.unwrap_or(0);
            let ga = cable.comps[i].g_a_us;
            v[i] = (b[i] + ga * v[p]) / d[i];
        }
        // SIZ spike rule.
        match &cell.kernel {
            Kernel::Izhikevich { .. } => {
                let p = izh.expect("izh params");
                thr_offset *= thr_decay;
                u += dt * p.recovery_time_constant_a * (p.recovery_sensitivity_b * v[siz] - u);
                if refr > 0 {
                    refr -= 1;
                }
                if ap_left > 0 {
                    ap_left -= 1;
                    if ap_left == 0 {
                        v[siz] = p.membrane_reset_potential_c;
                    }
                } else if v[siz] >= p.v_th {
                    v[siz] = p.membrane_reset_potential_c;
                    if refr == 0 {
                        v[siz] = p.v_th;
                        ap_left = ap_steps;
                        u += p.recovery_increment_d;
                        spikes.push(t);
                        refr = refr_steps;
                        if adaptive {
                            thr_offset = (thr_offset + bio.adaptive_threshold_increment)
                                .clamp(bio.adaptive_threshold_min, bio.adaptive_threshold_max);
                        }
                    }
                }
                if !v[siz].is_finite() {
                    v[siz] = rest;
                    u = p.recovery_sensitivity_b * rest;
                }
                if soma_sd {
                    let s = cable.soma;
                    if soma_left > 0 {
                        soma_left -= 1;
                        if soma_left == 0 {
                            v[s] = p.membrane_reset_potential_c;
                            soma_refr = refr_steps;
                        }
                    } else if soma_refr > 0 {
                        soma_refr -= 1;
                    } else if v[s] >= soma_th {
                        v[s] = p.v_th;
                        soma_left = ap_steps;
                    }
                }
            }
            Kernel::Lif { .. } => {
                if refr > 0 {
                    refr -= 1;
                    v[siz] = lif_reset.unwrap_or(rest);
                } else if v[siz] >= lif_th.unwrap_or(f64::INFINITY) {
                    spikes.push(t);
                    v[siz] = lif_reset.unwrap_or(rest);
                    refr = lif_refr;
                }
            }
            Kernel::Graded => {}
        }
        if k % record_every == 0 {
            for (tr, &ci) in traces.iter_mut().zip(record) {
                tr.push(v[ci] as f32);
            }
            stim_rec.push(i_na as f32);
            if let (Some(r), Some(g)) = (release.as_mut(), graded) {
                r.push(graded_release(v[siz], g) as f32);
            }
        }
    }
    Some(Run {
        traces,
        release,
        stim: stim_rec,
        spikes,
        record_dt: dt * record_every as f64,
        steps: (steps * n) as f64,
    })
}

fn features(run: &Run, record_sites: &[Site], delay: f64, dur: f64, amp: Option<f64>) -> Features {
    let rd = run.record_dt;
    let idx = |t: f64| ((t / rd) as usize).min(run.stim.len().saturating_sub(1));
    let mean = |tr: &[f32], a: usize, b: usize| {
        let s = &tr[a.min(tr.len())..b.min(tr.len())];
        if s.is_empty() {
            0.0
        } else {
            s.iter().map(|x| f64::from(*x)).sum::<f64>() / s.len() as f64
        }
    };
    let soma_i = record_sites.iter().position(|s| *s == Site::Soma);
    let siz_i = record_sites.iter().position(|s| *s == Site::Siz);
    let soma = soma_i
        .and_then(|i| run.traces.get(i))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let siz = siz_i
        .and_then(|i| run.traces.get(i))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut f = Features {
        spike_count: run
            .spikes
            .iter()
            .filter(|t| **t >= delay && **t < delay + dur)
            .count(),
        ..Default::default()
    };
    let in_stim: Vec<f64> = run
        .spikes
        .iter()
        .copied()
        .filter(|t| *t >= delay && *t < delay + dur)
        .collect();
    f.first_spike_latency_ms = in_stim.first().map(|t| t - delay);
    if in_stim.len() >= 2 {
        let isis: Vec<f64> = in_stim.windows(2).map(|w| w[1] - w[0]).collect();
        let m = isis.iter().sum::<f64>() / isis.len() as f64;
        let sd =
            (isis.iter().map(|x| libm::pow(x - m, 2.0)).sum::<f64>() / isis.len() as f64).sqrt();
        f.mean_frequency_hz = Some(1000.0 / m);
        f.isi_cv = Some(sd / m.max(1e-9));
    } else if in_stim.len() == 1 {
        f.mean_frequency_hz = Some(1000.0 / dur.max(1e-9));
    }
    let base_tr = if soma.is_empty() { siz } else { soma };
    if !base_tr.is_empty() {
        f.voltage_base_mv = mean(base_tr, idx(delay * 0.5), idx(delay));
        let end = delay + dur;
        f.steady_state_mv = mean(base_tr, idx(end - dur * 0.1), idx(end));
        f.voltage_deflection_mv = f.steady_state_mv - f.voltage_base_mv;
        if let Some(a) = amp
            && a.abs() > 1e-9
            && f.spike_count == 0
        {
            f.input_resistance_mohm = Some(f.voltage_deflection_mv / a);
            // Time to 63 % of the deflection.
            let target = f.voltage_base_mv + 0.632 * f.voltage_deflection_mv;
            let start = idx(delay);
            f.time_to_63pct_ms = base_tr[start..idx(end).max(start)]
                .iter()
                .position(|v| {
                    if f.voltage_deflection_mv >= 0.0 {
                        f64::from(*v) >= target
                    } else {
                        f64::from(*v) <= target
                    }
                })
                .map(|k| k as f64 * rd);
        }
    }
    // Spike peaks (max within 3 ms after each spike).
    let peak = |tr: &[f32]| -> Option<f64> {
        if tr.is_empty() || in_stim.is_empty() {
            return None;
        }
        let mut s = 0.0;
        for t in &in_stim {
            let a = idx(*t - rd);
            let b = idx(*t + 3.0) + 1;
            let m = tr[a.min(tr.len())..b.min(tr.len())]
                .iter()
                .fold(f32::MIN, |x, y| x.max(*y));
            s += f64::from(m);
        }
        Some(s / in_stim.len() as f64)
    };
    f.ap_peak_siz_mv = peak(siz);
    f.ap_peak_soma_mv = peak(soma);
    if let (Some(a), Some(b)) = (f.ap_peak_soma_mv, f.ap_peak_siz_mv) {
        let amp_soma = a - f.voltage_base_mv;
        let amp_siz = b - f.voltage_base_mv;
        if amp_siz.abs() > 1e-6 {
            f.soma_siz_amplitude_ratio = Some(amp_soma / amp_siz);
        }
    }
    if !base_tr.is_empty() && !in_stim.is_empty() {
        let a = idx(delay);
        let b = idx(delay + dur);
        f.ahp_min_mv = base_tr[a.min(base_tr.len())..b.min(base_tr.len())]
            .iter()
            .map(|x| f64::from(*x))
            .reduce(f64::min);
    }
    if !base_tr.is_empty() {
        f.efel = efeatures(base_tr, rd, delay, delay + dur, amp);
    }
    f
}

/// Width of the action potential at the SIZ in cable tiers (ms).
const AP_WIDTH_MS: f64 = 1.0;

/// Somatic spike threshold above the axon-initial-segment threshold (mV):
/// the AIS, with its dense Na channels, fires first (Kole & Stuart 2008).
const SOMA_THRESHOLD_OFFSET_MV: f64 = 10.0;

/// Whether the soma fires its own (somatic-dendritic) spike. Vertebrate
/// multipolar, bipolar and pseudo-unipolar (DRG) somata are excitable;
/// insect unipolar somata are passive, and unknown cells stay passive.
fn soma_excitable(class: NeuronTopology) -> bool {
    matches!(
        class,
        NeuronTopology::Multipolar | NeuronTopology::Bipolar | NeuronTopology::PseudoUnipolar
    )
}

/// eFEL defaults: spike threshold (mV), AP-begin derivative threshold
/// (mV/ms) and window (samples).
const EFEL_THRESHOLD_MV: f64 = -20.0;
const EFEL_DERIVATIVE_THRESHOLD: f64 = 10.0;
const EFEL_DERIVATIVE_WINDOW: usize = 3;

/// Electrophysiology features of one voltage trace under their eFEL names
/// (the names used by e-feature extraction and model validation tools):
/// `spike_count`, `time_to_first_spike`, `time_to_last_spike`,
/// `inv_time_to_first_spike`, `doublet_ISI`, `inv_first_ISI`, `ISI_CV`,
/// `ISI_log_slope`, `irregularity_index`, `adaptation_index`,
/// `mean_frequency`, `AP_height`, `AP_amplitude`, `AP1_amp`,
/// `APlast_amp`, `AP_duration_half_width`, `AHP_depth_abs`, `AHP_depth`,
/// `AHP_time_from_peak`, `AP_peak_upstroke`, `AP_peak_downstroke`,
/// `voltage_base`, `steady_state_voltage_stimend`, `voltage_after_stim`,
/// `ohmic_input_resistance_vb_ssse`, `sag_amplitude`,
/// `decay_time_constant_after_stim`, `depol_block_bool`.
///
/// Definitions follow eFEL's defaults (threshold -20 mV, AP begin at
/// dV/dt >= 10 mV/ms over 3 samples, first ISI ignored for the ISI
/// statistics, `voltage_base` over the last 10 % before the stimulus).
/// Features that need more spikes than the trace has are omitted.
pub fn efeatures(
    v: &[f32],
    dt: f64,
    stim_start: f64,
    stim_end: f64,
    amp_na: Option<f64>,
) -> std::collections::BTreeMap<String, f64> {
    let mut out = std::collections::BTreeMap::new();
    let n = v.len();
    if n < 3 || dt <= 0.0 {
        return out;
    }
    let total = (n - 1) as f64 * dt;
    let vf = |i: usize| f64::from(v[i]);
    let idx = |t: f64| ((t / dt).round().max(0.0) as usize).min(n - 1);
    let mean_between = |a: f64, b: f64| -> Option<f64> {
        let (i, j) = (idx(a), idx(b));
        (j > i).then(|| (i..j).map(vf).sum::<f64>() / (j - i) as f64)
    };
    let dvdt = |i: usize| -> f64 {
        if i + 1 < n {
            (vf(i + 1) - vf(i)) / dt
        } else {
            0.0
        }
    };
    // Peaks: maximum between each up- and down-crossing of the threshold.
    let mut peaks = Vec::new();
    let mut i = 1;
    while i < n {
        if vf(i - 1) < EFEL_THRESHOLD_MV && vf(i) >= EFEL_THRESHOLD_MV {
            let mut j = i;
            while j + 1 < n && vf(j + 1) >= EFEL_THRESHOLD_MV {
                j += 1;
            }
            let p = (i..=j)
                .max_by(|a, b| vf(*a).total_cmp(&vf(*b)))
                .unwrap_or(i);
            peaks.push(p);
            i = j + 1;
        } else {
            i += 1;
        }
    }
    let vb = mean_between(0.9 * stim_start, stim_start);
    if let Some(vb) = vb {
        out.insert("voltage_base".into(), vb);
    }
    let dur = (stim_end - stim_start).max(0.0);
    let ssse = mean_between(stim_end - 0.1 * dur, stim_end);
    if let Some(x) = ssse {
        out.insert("steady_state_voltage_stimend".into(), x);
    }
    if total > stim_end {
        let post = total - stim_end;
        if let Some(x) = mean_between(stim_end + 0.25 * post, stim_end + 0.75 * post) {
            out.insert("voltage_after_stim".into(), x);
        }
    }
    out.insert("spike_count".into(), peaks.len() as f64);
    let times: Vec<f64> = peaks.iter().map(|p| *p as f64 * dt).collect();
    let after: Vec<f64> = times.iter().copied().filter(|t| *t >= stim_start).collect();
    if let Some(t0) = after.first() {
        let ttfs = t0 - stim_start;
        out.insert("time_to_first_spike".into(), ttfs);
        if ttfs > 0.0 {
            out.insert("inv_time_to_first_spike".into(), 1000.0 / ttfs);
        }
    }
    if let Some(tl) = after.last() {
        out.insert("time_to_last_spike".into(), tl - stim_start);
    }
    let in_stim: Vec<f64> = after.iter().copied().filter(|t| *t <= stim_end).collect();
    if let Some(last) = in_stim.last()
        && *last > stim_start
    {
        out.insert(
            "mean_frequency".into(),
            1000.0 * in_stim.len() as f64 / (last - stim_start),
        );
    }
    let isis: Vec<f64> = after.windows(2).map(|w| w[1] - w[0]).collect();
    if let Some(first) = isis.first() {
        out.insert("doublet_ISI".into(), *first);
        if *first > 0.0 {
            out.insert("inv_first_ISI".into(), 1000.0 / first);
        }
    }
    let isv: &[f64] = if isis.len() > 1 { &isis[1..] } else { &[] };
    if isv.len() >= 2 {
        let m = isv.iter().sum::<f64>() / isv.len() as f64;
        let var = isv.iter().map(|x| libm::pow(x - m, 2.0)).sum::<f64>() / (isv.len() - 1) as f64;
        if m > 0.0 {
            out.insert("ISI_CV".into(), var.sqrt() / m);
        }
        let irr = isv.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (isv.len() - 1) as f64;
        out.insert("irregularity_index".into(), irr);
        let adapt: Vec<f64> = isv
            .windows(2)
            .filter(|w| w[0] + w[1] > 0.0)
            .map(|w| (w[1] - w[0]) / (w[1] + w[0]))
            .collect();
        if !adapt.is_empty() {
            out.insert(
                "adaptation_index".into(),
                adapt.iter().sum::<f64>() / adapt.len() as f64,
            );
        }
        // Slope of log(ISI) against log(ISI number).
        let pts: Vec<(f64, f64)> = isv
            .iter()
            .enumerate()
            .filter(|(_, x)| **x > 0.0)
            .map(|(k, x)| (libm::log((k + 1) as f64), libm::log(*x)))
            .collect();
        if pts.len() >= 2 {
            let mx = pts.iter().map(|p| p.0).sum::<f64>() / pts.len() as f64;
            let my = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
            let sxx: f64 = pts.iter().map(|p| libm::pow(p.0 - mx, 2.0)).sum();
            let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
            if sxx > 0.0 {
                out.insert("ISI_log_slope".into(), sxy / sxx);
            }
        }
    }
    // Per-spike shape.
    let mut begins = Vec::new();
    let mut amps = Vec::new();
    let mut widths = Vec::new();
    let mut ahp_abs = Vec::new();
    let mut ahp_t = Vec::new();
    let mut up = Vec::new();
    let mut down = Vec::new();
    for (k, &p) in peaks.iter().enumerate() {
        let lo = if k == 0 { 0 } else { peaks[k - 1] + 1 };
        let begin = (lo..p)
            .find(|&j| {
                (0..EFEL_DERIVATIVE_WINDOW)
                    .all(|w| j + w < p && dvdt(j + w) >= EFEL_DERIVATIVE_THRESHOLD)
            })
            .unwrap_or(lo);
        let vbeg = vf(begin);
        let amp = vf(p) - vbeg;
        begins.push(vbeg);
        amps.push(amp);
        let half = vbeg + amp / 2.0;
        let rise = (begin..=p).find(|&j| vf(j) >= half);
        let fall = (p..n).find(|&j| vf(j) < half);
        if let (Some(r), Some(f)) = (rise, fall) {
            widths.push((f - r) as f64 * dt);
        }
        if let Some(m) = (begin..p).map(dvdt).reduce(f64::max) {
            up.push(m);
        }
        let hi = if k + 1 < peaks.len() {
            peaks[k + 1]
        } else {
            idx(stim_end).max(p + 1).min(n)
        };
        if hi > p + 1 {
            let (jmin, vmin) = (p..hi)
                .map(|j| (j, vf(j)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .unwrap_or((p, vf(p)));
            ahp_abs.push(vmin);
            ahp_t.push((jmin - p) as f64 * dt);
            if let Some(m) = (p..jmin.max(p + 1)).map(dvdt).reduce(f64::min) {
                down.push(m);
            }
        }
    }
    let avg = |x: &[f64]| (!x.is_empty()).then(|| x.iter().sum::<f64>() / x.len() as f64);
    let heights: Vec<f64> = peaks.iter().map(|p| vf(*p)).collect();
    for (name, val) in [
        ("AP_height", avg(&heights)),
        ("AP_amplitude", avg(&amps)),
        ("AP1_amp", amps.first().copied()),
        ("APlast_amp", amps.last().copied()),
        ("AP_begin_voltage", avg(&begins)),
        ("AP_duration_half_width", avg(&widths)),
        ("AHP_depth_abs", avg(&ahp_abs)),
        ("AHP_time_from_peak", avg(&ahp_t)),
        ("AP_peak_upstroke", avg(&up)),
        ("AP_peak_downstroke", avg(&down)),
    ] {
        if let Some(x) = val {
            out.insert(name.into(), x);
        }
    }
    if let (Some(a), Some(vb)) = (avg(&ahp_abs), vb) {
        out.insert("AHP_depth".into(), a - vb);
    }
    if let (Some(vb), Some(ss), Some(a)) = (vb, ssse, amp_na)
        && a.abs() > 1e-12
    {
        out.insert("ohmic_input_resistance_vb_ssse".into(), (ss - vb) / a);
        if a < 0.0 {
            let vmin = (idx(stim_start)..idx(stim_end).max(idx(stim_start) + 1))
                .map(vf)
                .fold(f64::INFINITY, f64::min);
            if vmin.is_finite() {
                out.insert("sag_amplitude".into(), ss - vmin);
            }
        }
    }
    // Decay after the stimulus: log-linear fit of |v - v_base| over
    // 1-10 ms after the stimulus ends.
    if let Some(vb) = vb {
        let pts: Vec<(f64, f64)> = (idx(stim_end + 1.0)..idx(stim_end + 10.0))
            .filter_map(|j| {
                let d = (vf(j) - vb).abs();
                (d > 1e-6).then(|| (j as f64 * dt, libm::log(d)))
            })
            .collect();
        if pts.len() >= 3 && peaks.iter().all(|p| (*p as f64 * dt) < stim_end) {
            let mx = pts.iter().map(|p| p.0).sum::<f64>() / pts.len() as f64;
            let my = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
            let sxx: f64 = pts.iter().map(|p| libm::pow(p.0 - mx, 2.0)).sum();
            let sxy: f64 = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
            if sxx > 0.0 && sxy < 0.0 {
                out.insert("decay_time_constant_after_stim".into(), -sxx / sxy);
            }
        }
    }
    // Depolarisation block: the membrane stays above the AP threshold
    // (mean AP begin, else -50 mV) for more than 50 ms during the stimulus.
    let level = avg(&begins).unwrap_or(-50.0);
    let mut run = 0usize;
    let mut block = false;
    for j in idx(stim_start)..idx(stim_end) {
        if vf(j) > level {
            run += 1;
            if run as f64 * dt > 50.0 {
                block = true;
                break;
            }
        } else {
            run = 0;
        }
    }
    out.insert("depol_block_bool".into(), if block { 1.0 } else { 0.0 });
    out
}

type Job = (String, Option<f64>, Stim, f64, f64, f64);

/// Amplitude in a trace name: shortest decimal at 0.1 pA resolution
/// (`IDREST_0.478`).
fn fmt_amp(a: f64) -> String {
    let r = (a * 1e4).round() / 1e4;
    if r == 0.0 { "0".into() } else { format!("{r}") }
}

fn stim_for(p: &Protocol, hold: f64) -> Vec<Job> {
    match p {
        Protocol::Step {
            amp_na,
            delay_ms,
            duration_ms,
            total_ms,
        } => vec![(
            format!("STEP_{}", fmt_amp(*amp_na)),
            Some(*amp_na),
            Stim::new(*delay_ms, *duration_ms, StimKind::Step(*amp_na), hold),
            *delay_ms,
            *duration_ms,
            *total_ms,
        )],
        Protocol::Ramp {
            from_na,
            to_na,
            delay_ms,
            duration_ms,
            total_ms,
        } => vec![(
            format!("RAMP_{from_na:.3}_{to_na:.3}"),
            None,
            Stim::new(
                *delay_ms,
                *duration_ms,
                StimKind::Ramp(*from_na, *to_na),
                hold,
            ),
            *delay_ms,
            *duration_ms,
            *total_ms,
        )],
        Protocol::Noise {
            mean_na,
            sd_na,
            tau_ms,
            delay_ms,
            duration_ms,
            total_ms,
            seed,
        } => vec![(
            format!("NOISE_{mean_na:.3}_{sd_na:.3}"),
            None,
            Stim::new(
                *delay_ms,
                *duration_ms,
                StimKind::Noise {
                    mean: *mean_na,
                    sd: *sd_na,
                    tau: *tau_ms,
                    x: 0.0,
                    rng: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
                },
                hold,
            ),
            *delay_ms,
            *duration_ms,
            *total_ms,
        )],
        Protocol::Pulses {
            amp_na,
            width_ms,
            frequency_hz,
            delay_ms,
            duration_ms,
            total_ms,
        } => vec![(
            format!("PULSES_{amp_na:.3}_{frequency_hz:.1}Hz"),
            None,
            Stim::new(
                *delay_ms,
                *duration_ms,
                StimKind::Pulses {
                    amp: *amp_na,
                    width: *width_ms,
                    period: 1000.0 / frequency_hz.max(1e-6),
                },
                hold,
            ),
            *delay_ms,
            *duration_ms,
            *total_ms,
        )],
        Protocol::Sinusoid {
            amp_na,
            frequency_hz,
            delay_ms,
            duration_ms,
            total_ms,
        } => vec![(
            format!("SINE_{amp_na:.3}_{frequency_hz:.1}Hz"),
            None,
            Stim::new(
                *delay_ms,
                *duration_ms,
                StimKind::Sine {
                    amp: *amp_na,
                    freq_hz: *frequency_hz,
                },
                hold,
            ),
            *delay_ms,
            *duration_ms,
            *total_ms,
        )],
        Protocol::Steps {
            amps_na,
            delay_ms,
            duration_ms,
            total_ms,
        } => amps_na
            .iter()
            .map(|a| {
                (
                    format!("STEP_{}", fmt_amp(*a)),
                    Some(*a),
                    Stim::new(*delay_ms, *duration_ms, StimKind::Step(*a), hold),
                    *delay_ms,
                    *duration_ms,
                    *total_ms,
                )
            })
            .collect(),
        Protocol::Family {
            family, amps_na, ..
        } => {
            let (delay, dur, total, _) = family.design();
            amps_na
                .iter()
                .map(|a| {
                    (
                        format!("{}_{}", family.trace_prefix(), fmt_amp(*a)),
                        Some(*a),
                        Stim::new(delay, dur, StimKind::Step(*a), hold),
                        delay,
                        dur,
                        total,
                    )
                })
                .collect()
        }
    }
}

/// The stimulus waveform of a protocol as `(label, [(t_ms, nA)])`
/// breakpoints (steps exact; ramps, pulses and noise as drawn). Used to
/// preview a protocol before it runs.
pub fn stimulus_preview(p: &Protocol, holding_na: f64) -> Vec<(String, Vec<[f64; 2]>)> {
    stim_for(p, holding_na)
        .into_iter()
        .map(|(label, _, mut stim, _, _, total)| {
            let n = 2000usize;
            let dt = total / n as f64;
            let pts = (0..=n)
                .map(|k| {
                    let t = k as f64 * dt;
                    [t, stim.at(t, dt)]
                })
                .collect();
            (label, pts)
        })
        .collect()
}

/// Estimate rheobase (nA) by bisection with 300 ms steps.
fn rheobase(
    cell: &CellSpec,
    cable: &Cable,
    plan: &Plan,
    inject: usize,
    hold: f64,
    cancel: &AtomicBool,
) -> Option<f64> {
    if matches!(cell.kernel, Kernel::Graded) {
        return None;
    }
    let fires = |amp: f64| -> Option<bool> {
        let stim = Stim::new(20.0, 300.0, StimKind::Step(amp), hold);
        let r = run_sweep(cell, cable, plan, stim, inject, &[], 340.0, None, cancel)?;
        Some(r.spikes.iter().any(|t| *t >= 20.0))
    };
    let mut hi = 0.05;
    let mut tries = 0;
    while !fires(hi)? {
        hi *= 2.0;
        tries += 1;
        if tries > 12 {
            return None;
        }
    }
    let mut lo = 0.0;
    for _ in 0..10 {
        let mid = (lo + hi) / 2.0;
        if fires(mid)? {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    Some(hi)
}

/// Simulate `cell` with `req`. Never touches a network; cancel with
/// `cancel`. Returns `None` when cancelled.
pub fn simulate(cell: &CellSpec, req: &SimRequest, cancel: &AtomicBool) -> Option<SimResult> {
    let started = Instant::now();
    let mut record = req.record.clone();
    for s in [Site::Soma, Site::Siz] {
        if !record.contains(&s) {
            record.insert(0, s);
        }
    }
    let (sweep_count, total_ms) = req.protocol.shape();
    let total_ms = total_ms.clamp(1.0, 60_000.0);
    let plan = plan_tier(cell, req, total_ms, sweep_count);
    let cable = if plan.tier == 0 {
        build_cable(cell, f64::INFINITY, 1)
    } else {
        build_cable(cell, plan.target_len, plan.max_comps)
    };
    let inject = if plan.tier == 0 {
        0
    } else {
        site_comp(&cable, &req.inject_at)
    };
    let rec_idx: Vec<usize> = record
        .iter()
        .map(|s| {
            if plan.tier == 0 {
                0
            } else {
                site_comp(&cable, s)
            }
        })
        .collect();
    let mut notes = Vec::new();
    if cell.morphology_origin == "canonical" {
        notes.push(format!(
            "no reconstruction for this cell: canonical {} morphology (typical dimensions)",
            cell.topology.class.name()
        ));
    }
    if plan.tier == 0 {
        notes.push("tier 0: point neuron, soma and SIZ are the same compartment".into());
    }
    let hold = req.holding_na;
    let needs_rheobase = req.relative_to_threshold
        || matches!(&req.protocol, Protocol::Family { amps_na, .. } if amps_na.is_empty());
    let mut rheo = match &req.protocol {
        Protocol::Family {
            rheobase_na: Some(r),
            ..
        } => Some(*r),
        _ => None,
    };
    if needs_rheobase && rheo.is_none() {
        rheo = rheobase(cell, &cable, &plan, inject, hold, cancel);
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
    }
    let threshold = |notes: &mut Vec<String>| {
        rheo.unwrap_or_else(|| {
            notes.push("threshold current not found below 200 nA; using 0.1 nA as 100 %".into());
            0.1
        })
    };
    let jobs: Vec<Job> = match &req.protocol {
        Protocol::Family {
            family, amps_na, ..
        } if amps_na.is_empty() => {
            let r = threshold(&mut notes);
            let (_, _, _, pcts) = family.design();
            let amps: Vec<f64> = pcts.iter().map(|pc| r * pc / 100.0).collect();
            let p = Protocol::Family {
                family: *family,
                rheobase_na: Some(r),
                amps_na: amps,
            };
            stim_for(&p, hold)
                .into_iter()
                .zip(pcts)
                .map(|(mut j, pc)| {
                    j.0 = format!("{} ({pc:.0}%)", j.0);
                    j
                })
                .collect()
        }
        p if req.relative_to_threshold => {
            let r = threshold(&mut notes);
            stim_for(&p.scaled(r / 100.0), hold)
        }
        p => stim_for(p, hold),
    };
    // Synapse inputs: placed once on the morphology, mapped to this
    // tier's compartments; every sweep sees the same presynaptic trains.
    let placed = req.synapses.as_ref().map(|spec| {
        let placed = place(&cell.morphology, spec);
        let comps: Vec<usize> = placed
            .synapses
            .iter()
            .map(|p| match (plan.tier, p.section) {
                (0, _) => 0,
                (_, None) => cable.soma,
                (_, Some(section)) => site_comp(
                    &cable,
                    &Site::Section {
                        section,
                        position: p.position,
                    },
                ),
            })
            .collect();
        notes.extend(placed.notes.iter().cloned());
        (placed, comps)
    });
    let run_one = |job: Job| -> Option<(Sweep, f64)> {
        let (label, amp, stim, delay, dur, total) = job;
        let drive = match (req.synapses.as_ref(), placed.as_ref()) {
            (Some(spec), Some((p, comps))) => {
                Some(SynDrive::build(spec, p, &cell.bio, total, comps))
            }
            _ => None,
        };
        let run = run_sweep(
            cell,
            &cable,
            &plan,
            stim,
            inject,
            &rec_idx,
            total,
            drive.as_ref(),
            cancel,
        )?;
        let mut traces: Vec<Trace> = record
            .iter()
            .zip(run.traces.iter())
            .map(|(s, v)| Trace {
                site: s.label(),
                dt_ms: run.record_dt,
                values: v.clone(),
            })
            .collect();
        if let Some(r) = &run.release {
            traces.push(Trace {
                site: "release (0-1)".into(),
                dt_ms: run.record_dt,
                values: r.clone(),
            });
        }
        let features = features(&run, &record, delay, dur, amp);
        Some((
            Sweep {
                label,
                amplitude_na: amp,
                stimulus_na: Trace {
                    site: "stimulus (nA)".into(),
                    dt_ms: run.record_dt,
                    values: run.stim.clone(),
                },
                traces,
                spikes_ms: run.spikes.clone(),
                features,
            },
            run.steps,
        ))
    };
    let jobs_vec = jobs;
    #[cfg(feature = "parallel")]
    let results: Vec<Option<(Sweep, f64)>> = {
        use rayon::prelude::*;
        jobs_vec.into_par_iter().map(run_one).collect()
    };
    #[cfg(not(feature = "parallel"))]
    let results: Vec<Option<(Sweep, f64)>> = jobs_vec.into_iter().map(run_one).collect();
    let mut sweeps = Vec::new();
    let mut steps = 0.0;
    for r in results {
        let (s, n) = r?;
        steps += n;
        sweeps.push(s);
    }
    let area_um2: f64 = cable.comps.iter().map(|c| c.area_cm2 * 1e8).sum();
    let site_path = cable.comps.get(cable.siz).map_or(0.0, |c| c.path_um);
    let rest = match &cell.kernel {
        Kernel::Izhikevich { params, .. } => izh_resting_state(*params).0,
        Kernel::Graded => GradedParams::from_bio(&cell.bio).map_or(-70.0, |g| g.v_rest),
        Kernel::Lif { .. } => -70.0,
    };
    Some(SimResult {
        cell: CellSummary {
            name: cell.name.clone(),
            topology: cell.topology.class.name().into(),
            topology_confidence: cell.topology.confidence,
            soma_on_path: cell.topology.soma_on_path,
            kernel: match &cell.kernel {
                Kernel::Izhikevich { preset, .. } => format!("izhikevich {preset}"),
                Kernel::Lif { .. } => "lif".into(),
                Kernel::Graded => "graded".into(),
            },
            tier: plan.tier,
            tier_reason: plan.reason.clone(),
            dt_ms: plan.dt,
            compartments: cable.comps.len(),
            siz_compartment: cable.siz,
            siz_path_um: site_path,
            morphology_origin: cell.morphology_origin.clone(),
            membrane_area_um2: area_um2,
            capacitance_nf: cable.comps.iter().map(|c| c.c_nf).sum(),
            passive: (plan.tier > 0).then_some(cell.passive),
            rest_mv: rest,
        },
        sweeps,
        rheobase_na: rheo,
        wall_ms: started.elapsed().as_secs_f64() * 1e3,
        compartment_steps: steps,
        notes,
        synapses: placed.map(|(p, _)| p),
    })
}

/// Sections that can be recorded (dendritic terminals and branch points),
/// as `(section, label)`, for the UI pickers.
pub fn recordable_sections(m: &Morphology, limit: usize) -> Vec<(usize, String)> {
    let mut children = vec![0usize; m.sections.len()];
    for s in &m.sections {
        if let Some(p) = s.parent
            && p < children.len()
        {
            children[p] += 1;
        }
    }
    let mut out: Vec<(usize, String, f64)> = m
        .sections
        .iter()
        .enumerate()
        .filter(|(i, s)| matches!(s.section_type, BASAL | APICAL | AXON) && children[*i] != 1)
        .map(|(i, s)| {
            let pd = m.path_distance(i, 1.0).unwrap_or(0.0);
            (
                i,
                format!(
                    "sec {i} {} ({:.0} µm from soma)",
                    super::morph::section_type_name(s.section_type),
                    pd
                ),
                pd,
            )
        })
        .collect();
    out.sort_by(|a, b| b.2.partial_cmp(&a.2).unwrap_or(std::cmp::Ordering::Equal));
    out.truncate(limit);
    out.into_iter().map(|(i, l, _)| (i, l)).collect()
}
