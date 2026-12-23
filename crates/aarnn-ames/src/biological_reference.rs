// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Biological reference extraction (AMES module `biological-reference`).
//!
//! A [`BiologicalReference`] is the validated, content-hashed description of
//! one AARNN structure that every candidate circuit is measured against:
//! membrane and adaptation parameters, synaptic kinetics, the dendritic
//! compartment layout, every synaptic site with its sign, weight, delay and
//! attenuation, and the behaviour the source declares.
//!
//! Parameters come from the engine's own types and functions, never from a
//! parallel copy: `AarnnBioParams` (serde defaults), `NetworkConfig`
//! defaults and the `apply_aarnn_human_biomimicry_defaults` preset,
//! `IzhikevichParams::from_preset`, and the morphology-aware transport model
//! `aarnn::transmission::compute_delay_and_attenuation`. Every parameter
//! records where it came from (`provenance`), so a reader can tell an AARNN
//! value from a literature default or a procedural assumption.
//!
//! AMES reads network JSON offline. It never touches the `Runner`.

use std::collections::BTreeMap;

use aarnn_rust::aarnn::transmission::{DelayAttenuationSpec, compute_delay_and_attenuation};
use aarnn_rust::config::{
    AarnnBioParams, IzhikevichParams, NetworkConfig, NmdaGateModel,
    apply_aarnn_human_biomimicry_defaults,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{AmesError, Result};
use crate::morphology_extractor::{DendriteClass, MorphologyLayout, MorphologySource};
use crate::util;

pub const REFERENCE_SCHEMA: u32 = 1;
pub const MAX_COMPARTMENTS: usize = 64;
pub const MAX_SYNAPSES: usize = 512;
/// Network JSON larger than this is rejected before parsing.
pub const MAX_NETWORK_BYTES: u64 = 256 * 1024 * 1024;

/// Dendritic membrane time constant used when the source declares none.
/// AARNN spiking cells have no dendritic tau; 20 ms is the textbook passive
/// value (Koch 1999, Biophysics of Computation, ch. 2; Stuart, Spruston and
/// Hausser, Dendrites 3rd ed.). Owner-adjustable.
pub const LITERATURE_DENDRITE_TAU_MS: f64 = 20.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdaptiveThreshold {
    pub enabled: bool,
    pub tau_ms: f64,
    pub increment: f64,
    pub min: f64,
    pub max: f64,
}

/// The AARNN soma: Izhikevich (2003) membrane with AARNN's adaptive
/// threshold offset (subtracted from the input current, as in
/// `neuron_kernels::izh_transition`) and absolute refractoriness.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SomaSpec {
    pub izh_preset: String,
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub v_peak_mv: f64,
    pub refractory_ms: f64,
    pub tonic_current: f64,
    pub adaptive_threshold: AdaptiveThreshold,
}

/// AARNN synaptic filter (`aarnn::dynamics::apply_synaptic_filter`):
/// AMPA/NMDA/GABA traces, NMDA routed by `nmda_ratio` and gated by a
/// sigmoid of the local membrane potential. This is the engine's legacy NMDA
/// form; AMES does not model the Mg2+ block, which is now the engine's
/// default, in this reference yet.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynapseKinetics {
    pub ampa_tau_ms: f64,
    pub nmda_tau_ms: f64,
    pub gaba_tau_ms: f64,
    pub nmda_ratio: f64,
    pub synaptic_gain: f64,
    /// Slope of the NMDA gate sigmoid around -40 mV (0 = no voltage gate).
    pub nmda_voltage_sensitivity: f64,
    /// Neuromodulatory excitability gain (acetylcholine gain when enabled).
    pub excitability_gain: f64,
    /// Scale synaptic currents by the driving force (E - V), normalised so
    /// the current at rest equals the AARNN current. AMES extension for
    /// explicit compartments: without it, current-based input drives passive
    /// dendrites far beyond any reversal potential.
    pub conductance_based: bool,
    /// Reversal potentials (AARNN `graded_e_exc_mv` / `graded_e_inh_mv`).
    pub reversal_exc_mv: f64,
    pub reversal_inh_mv: f64,
}

impl SynapseKinetics {
    /// Excitatory driving-force factor, 1 at rest.
    pub fn df_exc(&self, v: f64, rest: f64) -> f64 {
        if self.conductance_based {
            (self.reversal_exc_mv - v) / (self.reversal_exc_mv - rest)
        } else {
            1.0
        }
    }

    /// Inhibitory driving-force factor, 1 at rest.
    pub fn df_inh(&self, v: f64, rest: f64) -> f64 {
        if self.conductance_based {
            (v - self.reversal_inh_mv) / (rest - self.reversal_inh_mv)
        } else {
            1.0
        }
    }
}

/// AARNN active dendrite (`aarnn::dynamics::apply_active_dendritic_compartment`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveDendrite {
    pub enabled: bool,
    pub ca_tau_ms: f64,
    pub plateau_tau_ms: f64,
    pub ca_influx_gain: f64,
    pub plateau_threshold: f64,
    pub plateau_gain: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Compartment {
    pub id: String,
    pub branch: u32,
    pub class: DendriteClass,
    /// `None`: attached to the soma.
    pub parent: Option<usize>,
    /// 1 = trunk (soma-adjacent).
    pub depth: u32,
    pub tau_m_ms: f64,
    /// Axial coupling to the parent, per ms (membrane capacitance = 1).
    pub coupling_per_ms: f64,
    /// Gain on the dendrite->soma current (trunk only; AARNN forward gain).
    pub forward_gain: f64,
    /// Gain on the soma->dendrite current (trunk only; AARNN bAP gain).
    pub bap_gain: f64,
    pub length_units: f64,
    /// AARNN structure signal `branching_gain` (1 for an unbranched branch).
    pub branching_gain: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
#[serde(rename_all = "kebab-case", tag = "kind", content = "index")]
pub enum Target {
    Soma,
    Compartment(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sign {
    Excitatory,
    Inhibitory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SynapseSite {
    pub id: String,
    /// Presynaptic source label.
    pub source: String,
    pub target: Target,
    pub sign: Sign,
    /// Magnitude (> 0), in AARNN native weight units.
    pub weight: f64,
    /// Axonal + bouton delay from the AARNN transport model (ms).
    pub delay_ms: f64,
    /// Axonal attenuation from the AARNN transport model (0..1].
    pub attenuation: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NeuronSpec {
    pub name: String,
    pub rest_mv: f64,
    pub soma: SomaSpec,
    pub kinetics: SynapseKinetics,
    pub dendrite: ActiveDendrite,
    pub compartments: Vec<Compartment>,
    pub synapses: Vec<SynapseSite>,
}

fn check_range(name: &str, v: f64, lo: f64, hi: f64) -> Result<()> {
    if !(v.is_finite() && v >= lo && v <= hi) {
        return Err(AmesError::invalid(format!(
            "{name} = {v} is outside [{lo}, {hi}]"
        )));
    }
    Ok(())
}

impl NeuronSpec {
    /// Structural and numerical validation. Every model and generator relies
    /// on this having passed.
    pub fn validate(&self) -> Result<()> {
        if self.compartments.len() > MAX_COMPARTMENTS {
            return Err(AmesError::Limit(format!(
                "{} compartments; the limit is {MAX_COMPARTMENTS}",
                self.compartments.len()
            )));
        }
        if self.synapses.len() > MAX_SYNAPSES {
            return Err(AmesError::Limit(format!(
                "{} synapses; the limit is {MAX_SYNAPSES}",
                self.synapses.len()
            )));
        }
        let s = &self.soma;
        check_range("rest_mv", self.rest_mv, -100.0, -40.0)?;
        check_range("izh a", s.a, 1e-4, 1.0)?;
        check_range("izh b", s.b, -1.0, 2.0)?;
        check_range("izh c", s.c, -100.0, -30.0)?;
        check_range("izh d", s.d, -10.0, 50.0)?;
        check_range("v_peak_mv", s.v_peak_mv, 0.0, 60.0)?;
        check_range("refractory_ms", s.refractory_ms, 0.0, 20.0)?;
        check_range("tonic_current", s.tonic_current, -1000.0, 1000.0)?;
        let at = &s.adaptive_threshold;
        check_range("adaptive_threshold.tau_ms", at.tau_ms, 1.0, 1e5)?;
        check_range("adaptive_threshold.increment", at.increment, 0.0, 100.0)?;
        if at.min > at.max || !at.min.is_finite() || !at.max.is_finite() {
            return Err(AmesError::invalid("adaptive threshold min > max"));
        }
        let k = &self.kinetics;
        check_range("ampa_tau_ms", k.ampa_tau_ms, 0.1, 1e4)?;
        check_range("nmda_tau_ms", k.nmda_tau_ms, 0.1, 1e4)?;
        check_range("gaba_tau_ms", k.gaba_tau_ms, 0.1, 1e4)?;
        check_range("nmda_ratio", k.nmda_ratio, 0.0, 1.0)?;
        check_range("synaptic_gain", k.synaptic_gain, 0.0, 1e4)?;
        check_range(
            "nmda_voltage_sensitivity",
            k.nmda_voltage_sensitivity,
            0.0,
            10.0,
        )?;
        check_range("excitability_gain", k.excitability_gain, 0.0, 100.0)?;
        if k.conductance_based {
            check_range(
                "reversal_exc_mv",
                k.reversal_exc_mv,
                self.rest_mv + 5.0,
                100.0,
            )?;
            check_range(
                "reversal_inh_mv",
                k.reversal_inh_mv,
                -150.0,
                self.rest_mv - 1.0,
            )?;
        }
        let d = &self.dendrite;
        check_range("dendrite.ca_tau_ms", d.ca_tau_ms, 0.1, 1e5)?;
        check_range("dendrite.plateau_tau_ms", d.plateau_tau_ms, 0.1, 1e5)?;
        check_range("dendrite.ca_influx_gain", d.ca_influx_gain, 0.0, 100.0)?;
        check_range("dendrite.plateau_threshold", d.plateau_threshold, 0.0, 1e6)?;
        check_range("dendrite.plateau_gain", d.plateau_gain, 0.0, 100.0)?;
        for (i, c) in self.compartments.iter().enumerate() {
            if let Some(p) = c.parent
                && p >= i
            {
                return Err(AmesError::invalid(format!(
                    "compartment {} has parent {p}; parents must precede children",
                    c.id
                )));
            }
            check_range(&format!("{}.tau_m_ms", c.id), c.tau_m_ms, 0.5, 1e4)?;
            check_range(
                &format!("{}.coupling_per_ms", c.id),
                c.coupling_per_ms,
                1e-6,
                50.0,
            )?;
            check_range(&format!("{}.forward_gain", c.id), c.forward_gain, 0.0, 10.0)?;
            check_range(&format!("{}.bap_gain", c.id), c.bap_gain, 0.0, 10.0)?;
            check_range(
                &format!("{}.branching_gain", c.id),
                c.branching_gain,
                1.0,
                3.0,
            )?;
        }
        for syn in &self.synapses {
            if let Target::Compartment(i) = syn.target
                && i >= self.compartments.len()
            {
                return Err(AmesError::invalid(format!(
                    "synapse {} targets missing compartment {i}",
                    syn.id
                )));
            }
            check_range(&format!("{}.weight", syn.id), syn.weight, 0.0, 1e4)?;
            check_range(&format!("{}.delay_ms", syn.id), syn.delay_ms, 0.0, 1000.0)?;
            check_range(
                &format!("{}.attenuation", syn.id),
                syn.attenuation,
                0.0,
                1.0,
            )?;
        }
        Ok(())
    }

    /// Compartments of one branch, soma side first.
    pub fn branch_compartments(&self, branch: u32) -> Vec<usize> {
        self.compartments
            .iter()
            .enumerate()
            .filter(|(_, c)| c.branch == branch)
            .map(|(i, _)| i)
            .collect()
    }

    pub fn branch_ids(&self) -> Vec<u32> {
        let mut b: Vec<u32> = self.compartments.iter().map(|c| c.branch).collect();
        b.sort_unstable();
        b.dedup();
        b
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceInfo {
    /// `built-in-canonical` or `aarnn-network-json`.
    pub kind: String,
    /// SHA-256 of the source file (network JSON) when there is one.
    pub file_sha256: Option<String>,
    pub neuron_id: Option<String>,
    pub type_name: Option<String>,
    pub morphology: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BiologicalReference {
    pub schema: u32,
    /// SHA-256 of the canonical JSON of everything except `id`.
    pub id: String,
    pub name: String,
    pub source: SourceInfo,
    pub spec: NeuronSpec,
    /// Behaviour the source declares; the fidelity evaluator measures it.
    pub expected_behaviour: Vec<String>,
    /// Parameter -> origin (`aarnn-network:<path>`, `aarnn-default`,
    /// `aarnn-preset:<fn>`, `literature:<ref>`, `procedural:<rule>`).
    pub provenance: BTreeMap<String, String>,
    pub limitations: Vec<String>,
}

#[derive(Serialize)]
struct HashView<'a> {
    schema: u32,
    name: &'a str,
    source: &'a SourceInfo,
    spec: &'a NeuronSpec,
    expected_behaviour: &'a [String],
    provenance: &'a BTreeMap<String, String>,
    limitations: &'a [String],
}

impl BiologicalReference {
    fn seal(mut self) -> Result<Self> {
        self.spec.validate()?;
        self.id = util::content_hash(&HashView {
            schema: self.schema,
            name: &self.name,
            source: &self.source,
            spec: &self.spec,
            expected_behaviour: &self.expected_behaviour,
            provenance: &self.provenance,
            limitations: &self.limitations,
        })?;
        Ok(self)
    }

    /// Recompute the content hash and compare (detects edited files).
    pub fn verify(&self) -> Result<()> {
        let again = self.clone().seal()?;
        if again.id != self.id {
            return Err(AmesError::invalid(format!(
                "biological reference {} fails its content hash (recomputed {})",
                self.id, again.id
            )));
        }
        Ok(())
    }

    /// Re-seal after a deliberate edit (e.g. a GNAT-verified reduction).
    pub fn resealed(mut self, name: String, note: String) -> Result<Self> {
        self.name = name;
        self.limitations.push(note);
        self.seal()
    }
}

fn expected_behaviour(spec: &NeuronSpec) -> Vec<String> {
    let mut v = vec![match spec.soma.izh_preset.to_uppercase().as_str() {
        "RS" => "regular spiking with spike-frequency adaptation (Izhikevich RS)".to_string(),
        "FS" => "fast spiking, little adaptation (Izhikevich FS)".to_string(),
        "IB" => "intrinsically bursting then tonic (Izhikevich IB)".to_string(),
        "CH" => "chattering bursts (Izhikevich CH)".to_string(),
        "LTS" => "low-threshold spiking with adaptation (Izhikevich LTS)".to_string(),
        p => format!("Izhikevich preset {p}"),
    }];
    if spec.soma.adaptive_threshold.enabled {
        v.push("activity-dependent threshold adaptation (AARNN adaptive threshold)".into());
    }
    if spec.dendrite.enabled {
        v.push("dendritic calcium plateau gain (AARNN active dendrite kernel)".into());
    }
    if spec.kinetics.nmda_voltage_sensitivity > 0.0 && spec.kinetics.nmda_ratio > 0.0 {
        v.push("voltage-gated NMDA drive: supralinear integration of clustered input".into());
    }
    if !spec.compartments.is_empty() {
        v.push("distance-dependent dendritic attenuation and filtering".into());
    }
    v
}

fn izh(bio: &AarnnBioParams) -> IzhikevichParams {
    IzhikevichParams::from_preset(&bio.izh_preset, 1.0)
}

/// Izhikevich resting potential (stable root of the nullcline intersection,
/// as `neuron_kernels::izh_resting_state`).
pub fn izh_rest(b: f64, c: f64) -> f64 {
    let k = 5.0 - b;
    let disc = k * k - 4.0 * 0.04 * 140.0;
    if disc < 0.0 || !disc.is_finite() {
        return c;
    }
    (-k - disc.sqrt()) / (2.0 * 0.04)
}

fn soma_from_bio(bio: &AarnnBioParams) -> SomaSpec {
    let p = izh(bio);
    SomaSpec {
        izh_preset: bio.izh_preset.clone(),
        a: p.recovery_time_constant_a,
        b: p.recovery_sensitivity_b,
        c: p.membrane_reset_potential_c,
        d: p.recovery_increment_d,
        v_peak_mv: p.v_th,
        refractory_ms: bio.izh_refractory_ms.max(0.0),
        tonic_current: bio.tonic_current,
        adaptive_threshold: AdaptiveThreshold {
            enabled: bio.adaptive_threshold_enabled,
            tau_ms: bio.adaptive_threshold_tau_ms.max(1.0),
            increment: bio.adaptive_threshold_increment.max(0.0),
            min: bio.adaptive_threshold_min,
            max: bio.adaptive_threshold_max,
        },
    }
}

fn kinetics_from(bio: &AarnnBioParams, net: &NetworkConfig) -> SynapseKinetics {
    SynapseKinetics {
        ampa_tau_ms: bio.ampa_tau_ms,
        nmda_tau_ms: bio.nmda_tau_ms,
        gaba_tau_ms: bio.gaba_tau_ms,
        nmda_ratio: bio.nmda_ratio.clamp(0.0, 1.0),
        synaptic_gain: bio.synaptic_gain,
        // The legacy slope; an ungated network has none. A network on the
        // Mg2+ block keeps its legacy slope here as the nearest form AMES
        // models (the block itself is not represented yet).
        nmda_voltage_sensitivity: match net.aarnn_nmda_gate_model {
            NmdaGateModel::Ungated => 0.0,
            NmdaGateModel::MgBlock | NmdaGateModel::LegacyInputSigmoid => {
                f64::from(net.aarnn_nmda_voltage_sensitivity).max(0.0)
            }
        },
        excitability_gain: if bio.neuromodulation_enabled {
            bio.acetylcholine_gain.max(0.0)
        } else {
            1.0
        },
        conductance_based: true,
        reversal_exc_mv: bio.graded_e_exc_mv,
        reversal_inh_mv: bio.graded_e_inh_mv,
    }
}

fn dendrite_from(bio: &AarnnBioParams) -> ActiveDendrite {
    ActiveDendrite {
        enabled: bio.dendritic_active_enabled,
        ca_tau_ms: bio.dendritic_ca_tau_ms.max(1.0),
        plateau_tau_ms: bio.dendritic_plateau_tau_ms.max(1.0),
        ca_influx_gain: bio.dendritic_ca_influx_gain.max(0.0),
        plateau_threshold: bio.dendritic_plateau_threshold.max(0.0),
        plateau_gain: bio.dendritic_plateau_gain.max(0.0),
    }
}

/// Build compartments from a layout. Coupling is set so that one
/// compartment passes `exp(-k L)` of its voltage towards a clamped parent
/// (k = `aarnn_distance_attenuation_per_unit`, L = compartment length),
/// i.e. `g_c = g_L A / (1 - A)`, with A clamped to [0.3, 0.95].
fn compartments_from(
    layout: &MorphologyLayout,
    net: &NetworkConfig,
    tau_m_ms: f64,
    prov: &mut BTreeMap<String, String>,
) -> Vec<Compartment> {
    let k_att = f64::from(net.aarnn_distance_attenuation_per_unit).max(0.0);
    let mut out = Vec::new();
    for (bi, br) in layout.branches.iter().enumerate() {
        let (fwd, bap) = match br.class {
            DendriteClass::Basal => (
                f64::from(net.aarnn_basal_forward_gain),
                f64::from(net.aarnn_basal_bap_gain),
            ),
            DendriteClass::Apical => (
                f64::from(net.aarnn_apical_forward_gain),
                f64::from(net.aarnn_apical_bap_gain),
            ),
        };
        let a = (-k_att * br.compartment_length_units)
            .exp()
            .clamp(0.3, 0.95);
        let g_l = 1.0 / tau_m_ms;
        let g_c = g_l * a / (1.0 - a);
        let mut parent = None;
        for depth in 1..=br.compartments {
            let idx = out.len();
            out.push(Compartment {
                id: format!(
                    "{}{}c{}",
                    match br.class {
                        DendriteClass::Basal => "basal",
                        DendriteClass::Apical => "apical",
                    },
                    bi,
                    depth
                ),
                branch: bi as u32,
                class: br.class,
                parent,
                depth,
                tau_m_ms,
                coupling_per_ms: g_c,
                forward_gain: if depth == 1 {
                    fwd.clamp(0.0, 10.0)
                } else {
                    1.0
                },
                bap_gain: if depth == 1 {
                    bap.clamp(0.0, 10.0)
                } else {
                    1.0
                },
                length_units: br.compartment_length_units,
                branching_gain: 1.0,
            });
            parent = Some(idx);
        }
    }
    prov.insert(
        "compartment.coupling_per_ms".into(),
        format!(
            "derived: g_c = g_L*A/(1-A), A = exp(-{k_att} * L) clamped to [0.3, 0.95] (aarnn_distance_attenuation_per_unit)"
        ),
    );
    prov.insert(
        "compartment.forward_gain/bap_gain".into(),
        "aarnn-network: aarnn_{basal,apical}_{forward,bap}_gain on the trunk junction".into(),
    );
    prov.insert(
        "compartment.branching_gain".into(),
        "procedural: 1.0 (unbranched branches; AARNN branch factor floor)".into(),
    );
    out
}

/// Delay and attenuation of one afferent through the engine's own transport
/// model (axon + bouton only: the dendritic part is simulated by the cable).
fn transport(net: &NetworkConfig, axon_length: f64, synapse_index: usize) -> (f64, f64) {
    let dt = 0.05;
    let v_ax = if net.axon_velocity > 0.0 {
        f64::from(net.axon_velocity)
    } else {
        f64::from(net.aarnn_velocity).max(1e-3)
    };
    let r = compute_delay_and_attenuation(DelayAttenuationSpec {
        depth: 1,
        dt_ms: dt,
        time_seed: 0,
        synapse_index,
        axon_steps: ((axon_length / v_ax) / dt).round().max(0.0) as usize,
        dendrite_steps: 0,
        bouton_latency_steps: (f64::from(net.bouton_latency_ms).max(0.0) / dt).round() as usize,
        jitter_ms: 0.0,
        attenuation_per_unit: f64::from(net.aarnn_distance_attenuation_per_unit),
        axon_length,
        dendrite_length: 0.0,
        path_length_scale: 10.0,
        dendritic_profile: None,
        myelination: None,
        fatigue: None,
    });
    (r.steps as f64 * dt, r.attenuation)
}

/// Options for the built-in canonical structure of the first experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalOptions {
    pub basal_branches: u32,
    pub apical_branches: u32,
    pub compartments_per_branch: u32,
    pub exc_per_compartment: u32,
    pub inh_per_branch: u32,
    pub inh_on_soma: u32,
    pub exc_weight: f64,
    pub inh_weight: f64,
}

impl Default for CanonicalOptions {
    fn default() -> Self {
        Self {
            basal_branches: 2,
            apical_branches: 2,
            compartments_per_branch: 3,
            exc_per_compartment: 2,
            inh_per_branch: 1,
            inh_on_soma: 2,
            exc_weight: 24.0,
            inh_weight: 14.0,
        }
    }
}

/// The first-experiment structure (spec section 8): one AARNN neuron with
/// several dendritic branches, excitatory and inhibitory inputs, propagation
/// delays and adaptation. Parameters are the engine's human-biomimicry
/// preset; the branch layout and synapse placement are procedural.
pub fn canonical(opts: &CanonicalOptions) -> Result<BiologicalReference> {
    let mut net = NetworkConfig::default();
    apply_aarnn_human_biomimicry_defaults(&mut net);
    let bio = net.aarnn_bio.clone();
    let mut prov = BTreeMap::new();
    let preset = "aarnn-preset:apply_aarnn_human_biomimicry_defaults";
    for k in [
        "soma.izh",
        "soma.adaptive_threshold",
        "soma.refractory_ms",
        "kinetics",
        "dendrite.active",
        "nmda_voltage_sensitivity",
        "distance_attenuation_per_unit",
        "axon_velocity/bouton_latency_ms",
    ] {
        prov.insert(k.into(), preset.into());
    }
    prov.insert(
        "compartment.tau_m_ms".into(),
        format!(
            "literature: {LITERATURE_DENDRITE_TAU_MS} ms passive dendritic membrane (Koch 1999)"
        ),
    );
    prov.insert(
        "kinetics.reversal_mv".into(),
        "aarnn: graded_e_exc_mv / graded_e_inh_mv; driving force is an AMES extension (normalised to the AARNN current at rest)".into(),
    );
    let layout = crate::morphology_extractor::ProceduralLayout {
        basal_branches: opts.basal_branches,
        apical_branches: opts.apical_branches,
        compartments_per_branch: opts.compartments_per_branch,
        basal_trunk_scale: f64::from(net.aarnn_basal_trunk_scale),
        apical_trunk_scale: f64::from(net.aarnn_apical_trunk_scale),
    }
    .layout()?;
    let compartments = compartments_from(&layout, &net, LITERATURE_DENDRITE_TAU_MS, &mut prov);
    let mut synapses = Vec::new();
    let mut rng = fastrand::Rng::with_seed(0xA3E5);
    let mut push = |target: Target, sign: Sign, weight: f64, synapses: &mut Vec<SynapseSite>| {
        let i = synapses.len();
        // Procedural axon length 2..60 AARNN units (0.1..3 ms at 20 units/ms).
        let axon_length = 2.0 + 58.0 * rng.f64();
        let (delay_ms, attenuation) = transport(&net, axon_length, i);
        synapses.push(SynapseSite {
            id: format!(
                "{}{}",
                match sign {
                    Sign::Excitatory => "e",
                    Sign::Inhibitory => "i",
                },
                i
            ),
            source: format!("afferent{i}"),
            target,
            sign,
            weight,
            delay_ms,
            attenuation,
        });
    };
    for (ci, c) in compartments.iter().enumerate() {
        for _ in 0..opts.exc_per_compartment {
            push(
                Target::Compartment(ci),
                Sign::Excitatory,
                opts.exc_weight,
                &mut synapses,
            );
        }
        if c.depth == 1 {
            for _ in 0..opts.inh_per_branch {
                push(
                    Target::Compartment(ci),
                    Sign::Inhibitory,
                    opts.inh_weight,
                    &mut synapses,
                );
            }
        }
    }
    for _ in 0..opts.inh_on_soma {
        push(
            Target::Soma,
            Sign::Inhibitory,
            opts.inh_weight,
            &mut synapses,
        );
    }
    prov.insert(
        "synapse.placement".into(),
        "procedural: E on every compartment, I on trunks and soma (perisomatic)".into(),
    );
    prov.insert(
        "synapse.delay_ms/attenuation".into(),
        "aarnn transport model (compute_delay_and_attenuation) with procedural axon lengths 2..60 units".into(),
    );
    prov.insert(
        "synapse.weight".into(),
        "procedural: chosen so training drive gives 5-30 Hz somatic firing".into(),
    );
    let soma = soma_from_bio(&bio);
    let rest = izh_rest(soma.b, soma.c);
    let spec = NeuronSpec {
        name: "canonical-multibranch".into(),
        rest_mv: rest,
        soma,
        kinetics: kinetics_from(&bio, &net),
        dendrite: dendrite_from(&bio),
        compartments,
        synapses,
    };
    BiologicalReference {
        schema: REFERENCE_SCHEMA,
        id: String::new(),
        name: "canonical-multibranch".into(),
        source: SourceInfo {
            kind: "built-in-canonical".into(),
            file_sha256: None,
            neuron_id: None,
            type_name: None,
            morphology: layout.source.clone(),
        },
        expected_behaviour: expected_behaviour(&spec),
        spec,
        provenance: prov,
        limitations: vec![
            "dendritic layout and synapse placement are procedural (no measured morphology)".into(),
            "short-term plasticity, homeostasis, neuromodulator dynamics and long-term plasticity are outside the phase-1 reference (static synapses)".into(),
        ],
    }
    .seal()
}

/// Which neuron of a network to extract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NeuronSelector {
    /// The first hidden neuron.
    FirstHidden,
    /// Hidden neuron by connectome label or `hidden:<index>` (explorer naming).
    Id(String),
}

/// Matrix reader shared with the connectome explorer (same format rules).
fn mat(v: &Value, key: &str) -> Result<(usize, usize, Vec<f64>)> {
    aarnn_explorer::model::mat(v, key).map_err(|e| AmesError::invalid(format!("{key}: {e}")))
}

fn position(node: &Value) -> Option<[f64; 3]> {
    Some([
        node["x"].as_f64()?,
        node["y"].as_f64()?,
        node["z"].as_f64()?,
    ])
}

/// Overlay the network's declared fields onto the engine defaults. Unknown
/// or malformed fields keep the engine default (recorded as a limitation).
fn network_config(v: &Value, limitations: &mut Vec<String>) -> NetworkConfig {
    match serde_json::from_value::<NetworkConfig>(v["net"].clone()) {
        Ok(n) => n,
        Err(e) => {
            limitations.push(format!(
                "`net` did not parse as NetworkConfig ({e}); engine defaults used for net-level fields"
            ));
            NetworkConfig::default()
        }
    }
}

/// Extract the biological reference of one hidden neuron from an AARNN
/// network JSON / snapshot (the format `aarnn-explorer` reads).
pub fn from_network_json(
    raw: &[u8],
    selector: &NeuronSelector,
    morphology: &dyn MorphologySource,
) -> Result<BiologicalReference> {
    if raw.len() as u64 > MAX_NETWORK_BYTES {
        return Err(AmesError::Limit(format!(
            "network JSON is {} bytes; the limit is {MAX_NETWORK_BYTES}",
            raw.len()
        )));
    }
    let file_sha = util::sha256_hex(raw);
    let v: Value = serde_json::from_slice(raw).map_err(|e| AmesError::json("network JSON", e))?;
    if !v["net"].is_object() || !v["topo"].is_object() {
        return Err(AmesError::invalid(
            "not an AARNN network snapshot: missing `net` or `topo`",
        ));
    }
    let mut limitations = Vec::new();
    let net = network_config(&v, &mut limitations);
    let cells = v["topo"]["layers"][0]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if cells.is_empty() {
        return Err(AmesError::invalid(
            "network has no hidden neurons in layer 0",
        ));
    }
    let labels = v["connectome_labels"]["hidden_nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let label = |j: usize| -> String {
        labels
            .get(j)
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("hidden:{j}"))
    };
    let j = match selector {
        NeuronSelector::FirstHidden => 0,
        NeuronSelector::Id(id) => (0..cells.len())
            .find(|&j| &label(j) == id)
            .ok_or_else(|| AmesError::invalid(format!("no hidden neuron `{id}`")))?,
    };
    let node = &cells[j];
    let type_name = node["type_name"].as_str().unwrap_or("").to_string();
    let mut prov = BTreeMap::new();
    let bio_value = v["net"]["neuron_types"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"].as_str() == Some(&type_name)))
        .map(|t| t["bio_params"].clone());
    let bio: AarnnBioParams = match bio_value {
        Some(b) => {
            prov.insert(
                "bio".into(),
                format!("aarnn-network: net.neuron_types[{type_name}].bio_params"),
            );
            serde_json::from_value(b).map_err(|e| AmesError::json("neuron type bio_params", e))?
        }
        None => {
            prov.insert(
                "bio".into(),
                "aarnn-network: net.aarnn_bio (serde defaults for missing fields)".into(),
            );
            net.aarnn_bio.clone()
        }
    };
    if bio.graded_enabled {
        return Err(AmesError::unsupported(
            "biological-reference",
            format!(
                "neuron `{}` is a graded (non-spiking) cell; phase 1 models spiking Izhikevich somata only",
                label(j)
            ),
        ));
    }
    let layout = morphology.layout()?;
    prov.insert(
        "compartment.tau_m_ms".into(),
        format!(
            "literature: {LITERATURE_DENDRITE_TAU_MS} ms passive dendritic membrane (Koch 1999)"
        ),
    );
    prov.insert(
        "kinetics.reversal_mv".into(),
        "aarnn: graded_e_exc_mv / graded_e_inh_mv; driving force is an AMES extension (normalised to the AARNN current at rest)".into(),
    );
    let compartments = compartments_from(&layout, &net, LITERATURE_DENDRITE_TAU_MS, &mut prov);
    let (h_in, s, w_in) = mat(&v, "w_in")?;
    let (h_r, h_c, w_rec) = mat(&v, "w_hh_rec")?;
    let h = cells.len();
    let sens_nodes = v["topo"]["sensory_nodes"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let post_pos = position(node);
    let mut afferents: Vec<(String, f64, Option<[f64; 3]>)> = Vec::new();
    if h_in == h && w_in.len() >= h * s {
        for i in 0..s {
            let w = w_in[j * s + i];
            if w != 0.0 && w.is_finite() {
                afferents.push((format!("s{i}"), w, sens_nodes.get(i).and_then(position)));
            }
        }
    }
    if h_r == h && h_c == h && w_rec.len() >= h * h {
        for pre in 0..h {
            let w = w_rec[j * h + pre];
            if w != 0.0 && w.is_finite() && pre != j {
                afferents.push((label(pre), w, cells.get(pre).and_then(position)));
            }
        }
    }
    if afferents.is_empty() {
        return Err(AmesError::invalid(format!(
            "neuron `{}` has no chemical afferents in w_in / w_hh_rec",
            label(j)
        )));
    }
    if afferents.len() > MAX_SYNAPSES {
        afferents.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()).then(a.0.cmp(&b.0)));
        limitations.push(format!(
            "{} afferents; the {MAX_SYNAPSES} strongest kept",
            afferents.len()
        ));
        afferents.truncate(MAX_SYNAPSES);
    }
    let n_comp = compartments.len();
    let trunks: Vec<usize> = (0..n_comp)
        .filter(|&i| compartments[i].depth == 1)
        .collect();
    let mut synapses = Vec::new();
    let mut missing_pos = 0usize;
    for (k, (src, w, pre_pos)) in afferents.iter().enumerate() {
        let axon_length = match (pre_pos, post_pos) {
            (Some(a), Some(b)) => {
                ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
            }
            _ => {
                missing_pos += 1;
                0.0
            }
        };
        let (delay_ms, attenuation) = transport(&net, axon_length, k);
        let sign = if *w > 0.0 {
            Sign::Excitatory
        } else {
            Sign::Inhibitory
        };
        let h = util::mix(0xD15C, util::tag(src));
        let target = if n_comp == 0 {
            Target::Soma
        } else {
            match sign {
                Sign::Excitatory => Target::Compartment((h % n_comp as u64) as usize),
                Sign::Inhibitory => {
                    if h.is_multiple_of(3) || trunks.is_empty() {
                        Target::Soma
                    } else {
                        Target::Compartment(trunks[(h / 3 % trunks.len() as u64) as usize])
                    }
                }
            }
        };
        synapses.push(SynapseSite {
            id: format!("{src}->{}", label(j)),
            source: src.clone(),
            target,
            sign,
            weight: w.abs(),
            delay_ms,
            attenuation,
        });
    }
    if missing_pos > 0 {
        limitations.push(format!(
            "{missing_pos} afferents lack positions: axonal delay = bouton latency only"
        ));
    }
    prov.insert(
        "synapse.placement".into(),
        "procedural: E hashed onto compartments, I onto soma or trunks (perisomatic)".into(),
    );
    prov.insert(
        "synapse.delay_ms/attenuation".into(),
        "aarnn transport model over pre/post topo positions".into(),
    );
    prov.insert(
        "synapse.weight".into(),
        "aarnn-network: |w_in| / |w_hh_rec| (sign gives E/I)".into(),
    );
    limitations.push(
        "gap junctions, short-term plasticity, homeostasis and neuromodulator dynamics are not modelled in phase 1".into(),
    );
    let soma = soma_from_bio(&bio);
    let rest = izh_rest(soma.b, soma.c);
    let spec = NeuronSpec {
        name: label(j),
        rest_mv: rest,
        soma,
        kinetics: kinetics_from(&bio, &net),
        dendrite: dendrite_from(&bio),
        compartments,
        synapses,
    };
    BiologicalReference {
        schema: REFERENCE_SCHEMA,
        id: String::new(),
        name: format!("{}:{}", label(j), type_name),
        source: SourceInfo {
            kind: "aarnn-network-json".into(),
            file_sha256: Some(file_sha),
            neuron_id: Some(label(j)),
            type_name: Some(type_name),
            morphology: layout.source.clone(),
        },
        expected_behaviour: expected_behaviour(&spec),
        spec,
        provenance: prov,
        limitations,
    }
    .seal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::morphology_extractor::ProceduralLayout;

    #[test]
    fn canonical_reference_is_valid_and_hashed() {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        assert_eq!(r.spec.compartments.len(), 12);
        assert!(r.spec.synapses.len() >= 24);
        assert_eq!(r.id.len(), 64);
        r.verify().unwrap();
        // Deterministic.
        let r2 = canonical(&CanonicalOptions::default()).unwrap();
        assert_eq!(r.id, r2.id);
        // RS preset from the engine.
        assert_eq!(r.spec.soma.a, 0.02);
        assert!((r.spec.rest_mv + 70.0).abs() < 1e-9);
        assert!(r.spec.synapses.iter().all(|s| s.delay_ms >= 0.5));
    }

    #[test]
    fn tampered_reference_fails_verification() {
        let mut r = canonical(&CanonicalOptions::default()).unwrap();
        r.spec.soma.d = 2.0;
        assert!(r.verify().is_err());
    }

    fn tiny_network() -> Vec<u8> {
        let m = |r: usize, c: usize, d: Vec<f64>| serde_json::json!({"rows":r,"cols":c,"data":d});
        serde_json::to_vec(&serde_json::json!({
            "net": {"aarnn_bio": {"izh_preset": "RS"}, "aarnn_nmda_voltage_sensitivity": 0.04},
            "topo": {
                "layers": [[{"x":0.0,"y":0.0,"z":0.0,"type_name":""},{"x":5.0,"y":0.0,"z":0.0,"type_name":""}]],
                "sensory_nodes": [{"x":10.0,"y":0.0,"z":0.0}],
                "output_nodes": []
            },
            "w_in": m(2, 1, vec![0.8, 0.0]),
            "w_hh_rec": m(2, 2, vec![0.0, -0.5, 0.3, 0.0]),
            "w_out": m(0, 2, vec![]),
            "w_gap": m(0, 0, vec![]),
        }))
        .unwrap()
    }

    #[test]
    fn extracts_from_network_json() {
        let layout = ProceduralLayout {
            basal_branches: 1,
            apical_branches: 1,
            compartments_per_branch: 2,
            basal_trunk_scale: 0.75,
            apical_trunk_scale: 1.35,
        };
        let r = from_network_json(&tiny_network(), &NeuronSelector::FirstHidden, &layout).unwrap();
        assert_eq!(r.spec.synapses.len(), 2);
        assert_eq!(r.source.kind, "aarnn-network-json");
        let inh = r
            .spec
            .synapses
            .iter()
            .find(|s| s.sign == Sign::Inhibitory)
            .unwrap();
        assert_eq!(inh.weight, 0.5);
        assert!((r.spec.kinetics.nmda_voltage_sensitivity - 0.04).abs() < 1e-6);
    }

    #[test]
    fn bad_network_json_is_a_typed_error() {
        let layout = ProceduralLayout {
            basal_branches: 1,
            apical_branches: 0,
            compartments_per_branch: 1,
            basal_trunk_scale: 1.0,
            apical_trunk_scale: 1.0,
        };
        assert!(from_network_json(b"{not json", &NeuronSelector::FirstHidden, &layout).is_err());
        assert!(from_network_json(b"{}", &NeuronSelector::FirstHidden, &layout).is_err());
        assert!(
            from_network_json(&tiny_network(), &NeuronSelector::Id("nope".into()), &layout)
                .is_err()
        );
    }
}
