// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Global configuration types for the simulator, UI Runner, and optional AARNN/morphology features.
//!
//! This module defines parameter structs used across both batch (matrix‑based) and
//! interactive (Runner/UI) modes. All values are expressed in SI‑like units unless
//! noted, with time in milliseconds and positions/lengths in normalized scene units
//! (roughly in the range [−1, +1]).
//!
//! Notes
//! - When the `growth3d` feature is enabled, some fields gate dynamic topology
//!   growth of hidden layers (spawn, cooldowns, proximity caps, etc.).
//! - When the `morpho` feature is enabled in combination with `growth3d`, the
//!   AARNN path can use per‑segment conduction (axon + bouton + dendrite) with
//!   distances measured from the morphology snapshot.
//! - Batch/CLI mode ignores morphology data and uses the classic matrix path.
// (Removed unused clap::ValueEnum import to silence warning)
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use crate::deployment::DeploymentConfig;
use crate::spike_io::profiles::{NetworkIoProfileSelector, SpikeIoConfig};

/// Startup policy for optional FPAA offload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FpaaStartupMode {
    Auto,
    Disabled,
    Required,
}

impl Default for FpaaStartupMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Preferred host transport when probing for an attached FPAA.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FpaaTransportPreference {
    Auto,
    PiHat,
    Usb,
}

impl Default for FpaaTransportPreference {
    fn default() -> Self {
        Self::Auto
    }
}

/// Requested backend for one AARNN kernel family.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FpaaKernelRoute {
    Software,
    Fpaa,
}

impl Default for FpaaKernelRoute {
    fn default() -> Self {
        Self::Software
    }
}

/// Per-kernel backend routing preferences for the AARNN path.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FpaaRoutingConfig {
    pub synaptic_filter: FpaaKernelRoute,
    pub short_term_plasticity: FpaaKernelRoute,
    pub adaptive_threshold_homeostasis: FpaaKernelRoute,
    pub active_dendrite: FpaaKernelRoute,
    pub gap_junction_field: FpaaKernelRoute,
    pub morphology_transmission: FpaaKernelRoute,
    pub triplet_scaling_dale_hybrid: FpaaKernelRoute,
}

impl Default for FpaaRoutingConfig {
    fn default() -> Self {
        Self {
            synaptic_filter: FpaaKernelRoute::Software,
            short_term_plasticity: FpaaKernelRoute::Software,
            adaptive_threshold_homeostasis: FpaaKernelRoute::Software,
            active_dendrite: FpaaKernelRoute::Software,
            gap_junction_field: FpaaKernelRoute::Software,
            morphology_transmission: FpaaKernelRoute::Software,
            triplet_scaling_dale_hybrid: FpaaKernelRoute::Software,
        }
    }
}

/// Host-side FPAA detection, verification, and routing settings.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FpaaConfig {
    /// Auto-detect, disable, or require a hardware FPAA at startup.
    pub startup_mode: FpaaStartupMode,
    /// Probe order for supported host transports.
    pub transport_preference: FpaaTransportPreference,
    /// Run host-side sample tests when an FPAA is detected.
    pub run_self_test_on_startup: bool,
    /// Root directory containing generated Okika manifests and configuration images.
    pub manifest_root: String,
    /// Runtime state file written after a successful hardware programming step.
    pub runtime_state_path: String,
    /// Preferred SPI device for Pi.HAT mode.
    pub spi_device: String,
    /// Optional USB device or product-name hint for serial-style USB adapters.
    pub usb_device_hint: String,
    /// Per-kernel routing requests.
    pub routing: FpaaRoutingConfig,
}

impl Default for FpaaConfig {
    fn default() -> Self {
        Self {
            startup_mode: FpaaStartupMode::Auto,
            transport_preference: FpaaTransportPreference::Auto,
            run_self_test_on_startup: true,
            manifest_root: "fpaa/okika".to_string(),
            runtime_state_path: "fpaa/runtime_state.json".to_string(),
            spi_device: "/dev/spidev0.0".to_string(),
            usb_device_hint: String::new(),
            routing: FpaaRoutingConfig::default(),
        }
    }
}

/// Species/organism biomimicry profile used to seed AARNN defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AarnnBiomimicryProfile {
    Human,
    Celegans,
    Drosophila,
    Hexapod,
    ZebraFish,
}

impl AarnnBiomimicryProfile {
    /// Whether the taxon's axons carry compact myelin. Vertebrates do:
    /// oligodendrocytes (CNS) and Schwann cells (PNS) wrap internodes
    /// between nodes of Ranvier. Invertebrates (Drosophila, C. elegans, the
    /// insect-like hexapod) have no compact myelin: their axons conduct
    /// without it, so their myelin stays 0 and never grows.
    pub fn has_compact_myelin(self) -> bool {
        matches!(self, Self::Human | Self::ZebraFish)
    }

    /// Best-effort parser from metadata hints (dataset names, species tags, file paths).
    pub fn from_hint(raw: &str) -> Option<Self> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        let normalized: String = lower
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { ' ' })
            .collect();
        let squashed: String = normalized
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();

        if squashed.contains("celegans")
            || squashed.contains("nematode")
            || squashed.contains("roundworm")
            || squashed.contains("cworm")
        {
            return Some(Self::Celegans);
        }

        if squashed.contains("drosophila")
            || squashed.contains("fruitfly")
            || squashed.contains("melanogaster")
            || squashed.contains("fafb")
            || squashed.contains("banc")
        {
            return Some(Self::Drosophila);
        }

        if squashed.contains("hexapod")
            || squashed.contains("freenove")
            || squashed.contains("sixleg")
            || squashed.contains("6leg")
        {
            return Some(Self::Hexapod);
        }

        if squashed.contains("zebrafish")
            || squashed.contains("danio")
            || squashed.contains("daniorerio")
            || squashed.contains("seunglab")
        {
            return Some(Self::ZebraFish);
        }

        if squashed.contains("human")
            || squashed.contains("homosapiens")
            || squashed.contains("nao")
        {
            return Some(Self::Human);
        }

        None
    }
}

/// Stage policy source for developmental workflow alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevelopmentStageMode {
    /// Infer stage from elapsed simulation time and per-profile stage boundaries.
    Auto,
    /// Hold an explicit fixed stage configured in `development_stage`.
    Manual,
}

impl Default for DevelopmentStageMode {
    fn default() -> Self {
        Self::Auto
    }
}

/// Developmental stage aligned with `GROWTH.md` sections 9-13.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DevelopmentStage {
    /// Section 9: axon growth and pathfinding.
    AxonPathfinding,
    /// Section 10: dendritic arborisation and spine formation.
    DendriticArborization,
    /// Section 11: synaptogenesis and early over-connection.
    Synaptogenesis,
    /// Section 12: refinement, pruning, and activity-dependent stabilization.
    RefinementPruning,
    /// Section 13: myelination and timing/efficiency stabilization.
    MyelinationStabilization,
}

impl Default for DevelopmentStage {
    fn default() -> Self {
        Self::AxonPathfinding
    }
}

/// Parameters for a Leaky Integrate-and-Fire (LIF) neuron model.
///
/// The LIF model is a standard simplified model of a biological neuron. It integrates
/// incoming current into a membrane potential, which decays over time towards a reset
/// value. If the potential exceeds a threshold, the neuron fires a spike and enters
/// a refractory period.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LIFParams {
    /// Membrane time constant τ_m (ms). Determines how fast the membrane potential
    /// decays back to the reset potential. A larger τ_m means slower decay.
    pub tau_m: f64,
    /// Reset potential (V_reset). The value to which the membrane potential is set
    /// immediately after a spike occurs.
    pub v_reset: f64,
    /// Firing threshold (V_th). If the membrane potential (V_m) crosses this value,
    /// the neuron generates an action potential (spike).
    pub v_th: f64,
    /// Refractory period duration (in simulation steps). After firing, the neuron
    /// is "paralyzed" and cannot fire again until this period has elapsed.
    pub refractory: usize,
    /// Simulation time step Δt (ms). This is the fundamental unit of time for the
    /// Euler integration of the membrane potential and other time-dependent variables.
    pub dt: f64,
}

impl Default for LIFParams {
    /// Returns default parameters for a typical LIF neuron.
    ///
    /// * `tau_m`: 20.0 ms
    /// * `v_reset`: 0.0
    /// * `v_th`: 1.0
    /// * `refractory`: 5 steps
    /// * `dt`: 1.0 ms
    fn default() -> Self {
        Self {
            tau_m: 20.0,
            v_reset: 0.0,
            v_th: 1.0,
            refractory: 5,
            dt: 1.0,
        }
    }
}

/// Parameters for the Izhikevich neuron model.
///
/// The Izhikevich model is more computationally efficient than Hodgkin-Huxley but
/// more biologically plausible than LIF. It can reproduce many firing patterns
/// seen in cortical neurons (e.g., regular spiking, bursting, chattering).
///
/// Ref: Izhikevich, E. M. (2003). Simple model of spiking neurons.
/// IEEE Transactions on Neural Networks, 14(6), 1569-1572.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct IzhikevichParams {
    /// Time scale of the recovery variable 'u' (parameter 'a').
    /// Smaller values result in slower recovery.
    pub recovery_time_constant_a: f64,
    /// Sensitivity of 'u' to the subthreshold fluctuations of membrane potential 'v' (parameter 'b').
    pub recovery_sensitivity_b: f64,
    /// After-spike reset value of membrane potential 'v' (parameter 'c').
    pub membrane_reset_potential_c: f64,
    /// After-spike reset increment of recovery variable 'u' (parameter 'd').
    pub recovery_increment_d: f64,
    /// Firing threshold (V_th). Typically 30 mV in the original model.
    pub v_th: f64,
    /// Simulation time step Δt (ms).
    pub dt: f64,
    /// Inhibitory reversal potential (mV); see
    /// `AarnnBioParams::inhibitory_reversal_mv`. None = current-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inh_reversal_mv: Option<f64>,
    /// Excitatory reversal potential (mV) for separate synaptic integration;
    /// see `AarnnBioParams::excitatory_reversal_mv`. None = 0 mV there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exc_reversal_mv: Option<f64>,
    /// How an inhibitory weight becomes a conductance under separate
    /// integration; see `AarnnBioParams::inhibitory_weight_reference`.
    #[serde(default, skip_serializing_if = "InhibitoryWeightReference::is_default")]
    pub inh_weight_reference: InhibitoryWeightReference,
    /// Shift (mV) of the intrinsic voltage frame: the quadratic, the
    /// recovery coupling, the reset `c` and the peak `v_th` act on
    /// `v - v_shift_mv`, while the synaptic reversals stay absolute. 0 (the
    /// default) is the preset's frame, unchanged. Set from
    /// `AarnnBioParams::izh_rest_mv` by `aarnn::dynamics::izh_params_for`.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub v_shift_mv: f64,
    /// The shifted cell's resting potential (mV), which is also its synaptic
    /// reference potential; `None` with no shift.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_mv: Option<f64>,
}

fn is_zero_f64(x: &f64) -> bool {
    *x == 0.0
}

/// How an inhibitory synaptic weight is turned into a conductance under
/// separate synaptic integration (`NetworkConfig::aarnn_synaptic_integration
/// = separate`), per cell type (`AarnnBioParams::inhibitory_weight_reference`).
///
/// A weight is a synapse's strength (in the connectome imports, its synapse
/// count scaled by the postsynaptic input resistance). The default refers
/// each channel's weight to its own driving force at the cell type's
/// synaptic reference potential `V_ref` (its intrinsic rest): the weight is
/// the current the synapse carries at rest, so an inhibitory weight `w` is
/// the conductance `w / (V_ref - E_inh)` and an excitatory one
/// `w / (E_exc - V_ref)`. With `E_inh` -75 mV and `V_ref` -70 mV that makes
/// one unit of inhibitory weight 14 times the conductance of one unit of
/// excitatory weight. The other forms give an inhibitory weight the
/// conductance of an excitatory weight of the same size (or the geometric
/// middle of the two, for a dose response), so the synapse count sets the
/// conductance whatever the channel's reversal. They are opt-in per network
/// for a pre-registered fly sensitivity experiment (owner decision, 29 Dec
/// 2026); the default is unchanged and bit-identical.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InhibitoryWeightReference {
    /// `g_i = w / (V_ref - E_inh)`: the weight is the inhibitory current at
    /// rest (the engine's form; the default).
    #[default]
    DrivingForce,
    /// `g_i = w / (E_exc - V_ref)`: equal conductance per unit weight for
    /// the excitatory and inhibitory channels, `E_inh` unchanged.
    EqualConductance,
    /// `g_i = w / sqrt((E_exc - V_ref) (V_ref - E_inh))`: the geometric
    /// middle of the two forms above (the dose-response arm).
    GeometricMean,
}

impl InhibitoryWeightReference {
    /// True for the default form (used to keep it out of serialised files).
    pub fn is_default(&self) -> bool {
        *self == Self::DrivingForce
    }
}

impl IzhikevichParams {
    /// Constructs an Izhikevich model using a named preset.
    ///
    /// Available presets:
    /// - "RS": Regular Spiking
    /// - "FS": Fast Spiking
    /// - "IB": Intrinsically Bursting
    /// - "CH": Chattering
    /// - "LTS": Low-Threshold Spiking
    /// - "RZ": Resonator
    /// - "TC": Thalamo-Cortical
    /// - "P": Persistent
    pub fn from_preset(name: &str, dt: f64) -> Self {
        // Construct a commonly used Izhikevich neuron variant by short code:
        // "RS", "FS", "IB", "CH", "LTS", "RZ", "TC", "P".
        //
        // The returned struct embeds the same `dt` value you pass here so that
        // step integration stays consistent with the Runner.
        let n = name.to_uppercase();
        let (a_val, b_val, c_val, d_val) = match n.as_str() {
            "RS" => (0.02, 0.2, -65.0, 8.0),
            "IB" => (0.02, 0.2, -55.0, 4.0),
            "CH" => (0.02, 0.2, -50.0, 2.0),
            "FS" => (0.1, 0.2, -65.0, 2.0),
            "LTS" => (0.02, 0.25, -65.0, 2.0),
            "RZ" => (0.1, 0.26, -65.0, 2.0),
            "TC" => (0.02, 0.25, -65.0, 0.05),
            "P" => (0.02, 1.0, -60.0, 0.0),
            _ => (0.02, 0.2, -65.0, 8.0),
        };
        Self {
            recovery_time_constant_a: a_val,
            recovery_sensitivity_b: b_val,
            membrane_reset_potential_c: c_val,
            recovery_increment_d: d_val,
            v_th: 30.0,
            dt,
            inh_reversal_mv: None,
            exc_reversal_mv: None,
            inh_weight_reference: InhibitoryWeightReference::DrivingForce,
            v_shift_mv: 0.0,
            rest_mv: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct STDPParams {
    /// Pre‑synaptic trace time constant τ_pre (ms)
    pub tau_pre: f64,
    /// Post‑synaptic trace time constant τ_post (ms)
    pub tau_post: f64,
    /// Learning rate (η). Scales all weight updates.
    pub eta: f64,
    /// Lower clamp for synaptic weights
    pub w_min: f64,
    /// Upper clamp for synaptic weights
    pub w_max: f64,
}

impl Default for STDPParams {
    fn default() -> Self {
        Self {
            tau_pre: 20.0,
            tau_post: 20.0,
            eta: 0.002,
            w_min: 0.0,
            w_max: 1.0,
        }
    }
}

/// A voltage-gated dendritic persistent inward current (PIC): the L-type
/// (Cav1.3) Ca2+ current in motoneuron dendrites that gives plateau
/// potentials and self-sustained firing. It replaces the calcium-integrator
/// plateau, whose time constants, threshold and gain have no published
/// source, for a cell type whose biology has a dendritic PIC.
///
/// One compartment carries it: activation `m` follows
/// `m_inf(V) = 1 / (1 + exp((v_half - V) / slope))` with `tau_on_ms` while
/// rising and `tau_off_ms` while falling, and the cell gets
/// `I = r g_L m (E - V)`, where `g_L` is the cell's own input conductance at
/// its intrinsic rest and `r` is the somatic share of the dendritic
/// conductance in the Booth-Rinzel-Kiehn two-compartment motoneuron:
/// `r = g_pic (1 - p) / g_leak * g_c / (g_c + g_leak (1 - p))`, with `p` the
/// soma's share of the membrane area. The gate follows the soma's voltage
/// (the dendrite's own voltage is not modelled).
///
/// [`DendriticPicParams::SPINAL_MOTONEURON`] holds the published values. No
/// value is known for an adult Drosophila neuron: leg motoneurons show no
/// plateau (Azevedo et al. 2020), and central neurons integrate passively
/// (Gouwens & Wilson 2009; Gruntman & Turner 2013). A fly network keeps it
/// off.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DendriticPicParams {
    /// Half-activation voltage (mV).
    pub v_half_mv: f64,
    /// Activation slope factor (mV).
    pub slope_mv: f64,
    /// Activation time constant (ms).
    pub tau_on_ms: f64,
    /// Deactivation time constant (ms).
    pub tau_off_ms: f64,
    /// Reversal potential (mV).
    pub reversal_mv: f64,
    /// Dendritic PIC conductance density (mS/cm2).
    pub g_pic_ms_cm2: f64,
    /// Leak conductance density (mS/cm2).
    pub g_leak_ms_cm2: f64,
    /// Soma-dendrite coupling conductance (mS/cm2).
    pub g_coupling_ms_cm2: f64,
    /// Soma's share of the membrane area (0-1).
    pub soma_area_fraction: f64,
}

impl DendriticPicParams {
    /// Mammalian spinal motoneuron. Gating voltage, slope, reversal and the
    /// conductances: the Booth-Rinzel-Kiehn model as tabulated by Kurian,
    /// Crook & Jung 2011 (J Comput Neurosci 31:625, doi:10.1007/s10827-011-0324-1,
    /// Table 1; from Booth et al. 1997, doi:10.1152/jn.1997.78.6.3371):
    /// theta -40 mV, k 7 mV, E_Ca +80 mV, g_CaP 0.25, g_L 0.51, g_c 0.1
    /// mS/cm2, p 0.1. Kinetics measured in rat motoneurons (Li & Bennett
    /// 2003, J Neurophysiol 90:857, doi:10.1152/jn.00236.2003): the
    /// nimodipine-sensitive L-type PIC activates in > 250 ms and deactivates
    /// in > 300 ms (the bounds are used).
    pub const SPINAL_MOTONEURON: Self = Self {
        v_half_mv: -40.0,
        slope_mv: 7.0,
        tau_on_ms: 250.0,
        tau_off_ms: 300.0,
        reversal_mv: 80.0,
        g_pic_ms_cm2: 0.25,
        g_leak_ms_cm2: 0.51,
        g_coupling_ms_cm2: 0.1,
        soma_area_fraction: 0.1,
    };

    /// The somatic share `r` of the dendritic PIC conductance, as a fraction
    /// of the cell's input conductance.
    pub fn somatic_ratio(&self) -> f64 {
        let dend = (1.0 - self.soma_area_fraction).clamp(0.0, 1.0);
        let gl = self.g_leak_ms_cm2.max(1e-12);
        let gc = self.g_coupling_ms_cm2.max(0.0);
        (self.g_pic_ms_cm2.max(0.0) * dend / gl) * (gc / (gc + gl * dend).max(1e-12))
    }
}

/// Biologically-motivated parameters for AARNN dynamics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AarnnBioParams {
    /// Enable short-term plasticity (STP) on presynaptic spikes.
    pub stp_enabled: bool,
    /// STP utilization (U) applied on each presynaptic spike.
    pub stp_u: f64,
    /// STP recovery time constant τ_rec (ms).
    pub stp_tau_rec_ms: f64,
    /// STP facilitation time constant τ_facil (ms).
    pub stp_tau_facil_ms: f64,
    /// Synaptic filtering: AMPA decay time constant (ms).
    pub ampa_tau_ms: f64,
    /// Synaptic filtering: NMDA decay time constant (ms).
    pub nmda_tau_ms: f64,
    /// Synaptic filtering: GABA decay time constant (ms).
    pub gaba_tau_ms: f64,
    /// Fraction of excitatory drive routed to NMDA (0-1).
    pub nmda_ratio: f64,
    /// Global synaptic gain applied to filtered currents.
    pub synaptic_gain: f64,
    /// Enable active dendritic compartment effects (calcium/plateau nonlinearity).
    pub dendritic_active_enabled: bool,
    /// Dendritic calcium integration time constant (ms).
    pub dendritic_ca_tau_ms: f64,
    /// Dendritic plateau state decay time constant (ms).
    pub dendritic_plateau_tau_ms: f64,
    /// Gain from local excitatory drive into dendritic calcium state.
    pub dendritic_ca_influx_gain: f64,
    /// Calcium threshold for triggering nonlinear dendritic plateau recruitment.
    pub dendritic_plateau_threshold: f64,
    /// Maximum multiplicative gain contributed by dendritic plateau state.
    pub dendritic_plateau_gain: f64,
    /// A voltage-gated dendritic persistent inward current (an L-type Ca2+
    /// PIC) for this cell type, in place of the calcium-integrator plateau
    /// above. `None` (the default) keeps that plateau; with
    /// `dendritic_active_enabled` false neither runs (a passive dendrite).
    /// See [`DendriticPicParams`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dendritic_pic: Option<DendriticPicParams>,
    /// A passive neurite between the cell's synapses and its spike
    /// initiation zone (SIZ): the membrane time constant (ms) of a
    /// first-order low-pass (cable and membrane RC filtering) through which
    /// the cell's whole input current, its synaptic channels taken at the
    /// SIZ potential, reaches the spike generator. Unit DC gain, so the
    /// steady-state drive and the rheobase are unchanged; fast input
    /// fluctuations are attenuated before the spike generator sees them, as
    /// in insect neurons, whose synapses lie on neurites away from an axonal
    /// SIZ (Gouwens & Wilson 2009, doi:10.1523/JNEUROSCI.0764-09.2009).
    /// Measured adult fly values: MN5 C 127 pF x R_in 97 MOhm, about 12 ms
    /// (Herrera-Valdez et al. 2013, doi:10.1007/s10827-012-0416-6); antennal
    /// lobe PN Rm Cm about 16.6 ms (Gouwens & Wilson 2009). `None` (the
    /// default) keeps the input unfiltered. Implemented for hidden cells,
    /// the cells that integrate synapses (in the imported fly connectomes
    /// the motor neurons are hidden "motor" cells, and each output node is a
    /// 1:1 "Effector" relay of one of them); per-cell state is kept for the
    /// flagged cells only. An output or sensory cell with the key, and a
    /// time that is not positive, are refused at import.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neurite_filter_tau_ms: Option<f64>,

    /// Measured resting membrane potential of the cell type (mV), for an
    /// Izhikevich-type cell. `None` (the default): the preset's own voltage
    /// frame (RS rests at -70 mV with its saddle at -50 mV, the cortical
    /// values of Izhikevich 2003), unchanged.
    ///
    /// `Some(r)`: the cell's intrinsic dynamics (the quadratic, the recovery
    /// variable's voltage coupling, the reset and the spike peak) run in a
    /// frame shifted by `r - v*`, where `v*` is the preset's stable rest at
    /// the type's resting threshold offset `x0` (0 clamped into
    /// `[adaptive_threshold_min, adaptive_threshold_max]`, the value the
    /// adaptive offset decays to; 0 with the adaptive threshold off). The
    /// unstimulated cell then rests at `r`. Rest, saddle (spike threshold),
    /// reset and peak move together, so the rest-to-threshold gap, the
    /// rheobase, the input resistance and every other intrinsic property are
    /// unchanged. What changes is where the cell sits against the synaptic
    /// reversals: `E_exc`, `E_inh`, the NMDA reversal and the NMDA gate stay
    /// in absolute mV, and the synaptic reference potential (a weight is the
    /// current its synapse carries at the cell's rest) is `r`.
    ///
    /// Drosophila front-leg tibia flexor motor neurons rest at -68 (fast),
    /// -60 (intermediate) and -48 mV (slow), class means of in vivo
    /// whole-cell recordings with the fly not moving (Azevedo et al. 2020,
    /// eLife 9:e56754, doi:10.7554/eLife.56754, Fig 3C). These are
    /// in-network values (synaptic input present). With the class offsets of
    /// the fly importer (fast 12, intermediate 6.24, slow 0) they put every
    /// class's saddle at -28 mV, the equal spike threshold the offsets
    /// assume.
    ///
    /// Opt-in per cell type. Refused at import when not finite, on a graded
    /// (non-spiking) type, or for a preset with no resting state at `x0`.
    /// The device (OpenCL) transitions do not implement the shift: a network
    /// that sets it runs the CPU transition and says so. The batch simulator
    /// refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub izh_rest_mv: Option<f64>,

    /// Izhikevich preset name (e.g. "RS", "FS", "IB").
    pub izh_preset: String,
    /// Adaptive threshold enabled for AARNN/Izh neurons.
    pub adaptive_threshold_enabled: bool,
    /// Adaptive threshold decay time constant (ms).
    pub adaptive_threshold_tau_ms: f64,
    /// Threshold increment added on spike.
    pub adaptive_threshold_increment: f64,
    /// Clamp for adaptive threshold offset (min).
    pub adaptive_threshold_min: f64,
    /// Clamp for adaptive threshold offset (max).
    pub adaptive_threshold_max: f64,
    /// Additional refractory period for AARNN/Izh neurons (ms).
    pub izh_refractory_ms: f64,
    /// Homeostatic firing rate target (Hz).
    pub homeostasis_target_rate_hz: f64,
    /// Homeostasis decay time constant (ms).
    pub homeostasis_tau_ms: f64,
    /// Homeostasis gain applied to threshold offsets.
    pub homeostasis_gain: f64,
    /// GABA-A / glycine reversal potential (mV) of Izhikevich-type cells.
    /// None (default): inhibition is a current, as before. Some(E): a net
    /// inhibitory chemical synaptic input is a conductance
    /// g = -I / (V_ref - E), with V_ref the cell type's intrinsic rest (so
    /// at rest it carries the same current), and g (E - v) is integrated
    /// semi-implicitly: inhibition shunts the membrane towards E and never
    /// past it. Only the synaptic drive: tonic, electrical (gap junction)
    /// and dendritic currents and the adaptive-threshold offset stay
    /// currents. Graded cells use `graded_e_inh_mv` instead. With
    /// current-based inhibition, forward Euler of a large
    /// inhibitory transient overshoots below the quadratic's lower root,
    /// where the membrane catapults back up into a spike, so strongly
    /// inhibited cells fired and inhibitory loops acted as excitatory ones.
    /// Cl- reversal is about -70 to -80 mV in mature neurons (Kaila 1994).
    ///
    /// With `NetworkConfig::aarnn_synaptic_integration = separate` this is
    /// the reversal of the cell's own inhibitory (GABA-A / GluCl) channel,
    /// which then acts at every depth whatever the excitatory input; None
    /// there means [`crate::aarnn::dynamics::DEFAULT_INHIBITORY_REVERSAL_MV`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inhibitory_reversal_mv: Option<f64>,
    /// Reversal potential (mV) of the excitatory (AMPA / kainate / nicotinic
    /// ACh) channel under `NetworkConfig::aarnn_synaptic_integration =
    /// separate`; None means
    /// [`crate::aarnn::dynamics::DEFAULT_EXCITATORY_REVERSAL_MV`] (0 mV:
    /// cation channels permeable to Na+ and K+ reverse near 0 mV, AMPA
    /// receptors of hippocampal neurons at about 0 mV, Jonas & Sakmann
    /// 1992; insect nicotinic receptors at about -5 to 0 mV). Ignored by the
    /// net integration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excitatory_reversal_mv: Option<f64>,
    /// How this cell type's inhibitory weights become conductances under
    /// separate integration ([`InhibitoryWeightReference`]). Default
    /// `driving_force`: unchanged. Opt-in; not written when default.
    #[serde(default, skip_serializing_if = "InhibitoryWeightReference::is_default")]
    pub inhibitory_weight_reference: InhibitoryWeightReference,
    /// Neuromodulation enabled (affects plasticity/excitability).
    pub neuromodulation_enabled: bool,
    /// Dopaminergic gain multiplier for plasticity.
    pub dopamine_gain: f64,
    /// Acetylcholine gain multiplier for excitability.
    pub acetylcholine_gain: f64,
    /// Serotonin gain multiplier for plasticity damping.
    pub serotonin_gain: f64,
    /// Postsynaptic dopamine receptor sensitivity: change of synaptic
    /// efficacy per unit dopamine above baseline (+ D1-like, - D2-like).
    /// Used from depth 2 (per type); depth 1 uses the network default type.
    pub dopamine_receptor_gain: f64,
    /// Postsynaptic serotonin receptor sensitivity (- 5-HT1-like, + 5-HT2-like).
    pub serotonin_receptor_gain: f64,
    /// Postsynaptic noradrenaline / octopamine receptor sensitivity (+ beta-like gain increase).
    pub noradrenaline_receptor_gain: f64,

    /// Graded (non-spiking) membrane. The cell integrates its synaptic
    /// current on a leaky membrane and releases transmitter continuously as a
    /// sigmoid of voltage instead of firing Izhikevich spikes (most C. elegans
    /// motor neurons; Liu et al. 2014, Kato et al. 2015). Spike-only
    /// mechanisms (adaptive threshold, refractoriness, STP) do not apply.
    pub graded_enabled: bool,
    /// Graded membrane time constant (ms).
    pub graded_tau_ms: f64,
    /// Graded resting potential (mV); release is exactly zero here. The
    /// default matches the -70 mV rest of the b = 0.2 Izhikevich presets so
    /// gap junctions between graded and spiking cells carry no tonic current.
    pub graded_v_rest_mv: f64,
    /// Steady-state depolarisation per unit current (mV per mV/ms). With 5,
    /// half release is reached at the current where a regular-spiking
    /// Izhikevich cell starts to fire (~4 mV/ms).
    pub graded_input_resistance: f64,
    /// Voltage of half-maximal transmitter release (mV).
    pub graded_release_v_half_mv: f64,
    /// Release sigmoid slope (mV).
    pub graded_release_slope_mv: f64,
    /// Presynaptic event rate equivalent to full release (Hz): a graded cell
    /// at release r delivers the mean synaptic charge of a spiking cell at
    /// r times this rate. For output cells it is the pulse rate of the
    /// pulse-density code sent to the body (500 Hz = one event per 2 ms frame).
    pub graded_release_max_hz: f64,
    /// Regenerative (plateau, e.g. L-type Ca2+) depolarisation at full
    /// activation (mV). Above 4 x `graded_plateau_slope_mv` the membrane is
    /// bistable (B-type motor neurons, RMD plateau potentials; Mellem et al.
    /// 2008, Boyle et al. 2012). 0 disables.
    pub graded_plateau_mv: f64,
    /// Plateau activation half voltage (mV).
    pub graded_plateau_v_half_mv: f64,
    /// Plateau activation slope (mV).
    pub graded_plateau_slope_mv: f64,
    /// Reversal potential of depolarising (excitatory) drive (mV). Synaptic
    /// and coupling input acts as a conductance: depolarisation saturates
    /// towards this value instead of growing without bound.
    pub graded_e_exc_mv: f64,
    /// Reversal potential of hyperpolarising (inhibitory) drive (mV).
    pub graded_e_inh_mv: f64,
    /// Constant input current (mV/ms, the Izhikevich current unit) added to
    /// the cell every step, for graded and spiking cells alike: a tonic
    /// behavioural-state or descending drive (e.g. forward command input to
    /// AVB, Boyle, Berri & Cohen 2012). 0 disables.
    pub tonic_current: f64,
}

/// How the membrane potential acts on the NMDA branch of the synaptic filter
/// (`aarnn::dynamics::NmdaGate`).
///
/// Default: `legacy_input_sigmoid` (since 11 Dec 2026), so that a network,
/// preset or snapshot that does not name a gate runs as it was tuned. A
/// configuration written before this field existed is handled once, at
/// load, by `aarnn::nmda_retune::migrate_legacy_nmda_tuning`: the families
/// whose Mg2+-block retune passed validation (the NAO fleet, the zebrafish,
/// C. elegans and the designed circuits; `nmda_retune::RETUNED_FAMILIES`)
/// move to `mg_block` with retuned NMDA ratios, and every other family,
/// including the production shared brain's (`nmda_retune::SHARED_BRAIN_FAMILY`,
/// the human profile at 0.04 per mV), keeps this legacy gate. A
/// configuration that names its gate is never changed.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NmdaGateModel {
    /// The Mg2+ block of real neurons (Jahr & Stevens 1990). The NMDA state
    /// integrates the ungated excitatory input, and every step its current is
    /// the state times `B(V) (E - V)`, normalised to the peak inward drive of
    /// the 1 mM reference block. Parameters: `aarnn_nmda_mg_mm`,
    /// `aarnn_nmda_mg_slope_per_mv`, `aarnn_nmda_e_rev_mv`.
    #[serde(alias = "mg")]
    MgBlock,
    /// The engine's form before December 2026: each excitatory deposit is
    /// scaled once, when it arrives, by `1 / (1 + exp(-s (V + 40)))` with
    /// `s = aarnn_nmda_voltage_sensitivity` (0 disables the gate). Kept so
    /// earlier results can be reproduced. The default (see above).
    #[default]
    #[serde(alias = "legacy")]
    LegacyInputSigmoid,
    /// No voltage dependence: the NMDA current is its state. The knockout
    /// control for the voltage gate (the same arithmetic as the legacy form
    /// with a sensitivity of 0, the earlier default).
    #[serde(alias = "none")]
    Ungated,
}

/// How excitatory and inhibitory chemical synaptic input reach an AARNN
/// membrane (`NetworkConfig::aarnn_synaptic_integration`).
///
/// Default: `net`, the engine's form before December 2026, so every network,
/// preset and snapshot runs as it was tuned (bit-identical).
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SynapticIntegration {
    /// Legacy: each cell's input of a step is the NET sum of its excitatory
    /// and inhibitory synaptic events (`W s`), split by sign only afterwards,
    /// so excitation and inhibition arriving in the same step cancel before
    /// the receptor kinetics and only the remainder enters AMPA/NMDA or
    /// GABA. Every channel acts as a current.
    #[default]
    #[serde(alias = "legacy")]
    Net,
    /// Biomimetic: excitatory and inhibitory events are accumulated apart
    /// and drive separate receptor populations (AMPA/NMDA and GABA-A states),
    /// as in neurons, where they are different channels with their own
    /// conductances and time courses. The receptor kinetics run at every
    /// runtime depth, depth 0 included: the synapse is the same at every
    /// depth, which differs only in the cell's detail. (The net form's
    /// depth 0 lands each event's whole kernel charge in one step, a delta
    /// synapse that inflates excitation and, for inhibition, overshoots the
    /// Izhikevich quadratic's lower root; real AMPA and GABA-A currents
    /// decay over milliseconds, Hestrin et al. 1990, Otis & Mody 1992.)
    /// Each channel acts as a conductance through its own reversal potential
    /// (`AarnnBioParams::excitatory_reversal_mv`, `inhibitory_reversal_mv`;
    /// the NMDA Mg2+ block's `aarnn_nmda_e_rev_mv`), normalised to carry the
    /// same current as the net form at the cell type's intrinsic resting
    /// potential (for a spiking cell its preset's rest with no input, the
    /// saddle-node potential for a preset without one; for a graded cell
    /// `graded_v_rest_mv`, as its net input). The conductance belongs to the
    /// synapse: a tonic current changes the cell's potential and so the
    /// driving force, not the conductance. Channels are integrated
    /// semi-implicitly so none drives the membrane past its reversal. A
    /// reversal within `MIN_DRIVING_FORCE_MV` of the reference (or beyond
    /// it) refuses the network; reversals are never moved.
    /// Graded (non-spiking) cells use their own reversals for the two
    /// channels, `AarnnBioParams::graded_e_exc_mv` and `graded_e_inh_mv`
    /// (not the spiking cells' `excitatory_reversal_mv` /
    /// `inhibitory_reversal_mv`).
    /// The receptor class of an event is the sign of its synapse's weight.
    /// AARNN neuron model only (the LIF and plain Izhikevich models log an
    /// error and run the net form; the batch simulator `sim::run_snn`
    /// refuses it); the OpenCL core pipeline has no kernel for it and is
    /// refused (the CPU reference runs), see `Runner::device_blocker`.
    ///
    /// Deployment: a binary built before this mode existed drops the
    /// `aarnn_synaptic_integration` and reversal fields when it loads a
    /// snapshot or configuration (unknown fields are ignored), so it would
    /// silently run a separate-mode network as `net`. Do not enable
    /// `separate` in production (shared brain, distributed owners and
    /// workers, backups restored by other nodes) until every node that can
    /// load the network runs a version with it.
    #[serde(alias = "conductance", alias = "split")]
    Separate,
}

/// Selectable signal sources for neuromodulator dynamics (AARNN).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NeuromodSignal {
    None,
    RewardProxy,
    PerceptualError,
    WorldModelError,
    OutputSpikes,
    SensorySpikes,
    HiddenSpikes,
    Stability,
}

impl Default for AarnnBioParams {
    fn default() -> Self {
        Self {
            stp_enabled: true,
            stp_u: 0.2,
            stp_tau_rec_ms: 800.0,
            stp_tau_facil_ms: 200.0,
            ampa_tau_ms: 5.0,
            nmda_tau_ms: 100.0,
            gaba_tau_ms: 10.0,
            nmda_ratio: 0.25,
            synaptic_gain: 1.0,
            dendritic_active_enabled: true,
            dendritic_ca_tau_ms: 120.0,
            dendritic_plateau_tau_ms: 350.0,
            dendritic_ca_influx_gain: 0.10,
            dendritic_plateau_threshold: 1.0,
            dendritic_plateau_gain: 0.40,
            dendritic_pic: None,
            neurite_filter_tau_ms: None,
            izh_rest_mv: None,
            izh_preset: "RS".to_string(),
            adaptive_threshold_enabled: true,
            adaptive_threshold_tau_ms: 200.0,
            adaptive_threshold_increment: 0.5,
            adaptive_threshold_min: -2.0,
            adaptive_threshold_max: 5.0,
            izh_refractory_ms: 2.0,
            homeostasis_target_rate_hz: 3.0,
            homeostasis_tau_ms: 2000.0,
            homeostasis_gain: 0.25,
            inhibitory_reversal_mv: None,
            excitatory_reversal_mv: None,
            inhibitory_weight_reference: InhibitoryWeightReference::DrivingForce,
            neuromodulation_enabled: true,
            dopamine_gain: 1.0,
            acetylcholine_gain: 1.0,
            serotonin_gain: 1.0,
            dopamine_receptor_gain: 0.4,
            serotonin_receptor_gain: -0.25,
            noradrenaline_receptor_gain: 0.3,
            graded_enabled: false,
            graded_tau_ms: 30.0,
            graded_v_rest_mv: -70.0,
            graded_input_resistance: 5.0,
            graded_release_v_half_mv: -50.0,
            graded_release_slope_mv: 5.0,
            graded_release_max_hz: 50.0,
            graded_plateau_mv: 0.0,
            graded_plateau_v_half_mv: -55.0,
            graded_plateau_slope_mv: 3.0,
            graded_e_exc_mv: 0.0,
            graded_e_inh_mv: -80.0,
            tonic_current: 0.0,
        }
    }
}

/// Where a neuron's soma sits relative to its signal path. Mammalian and
/// most vertebrate neurons are multipolar: dendrites and the axon leave the
/// soma, which is on the path. Insect (and nematode) neurons are mostly
/// unipolar: one primary neurite (cell body fibre) leaves a soma in the
/// cortical rind, dendrites and axon branch off it and the spike initiation
/// zone lies on the neurite near the arbor, so the soma is a passive side
/// branch. Pseudo-unipolar (vertebrate DRG): one stem splitting into a
/// peripheral and a central axon. Bipolar (retinal bipolar, olfactory
/// receptor neurons): one dendrite and one axon at opposite poles.
/// Anaxonal (amacrine, many insect local interneurons): no axon.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeuronTopology {
    #[default]
    Multipolar,
    Unipolar,
    PseudoUnipolar,
    Bipolar,
    Anaxonal,
    Unknown,
}

impl NeuronTopology {
    /// The class of a biomimicry profile's typical neuron.
    pub fn for_profile(profile: AarnnBiomimicryProfile) -> Self {
        match profile {
            AarnnBiomimicryProfile::Drosophila
            | AarnnBiomimicryProfile::Hexapod
            | AarnnBiomimicryProfile::Celegans => Self::Unipolar,
            AarnnBiomimicryProfile::Human | AarnnBiomimicryProfile::ZebraFish => Self::Multipolar,
        }
    }

    /// Whether the signal path from dendrites to axon runs through the soma.
    pub fn soma_on_path(self) -> bool {
        !matches!(self, Self::Unipolar | Self::PseudoUnipolar)
    }
}

/// Topology of a neuron type, with the spike initiation site as data (from
/// a reconstructed morphology when the source has one).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct NeuronTopologySpec {
    pub class: NeuronTopology,
    /// Path distance from the soma to the spike initiation site (um).
    pub initiation_site_um: Option<f64>,
    /// Path distance from the soma to where the neurites diverge (um).
    pub junction_um: Option<f64>,
    pub confidence: Option<f64>,
    /// How the class was decided (inferred from morphology, profile, ...).
    pub basis: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NeuronTypeConfig {
    pub name: String,
    pub bio_params: AarnnBioParams,
}

/// Axis of the default AARNN layout that carries hidden-layer (laminar)
/// depth; the other two axes hold the column lattice.
///
/// Every atlas in this file uses x for left/right: Left/Right Cortex sit at
/// x = -35/+35, the fly's optic, antennal, lateral-horn and mushroom-body
/// pairs and the larva's brain/MB pairs at ±x, the zebrafish tectum at ±10
/// and the hexapod leg ganglia at ±20-24. y runs along the body (VNC, spinal
/// cord, nematode cords) and z is dorsoventral. The legacy layout put depth
/// on x, so each hemisphere held a different set of layers: with two layers
/// the shared brain's layer 0 could only be left cortex and layer 1 only
/// right cortex (3 Dec 2026). [`Self::DepthZ`] puts depth on z, so every
/// layer spans both hemispheres.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AarnnLaminarAxis {
    /// Not yet decided. A freshly built topology takes [`Self::DepthZ`]; an
    /// imported topology keeps its stored positions and takes
    /// [`Self::LegacyX`] (it was laid out before this setting existed).
    #[default]
    Auto,
    /// Depth along x, columns on (y, z): the layout before 3 Dec 2026.
    LegacyX,
    /// Depth along z (dorsoventral), columns on (x, y), with each layer's
    /// cells split between the two sides of the midline.
    DepthZ,
}

impl AarnnLaminarAxis {
    pub fn is_auto(&self) -> bool {
        matches!(self, Self::Auto)
    }
}

/// How the axonal conduction length behind a morphological synapse's delay
/// is measured (`NetworkConfig::axon_delay_model`).
///
/// Real axons wind and branch, so a spike reaches each bouton after the
/// length along the axon's own tree, not the chord from the soma. On 100
/// held-out reconstructed mouse axons, length along the axon cut the
/// arrival-time error by 54 % against the straight line (atlasbrain.org
/// research note v3.1, 17 Dec 2026).
///
/// New networks use [`Self::Path`]. A snapshot written before this setting
/// existed loads as [`Self::Straight`], so a saved or running network keeps
/// its timing on upgrade until it is switched explicitly
/// (`Runner::set_axon_delay_model`, `aarnn_rust network axon-delay-model`, or
/// a configuration that names the model). [`Self::ENV`] overrides the
/// setting for every network the process builds or loads. Layers without
/// morphology keep the distance between somas: there is no tree to walk.
/// How the runner stores the weight matrices (see
/// `docs/execplans/sparse-recurrent-weights.md`).
///
/// `Dense` (the default) keeps every matrix dense, as before. `Sparse`
/// stores the recurrent matrices row-sparse. `Auto` (what connectome
/// importers set) stores a recurrent matrix sparse when the snapshot gives
/// it as CSR or its dense form would exceed
/// [`NetworkConfig::weight_storage_dense_max_bytes`]. Both forms give the
/// same results on a network small enough for either.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WeightStorage {
    #[default]
    Dense,
    Sparse,
    Auto,
}

impl WeightStorage {
    pub fn is_dense(&self) -> bool {
        matches!(self, Self::Dense)
    }
}

/// Default [`NetworkConfig::weight_storage_dense_max_bytes`]: 2 GiB.
pub const WEIGHT_STORAGE_DENSE_MAX_BYTES_DEFAULT: u64 = 2 << 30;

fn weight_storage_dense_max_bytes_is_default(v: &u64) -> bool {
    *v == WEIGHT_STORAGE_DENSE_MAX_BYTES_DEFAULT
}

fn weight_storage_dense_max_bytes_default() -> u64 {
    WEIGHT_STORAGE_DENSE_MAX_BYTES_DEFAULT
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxonDelayModel {
    /// Soma to bouton along the presynaptic axon tree: every ancestor
    /// segment of the bouton's segment (followed by `parent_idx`), the part
    /// of the bouton's segment up to the bouton, and the bouton's offset from
    /// that segment.
    #[default]
    Path,
    /// The soma-to-hillock segment plus a straight line from the hillock to
    /// the bouton (the model before 17 Dec 2026).
    Straight,
}

impl AxonDelayModel {
    /// Environment variable that overrides the configured model
    /// (`path` or `straight`).
    pub const ENV: &'static str = "NM_AXON_DELAY_MODEL";

    /// Parse `path` or `straight` (case and surrounding space ignored).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "path" => Some(Self::Path),
            "straight" => Some(Self::Straight),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::Straight => "straight",
        }
    }

    /// The model named by [`Self::ENV`], if it is set to a valid value. An
    /// invalid value is ignored (and reported once).
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var(Self::ENV).ok()?;
        if raw.trim().is_empty() {
            return None;
        }
        let parsed = Self::parse(&raw);
        if parsed.is_none() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                crate::nm_err!(
                    "[warn] {}={raw:?} is not `path` or `straight`; ignored",
                    Self::ENV
                );
            });
        }
        parsed
    }

    /// The model a network uses: [`Self::ENV`] when set, else the configured
    /// model, else `unset` (the model for a configuration that does not
    /// name one in its context).
    pub fn resolve(configured: Option<Self>, unset: Self) -> Self {
        Self::resolve_with(Self::from_env(), configured, unset)
    }

    /// [`Self::resolve`] with the environment override given explicitly.
    pub fn resolve_with(env: Option<Self>, configured: Option<Self>, unset: Self) -> Self {
        env.or(configured).unwrap_or(unset)
    }
}

impl std::fmt::Display for AxonDelayModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where an axon's myelin lives (`NetworkConfig::myelin_model`).
///
/// Myelin wraps an axon's internodes, between nodes of Ranvier, so every
/// bouton downstream of a stretch of axon shares that stretch's myelin, and
/// adaptive myelination follows the axon's own spike traffic (Gibson et al.
/// 2014, Science 344:1252304). [`Self::PerSegment`] stores the myelin on
/// each axon segment (`AxonSeg::myelin`): a bouton's axonal conduction time
/// integrates length / velocity(myelin) over its path along the tree, and
/// the dendritic part and the bouton latency are not myelinated.
/// [`Self::PerSynapseLegacy`] is the model before 18 Dec 2026: one myelin
/// value per synapse, driven by pre x post coincidence, dividing the whole
/// route delay; it reproduces results recorded with it.
///
/// Taxa without compact myelin
/// ([`AarnnBiomimicryProfile::has_compact_myelin`]) keep no myelin state in
/// either model. [`Self::ENV`] overrides the setting for every network the
/// process builds or loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MyelinModel {
    /// Myelin per axon segment (the default).
    #[default]
    PerSegment,
    /// One myelin value per synapse (the model before 18 Dec 2026).
    PerSynapseLegacy,
}

impl MyelinModel {
    /// Environment variable that overrides the configured model
    /// (`per_segment` or `per_synapse_legacy`).
    pub const ENV: &'static str = "NM_MYELIN_MODEL";

    /// Parse `per_segment` or `per_synapse_legacy` (case, surrounding space
    /// and `-`/`_` ignored).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "per_segment" | "segment" => Some(Self::PerSegment),
            "per_synapse_legacy" | "per_synapse" | "legacy" => Some(Self::PerSynapseLegacy),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::PerSegment => "per_segment",
            Self::PerSynapseLegacy => "per_synapse_legacy",
        }
    }

    /// The model named by [`Self::ENV`], if it is set to a valid value. An
    /// invalid value is ignored (and reported once).
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var(Self::ENV).ok()?;
        if raw.trim().is_empty() {
            return None;
        }
        let parsed = Self::parse(&raw);
        if parsed.is_none() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                crate::nm_err!(
                    "[warn] {}={raw:?} is not `per_segment` or `per_synapse_legacy`; ignored",
                    Self::ENV
                );
            });
        }
        parsed
    }

    /// The model a network uses: [`Self::ENV`] when set, else the
    /// configured model, else [`Self::PerSegment`].
    pub fn resolve(configured: Option<Self>) -> Self {
        Self::from_env().or(configured).unwrap_or_default()
    }
}

impl std::fmt::Display for MyelinModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Population-ratio controller for developmental sensory and motor formation.
///
/// The hidden population is the model's interneuron budget.  A floor is used
/// when deriving I/O targets so a small developing network cannot be flooded
/// with peripheral cells.  Existing explicitly provisioned I/O is preserved;
/// this policy governs additions during growth.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GrowthIoRatioPolicy {
    /// Enable ratio-managed formation of biological sensory and motor neurons.
    pub enabled: bool,
    /// Number of hidden/interneuron neurons per sensory neuron.
    pub sensory_per_interneuron: u64,
    /// Number of hidden/interneuron neurons per motor neuron.
    pub motor_per_interneuron: u64,
    /// Exact sensory/interneuron ratio numerator.  A zero value uses the
    /// legacy `sensory_per_interneuron` denominator as `1 / denominator`.
    #[serde(default)]
    pub sensory_ratio_numerator: u64,
    /// Exact sensory/interneuron ratio denominator.
    #[serde(default)]
    pub sensory_ratio_denominator: u64,
    /// Exact motor/interneuron ratio numerator.  A zero value uses the
    /// legacy `motor_per_interneuron` denominator as `1 / denominator`.
    #[serde(default)]
    pub motor_ratio_numerator: u64,
    /// Exact motor/interneuron ratio denominator.
    #[serde(default)]
    pub motor_ratio_denominator: u64,
    /// Share of the hidden (central) population that may receive direct
    /// sensory synapses, in parts per million. Newborns receive sensory
    /// synapses only while fewer hidden cells than this share have one.
    /// Unset (configs and snapshots before 3 Dec 2026): the mimicked
    /// animal's value from [`Self::sensory_recipient_ppm_for`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensory_recipient_ppm: Option<u32>,
}

impl GrowthIoRatioPolicy {
    /// The CNS ratios requested for the human 86-billion-neuron profile.
    pub const HUMAN_SENSORY_PER_INTERNEURON: u64 = 8_600;
    pub const HUMAN_MOTOR_PER_INTERNEURON: u64 = 172_000;

    // Canonical projected populations used by the checked-in species/network
    // generators.  C. elegans I/O is external adapter/readout state, but its
    // mapped ratio remains available for reports and for any future biological
    // projection of that profile.
    pub const CELEGANS_INTERNEURONS: u64 = 302;
    pub const CELEGANS_SENSORY: u64 = 24;
    pub const CELEGANS_MOTOR: u64 = 96;
    pub const DROSOPHILA_INTERNEURONS: u64 = 20_000;
    pub const DROSOPHILA_SENSORY: u64 = 418;
    pub const DROSOPHILA_MOTOR: u64 = 48;
    pub const ZEBRAFISH_INTERNEURONS: u64 = 2_000;
    pub const ZEBRAFISH_SENSORY: u64 = 32;
    pub const ZEBRAFISH_MOTOR: u64 = 32;

    // Share of central (non-sensory, non-motor) neurons that receive a direct
    // synapse from a primary sensory neuron, in parts per million. It is an
    // intensive quantity, so it transfers to a model brain of any size; a
    // per-afferent fan-out (cells one sensory neuron contacts) shrinks with
    // brain size and would leave a small human-profile model with none.

    /// C. elegans: 79 of 96 central neurons (68/80 interneurons, 11/16
    /// neuromodulatory) receive at least one chemical synapse from the 68
    /// sensory neurons. Cook et al. 2019, Nature 571:63-71, hermaphrodite
    /// connectome as distributed in OpenWorm c302 `herm_full_edgelist.csv`
    /// (`data/celegans/`), cells classed by `scripts/celegans_anatomy.py`;
    /// motor and pharyngeal neurons and muscles excluded.
    pub const CELEGANS_SENSORY_RECIPIENT_PPM: u32 = 822_917;
    /// Drosophila: 23,103 of 128,871 central neurons (brain, optic-lobe and
    /// VNC intrinsic, visual projection and centrifugal, ascending,
    /// descending and visceral classes) receive at least 5 synapses from the
    /// 17,093 sensory neurons (`sensory`, `sensory_ascending`,
    /// `sensory_descending`). BANC v888: Bates et al. 2026, Nature
    /// 656:957-970, doi:10.1038/s41586-026-10735-w; data
    /// doi:10.7910/DVN/7WTH1N (CC BY 4.0). At 1 or more synapses it is 25.7 %.
    pub const DROSOPHILA_SENSORY_RECIPIENT_PPM: u32 = 179_272;
    /// Human: an order-of-magnitude estimate, not a measurement. Primary
    /// afferents end on retinal bipolar and horizontal cells, olfactory-bulb
    /// neurons, brainstem sensory nuclei and the spinal dorsal horn: at most
    /// about 10^9 cells, against about 8.6 x 10^10 neurons in the brain alone
    /// (Azevedo et al. 2009, J Comp Neurol 513:532-541). So 1 % or less.
    pub const HUMAN_SENSORY_RECIPIENT_PPM: u32 = 10_000;
    /// Zebrafish: no whole-CNS zebrafish connectome exists yet. The larval
    /// CNS (about 10^5 neurons, dominated by a retinorecipient tectum) is
    /// closest in scale and make-up to the fly's, so the Drosophila
    /// measurement stands in until a zebrafish one is available.
    pub const ZEBRAFISH_SENSORY_RECIPIENT_PPM: u32 = Self::DROSOPHILA_SENSORY_RECIPIENT_PPM;
    /// Unknown network: the mean of the four source animals (hexapod and NAO
    /// derive from Drosophila and human and are not counted again).
    pub const UNKNOWN_SENSORY_RECIPIENT_PPM: u32 = ((Self::CELEGANS_SENSORY_RECIPIENT_PPM as u64
        + Self::DROSOPHILA_SENSORY_RECIPIENT_PPM as u64
        + Self::HUMAN_SENSORY_RECIPIENT_PPM as u64
        + Self::ZEBRAFISH_SENSORY_RECIPIENT_PPM as u64)
        / 4) as u32;

    /// The sensory-recipient share for a network: its explicit
    /// [`Self::sensory_recipient_ppm`], else the mimicked animal's. Hexapod
    /// follows Drosophila and NAO follows human, as the population ratios do.
    pub fn sensory_recipient_ppm_for(cfg: &NetworkConfig) -> u32 {
        if let Some(ppm) = cfg.growth_io_ratio_policy.sensory_recipient_ppm {
            return ppm.min(1_000_000);
        }
        match cfg.clumping_design {
            ClumpingDesign::HumanBrain => Self::HUMAN_SENSORY_RECIPIENT_PPM,
            ClumpingDesign::FruitFly | ClumpingDesign::FruitFlyLarva | ClumpingDesign::Hexapod => {
                Self::DROSOPHILA_SENSORY_RECIPIENT_PPM
            }
            ClumpingDesign::ZebraFish => Self::ZEBRAFISH_SENSORY_RECIPIENT_PPM,
            ClumpingDesign::NematodeWorm => Self::CELEGANS_SENSORY_RECIPIENT_PPM,
            ClumpingDesign::None => match cfg.spike_io.profile {
                NetworkIoProfileSelector::Celegans => Self::CELEGANS_SENSORY_RECIPIENT_PPM,
                NetworkIoProfileSelector::Drosophila | NetworkIoProfileSelector::Hexapod => {
                    Self::DROSOPHILA_SENSORY_RECIPIENT_PPM
                }
                NetworkIoProfileSelector::ZebraFish => Self::ZEBRAFISH_SENSORY_RECIPIENT_PPM,
                NetworkIoProfileSelector::Nao => Self::HUMAN_SENSORY_RECIPIENT_PPM,
                NetworkIoProfileSelector::Auto | NetworkIoProfileSelector::Generic => {
                    Self::UNKNOWN_SENSORY_RECIPIENT_PPM
                }
            },
        }
    }

    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            sensory_per_interneuron: Self::HUMAN_SENSORY_PER_INTERNEURON,
            motor_per_interneuron: Self::HUMAN_MOTOR_PER_INTERNEURON,
            sensory_ratio_numerator: 0,
            sensory_ratio_denominator: 0,
            motor_ratio_numerator: 0,
            motor_ratio_denominator: 0,
            sensory_recipient_ppm: None,
        }
    }

    pub const fn human_cns() -> Self {
        Self::from_ratios(
            1,
            Self::HUMAN_SENSORY_PER_INTERNEURON,
            1,
            Self::HUMAN_MOTOR_PER_INTERNEURON,
        )
    }

    pub const fn celegans() -> Self {
        Self::from_reference_population(
            Self::CELEGANS_INTERNEURONS,
            Self::CELEGANS_SENSORY,
            Self::CELEGANS_MOTOR,
        )
    }

    pub const fn drosophila() -> Self {
        Self::from_reference_population(
            Self::DROSOPHILA_INTERNEURONS,
            Self::DROSOPHILA_SENSORY,
            Self::DROSOPHILA_MOTOR,
        )
    }

    pub const fn zebrafish() -> Self {
        Self::from_reference_population(
            Self::ZEBRAFISH_INTERNEURONS,
            Self::ZEBRAFISH_SENSORY,
            Self::ZEBRAFISH_MOTOR,
        )
    }

    /// Hexapod growth follows the Drosophila-derived neural architecture.
    pub const fn hexapod() -> Self {
        Self::drosophila()
    }

    /// NAO uses the human-derived profile and therefore the human CNS policy.
    pub const fn nao() -> Self {
        Self::human_cns()
    }

    /// Average the four independent source network types.  Hexapod and NAO
    /// are derived profiles, so including them again would double-weight their
    /// Drosophila and human parents in the unknown-network default.
    pub const fn unknown_network_average() -> Self {
        Self::from_ratios(7_563_467, 259_720_000, 43_670_179, 519_440_000)
    }

    const fn ceil_div(numerator: u64, denominator: u64) -> u64 {
        if numerator == 0 {
            1
        } else {
            let denominator = if denominator == 0 { 1 } else { denominator };
            numerator.saturating_add(denominator.saturating_sub(1)) / denominator
        }
    }

    const fn nonzero(value: u64) -> u64 {
        if value == 0 { 1 } else { value }
    }

    const fn from_ratios(
        sensory_numerator: u64,
        sensory_denominator: u64,
        motor_numerator: u64,
        motor_denominator: u64,
    ) -> Self {
        Self {
            enabled: true,
            sensory_per_interneuron: Self::ceil_div(sensory_denominator, sensory_numerator),
            motor_per_interneuron: Self::ceil_div(motor_denominator, motor_numerator),
            sensory_ratio_numerator: sensory_numerator,
            sensory_ratio_denominator: Self::nonzero(sensory_denominator),
            motor_ratio_numerator: motor_numerator,
            motor_ratio_denominator: Self::nonzero(motor_denominator),
            sensory_recipient_ppm: None,
        }
    }

    const fn from_reference_population(interneurons: u64, sensory: u64, motor: u64) -> Self {
        let interneurons = Self::nonzero(interneurons);
        Self::from_ratios(sensory, interneurons, motor, interneurons)
    }

    fn ratio_parts(&self) -> (u128, u128, u128, u128) {
        let sensory_numerator = if self.sensory_ratio_numerator == 0 {
            1
        } else {
            self.sensory_ratio_numerator
        };
        let sensory_denominator = if self.sensory_ratio_denominator == 0 {
            self.sensory_per_interneuron.max(1)
        } else {
            self.sensory_ratio_denominator
        };
        let motor_numerator = if self.motor_ratio_numerator == 0 {
            1
        } else {
            self.motor_ratio_numerator
        };
        let motor_denominator = if self.motor_ratio_denominator == 0 {
            self.motor_per_interneuron.max(1)
        } else {
            self.motor_ratio_denominator
        };
        (
            u128::from(sensory_numerator),
            u128::from(sensory_denominator),
            u128::from(motor_numerator),
            u128::from(motor_denominator),
        )
    }

    /// Return the maximum ratio-managed sensory and motor counts supported by
    /// a mature hidden/interneuron population.  Integer division deliberately
    /// floors both values: the next peripheral neuron is admitted only after
    /// its required hidden population exists.
    pub fn targets_for_interneurons(&self, interneurons: u64) -> (u64, u64) {
        if !self.enabled {
            return (0, 0);
        }
        let (sensory_numerator, sensory_denominator, motor_numerator, motor_denominator) =
            self.ratio_parts();
        let hidden = u128::from(interneurons);
        (
            hidden
                .saturating_mul(sensory_numerator)
                .checked_div(sensory_denominator)
                .unwrap_or(u128::MAX)
                .min(u128::from(u64::MAX)) as u64,
            hidden
                .saturating_mul(motor_numerator)
                .checked_div(motor_denominator)
                .unwrap_or(u128::MAX)
                .min(u128::from(u64::MAX)) as u64,
        )
    }

    /// Calculate the integer composition of a final population volume while
    /// preserving the requested total.  Largest-remainder allocation keeps
    /// rounding error below one neuron per population.
    pub fn population_for_total_volume(&self, total_volume: u64) -> GrowthPopulationCounts {
        if !self.enabled {
            return GrowthPopulationCounts {
                interneurons: total_volume,
                sensory: 0,
                motor: 0,
            };
        }

        let (sensory_numerator, sensory_denominator, motor_numerator, motor_denominator) =
            self.ratio_parts();
        let common_denominator = sensory_denominator.saturating_mul(motor_denominator);
        let total_denominator = common_denominator
            .saturating_add(sensory_numerator.saturating_mul(motor_denominator))
            .saturating_add(motor_numerator.saturating_mul(sensory_denominator));
        let total = u128::from(total_volume);
        let hidden_numerator = total.saturating_mul(common_denominator);
        let sensory_population_numerator = total
            .saturating_mul(sensory_numerator)
            .saturating_mul(motor_denominator);
        let motor_population_numerator = total
            .saturating_mul(motor_numerator)
            .saturating_mul(sensory_denominator);
        let hidden_floor = hidden_numerator / total_denominator.max(1);
        let sensory_floor = sensory_population_numerator / total_denominator.max(1);
        let motor_floor = motor_population_numerator / total_denominator.max(1);

        let mut counts = GrowthPopulationCounts {
            interneurons: hidden_floor as u64,
            sensory: sensory_floor as u64,
            motor: motor_floor as u64,
        };
        let remainder = total_volume.saturating_sub(counts.total());
        // The exact fractional remainders determine which populations receive
        // the one-neuron rounding corrections.  At most two corrections are
        // needed because the three floors leave fewer than three neurons.
        let mut order = [
            (hidden_numerator % total_denominator.max(1), 0usize),
            (
                sensory_population_numerator % total_denominator.max(1),
                1usize,
            ),
            (
                motor_population_numerator % total_denominator.max(1),
                2usize,
            ),
        ];
        order.sort_by(|left, right| right.cmp(left));
        for (_, population) in order.into_iter().take(remainder as usize) {
            match population {
                0 => counts.interneurons = counts.interneurons.saturating_add(1),
                1 => counts.sensory = counts.sensory.saturating_add(1),
                _ => counts.motor = counts.motor.saturating_add(1),
            }
        }
        counts
    }

    /// Return the user-facing source profile represented by this policy.
    ///
    /// The comparison is deliberately made against the exact policy values so
    /// imported configurations remain authoritative.  A policy that does not
    /// match one of the known source networks is reported as custom rather
    /// than being silently assigned a biological profile.
    pub fn profile_label(&self) -> &'static str {
        if !self.enabled {
            "Disabled"
        } else if self.ratio_parts() == Self::human_cns().ratio_parts() {
            "Human CNS / NAO"
        } else if self.ratio_parts() == Self::celegans().ratio_parts() {
            "C. elegans"
        } else if self.ratio_parts() == Self::drosophila().ratio_parts() {
            "Drosophila / Hexapod"
        } else if self.ratio_parts() == Self::zebrafish().ratio_parts() {
            "Zebrafish"
        } else if self.ratio_parts() == Self::unknown_network_average().ratio_parts() {
            "Unknown network average"
        } else {
            "Custom ratio policy"
        }
    }

    /// Build a consistent report for UI and command-line observability.
    pub fn view(
        &self,
        mature_interneurons: u64,
        sensory: u64,
        motor: u64,
        io_channels_are_biological: bool,
    ) -> GrowthIoRatioView {
        let (sensory_numerator, sensory_denominator, motor_numerator, motor_denominator) =
            self.ratio_parts();
        let (target_sensory, target_motor) = self.targets_for_interneurons(mature_interneurons);
        GrowthIoRatioView {
            profile: self.profile_label(),
            enabled: self.enabled,
            io_channels_are_biological,
            mature_interneurons,
            sensory,
            motor,
            target_sensory,
            target_motor,
            sensory_numerator: sensory_numerator.min(u128::from(u64::MAX)) as u64,
            sensory_denominator: sensory_denominator.min(u128::from(u64::MAX)) as u64,
            motor_numerator: motor_numerator.min(u128::from(u64::MAX)) as u64,
            motor_denominator: motor_denominator.min(u128::from(u64::MAX)) as u64,
        }
    }
}

/// A point-in-time projection of the growth ratio used by presentation layers.
///
/// `mature_interneurons` is the hidden population that is eligible to form
/// peripheral neurons.  Provisional early cells are intentionally excluded.
#[derive(Clone, Debug, PartialEq)]
pub struct GrowthIoRatioView {
    pub profile: &'static str,
    pub enabled: bool,
    pub io_channels_are_biological: bool,
    pub mature_interneurons: u64,
    pub sensory: u64,
    pub motor: u64,
    pub target_sensory: u64,
    pub target_motor: u64,
    pub sensory_numerator: u64,
    pub sensory_denominator: u64,
    pub motor_numerator: u64,
    pub motor_denominator: u64,
}

impl GrowthIoRatioView {
    fn ratio_text(kind: &str, numerator: u64, denominator: u64) -> String {
        if numerator == 1 {
            format!(
                "1 {} : {} interneurons",
                kind,
                format_population_count(denominator)
            )
        } else {
            format!(
                "{}/{} {} / interneurons (1 {} : {:.2} interneurons)",
                format_population_count(numerator),
                format_population_count(denominator),
                kind,
                kind,
                denominator as f64 / numerator.max(1) as f64
            )
        }
    }

    pub fn sensory_ratio_text(&self) -> String {
        Self::ratio_text("sensory", self.sensory_numerator, self.sensory_denominator)
    }

    pub fn motor_ratio_text(&self) -> String {
        Self::ratio_text("motor", self.motor_numerator, self.motor_denominator)
    }

    pub fn population_text(&self) -> String {
        format!(
            "mature interneurons: {} | sensory: {} | motor: {} | ratio targets: sensory {} / motor {}",
            format_population_count(self.mature_interneurons),
            format_population_count(self.sensory),
            format_population_count(self.motor),
            format_population_count(self.target_sensory),
            format_population_count(self.target_motor),
        )
    }
}

fn format_population_count(value: u64) -> String {
    let digits = value.to_string();
    let first_group = digits.len() % 3;
    let first_group = if first_group == 0 { 3 } else { first_group };
    let mut result = String::with_capacity(digits.len() + digits.len() / 3);
    result.push_str(&digits[..first_group]);
    for chunk in digits[first_group..].as_bytes().chunks(3) {
        result.push(',');
        result.push_str(std::str::from_utf8(chunk).unwrap_or_default());
    }
    result
}

impl Default for GrowthIoRatioPolicy {
    fn default() -> Self {
        Self::disabled()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrowthPopulationCounts {
    pub interneurons: u64,
    pub sensory: u64,
    pub motor: u64,
}

impl GrowthPopulationCounts {
    pub const fn total(self) -> u64 {
        self.interneurons
            .saturating_add(self.sensory)
            .saturating_add(self.motor)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "shape", rename_all = "snake_case")]
pub enum RegionShape {
    Ellipsoid {
        center: [f32; 3],
        radii: [f32; 3],
    },
    #[allow(non_snake_case)]
    Torus {
        center: [f32; 3],
        R: f32,
        r: f32,
        plane: String,
    },
    Tube {
        line_from: [f32; 3],
        line_to: [f32; 3],
        radius: f32,
    },
    RepeatedEllipsoids {
        count: usize,
        center_start: [f32; 3],
        step: [f32; 3],
        radii: [f32; 3],
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BrainRegionConfig {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shape: Option<RegionShape>,
    // Backward-compatible fields for legacy configs that assume ellipsoids
    #[serde(default)]
    pub center: [f32; 3],
    #[serde(default)]
    pub radii: [f32; 3],
    /// Distribution of neuron types in this region: (type_name, probability)
    /// The f32 is the relative weight in the distribution.
    pub type_distribution: Vec<(String, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ClumpingDesign {
    None,
    HumanBrain,
    FruitFly,
    FruitFlyLarva,
    ZebraFish,
    NematodeWorm,
    Hexapod,
}

impl ClumpingDesign {
    #[allow(dead_code)]
    pub fn to_str(&self) -> &'static str {
        match self {
            Self::None => "None",
            Self::HumanBrain => "Human Brain",
            Self::FruitFly => "Fruit Fly (Adult)",
            Self::FruitFlyLarva => "Fruit Fly (Larva)",
            Self::ZebraFish => "Zebra Fish",
            Self::NematodeWorm => "Nematode Worm",
            Self::Hexapod => "Hexapod",
        }
    }
}

/// Default hidden layer count for laminar AARNN organization by clumping style.
///
/// `None` means "leave existing hidden-layer count unchanged".
pub fn default_hidden_layers_for_clumping(design: ClumpingDesign) -> Option<usize> {
    match design {
        ClumpingDesign::None => None,
        ClumpingDesign::HumanBrain => Some(6),
        ClumpingDesign::FruitFly => Some(10),
        ClumpingDesign::FruitFlyLarva => Some(10),
        ClumpingDesign::ZebraFish => Some(6),
        ClumpingDesign::NematodeWorm => Some(1),
        ClumpingDesign::Hexapod => Some(6),
    }
}

fn clamp_laminar_io_layers(cfg: &mut NetworkConfig) {
    if cfg.num_hidden_layers == 0 {
        cfg.num_hidden_layers = 1;
    }
    let max_layer = cfg.num_hidden_layers - 1;
    if let Some(l) = cfg.sensory_target_layer {
        cfg.sensory_target_layer = Some(l.min(max_layer));
    }
    if let Some(l) = cfg.output_source_layer {
        cfg.output_source_layer = Some(l.min(max_layer));
    }
}

/// Apply hidden-layer defaults implied by the current clumping style.
///
/// This updates only laminar sizing/IO-layer bounds and leaves brain regions intact.
pub fn apply_clumping_layer_defaults(cfg: &mut NetworkConfig) {
    if let Some(layers) = default_hidden_layers_for_clumping(cfg.clumping_design) {
        cfg.num_hidden_layers = layers.max(1);
        cfg.max_layers = cfg.max_layers.max(cfg.num_hidden_layers);
    }
    clamp_laminar_io_layers(cfg);
}

fn apply_human_brain_design(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Generic;
    cfg.max_total_neurons = 86_000_000_000;
    cfg.brain_regions.push(BrainRegionConfig {
        name: "Left Cortex".to_string(),
        shape: None,
        center: [-35.0, 0.0, 25.0],
        radii: [35.0, 55.0, 30.0],
        type_distribution: vec![
            ("L2_3_Pyramidal".to_string(), 0.35),
            ("L5_Pyramidal".to_string(), 0.25),
            ("L6_Corticothalamic".to_string(), 0.15),
            ("PV_Interneuron".to_string(), 0.10),
            ("SOM_Interneuron".to_string(), 0.08),
            ("VIP_Interneuron".to_string(), 0.07),
        ],
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "Right Cortex".to_string(),
        shape: None,
        center: [35.0, 0.0, 25.0],
        radii: [35.0, 55.0, 30.0],
        type_distribution: vec![
            ("L2_3_Pyramidal".to_string(), 0.35),
            ("L5_Pyramidal".to_string(), 0.25),
            ("L6_Corticothalamic".to_string(), 0.15),
            ("PV_Interneuron".to_string(), 0.10),
            ("SOM_Interneuron".to_string(), 0.08),
            ("VIP_Interneuron".to_string(), 0.07),
        ],
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "Thalamus".to_string(),
        shape: None,
        center: [0.0, -5.0, 10.0],
        radii: [12.0, 10.0, 8.0],
        type_distribution: vec![
            ("Pyramidal".to_string(), 0.85),
            ("Interneuron".to_string(), 0.15),
        ],
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "Hippocampus".to_string(),
        shape: None,
        center: [0.0, -25.0, 5.0],
        radii: [18.0, 8.0, 6.0],
        type_distribution: vec![
            ("Pyramidal".to_string(), 0.9),
            ("Interneuron".to_string(), 0.1),
        ],
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "Cerebellum".to_string(),
        shape: None,
        center: [0.0, -55.0, 0.0],
        radii: [35.0, 20.0, 15.0],
        type_distribution: vec![
            ("Pyramidal".to_string(), 0.2),
            ("Interneuron".to_string(), 0.8),
        ],
    });
}

fn apply_fruit_fly_adult_design(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Drosophila;
    cfg.max_total_neurons = 139_255;

    let optic_types = vec![
        ("sensory_spn".to_string(), 0.55),
        ("local_interneuron".to_string(), 0.30),
        ("projection_pn".to_string(), 0.10),
        ("neuromod".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "optic_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-28.0, 0.0, 0.0],
            radii: [14.0, 18.0, 14.0],
        }),
        center: [-28.0, 0.0, 0.0],
        radii: [14.0, 18.0, 14.0],
        type_distribution: optic_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "optic_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [28.0, 0.0, 0.0],
            radii: [14.0, 18.0, 14.0],
        }),
        center: [28.0, 0.0, 0.0],
        radii: [14.0, 18.0, 14.0],
        type_distribution: optic_types,
    });

    let antennal_types = vec![
        ("local_interneuron".to_string(), 0.45),
        ("projection_pn".to_string(), 0.35),
        ("sensory_spn".to_string(), 0.15),
        ("neuromod".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "antennal_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-12.0, 18.0, -2.0],
            radii: [7.0, 6.0, 6.0],
        }),
        center: [-12.0, 18.0, -2.0],
        radii: [7.0, 6.0, 6.0],
        type_distribution: antennal_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "antennal_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [12.0, 18.0, -2.0],
            radii: [7.0, 6.0, 6.0],
        }),
        center: [12.0, 18.0, -2.0],
        radii: [7.0, 6.0, 6.0],
        type_distribution: antennal_types,
    });

    let lateral_horn_types = vec![
        ("projection_pn".to_string(), 0.55),
        ("local_interneuron".to_string(), 0.30),
        ("neuromod".to_string(), 0.10),
        ("feedback_pn".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "lateral_horn_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-14.0, 10.0, 6.0],
            radii: [6.0, 8.0, 6.0],
        }),
        center: [-14.0, 10.0, 6.0],
        radii: [6.0, 8.0, 6.0],
        type_distribution: lateral_horn_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "lateral_horn_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [14.0, 10.0, 6.0],
            radii: [6.0, 8.0, 6.0],
        }),
        center: [14.0, 10.0, 6.0],
        radii: [6.0, 8.0, 6.0],
        type_distribution: lateral_horn_types,
    });

    let mushroom_body_types = vec![
        ("kenyon_cell".to_string(), 0.70),
        ("mb_input_pn".to_string(), 0.15),
        ("local_interneuron".to_string(), 0.10),
        ("neuromod".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "mushroom_body_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-8.0, 5.0, 10.0],
            radii: [6.0, 10.0, 8.0],
        }),
        center: [-8.0, 5.0, 10.0],
        radii: [6.0, 10.0, 8.0],
        type_distribution: mushroom_body_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "mushroom_body_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [8.0, 5.0, 10.0],
            radii: [6.0, 10.0, 8.0],
        }),
        center: [8.0, 5.0, 10.0],
        radii: [6.0, 10.0, 8.0],
        type_distribution: mushroom_body_types,
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "central_complex".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 0.0, 8.0],
            radii: [10.0, 10.0, 6.0],
        }),
        center: [0.0, 0.0, 8.0],
        radii: [10.0, 10.0, 6.0],
        type_distribution: vec![
            ("local_interneuron".to_string(), 0.45),
            ("projection_pn".to_string(), 0.35),
            ("neuromod".to_string(), 0.10),
            ("descending_dn".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "SEZ".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 15.0, -10.0],
            radii: [12.0, 10.0, 8.0],
        }),
        center: [0.0, 15.0, -10.0],
        radii: [12.0, 10.0, 8.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.35),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.15),
            ("descending_dn".to_string(), 0.10),
            ("neuromod".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "VNC".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: [0.0, -120.0, -8.0],
            line_to: [0.0, -40.0, -8.0],
            radius: 10.0,
        }),
        center: [0.0, -80.0, -8.0],
        radii: [10.0, 40.0, 10.0],
        type_distribution: vec![
            ("motor_premotor".to_string(), 0.45),
            ("local_interneuron".to_string(), 0.25),
            ("sensory_spn".to_string(), 0.20),
            ("descending_target".to_string(), 0.10),
        ],
    });
}

fn apply_fruit_fly_larva_design(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Drosophila;
    cfg.max_total_neurons = 3016;

    let brain_types = vec![
        ("sensory_spn".to_string(), 0.20),
        ("local_interneuron".to_string(), 0.45),
        ("projection_pn".to_string(), 0.20),
        ("neuromod".to_string(), 0.10),
        ("descending_dn".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "brain_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-8.0, 28.0, 4.0],
            radii: [7.0, 10.0, 7.0],
        }),
        center: [-8.0, 28.0, 4.0],
        radii: [7.0, 10.0, 7.0],
        type_distribution: brain_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "brain_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [8.0, 28.0, 4.0],
            radii: [7.0, 10.0, 7.0],
        }),
        center: [8.0, 28.0, 4.0],
        radii: [7.0, 10.0, 7.0],
        type_distribution: brain_types,
    });

    let mb_types = vec![
        ("kenyon_cell".to_string(), 0.75),
        ("mb_input_pn".to_string(), 0.10),
        ("local_interneuron".to_string(), 0.10),
        ("neuromod".to_string(), 0.05),
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "MB_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-6.0, 30.0, 8.0],
            radii: [4.0, 6.0, 4.0],
        }),
        center: [-6.0, 30.0, 8.0],
        radii: [4.0, 6.0, 4.0],
        type_distribution: mb_types.clone(),
    });
    cfg.brain_regions.push(BrainRegionConfig {
        name: "MB_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [6.0, 30.0, 8.0],
            radii: [4.0, 6.0, 4.0],
        }),
        center: [6.0, 30.0, 8.0],
        radii: [4.0, 6.0, 4.0],
        type_distribution: mb_types,
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "SEZ".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 18.0, -4.0],
            radii: [10.0, 8.0, 7.0],
        }),
        center: [0.0, 18.0, -4.0],
        radii: [10.0, 8.0, 7.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.35),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.15),
            ("descending_dn".to_string(), 0.10),
            ("neuromod".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "VNC".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: [0.0, -110.0, -3.0],
            line_to: [0.0, 10.0, -3.0],
            radius: 8.0,
        }),
        center: [0.0, -50.0, -3.0],
        radii: [8.0, 60.0, 8.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.20),
            ("local_interneuron".to_string(), 0.30),
            ("motor_premotor".to_string(), 0.40),
            ("relay".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "segments".to_string(),
        shape: Some(RegionShape::RepeatedEllipsoids {
            count: 10,
            center_start: [0.0, -100.0, -3.0],
            step: [0.0, 12.0, 0.0],
            radii: [6.0, 4.0, 5.0],
        }),
        center: [0.0, -46.0, -3.0],
        radii: [6.0, 54.0, 5.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.15),
            ("local_interneuron".to_string(), 0.35),
            ("motor_premotor".to_string(), 0.45),
            ("neuromod".to_string(), 0.05),
        ],
    });
}

fn apply_zebra_fish_design(cfg: &mut NetworkConfig) {
    cfg.max_total_neurons = 100_000;

    cfg.brain_regions.push(BrainRegionConfig {
        name: "olfactory_bulbs".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 58.0, 0.0],
            radii: [6.0, 4.0, 5.0],
        }),
        center: [0.0, 58.0, 0.0],
        radii: [6.0, 4.0, 5.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.40),
            ("local_interneuron".to_string(), 0.40),
            ("projection_pn".to_string(), 0.15),
            ("neuromod".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "telencephalon".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 50.0, 4.0],
            radii: [12.0, 10.0, 10.0],
        }),
        center: [0.0, 50.0, 4.0],
        radii: [12.0, 10.0, 10.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.20),
            ("local_interneuron".to_string(), 0.45),
            ("projection_pn".to_string(), 0.25),
            ("neuromod".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "diencephalon".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 40.0, 0.0],
            radii: [12.0, 10.0, 10.0],
        }),
        center: [0.0, 40.0, 0.0],
        radii: [12.0, 10.0, 10.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.15),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.30),
            ("neuromod".to_string(), 0.20),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "pretectum".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 34.0, 2.0],
            radii: [8.0, 6.0, 6.0],
        }),
        center: [0.0, 34.0, 2.0],
        radii: [8.0, 6.0, 6.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.25),
            ("local_interneuron".to_string(), 0.45),
            ("projection_pn".to_string(), 0.20),
            ("command_neuron".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "tectum_L".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [-10.0, 26.0, 8.0],
            radii: [10.0, 10.0, 8.0],
        }),
        center: [-10.0, 26.0, 8.0],
        radii: [10.0, 10.0, 8.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.45),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.15),
            ("command_neuron".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "tectum_R".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [10.0, 26.0, 8.0],
            radii: [10.0, 10.0, 8.0],
        }),
        center: [10.0, 26.0, 8.0],
        radii: [10.0, 10.0, 8.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.45),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.15),
            ("command_neuron".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "cerebellum".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 18.0, 10.0],
            radii: [12.0, 8.0, 8.0],
        }),
        center: [0.0, 18.0, 10.0],
        radii: [12.0, 8.0, 8.0],
        type_distribution: vec![
            ("granule_like".to_string(), 0.55),
            ("purkinje_like".to_string(), 0.05),
            ("local_interneuron".to_string(), 0.30),
            ("projection_pn".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "hindbrain".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 8.0, 0.0],
            radii: [14.0, 12.0, 12.0],
        }),
        center: [0.0, 8.0, 0.0],
        radii: [14.0, 12.0, 12.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.15),
            ("local_interneuron".to_string(), 0.35),
            ("projection_pn".to_string(), 0.25),
            ("motor_premotor".to_string(), 0.20),
            ("command_neuron".to_string(), 0.05),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "spinal_cord".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: [0.0, -200.0, -2.0],
            line_to: [0.0, 0.0, -2.0],
            radius: 8.0,
        }),
        center: [0.0, -100.0, -2.0],
        radii: [8.0, 100.0, 8.0],
        type_distribution: vec![
            ("sensory_spn".to_string(), 0.20),
            ("local_interneuron".to_string(), 0.30),
            ("motor_premotor".to_string(), 0.45),
            ("relay".to_string(), 0.05),
        ],
    });
}

fn apply_nematode_worm_design(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Celegans;
    cfg.max_total_neurons = 302;
    // Head ganglia (ellipsoid): center (0,7,0), radii (6,8,6)
    cfg.brain_regions.push(BrainRegionConfig {
        name: "head_ganglia".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 7.0, 0.0],
            radii: [6.0, 8.0, 6.0],
        }),
        center: [0.0, 7.0, 0.0],
        radii: [6.0, 8.0, 6.0],
        type_distribution: vec![
            ("Sensory".to_string(), 0.55),
            ("Interneuron".to_string(), 0.30),
            ("Neuromodulatory".to_string(), 0.10),
            ("Motor".to_string(), 0.05),
        ],
    });
    // Nerve ring (torus) around y ≈ 10, major R=6, minor r=1.5 in x–z plane
    cfg.brain_regions.push(BrainRegionConfig {
        name: "nerve_ring".to_string(),
        shape: Some(RegionShape::Torus {
            center: [0.0, 10.0, 0.0],
            R: 6.0,
            r: 1.5,
            plane: "x-z".to_string(),
        }),
        center: [0.0, 10.0, 0.0], // representative center
        radii: [7.5, 1.5, 7.5],   // approximate for legacy ellipsoid logic
        type_distribution: vec![
            ("Sensory".to_string(), 0.15),
            ("Interneuron".to_string(), 0.75),
            ("Neuromodulatory".to_string(), 0.10),
        ],
    });
    // Ventral nerve cord (tube) along y:15–95 at z≈−6, radius 1.2
    let v_from = [0.0, 15.0, -6.0];
    let v_to = [0.0, 95.0, -6.0];
    let v_mid = [
        (v_from[0] + v_to[0]) * 0.5,
        (v_from[1] + v_to[1]) * 0.5,
        (v_from[2] + v_to[2]) * 0.5,
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "ventral_nerve_cord".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: v_from,
            line_to: v_to,
            radius: 1.2,
        }),
        center: v_mid,
        radii: [1.2, ((v_to[1] - v_from[1]).abs()) * 0.5, 1.2],
        type_distribution: vec![
            ("Sensory".to_string(), 0.10),
            ("Interneuron".to_string(), 0.25),
            ("Motor".to_string(), 0.60),
            ("Neuromodulatory".to_string(), 0.05),
        ],
    });
    // Dorsal nerve cord (tube) along y:15–95 at z≈+6, radius 1.0
    let d_from = [0.0, 15.0, 6.0];
    let d_to = [0.0, 95.0, 6.0];
    let d_mid = [
        (d_from[0] + d_to[0]) * 0.5,
        (d_from[1] + d_to[1]) * 0.5,
        (d_from[2] + d_to[2]) * 0.5,
    ];
    cfg.brain_regions.push(BrainRegionConfig {
        name: "dorsal_nerve_cord".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: d_from,
            line_to: d_to,
            radius: 1.0,
        }),
        center: d_mid,
        radii: [1.0, ((d_to[1] - d_from[1]).abs()) * 0.5, 1.0],
        type_distribution: vec![
            ("Motor".to_string(), 0.95),
            ("Interneuron".to_string(), 0.05),
        ],
    });
    // Tail ganglia (ellipsoid) center (0,95,0), radii (5,6,5)
    cfg.brain_regions.push(BrainRegionConfig {
        name: "tail_ganglia".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 95.0, 0.0],
            radii: [5.0, 6.0, 5.0],
        }),
        center: [0.0, 95.0, 0.0],
        radii: [5.0, 6.0, 5.0],
        type_distribution: vec![
            ("Sensory".to_string(), 0.60),
            ("Interneuron".to_string(), 0.20),
            ("Motor".to_string(), 0.15),
            ("Neuromodulatory".to_string(), 0.05),
        ],
    });
}

fn apply_hexapod_design(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Hexapod;
    cfg.max_total_neurons = 120_000;

    cfg.brain_regions.push(BrainRegionConfig {
        name: "supraesophageal_ganglion".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, 8.0, 6.0],
            radii: [14.0, 10.0, 8.0],
        }),
        center: [0.0, 8.0, 6.0],
        radii: [14.0, 10.0, 8.0],
        type_distribution: vec![
            ("Sensory".to_string(), 0.30),
            ("Interneuron".to_string(), 0.45),
            ("Motor".to_string(), 0.15),
            ("Neuromodulatory".to_string(), 0.10),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "subesophageal_ganglion".to_string(),
        shape: Some(RegionShape::Ellipsoid {
            center: [0.0, -6.0, 2.0],
            radii: [12.0, 8.0, 6.0],
        }),
        center: [0.0, -6.0, 2.0],
        radii: [12.0, 8.0, 6.0],
        type_distribution: vec![
            ("Interneuron".to_string(), 0.46),
            ("Motor".to_string(), 0.34),
            ("Sensory".to_string(), 0.12),
            ("Neuromodulatory".to_string(), 0.08),
        ],
    });

    cfg.brain_regions.push(BrainRegionConfig {
        name: "thoracic_pattern_network".to_string(),
        shape: Some(RegionShape::Tube {
            line_from: [-18.0, -28.0, -2.0],
            line_to: [18.0, -28.0, -2.0],
            radius: 5.5,
        }),
        center: [0.0, -28.0, -2.0],
        radii: [18.0, 5.5, 5.5],
        type_distribution: vec![
            ("Interneuron".to_string(), 0.42),
            ("Motor".to_string(), 0.35),
            ("command_neuron".to_string(), 0.15),
            ("Neuromodulatory".to_string(), 0.08),
        ],
    });

    for (name, center) in [
        ("left_front_leg_ganglion", [20.0, 18.0, -4.0]),
        ("left_mid_leg_ganglion", [24.0, 0.0, -4.0]),
        ("left_rear_leg_ganglion", [20.0, -18.0, -4.0]),
        ("right_front_leg_ganglion", [-20.0, 18.0, -4.0]),
        ("right_mid_leg_ganglion", [-24.0, 0.0, -4.0]),
        ("right_rear_leg_ganglion", [-20.0, -18.0, -4.0]),
    ] {
        cfg.brain_regions.push(BrainRegionConfig {
            name: name.to_string(),
            shape: Some(RegionShape::Ellipsoid {
                center,
                radii: [7.0, 6.0, 5.0],
            }),
            center,
            radii: [7.0, 6.0, 5.0],
            type_distribution: vec![
                ("Sensory".to_string(), 0.22),
                ("Interneuron".to_string(), 0.38),
                ("Motor".to_string(), 0.32),
                ("Neuromodulatory".to_string(), 0.08),
            ],
        });
    }
}

pub fn apply_clumping_design(cfg: &mut NetworkConfig, design: ClumpingDesign) {
    cfg.brain_regions.clear();
    cfg.max_total_neurons = 0; // Default: no limit
    ensure_default_neuron_types(cfg);

    match design {
        ClumpingDesign::None => {}
        ClumpingDesign::HumanBrain => apply_human_brain_design(cfg),
        ClumpingDesign::FruitFly => apply_fruit_fly_adult_design(cfg),
        ClumpingDesign::FruitFlyLarva => apply_fruit_fly_larva_design(cfg),
        ClumpingDesign::ZebraFish => apply_zebra_fish_design(cfg),
        ClumpingDesign::NematodeWorm => apply_nematode_worm_design(cfg),
        ClumpingDesign::Hexapod => apply_hexapod_design(cfg),
    }
    cfg.clumping_design = design;
    match design {
        ClumpingDesign::HumanBrain => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::human_cns();
        }
        ClumpingDesign::FruitFly | ClumpingDesign::FruitFlyLarva => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::drosophila();
        }
        ClumpingDesign::ZebraFish => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::zebrafish();
        }
        ClumpingDesign::NematodeWorm => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::celegans();
        }
        ClumpingDesign::Hexapod => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::hexapod();
        }
        ClumpingDesign::None => {
            cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::unknown_network_average();
        }
    }
    apply_clumping_layer_defaults(cfg);
}

/// Compute a scale factor for region coordinates so they can be compared against
/// runtime topology coordinates (typically normalized to about [-1, 1]).
///
/// Preset region layouts (e.g., HumanBrain) are authored in large anatomical units.
/// Returning a scale here avoids hard global pulls/drift when those presets are
/// used together with normalized runtime positions.
#[cfg(feature = "growth3d")]
pub fn brain_region_space_scale(regions: &[BrainRegionConfig]) -> f32 {
    fn absorb(max_abs: &mut f32, v: f32) {
        *max_abs = max_abs.max(v.abs());
    }
    fn absorb3(max_abs: &mut f32, v: [f32; 3]) {
        absorb(max_abs, v[0]);
        absorb(max_abs, v[1]);
        absorb(max_abs, v[2]);
    }

    let mut max_abs = 0.0f32;
    for region in regions {
        absorb3(&mut max_abs, region.center);
        absorb3(&mut max_abs, region.radii);
        match &region.shape {
            Some(RegionShape::Ellipsoid { center, radii }) => {
                absorb3(&mut max_abs, *center);
                absorb3(&mut max_abs, *radii);
            }
            Some(RegionShape::Torus { center, R, r, .. }) => {
                absorb3(&mut max_abs, *center);
                absorb(&mut max_abs, *R);
                absorb(&mut max_abs, *r);
            }
            Some(RegionShape::Tube {
                line_from,
                line_to,
                radius,
            }) => {
                absorb3(&mut max_abs, *line_from);
                absorb3(&mut max_abs, *line_to);
                absorb(&mut max_abs, *radius);
            }
            Some(RegionShape::RepeatedEllipsoids {
                count,
                center_start,
                step,
                radii,
            }) => {
                absorb3(&mut max_abs, *center_start);
                absorb3(&mut max_abs, *step);
                absorb3(&mut max_abs, *radii);
                let last = count.saturating_sub(1) as f32;
                absorb(&mut max_abs, center_start[0] + step[0] * last);
                absorb(&mut max_abs, center_start[1] + step[1] * last);
                absorb(&mut max_abs, center_start[2] + step[2] * last);
            }
            None => {}
        }
    }

    if max_abs > 2.0 { 1.0 / max_abs } else { 1.0 }
}

/// Apply the baseline AARNN biomimicry profile used by UI defaults:
/// human-brain clumping + core AARNN growth/morphology/delay settings.
pub fn apply_aarnn_human_biomimicry_defaults(cfg: &mut NetworkConfig) {
    human_biomimicry_tuning(cfg);
    crate::aarnn::nmda_retune::retune_profile_nmda_for_mg_block(cfg);
}

/// The human profile's settings, which the other species profiles start from.
fn human_biomimicry_tuning(cfg: &mut NetworkConfig) {
    cfg.spike_io.profile = NetworkIoProfileSelector::Generic;
    cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::human_cns();
    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.development_growth_interval_ms = 12.0;
    cfg.development_pruning_interval_ms = 60.0;
    cfg.development_io_formation_interval_ms = 500.0;
    cfg.development_stage_mode = DevelopmentStageMode::Auto;
    cfg.development_stage = DevelopmentStage::AxonPathfinding;
    cfg.development_stage_dendrite_start_ms = 20_000.0;
    cfg.development_stage_synaptogenesis_start_ms = 70_000.0;
    cfg.development_stage_refinement_start_ms = 180_000.0;
    cfg.development_stage_myelination_start_ms = 420_000.0;

    cfg.use_aarnn_delays = true;
    cfg.aarnn_layer_depth = 5;
    cfg.aarnn_bio = AarnnBioParams::default();
    cfg.aarnn_bio.stp_enabled = true;
    cfg.aarnn_bio.neuromodulation_enabled = true;
    cfg.aarnn_bio.dendritic_active_enabled = true;
    cfg.aarnn_bio.dendritic_ca_tau_ms = 120.0;
    cfg.aarnn_bio.dendritic_plateau_tau_ms = 350.0;
    cfg.aarnn_bio.dendritic_ca_influx_gain = 0.1;
    cfg.aarnn_bio.dendritic_plateau_threshold = 1.0;
    cfg.aarnn_bio.dendritic_plateau_gain = 0.4;

    cfg.aarnn_velocity = 10.0;
    cfg.axon_velocity = 20.0;
    cfg.dend_velocity = 5.0;
    cfg.p_release_default = 0.7;
    cfg.bouton_latency_ms = 0.5;
    cfg.bouton_jitter_ms = 0.1;

    cfg.enforce_unique_geometry = true;
    cfg.use_mid_bends = true;

    cfg.aarnn_synaptic_energy_randomness = 0.1;
    cfg.aarnn_resonance_gain = 0.2;
    cfg.aarnn_resonance_decay = 0.1;
    cfg.aarnn_neuromod_baseline_dopamine = 1.0;
    cfg.aarnn_neuromod_baseline_ach = 1.0;
    cfg.aarnn_neuromod_baseline_serotonin = 1.0;
    cfg.aarnn_neuromod_dopamine_signal = NeuromodSignal::PerceptualError;
    cfg.aarnn_neuromod_ach_signal = NeuromodSignal::SensorySpikes;
    cfg.aarnn_neuromod_serotonin_signal = NeuromodSignal::Stability;
    cfg.aarnn_reward_proxy = 0.0;
    cfg.aarnn_neuromod_decay = 0.05;
    cfg.aarnn_neuromod_error_gain = 0.0;
    cfg.aarnn_neuromod_activity_gain = 0.0;
    cfg.aarnn_neuromod_stability_gain = 0.0;

    cfg.aarnn_inhibitory_fraction = 0.2;
    cfg.aarnn_dale_strictness = 0.75;
    cfg.aarnn_gap_junction_strength = 0.02;
    cfg.aarnn_gap_junction_radius = 0.2;
    cfg.aarnn_gap_junction_inhibitory_only = true;
    cfg.aarnn_nmda_voltage_sensitivity = 0.04;
    cfg.volume_transmission_enabled = true;
    cfg.volume_transmission_radius = 0.35;
    cfg.volume_transmission_strength = 0.1;
    cfg.aarnn_triplet_ltp_gain = 0.25;
    cfg.aarnn_triplet_ltd_gain = 0.15;
    cfg.aarnn_synaptic_scaling_strength = 0.02;
    cfg.aarnn_synaptic_scaling_target = 1.0;
    cfg.aarnn_apical_trunk_scale = 1.35;
    cfg.aarnn_basal_trunk_scale = 0.75;
    cfg.aarnn_apical_forward_gain = 0.85;
    cfg.aarnn_basal_forward_gain = 1.10;
    cfg.aarnn_apical_bap_gain = 1.25;
    cfg.aarnn_basal_bap_gain = 0.95;
    cfg.aarnn_apical_hebbian_mix = 0.35;
    cfg.aarnn_basal_hebbian_mix = 0.70;
    cfg.aarnn_bouton_hebbian_gain = 1.0;
    cfg.aarnn_bouton_non_hebbian_gain = 1.0;
    cfg.aarnn_distance_attenuation_per_unit = 0.15;
    cfg.aarnn_release_prob_heterogeneity = 0.1;
    cfg.aarnn_myelination_enabled = true;
    cfg.aarnn_myelination_rate = 0.003;
    cfg.aarnn_demyelination_rate = 0.0008;
    cfg.aarnn_myelination_activity_target = 0.12;
    cfg.aarnn_myelin_min_conduction_gain = 0.8;
    cfg.aarnn_myelin_max_conduction_gain = 2.2;
    cfg.aarnn_myelin_initial = 0.35;
    cfg.aarnn_import_topology_rewire_enabled = false;
    cfg.aarnn_import_topology_rewire_keep_fraction = 1.0;
    cfg.aarnn_import_topology_rewire_region_bias = 0.0;

    apply_clumping_design(cfg, ClumpingDesign::HumanBrain);
}

/// Apply one of the species/organism biomimicry presets to a full config.
pub fn apply_aarnn_biomimicry_profile_defaults(
    cfg: &mut NetworkConfig,
    profile: AarnnBiomimicryProfile,
) {
    match profile {
        AarnnBiomimicryProfile::Human => apply_aarnn_human_biomimicry_defaults(cfg),
        AarnnBiomimicryProfile::Celegans => apply_aarnn_celegans_biomimicry_defaults(cfg),
        AarnnBiomimicryProfile::Drosophila => apply_aarnn_drosophila_biomimicry_defaults(cfg),
        AarnnBiomimicryProfile::Hexapod => apply_aarnn_hexapod_biomimicry_defaults(cfg),
        AarnnBiomimicryProfile::ZebraFish => apply_aarnn_zebrafish_biomimicry_defaults(cfg),
    }
    cfg.growth_io_ratio_policy = match profile {
        AarnnBiomimicryProfile::Human => GrowthIoRatioPolicy::human_cns(),
        AarnnBiomimicryProfile::Celegans => GrowthIoRatioPolicy::celegans(),
        AarnnBiomimicryProfile::Drosophila => GrowthIoRatioPolicy::drosophila(),
        AarnnBiomimicryProfile::Hexapod => GrowthIoRatioPolicy::hexapod(),
        AarnnBiomimicryProfile::ZebraFish => GrowthIoRatioPolicy::zebrafish(),
    };
}

/// Backfill profile-specific values only for fields absent from an imported `net` JSON object.
///
/// This keeps explicitly serialized values authoritative while making older/incomplete
/// snapshots resilient when new biomimicry fields are introduced.
pub fn backfill_aarnn_biomimicry_profile_missing_fields(
    cfg: &mut NetworkConfig,
    profile: AarnnBiomimicryProfile,
    present_net_fields: &HashSet<String>,
) {
    let mut template = NetworkConfig::default();
    apply_aarnn_biomimicry_profile_defaults(&mut template, profile);

    macro_rules! backfill {
        ($field:ident) => {
            if !present_net_fields.contains(stringify!($field)) {
                cfg.$field = template.$field.clone();
            }
        };
    }

    backfill!(clumping_design);
    backfill!(io_channels_are_biological);
    backfill!(brain_regions);
    backfill!(growth_enabled);
    backfill!(growth_io_ratio_policy);
    backfill!(use_morphology);
    backfill!(morpho_growth_enabled);
    backfill!(max_layers);
    backfill!(layer_split_threshold);
    backfill!(spawn_radius);
    backfill!(new_edge_prob);
    backfill!(proximity_degree_cap);
    backfill!(development_growth_interval_ms);
    backfill!(development_pruning_interval_ms);
    backfill!(development_io_formation_interval_ms);
    backfill!(development_stage_mode);
    backfill!(development_stage);
    backfill!(development_stage_dendrite_start_ms);
    backfill!(development_stage_synaptogenesis_start_ms);
    backfill!(development_stage_refinement_start_ms);
    backfill!(development_stage_myelination_start_ms);

    backfill!(aarnn_layer_depth);
    backfill!(use_aarnn_delays);
    backfill!(aarnn_velocity);
    backfill!(axon_velocity);
    backfill!(dend_velocity);
    backfill!(p_release_default);
    backfill!(bouton_latency_ms);
    backfill!(bouton_jitter_ms);

    backfill!(aarnn_dale_strictness);
    backfill!(aarnn_inhibitory_fraction);
    backfill!(aarnn_gap_junction_strength);
    backfill!(aarnn_gap_junction_radius);
    backfill!(aarnn_gap_junction_inhibitory_only);
    backfill!(aarnn_nmda_voltage_sensitivity);
    backfill!(aarnn_nmda_gate_model);
    backfill!(aarnn_nmda_mg_mm);
    backfill!(aarnn_nmda_mg_slope_per_mv);
    backfill!(aarnn_nmda_e_rev_mv);
    backfill!(aarnn_distance_attenuation_per_unit);
    backfill!(aarnn_release_prob_heterogeneity);

    backfill!(volume_transmission_enabled);
    backfill!(volume_transmission_radius);
    backfill!(volume_transmission_strength);
    backfill!(aarnn_triplet_ltp_gain);
    backfill!(aarnn_triplet_ltd_gain);
    backfill!(aarnn_synaptic_scaling_strength);
    backfill!(aarnn_synaptic_scaling_target);
    backfill!(aarnn_apical_trunk_scale);
    backfill!(aarnn_basal_trunk_scale);
    backfill!(aarnn_apical_forward_gain);
    backfill!(aarnn_basal_forward_gain);
    backfill!(aarnn_apical_bap_gain);
    backfill!(aarnn_basal_bap_gain);
    backfill!(aarnn_apical_hebbian_mix);
    backfill!(aarnn_basal_hebbian_mix);
    backfill!(aarnn_bouton_hebbian_gain);
    backfill!(aarnn_bouton_non_hebbian_gain);

    backfill!(aarnn_myelination_enabled);
    backfill!(aarnn_myelination_rate);
    backfill!(aarnn_demyelination_rate);
    backfill!(aarnn_myelination_activity_target);
    backfill!(aarnn_myelin_min_conduction_gain);
    backfill!(aarnn_myelin_max_conduction_gain);
    backfill!(aarnn_myelin_initial);

    backfill!(perceptual_loop_enabled);
    backfill!(world_model_enabled);
    backfill!(sleep_enabled);
    backfill!(sleep_cycle_ms);
    backfill!(sleep_duration_ms);
    backfill!(theta_rhythm_enabled);
    backfill!(theta_rhythm_hz);
    backfill!(theta_rhythm_duty);
    backfill!(theta_rhythm_phase_jitter);
    backfill!(thalamic_gating_enabled);
    backfill!(spike_io);

    backfill!(aarnn_import_topology_rewire_enabled);
    backfill!(aarnn_import_topology_rewire_keep_fraction);
    backfill!(aarnn_import_topology_rewire_region_bias);

    if !present_net_fields.contains("num_hidden_layers") {
        apply_clumping_layer_defaults(cfg);
    } else {
        clamp_laminar_io_layers(cfg);
    }

    if !present_net_fields.contains("brain_regions") && cfg.clumping_design != ClumpingDesign::None
    {
        apply_clumping_design(cfg, cfg.clumping_design);
    }
}

/// Apply a C. elegans profile tuned for compact, unmyelinated circuitry with strong
/// local coupling and restrained structural development.
pub fn apply_aarnn_celegans_biomimicry_defaults(cfg: &mut NetworkConfig) {
    human_biomimicry_tuning(cfg);
    cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::celegans();
    cfg.spike_io.profile = NetworkIoProfileSelector::Celegans;
    // C. elegans imports contain 302 biological neurons. Sensory channels and
    // muscle targets are external adapters/readouts driven by that population.
    cfg.io_channels_are_biological = false;

    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.development_growth_interval_ms = 6.0;
    cfg.development_pruning_interval_ms = 30.0;
    cfg.development_io_formation_interval_ms = 350.0;
    cfg.development_stage_mode = DevelopmentStageMode::Auto;
    cfg.development_stage = DevelopmentStage::AxonPathfinding;
    cfg.development_stage_dendrite_start_ms = 2_000.0;
    cfg.development_stage_synaptogenesis_start_ms = 8_000.0;
    cfg.development_stage_refinement_start_ms = 30_000.0;
    cfg.development_stage_myelination_start_ms = 60_000.0;
    cfg.max_layers = 1;
    cfg.layer_split_threshold = 4096;
    cfg.spawn_radius = 0.045;
    cfg.new_edge_prob = 0.025;
    cfg.proximity_degree_cap = 3;

    cfg.aarnn_layer_depth = 3;
    cfg.use_aarnn_delays = true;
    cfg.aarnn_velocity = 5.5;
    cfg.axon_velocity = 6.8;
    cfg.dend_velocity = 3.6;
    cfg.p_release_default = 0.72;
    cfg.bouton_latency_ms = 0.4;
    cfg.bouton_jitter_ms = 0.05;

    cfg.aarnn_dale_strictness = 0.90;
    cfg.aarnn_inhibitory_fraction = 0.36;
    cfg.aarnn_gap_junction_strength = 0.06;
    cfg.aarnn_gap_junction_radius = 0.28;
    cfg.aarnn_gap_junction_inhibitory_only = false;
    cfg.aarnn_nmda_voltage_sensitivity = 0.02;
    cfg.aarnn_distance_attenuation_per_unit = 0.26;
    cfg.aarnn_release_prob_heterogeneity = 0.12;

    cfg.volume_transmission_enabled = true;
    cfg.volume_transmission_radius = 0.18;
    cfg.volume_transmission_strength = 0.08;
    cfg.aarnn_triplet_ltp_gain = 0.12;
    cfg.aarnn_triplet_ltd_gain = 0.08;
    cfg.aarnn_synaptic_scaling_strength = 0.03;
    cfg.aarnn_synaptic_scaling_target = 0.85;

    cfg.aarnn_myelination_enabled = false;
    cfg.aarnn_myelination_rate = 0.0;
    cfg.aarnn_demyelination_rate = 0.0;
    cfg.aarnn_myelin_min_conduction_gain = 1.0;
    cfg.aarnn_myelin_max_conduction_gain = 1.0;
    cfg.aarnn_myelin_initial = 0.0;

    cfg.perceptual_loop_enabled = true;
    cfg.world_model_enabled = false;
    cfg.sleep_enabled = true;
    cfg.sleep_cycle_ms = 180_000.0;
    cfg.sleep_duration_ms = 1200.0;
    cfg.theta_rhythm_enabled = false;
    cfg.thalamic_gating_enabled = false;

    cfg.aarnn_import_topology_rewire_enabled = true;
    cfg.aarnn_import_topology_rewire_keep_fraction = 0.74;
    cfg.aarnn_import_topology_rewire_region_bias = 0.30;

    apply_clumping_design(cfg, ClumpingDesign::NematodeWorm);
    crate::aarnn::nmda_retune::retune_profile_nmda_for_mg_block(cfg);
}

/// Apply an adult Drosophila profile with strong compartmental regional structure,
/// active plasticity, and restrained developmental growth.
pub fn apply_aarnn_drosophila_biomimicry_defaults(cfg: &mut NetworkConfig) {
    human_biomimicry_tuning(cfg);
    cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::drosophila();
    cfg.spike_io.profile = NetworkIoProfileSelector::Drosophila;

    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.development_growth_interval_ms = 8.0;
    cfg.development_pruning_interval_ms = 40.0;
    cfg.development_io_formation_interval_ms = 400.0;
    cfg.development_stage_mode = DevelopmentStageMode::Auto;
    cfg.development_stage = DevelopmentStage::AxonPathfinding;
    cfg.development_stage_dendrite_start_ms = 5_000.0;
    cfg.development_stage_synaptogenesis_start_ms = 18_000.0;
    cfg.development_stage_refinement_start_ms = 80_000.0;
    cfg.development_stage_myelination_start_ms = 160_000.0;
    cfg.max_layers = cfg.max_layers.max(8);
    cfg.spawn_radius = 0.065;
    cfg.new_edge_prob = 0.04;
    cfg.proximity_degree_cap = 5;

    cfg.aarnn_layer_depth = 4;
    cfg.use_aarnn_delays = true;
    cfg.aarnn_velocity = 8.5;
    cfg.axon_velocity = 12.0;
    cfg.dend_velocity = 4.6;
    cfg.p_release_default = 0.68;
    cfg.bouton_latency_ms = 0.45;
    cfg.bouton_jitter_ms = 0.08;

    cfg.aarnn_dale_strictness = 0.82;
    cfg.aarnn_inhibitory_fraction = 0.30;
    cfg.aarnn_gap_junction_strength = 0.03;
    cfg.aarnn_gap_junction_radius = 0.22;
    cfg.aarnn_gap_junction_inhibitory_only = false;
    cfg.aarnn_nmda_voltage_sensitivity = 0.03;
    cfg.aarnn_distance_attenuation_per_unit = 0.20;
    cfg.aarnn_release_prob_heterogeneity = 0.10;

    cfg.volume_transmission_enabled = true;
    cfg.volume_transmission_radius = 0.28;
    cfg.volume_transmission_strength = 0.09;
    cfg.aarnn_triplet_ltp_gain = 0.18;
    cfg.aarnn_triplet_ltd_gain = 0.11;
    cfg.aarnn_synaptic_scaling_strength = 0.025;
    cfg.aarnn_synaptic_scaling_target = 1.0;

    cfg.aarnn_myelination_enabled = false;
    cfg.aarnn_myelination_rate = 0.0;
    cfg.aarnn_demyelination_rate = 0.0;
    cfg.aarnn_myelin_min_conduction_gain = 1.0;
    cfg.aarnn_myelin_max_conduction_gain = 1.0;
    cfg.aarnn_myelin_initial = 0.0;

    cfg.perceptual_loop_enabled = true;
    cfg.world_model_enabled = true;
    cfg.sleep_enabled = true;
    cfg.sleep_cycle_ms = 120_000.0;
    cfg.sleep_duration_ms = 900.0;
    cfg.theta_rhythm_enabled = true;
    cfg.theta_rhythm_hz = 8.0;
    cfg.theta_rhythm_duty = 0.24;
    cfg.theta_rhythm_phase_jitter = 0.04;
    cfg.thalamic_gating_enabled = false;

    cfg.aarnn_import_topology_rewire_enabled = true;
    cfg.aarnn_import_topology_rewire_keep_fraction = 0.78;
    cfg.aarnn_import_topology_rewire_region_bias = 0.24;

    apply_clumping_design(cfg, ClumpingDesign::FruitFly);
    crate::aarnn::nmda_retune::retune_profile_nmda_for_mg_block(cfg);
}

/// Apply a six-legged hexapod profile aligned with Freenove-style locomotion:
/// compact thoracic coordination loops, no myelination, and 18 motor outputs.
pub fn apply_aarnn_hexapod_biomimicry_defaults(cfg: &mut NetworkConfig) {
    human_biomimicry_tuning(cfg);
    cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::hexapod();
    cfg.spike_io.profile = NetworkIoProfileSelector::Hexapod;

    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.development_growth_interval_ms = 7.0;
    cfg.development_pruning_interval_ms = 34.0;
    cfg.development_io_formation_interval_ms = 320.0;
    cfg.development_stage_mode = DevelopmentStageMode::Auto;
    cfg.development_stage = DevelopmentStage::AxonPathfinding;
    cfg.development_stage_dendrite_start_ms = 4_000.0;
    cfg.development_stage_synaptogenesis_start_ms = 14_000.0;
    cfg.development_stage_refinement_start_ms = 60_000.0;
    cfg.development_stage_myelination_start_ms = 130_000.0;
    cfg.max_layers = cfg.max_layers.max(6);
    cfg.spawn_radius = 0.055;
    cfg.new_edge_prob = 0.032;
    cfg.proximity_degree_cap = 4;

    cfg.aarnn_layer_depth = 4;
    cfg.use_aarnn_delays = true;
    cfg.aarnn_velocity = 7.4;
    cfg.axon_velocity = 9.2;
    cfg.dend_velocity = 4.0;
    cfg.p_release_default = 0.70;
    cfg.bouton_latency_ms = 0.35;
    cfg.bouton_jitter_ms = 0.06;

    cfg.aarnn_dale_strictness = 0.86;
    cfg.aarnn_inhibitory_fraction = 0.33;
    cfg.aarnn_gap_junction_strength = 0.04;
    cfg.aarnn_gap_junction_radius = 0.24;
    cfg.aarnn_gap_junction_inhibitory_only = false;
    cfg.aarnn_nmda_voltage_sensitivity = 0.028;
    cfg.aarnn_distance_attenuation_per_unit = 0.22;
    cfg.aarnn_release_prob_heterogeneity = 0.11;

    cfg.volume_transmission_enabled = true;
    cfg.volume_transmission_radius = 0.22;
    cfg.volume_transmission_strength = 0.07;
    cfg.aarnn_triplet_ltp_gain = 0.16;
    cfg.aarnn_triplet_ltd_gain = 0.10;
    cfg.aarnn_synaptic_scaling_strength = 0.028;
    cfg.aarnn_synaptic_scaling_target = 0.92;

    cfg.aarnn_myelination_enabled = false;
    cfg.aarnn_myelination_rate = 0.0;
    cfg.aarnn_demyelination_rate = 0.0;
    cfg.aarnn_myelin_min_conduction_gain = 1.0;
    cfg.aarnn_myelin_max_conduction_gain = 1.0;
    cfg.aarnn_myelin_initial = 0.0;

    cfg.perceptual_loop_enabled = true;
    cfg.world_model_enabled = false;
    cfg.sleep_enabled = true;
    cfg.sleep_cycle_ms = 90_000.0;
    cfg.sleep_duration_ms = 750.0;
    cfg.theta_rhythm_enabled = true;
    cfg.theta_rhythm_hz = 6.0;
    cfg.theta_rhythm_duty = 0.28;
    cfg.theta_rhythm_phase_jitter = 0.03;
    cfg.thalamic_gating_enabled = false;

    cfg.aarnn_import_topology_rewire_enabled = true;
    cfg.aarnn_import_topology_rewire_keep_fraction = 0.80;
    cfg.aarnn_import_topology_rewire_region_bias = 0.26;

    apply_clumping_design(cfg, ClumpingDesign::Hexapod);
    crate::aarnn::nmda_retune::retune_profile_nmda_for_mg_block(cfg);
}

/// Apply a larval zebrafish (*Danio rerio*) profile: myelinated vertebrate axons,
/// active theta oscillations, functional thalamic gating, and partial early-stage
/// myelination.  The spike_io profile is set to `zebrafish` so the lateral-line
/// spontaneous-discharge encoding and smooth CPG motor decoding are selected
/// automatically by `encode_profile_inputs_with` / `decode_profile_outputs`.
pub fn apply_aarnn_zebrafish_biomimicry_defaults(cfg: &mut NetworkConfig) {
    human_biomimicry_tuning(cfg);
    cfg.growth_io_ratio_policy = GrowthIoRatioPolicy::zebrafish();
    cfg.spike_io.profile = NetworkIoProfileSelector::ZebraFish;

    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.development_growth_interval_ms = 7.0;
    cfg.development_pruning_interval_ms = 35.0;
    cfg.development_io_formation_interval_ms = 380.0;
    cfg.development_stage_mode = DevelopmentStageMode::Auto;
    cfg.development_stage = DevelopmentStage::AxonPathfinding;
    cfg.development_stage_dendrite_start_ms = 4_500.0;
    cfg.development_stage_synaptogenesis_start_ms = 16_000.0;
    cfg.development_stage_refinement_start_ms = 70_000.0;
    cfg.development_stage_myelination_start_ms = 140_000.0;
    cfg.max_layers = cfg.max_layers.max(6);
    cfg.layer_split_threshold = 8192;
    cfg.spawn_radius = 0.038;
    cfg.new_edge_prob = 0.018;
    cfg.proximity_degree_cap = 4;

    // Myelinated vertebrate axons — faster than invertebrate, slower than mammal.
    cfg.aarnn_layer_depth = 4;
    cfg.use_aarnn_delays = true;
    cfg.aarnn_velocity = 8.2;
    cfg.axon_velocity = 12.5;
    cfg.dend_velocity = 4.8;
    cfg.p_release_default = 0.68;
    cfg.bouton_latency_ms = 0.30;
    cfg.bouton_jitter_ms = 0.04;

    // Vertebrate excitation/inhibition balance (~30% inhibitory interneurons).
    cfg.aarnn_dale_strictness = 0.88;
    cfg.aarnn_inhibitory_fraction = 0.30;
    cfg.aarnn_gap_junction_strength = 0.04;
    cfg.aarnn_gap_junction_radius = 0.22;
    cfg.aarnn_gap_junction_inhibitory_only = false;
    cfg.aarnn_nmda_voltage_sensitivity = 0.025;
    cfg.aarnn_distance_attenuation_per_unit = 0.20;
    cfg.aarnn_release_prob_heterogeneity = 0.14;

    cfg.volume_transmission_enabled = true;
    cfg.volume_transmission_radius = 0.15;
    cfg.volume_transmission_strength = 0.06;
    cfg.aarnn_triplet_ltp_gain = 0.14;
    cfg.aarnn_triplet_ltd_gain = 0.09;
    cfg.aarnn_synaptic_scaling_strength = 0.04;
    cfg.aarnn_synaptic_scaling_target = 0.80;

    // Larval stage: partial myelination — actively developing, not yet adult.
    cfg.aarnn_myelination_enabled = true;
    cfg.aarnn_myelination_rate = 0.0004;
    cfg.aarnn_demyelination_rate = 0.00005;
    cfg.aarnn_myelination_activity_target = 0.08;
    cfg.aarnn_myelin_min_conduction_gain = 1.0;
    cfg.aarnn_myelin_max_conduction_gain = 3.5;
    cfg.aarnn_myelin_initial = 0.40;

    // Zebrafish brain oscillatory systems.
    cfg.perceptual_loop_enabled = true;
    cfg.world_model_enabled = true;
    cfg.sleep_enabled = true;
    cfg.sleep_cycle_ms = 120_000.0; // ~2 min larval circadian cycle
    cfg.sleep_duration_ms = 800.0;
    cfg.theta_rhythm_enabled = true;
    cfg.theta_rhythm_hz = 7.0; // zebrafish hippocampal-homolog theta ~7 Hz
    cfg.theta_rhythm_duty = 0.22;
    cfg.theta_rhythm_phase_jitter = 0.04;
    cfg.thalamic_gating_enabled = true; // zebrafish has a functional thalamus equivalent

    cfg.aarnn_import_topology_rewire_enabled = true;
    cfg.aarnn_import_topology_rewire_keep_fraction = 0.78;
    cfg.aarnn_import_topology_rewire_region_bias = 0.35;

    apply_clumping_design(cfg, ClumpingDesign::ZebraFish);
    crate::aarnn::nmda_retune::retune_profile_nmda_for_mg_block(cfg);
}

/// Infer the closest biomimicry profile from a resolved network configuration.
impl NetworkConfig {
    /// Topology of a cell of `type_name`: its type's entry, else the
    /// network default, else the biomimicry profile's class.
    pub fn neuron_topology_for(&self, type_name: Option<&str>) -> NeuronTopologySpec {
        if let Some(spec) = type_name.and_then(|t| self.aarnn_neuron_topologies.get(t)) {
            if spec.class != NeuronTopology::Unknown {
                return spec.clone();
            }
        }
        let (class, basis) = match self.aarnn_neuron_topology_default {
            Some(c) if c != NeuronTopology::Unknown => (c, "network default"),
            _ => (
                NeuronTopology::for_profile(infer_biomimicry_profile(self)),
                "biomimicry profile",
            ),
        };
        NeuronTopologySpec {
            class,
            basis: basis.into(),
            ..NeuronTopologySpec::default()
        }
    }
}

pub fn infer_biomimicry_profile(cfg: &NetworkConfig) -> AarnnBiomimicryProfile {
    match cfg.spike_io.profile {
        NetworkIoProfileSelector::Celegans => return AarnnBiomimicryProfile::Celegans,
        NetworkIoProfileSelector::Drosophila => return AarnnBiomimicryProfile::Drosophila,
        NetworkIoProfileSelector::Hexapod => return AarnnBiomimicryProfile::Hexapod,
        NetworkIoProfileSelector::ZebraFish => return AarnnBiomimicryProfile::ZebraFish,
        _ => {}
    }

    match cfg.clumping_design {
        ClumpingDesign::NematodeWorm => AarnnBiomimicryProfile::Celegans,
        ClumpingDesign::FruitFly | ClumpingDesign::FruitFlyLarva => {
            AarnnBiomimicryProfile::Drosophila
        }
        ClumpingDesign::Hexapod => AarnnBiomimicryProfile::Hexapod,
        ClumpingDesign::ZebraFish => AarnnBiomimicryProfile::ZebraFish,
        _ => AarnnBiomimicryProfile::Human,
    }
}

fn ensure_default_neuron_types(cfg: &mut NetworkConfig) {
    let existing = cfg.neuron_types.len();
    add_default_neuron_types(cfg);
    // Under the Mg2+ block the cell types added here take the network's NMDA
    // ratio: a legacy-tuned configuration converted at load (or a profile)
    // has already set it to the block-equivalent value, which the 0.25
    // default (tuned under the legacy gate) is not.
    if cfg.aarnn_nmda_gate_model == NmdaGateModel::MgBlock {
        let ratio = cfg.aarnn_bio.nmda_ratio;
        for t in &mut cfg.neuron_types[existing..] {
            t.bio_params.nmda_ratio = ratio;
        }
    }
}

fn add_default_neuron_types(cfg: &mut NetworkConfig) {
    if !cfg.neuron_types.iter().any(|t| t.name == "Pyramidal") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "Pyramidal".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                synaptic_gain: 1.0,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "Interneuron") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "Interneuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "FS".to_string(),
                synaptic_gain: 1.0,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "PV_Interneuron") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "PV_Interneuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "FS".to_string(),
                synaptic_gain: 1.1,
                homeostasis_target_rate_hz: 12.0,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "SOM_Interneuron") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "SOM_Interneuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "LTS".to_string(),
                synaptic_gain: 0.9,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "VIP_Interneuron") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "VIP_Interneuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(),
                neuromodulation_enabled: true,
                synaptic_gain: 0.8,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "L2_3_Pyramidal") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "L2_3_Pyramidal".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                synaptic_gain: 1.05,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg
        .neuron_types
        .iter()
        .any(|t| t.name == "L4_SpinyStellate")
    {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "L4_SpinyStellate".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                adaptive_threshold_enabled: true,
                adaptive_threshold_increment: 1.2,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "L5_Pyramidal") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "L5_Pyramidal".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(),
                synaptic_gain: 1.2,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg
        .neuron_types
        .iter()
        .any(|t| t.name == "L6_Corticothalamic")
    {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "L6_Corticothalamic".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                synaptic_gain: 0.95,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "Sensory") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "Sensory".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(), // adapting RS for tonic + bursts
                synaptic_gain: 1.0,
                adaptive_threshold_enabled: true,
                ..AarnnBioParams::default()
            },
        });
    }
    // Fly specific types
    if !cfg.neuron_types.iter().any(|t| t.name == "sensory_spn") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "sensory_spn".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                adaptive_threshold_enabled: true,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg
        .neuron_types
        .iter()
        .any(|t| t.name == "local_interneuron")
    {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "local_interneuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "FS".to_string(),
                synaptic_gain: 0.8,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "projection_pn") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "projection_pn".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "kenyon_cell") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "kenyon_cell".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                adaptive_threshold_increment: 1.0, // higher threshold for sparse firing
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "mb_input_pn") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "mb_input_pn".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "feedback_pn") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "feedback_pn".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "neuromod") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "neuromod".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(),
                neuromodulation_enabled: true,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "motor_premotor") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "motor_premotor".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "CH".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "descending_dn") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "descending_dn".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg
        .neuron_types
        .iter()
        .any(|t| t.name == "descending_target")
    {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "descending_target".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "Motor") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "Motor".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "CH".to_string(), // rhythmic/oscillator-like
                synaptic_gain: 1.1,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "Neuromodulatory") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "Neuromodulatory".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(), // state/persistent activity
                neuromodulation_enabled: true,
                synaptic_gain: 0.9,
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "command_neuron") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "command_neuron".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "IB".to_string(),
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "granule_like") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "granule_like".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "RS".to_string(),
                adaptive_threshold_increment: 1.5, // higher for sparse firing
                ..AarnnBioParams::default()
            },
        });
    }
    if !cfg.neuron_types.iter().any(|t| t.name == "purkinje_like") {
        cfg.neuron_types.push(NeuronTypeConfig {
            name: "purkinje_like".to_string(),
            bio_params: AarnnBioParams {
                izh_preset: "FS".to_string(),
                synaptic_gain: 2.0, // strong influence
                ..AarnnBioParams::default()
            },
        });
    }
}

/// Cells whose incoming synapses learn (`NetworkConfig::aarnn_plastic_cells`).
///
/// `hidden[l][j]` marks hidden cell `j` of layer `l`, `outputs[k]` output
/// `k`; a cell missing from the lists does not learn. Indices follow the
/// built network, so growth that adds or removes cells leaves new cells
/// non-plastic, unless `newborns` is set: then a hidden cell past the end of
/// its layer's list (born after the mask was written) learns. Adult-born
/// neurons go through a critical period of enhanced plasticity; without it a
/// newborn in a masked network can never integrate by experience.
///
/// `pre_hidden[l][i]`, when given, also restricts learning by presynaptic
/// cell: a synapse from hidden cell `i` of layer `l` onto a plastic cell
/// learns only if that entry is true (cells past the list follow
/// `newborns`). Empty (default): every input of a plastic cell learns.
/// Synapse classes differ in plasticity (a Purkinje cell's parallel-fibre
/// synapses learn, its climbing fibre does not): with every input plastic,
/// a designed entry cell's own control wiring (mode drive, adaptation,
/// oscillator bias) grew to the clamp in 50 s and latched it (24 Nov).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlasticCellMask {
    pub enabled: bool,
    pub hidden: Vec<Vec<bool>>,
    pub outputs: Vec<bool>,
    pub newborns: bool,
    pub pre_hidden: Vec<Vec<bool>>,
    /// With `pre_hidden` given: whether synapses FROM newborns (cells past
    /// the list) onto plastic cells learn. Separate from `newborns` (their
    /// own inputs learn): with both on, the hexapod's niche newborns
    /// potentiated their sonar and newborn-to-newborn inputs to the cap,
    /// excited each other into saturation and held the learning-turn cell on
    /// at every distance (24 Nov). With their inputs fixed (inherited, diverse
    /// tunings) and their outputs plastic, experience selects which newborns
    /// predict the teacher.
    pub newborn_outputs: bool,
}

impl PlasticCellMask {
    /// Follow the removal of hidden cell `cell` of `layer`: later cells move
    /// down one index, so their mask entries must move with them.
    pub fn remove_hidden(&mut self, layer: usize, cell: usize) {
        for mask in [&mut self.hidden, &mut self.pre_hidden] {
            if let Some(l) = mask.get_mut(layer)
                && cell < l.len()
            {
                l.remove(cell);
            }
        }
    }

    #[inline]
    pub fn hidden_learns(&self, layer: usize, cell: usize) -> bool {
        if !self.enabled {
            return true;
        }
        match self.hidden.get(layer) {
            Some(l) => l.get(cell).copied().unwrap_or(self.newborns),
            None => self.newborns,
        }
    }

    /// Whether synapses from hidden cell `cell` of layer `layer` may learn
    /// (onto a plastic cell); see `pre_hidden`.
    #[inline]
    pub fn hidden_pre_learns(&self, layer: usize, cell: usize) -> bool {
        if !self.enabled || self.pre_hidden.is_empty() {
            return true;
        }
        match self.pre_hidden.get(layer) {
            Some(l) => l.get(cell).copied().unwrap_or(self.newborn_outputs),
            None => self.newborn_outputs,
        }
    }

    #[inline]
    pub fn output_learns(&self, cell: usize) -> bool {
        !self.enabled || self.outputs.get(cell).copied().unwrap_or(false)
    }
}

/// How long-term plasticity bounds a learning synapse
/// (`NetworkConfig::aarnn_plasticity_bound`).
///
/// `mode` "" or "global" (the default) keeps the runtime's clamp: every
/// learning synapse stays within `[w_min, w_max]` (or
/// `aarnn_plasticity_w_max`), and an imported efficacy above it can only be
/// depressed. That clamp is calibrated for designed circuits; on an imported
/// connectome, where an efficacy is the synapse count times a per-synapse
/// charge, it ratchets every strong connection down to `w_max` (BANC fly:
/// 84,767 -> 6,569 recurrent entries above 1.0 in 900 steps, D54).
///
/// `mode` "per_edge": each synapse is bounded relative to its own reference
/// efficacy `w0` (the connectome or designed weight it was built with):
/// its magnitude stays in `[lo, hi] x |w0|` with its sign kept (Dale's law),
/// and a step changes it by `|w0|` times the rule's change, so a connection
/// of many contacts changes in proportion to its contacts and every
/// connection learns at the same relative rate. Inside the window the step
/// is soft-bounded (weight-dependent STDP): potentiation scales with
/// `(1 - x)^mu` and depression with `x^mu`, `x` the position in the window
/// (van Rossum, Bi & Turrigiano 2000, J Neurosci 20:8812; Gutig et al. 2003,
/// J Neurosci 23:3697). With `lo + hi = 2` balanced potentiation and
/// depression settle at `w0`, so the built circuit is the equilibrium and
/// only biased (correlated or modulator-gated) activity moves a synapse away
/// from it. A synapse with no reference (made by growth after the references
/// were taken) keeps the global clamp, unless it already exceeds it (an
/// inherited share of a strong connection), when its first magnitude
/// becomes its reference.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlasticityBound {
    /// "" / "global" (default) or "per_edge".
    pub mode: String,
    /// Lowest magnitude, as a fraction of the reference. KC->MBON
    /// depression after dopamine pairing removes most of the response
    /// (Hige et al. 2015, Neuron 88:985).
    pub lo: f64,
    /// Highest magnitude, as a multiple of the reference. Potentiation by
    /// spike timing saturates near a doubling (Bi & Poo 1998, J Neurosci
    /// 18:10464).
    pub hi: f64,
    /// Soft-bound exponent: 0 = additive steps with hard edges, 1 =
    /// multiplicative (steps shrink linearly toward each edge).
    pub mu: f64,
}

impl Default for PlasticityBound {
    fn default() -> Self {
        Self {
            mode: String::new(),
            lo: 0.2,
            hi: 1.8,
            mu: 1.0,
        }
    }
}

impl PlasticityBound {
    /// Whether synapses are bounded relative to their own reference weight.
    #[inline]
    pub fn per_edge(&self) -> bool {
        self.mode.eq_ignore_ascii_case("per_edge")
    }
}

/// One dopamine-gated plasticity site (`NetworkConfig::aarnn_dopamine_gated_sites`):
/// the synapses from `pre` cells onto `post` cells learn under the dopamine
/// that `modulator` cells release onto each postsynaptic cell.
///
/// Built for the Drosophila mushroom body, where long-term plasticity sits
/// at Kenyon cell -> output neuron (KC->MBON) synapses and each compartment's
/// dopaminergic neurons (PAM, PPL1) gate it (Aso et al. 2014, eLife
/// 3:e04580; Hige et al. 2015, Neuron 88:985). The rule needs no
/// postsynaptic spike (KC activity paired with dopamine depresses the
/// synapse whatever the MBON does, Hige et al. 2015), and its sign follows
/// the order of the two signals: KC activity followed by dopamine depresses,
/// dopamine followed by KC activity potentiates (Handler et al. 2019, Cell
/// 178:60; event timing turns punishment to reward, Tanimoto et al. 2004,
/// Nature 430:983). Per synapse and step:
/// `dw = -eta x eta_scale x (da_j x e_i - s_i x d_j)`, with `e_i` the
/// presynaptic eligibility trace, `s_i` the presynaptic spike, `da_j` the
/// dopamine released onto postsynaptic cell `j` this step and `d_j` its
/// trace. `da_j` is the spiking of the modulator cells that synapse onto `j`,
/// weighted by their synaptic efficacy onto it, so each output neuron reads
/// its own compartment's dopamine from the connectome.
///
/// Cells are chosen by connectome cell type: `*_types` are prefixes of the
/// type field of the connectome's hidden-node labels
/// (`region:type:side:id`, e.g. "KC" matches KCg-m and KCab; "*" matches
/// every cell). The resolved
/// masks (`*_cells`, per hidden layer) are filled when the network loads,
/// or may be given directly.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DopamineGatedSite {
    pub name: String,
    pub pre_types: Vec<String>,
    pub post_types: Vec<String>,
    pub modulator_types: Vec<String>,
    /// Presynaptic eligibility time constant (ms; 0 = 2000). The pairing
    /// window of KC activity and dopamine is seconds long (Handler et al.
    /// 2019; Tanimoto et al. 2004).
    pub pre_tau_ms: f64,
    /// Dopamine trace time constant (ms; 0 = 2000).
    pub dopamine_tau_ms: f64,
    /// Factor on the network's learning rate (0 = 1).
    pub eta_scale: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pre_cells: Vec<Vec<bool>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub post_cells: Vec<Vec<bool>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modulator_cells: Vec<Vec<bool>>,
}

impl DopamineGatedSite {
    pub const DEFAULT_TAU_MS: f64 = 2000.0;

    #[inline]
    pub fn pre_tau(&self) -> f64 {
        if self.pre_tau_ms > 0.0 {
            self.pre_tau_ms
        } else {
            Self::DEFAULT_TAU_MS
        }
    }

    #[inline]
    pub fn dopamine_tau(&self) -> f64 {
        if self.dopamine_tau_ms > 0.0 {
            self.dopamine_tau_ms
        } else {
            Self::DEFAULT_TAU_MS
        }
    }

    #[inline]
    pub fn eta_factor(&self) -> f64 {
        if self.eta_scale > 0.0 {
            self.eta_scale
        } else {
            1.0
        }
    }

    #[inline]
    fn mask_has(mask: &[Vec<bool>], layer: usize, cell: usize) -> bool {
        mask.get(layer)
            .and_then(|l| l.get(cell))
            .copied()
            .unwrap_or(false)
    }

    #[inline]
    pub fn is_pre(&self, layer: usize, cell: usize) -> bool {
        Self::mask_has(&self.pre_cells, layer, cell)
    }

    #[inline]
    pub fn is_post(&self, layer: usize, cell: usize) -> bool {
        Self::mask_has(&self.post_cells, layer, cell)
    }

    #[inline]
    pub fn is_modulator(&self, layer: usize, cell: usize) -> bool {
        Self::mask_has(&self.modulator_cells, layer, cell)
    }

    /// Whether the masks are resolved (any role marked in any layer).
    pub fn resolved(&self) -> bool {
        [&self.pre_cells, &self.post_cells, &self.modulator_cells]
            .iter()
            .any(|m| !m.is_empty())
    }

    /// Fill the masks from connectome hidden-node labels (`region:type:side:id`,
    /// one list per hidden layer), matching each label's type field against
    /// the configured prefixes. Masks given directly are kept. Returns the
    /// counts of (pre, post, modulator) cells marked.
    pub fn resolve_from_labels(&mut self, hidden_nodes: &[Vec<String>]) -> (usize, usize, usize) {
        if self.resolved() {
            let count = |m: &Vec<Vec<bool>>| m.iter().flatten().filter(|x| **x).count();
            return (
                count(&self.pre_cells),
                count(&self.post_cells),
                count(&self.modulator_cells),
            );
        }
        fn cell_type(label: &str) -> &str {
            label.split(':').nth(1).unwrap_or(label)
        }
        let mark = |prefixes: &[String]| -> (Vec<Vec<bool>>, usize) {
            let mut n = 0;
            let mask = hidden_nodes
                .iter()
                .map(|layer| {
                    layer
                        .iter()
                        .map(|label| {
                            let t = cell_type(label);
                            let hit = prefixes
                                .iter()
                                .any(|p| p == "*" || (!p.is_empty() && t.starts_with(p.as_str())));
                            n += usize::from(hit);
                            hit
                        })
                        .collect()
                })
                .collect();
            (mask, n)
        };
        let (pre, n_pre) = mark(&self.pre_types);
        let (post, n_post) = mark(&self.post_types);
        let (modulator, n_mod) = mark(&self.modulator_types);
        self.pre_cells = pre;
        self.post_cells = post;
        self.modulator_cells = modulator;
        (n_pre, n_post, n_mod)
    }

    /// Drop hidden cell `cell` of layer `layer` from the masks (the cell was
    /// removed and later cells moved down one index).
    pub fn remove_cell(&mut self, layer: usize, cell: usize) {
        for mask in [
            &mut self.pre_cells,
            &mut self.post_cells,
            &mut self.modulator_cells,
        ] {
            if let Some(l) = mask.get_mut(layer)
                && cell < l.len()
            {
                l.remove(cell);
            }
        }
    }
}

/// Default `NetworkConfig::aarnn_output_min_rate_hz`.
pub const OUTPUT_MIN_RATE_HZ_DEFAULT: f32 = 0.0;

/// Configuration for the entire neural network and its simulation environment.
///
/// This struct covers everything from layer sizes and connection probabilities to
/// advanced 3D growth and morphological developmental parameters.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NetworkConfig {
    /// Number of sensory input channels. Legacy profiles may account for these
    /// channels as neurons; connectome profiles can mark them as external I/O
    /// with `io_channels_are_biological`.
    pub num_sensory_neurons: usize,
    /// Number of hidden layers in the network. In the classic matrix path, this is fixed.
    /// With `growth3d` enabled, this can be an initial value.
    pub num_hidden_layers: usize,
    /// Initial number of neurons per hidden layer.
    pub num_hidden_per_layer_initial: usize,
    /// Number of output/readout channels. Legacy profiles may account for these
    /// channels as neurons; connectome profiles can use them as motor/effector
    /// readouts driven by biological neurons.
    pub num_output_neurons: usize,
    /// Whether sensory and output channels are biological neurons for counting
    /// and growth limits. This remains true by default for compatibility with
    /// existing network profiles. A connectome import sets it false when I/O
    /// channels are external adapters/readouts.
    pub io_channels_are_biological: bool,
    /// Maximum total number of biological neurons allowed in the network when
    /// I/O channels are external, otherwise the legacy sensory + hidden + output
    /// total. If 0, no limit is enforced.
    pub max_total_neurons: u64,
    /// Probability of a synapse being created between an input neuron and a neuron
    /// in the first hidden layer during initialization.
    pub p_in: f64,
    /// Probability of a synapse being created between neurons in adjacent hidden layers.
    pub p_hidden: f64,
    /// Probability of a synapse being created between a neuron in the last hidden layer
    /// and an output neuron.
    pub p_out: f64,
    /// GA local evaluation stall timeout in seconds.
    pub ga_stall_timeout_secs: u64,

    /// Target hidden layer index for sensory inputs. If None, uses model-specific defaults.
    pub sensory_target_layer: Option<usize>,
    /// Source hidden layer index for output neurons. If None, uses model-specific defaults.
    pub output_source_layer: Option<usize>,

    /// Defined brain regions for multi-area clumping and type allocation.
    pub brain_regions: Vec<BrainRegionConfig>,
    /// Selected clumping design preset.
    pub clumping_design: ClumpingDesign,
    /// Available neuron types and their biological parameters.
    pub neuron_types: Vec<NeuronTypeConfig>,

    /// Profile-specific controller for adding sensory and motor neurons as the
    /// hidden/interneuron population develops.  Known profiles use their
    /// mapped populations; an unknown network uses the average of the
    /// independent human, C. elegans, Drosophila and zebrafish source types.
    #[serde(default = "GrowthIoRatioPolicy::unknown_network_average")]
    pub growth_io_ratio_policy: GrowthIoRatioPolicy,

    // --- Growth (3D topology) Parameters ---
    // These are effective when the project is built with the "growth3d" feature.
    /// Master toggle for dynamic 3D growth in the Runner.
    pub growth_enabled: bool,
    /// Maximum number of hidden layers allowed when growing the network dynamically.
    pub max_layers: usize,
    /// Firing rate threshold (Exponential Moving Average) that triggers a neuron to
    /// "spawn" a new child neuron if it remains saturated.
    pub saturation_threshold: f32,
    /// Time window (ms) for calculating the EMA of the firing rate.
    pub saturation_window_ms: f32,
    /// Cooldown period (ms) for a specific neuron after it has successfully spawned.
    pub growth_cooldown_ms: f32,
    /// Radial distance from the parent neuron within which the new neuron is placed.
    pub spawn_radius: f32,
    /// Probability that a portion of the parent's incoming synaptic weights are
    /// migrated to the new child neuron.
    pub migrate_in_prob: f32,
    /// Probability that a portion of the parent's outgoing synaptic weights are
    /// migrated to the new child neuron.
    pub migrate_out_prob: f32,
    /// Probability of creating additional edges between the new neuron and its neighbors.
    pub new_edge_prob: f32,
    /// Scale of every synapse a newborn neuron receives at random (input,
    /// output and new hidden edges are drawn from 0.05-0.25 and multiplied by
    /// this). 1.0 keeps the historical strength. Designed circuits set it
    /// small, so newborns start nearly silent and gain influence only through
    /// experience: at full strength 42 newborns wired into a designed
    /// hexapod CPG drove every motor output to saturation in 3 s (24 Nov).
    pub growth_new_synapse_scale: f64,
    /// Where a new neuron (spontaneous or activity-triggered) is placed among
    /// the free candidate locations around its parent's layer band and
    /// column, scored by the local energy field (activity, morphology,
    /// ambient): "high" (default) the highest-energy location, "low" the
    /// lowest, "mid" the location nearest the midpoint between the highest-
    /// and lowest-energy ones (user's comparison, 24 Nov).
    pub growth_placement_mode: String,
    /// While growth is on, every step tops up any sensory channel with no
    /// hidden target (1 wire) and any output with too few hidden inputs (8-32
    /// for invertebrates) with random 0.1-0.4 wires to the nearest cells. That
    /// floor bootstraps random networks; a designed circuit already has its
    /// connectome's IO, and the extra wires saturated every servo of the
    /// Freenove hexapod CPG and killed its swing rhythm even with no newborn
    /// (24 Nov, measured). Designed circuits set it false.
    pub growth_io_floor_enabled: bool,
    /// Cell type of a new neuron whose location has no brain region with a
    /// type distribution (designed circuits have no `brain_regions`). Empty
    /// (default) keeps the old fallback: a canonical laminar type if the
    /// network has one, else `aarnn_bio`. Designed circuits name an immature
    /// graded interneuron (no tonic drive, ~0.4 Hz release at rest): with the
    /// template's spiking `aarnn_bio` their newborns fired at ~250 Hz and
    /// saturated every hexapod servo through near-silent synapses (24 Nov).
    pub growth_newborn_type: String,
    /// Scale of synapses INTO a newborn (sensory contacts, inherited inputs,
    /// the parent's recurrent inputs); negative (default) = the same as
    /// `growth_new_synapse_scale`, which then scales its outputs only. Adult-
    /// born neurons receive input before their output synapses mature: a
    /// newborn with real inputs and silent outputs takes part in the
    /// network's activity without driving it, so experience (plasticity) can
    /// select which of its outputs grow.
    pub growth_new_input_synapse_scale: f64,
    /// A newborn inherits its parent's sensory inputs (lineage: clonally
    /// related neurons share input selectivity), each scaled by the input
    /// scale and jittered 0.5-1.5x, so it shares the parent's modality with
    /// its own sensitivity. Default false (one contact to the nearest
    /// unused sensory channel).
    pub growth_inherit_sensory_inputs: bool,
    /// Neurogenic niche: `growth_parent_cells[l][j]` marks hidden cells that
    /// may give rise to new neurons (by saturation or spontaneously). Empty
    /// (default): every cell. Cells past the list (newborns) do not divide.
    /// Adult neurogenesis is confined to niches (dentate gyrus, olfactory
    /// bulb; the mushroom-body Kenyon cells in insects). Without one, the
    /// designed hexapod's always-saturated CPG cells (first in index order)
    /// fathered all 151 newborns and none joined the learning circuit (24 Nov).
    pub growth_parent_cells: Vec<Vec<bool>>,
    /// A newborn takes its parent's cell type (clonal identity: sister
    /// neurons share their parent's type, as mushroom-body Kenyon-cell clones
    /// do) instead of `growth_newborn_type`. With inherited, jittered inputs
    /// (`growth_inherit_sensory_inputs`) a sharply tuned relay's daughters get
    /// their own thresholds: new tunings, off beyond them. Newborns of a
    /// generic graded type responded weakly at every distance, so teacher-
    /// gated learning strengthened all of them and the learning-turn cell
    /// fired everywhere (hexapod, 24 Nov). Default false.
    pub growth_newborn_inherit_type: bool,
    /// Number of neurons in a layer that triggers a potential layer split.
    pub layer_split_threshold: usize,
    /// Global cooldown (ms) to prevent a burst of growth events across the entire network.
    pub global_growth_cooldown_ms: f32,
    /// Minimum interval (ms) between structural growth scans and spawn scheduling.
    /// This decouples fast spike traversal from slower developmental updates.
    pub development_growth_interval_ms: f32,
    /// Policy mode for section-aligned developmental stage progression.
    pub development_stage_mode: DevelopmentStageMode,
    /// Active developmental stage used when `development_stage_mode` is `Manual`.
    pub development_stage: DevelopmentStage,
    /// Auto-stage transition boundary (ms): section 9 -> section 10.
    pub development_stage_dendrite_start_ms: f32,
    /// Auto-stage transition boundary (ms): section 10 -> section 11.
    pub development_stage_synaptogenesis_start_ms: f32,
    /// Auto-stage transition boundary (ms): section 11 -> section 12.
    pub development_stage_refinement_start_ms: f32,
    /// Auto-stage transition boundary (ms): section 12 -> section 13.
    pub development_stage_myelination_start_ms: f32,
    /// Maximum number of proximity-biased edges created during a single spawn event.
    pub proximity_degree_cap: usize,

    // --- Morphology & AARNN (Adaptive Axonal-Relay Neural Network) Parameters ---
    /// Toggle for using the detailed morphological data model and AARNN conduction.
    pub use_morphology: bool,
    /// Default signal propagation velocity (units/ms) for axons/dendrites.
    pub aarnn_velocity: f32,
    /// Specific axonal conduction velocity. Falls back to `aarnn_velocity` if ≤ 0.
    pub axon_velocity: f32,
    /// Specific dendritic conduction velocity. Falls back to `aarnn_velocity` if ≤ 0.
    pub dend_velocity: f32,
    /// Baseline probability of neurotransmitter release at a synaptic bouton.
    pub p_release_default: f32,
    /// Whether to simulate discrete time delays based on physical connection lengths.
    pub use_aarnn_delays: bool,
    /// Fixed latency (ms) added at each synaptic bouton (synaptic cleft delay).
    pub bouton_latency_ms: f32,
    /// Magnitude of random jitter (± ms) added to the bouton latency.
    pub bouton_jitter_ms: f32,
    /// How the axonal conduction length behind a morphological synapse's
    /// delay is measured ([`AxonDelayModel`]). `None` (absent from the
    /// document) is resolved where the configuration is used: a new network
    /// takes [`AxonDelayModel::Path`], a snapshot written before this field
    /// existed [`AxonDelayModel::Straight`], and a configuration applied to a
    /// running network keeps the network's model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub axon_delay_model: Option<AxonDelayModel>,
    /// Where axonal myelin is kept ([`MyelinModel`]). `None` (absent from
    /// the document) is [`MyelinModel::PerSegment`]; a snapshot written
    /// before this field existed has its per-synapse myelin moved onto the
    /// axon segments when it loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub myelin_model: Option<MyelinModel>,

    // --- Geometry & Physics Constraints ---
    /// If true, the system ensures neurons and segments do not occupy the same 3D space.
    pub enforce_unique_geometry: bool,
    /// Minimum allowed 3D distance between neurons within the same layer.
    pub min_node_sep: f32,
    /// Minimum allowed 3D distance between segment endpoints within a single neuron.
    pub min_segment_sep: f32,
    /// Distance along the connection vector to offset the synapse site from the soma.
    pub synapse_offset: f32,
    /// Maximum number of attempts to find a valid, non-colliding position for a new node.
    pub max_place_tries: usize,
    /// Number of iterations for the iterative relaxation pass to resolve geometric conflicts.
    pub relax_iters: usize,
    /// Maximum displacement per relaxation iteration.
    pub relax_step: f32,
    /// Minimum 3D distance between any two connection segments to prevent intersection.
    pub seg_eps: f32,
    /// Attempts to reroute or "bend" a path to avoid collisions with other segments.
    pub max_reroute_tries: usize,
    /// If true, use mid-point bends in connections to avoid obstacle occupancy.
    pub use_mid_bends: bool,

    // --- Morphological Development (AARNN-specific) ---
    /// Enable dynamic growth and retraction of axons and dendrites during simulation.
    pub morpho_growth_enabled: bool,
    /// Whether morphological growth may move an existing synapse to a closer
    /// target (a capped sensory channel or output trades its farthest synapse
    /// for a new contact; the post-fallback planner moves sensory and output
    /// synapses to nearer cells). Default true. Designed circuits set false:
    /// migration moved the Freenove hexapod CPG's premotor synapses onto
    /// other servos (~560 in 120 s) and the walk stalled (24 Nov).
    pub morpho_synapse_migration_enabled: bool,
    /// EMA window (ms) for tracking synaptic activity, which drives morphological changes.
    pub synaptic_energy_window_ms: f32,
    /// Radius within which "synaptic energy" from active synapses attracts dendrite growth.
    pub energy_attraction_radius: f32,
    /// Scaling factor for the spatial decay of the energy attraction field.
    pub energy_kernel_k: f32,
    /// Probability of a neuron sprouting a new dendritic branch per simulation step.
    pub dendrite_sprout_prob: f32,
    /// Degree of randomness in the initial synaptic energy levels.
    pub aarnn_synaptic_energy_randomness: f32,
    /// Enable cyclic perceptual loop with prediction and update (AARNN).
    pub perceptual_loop_enabled: bool,
    /// Learning rate for sensory prediction update (0..1).
    pub perceptual_prediction_lr: f32,
    /// Per-step decay applied to prediction state (0..1).
    pub perceptual_prediction_decay: f32,
    /// Threshold for predicted sensory spikes (0..1).
    pub perceptual_prediction_threshold: f32,
    /// Gain applied to prediction error to drive hidden layer 0.
    pub perceptual_error_gain: f32,
    /// Blend factor for output-driven prediction (0..1).
    pub perceptual_feedback_gain: f32,
    /// Enable low-dimensional world-model phase-space state (AARNN).
    pub world_model_enabled: bool,
    /// Dimension of the world-model state vector.
    pub world_model_dim: usize,
    /// EMA decay applied to the world-model state (0..1).
    pub world_model_decay: f32,
    /// Enable sleep/dream cycles (AARNN).
    pub sleep_enabled: bool,
    /// Sleep cycle length in milliseconds.
    pub sleep_cycle_ms: f32,
    /// Sleep duration per cycle in milliseconds.
    pub sleep_duration_ms: f32,
    /// Probability of replaying sensory history during sleep (0..1).
    pub sleep_dream_replay_prob: f32,
    /// Threshold for dream spikes from predictions (0..1).
    pub sleep_dream_threshold: f32,
    /// Consolidation gain applied during sleep (0..1).
    pub sleep_consolidation_gain: f32,
    /// Enable a global theta rhythm drive as a deterministic alternative to random spiking.
    pub theta_rhythm_enabled: bool,
    /// Theta rhythm frequency in Hz.
    pub theta_rhythm_hz: f32,
    /// Fraction of the theta cycle that is "active" (0..1).
    pub theta_rhythm_duty: f32,
    /// Current injected into hidden layer 0 during the active theta phase.
    pub theta_rhythm_drive: f32,
    /// Phase jitter across neurons (0..1), 0 = fully synchronized.
    pub theta_rhythm_phase_jitter: f32,
    /// Enable thalamic gating of sensory inputs (AARNN).
    pub thalamic_gating_enabled: bool,
    /// Thalamic gating frequency in Hz.
    pub thalamic_gate_hz: f32,
    /// Fraction of the gating cycle that is open (0..1).
    pub thalamic_gate_duty: f32,
    /// Minimum pass-through probability during the closed phase (0..1).
    pub thalamic_gate_floor: f32,
    /// Ambient energy level in the environment that influences growth.
    pub aarnn_ambient_energy_level: f32,
    /// Resonance gain for pseudo-spontaneous spiking driven by recent activity.
    pub aarnn_resonance_gain: f32,
    /// EMA decay for resonance state readout (0..1).
    pub aarnn_resonance_decay: f32,
    /// Neuromodulator baseline for dopamine (0..1+).
    pub aarnn_neuromod_baseline_dopamine: f32,
    /// Neuromodulator baseline for acetylcholine (0..1+).
    pub aarnn_neuromod_baseline_ach: f32,
    /// Neuromodulator baseline for serotonin (0..1+).
    pub aarnn_neuromod_baseline_serotonin: f32,
    /// Dopamine signal source for neuromodulation.
    pub aarnn_neuromod_dopamine_signal: NeuromodSignal,
    /// Acetylcholine signal source for neuromodulation.
    pub aarnn_neuromod_ach_signal: NeuromodSignal,
    /// Serotonin signal source for neuromodulation.
    pub aarnn_neuromod_serotonin_signal: NeuromodSignal,
    /// Reward proxy value (0..1) used when RewardProxy is selected (bias added to external reward).
    pub aarnn_reward_proxy: f32,
    /// EMA decay for neuromodulator state (0..1).
    pub aarnn_neuromod_decay: f32,
    /// Gain applied to the selected dopamine signal (0..1+).
    pub aarnn_neuromod_error_gain: f32,
    /// Gain applied to the selected acetylcholine signal (0..1+).
    pub aarnn_neuromod_activity_gain: f32,
    /// Gain applied to the selected serotonin signal (0..1+).
    pub aarnn_neuromod_stability_gain: f32,
    /// Neuromodulators act on synaptic transmission (depth >= 1): postsynaptic
    /// efficacy from DA/5-HT/NA (receptor sensitivities in the bio params) and
    /// dynamic ACh excitability; from depth 2 also per-type receptors and the
    /// presynaptic release probability. Neutral at baseline levels.
    pub aarnn_neuromod_transmission_enabled: bool,
    /// Noradrenaline (octopamine/tyramine in invertebrates) baseline level.
    pub aarnn_neuromod_baseline_noradrenaline: f32,
    /// Environmental and cellular drive of the levels (food, light, heat,
    /// noxious input, energy reserve, activity, novelty, modulatory cells).
    pub aarnn_neuromod_env_enabled: bool,
    /// External reward -> dopamine.
    pub aarnn_neuromod_reward_dopamine_gain: f32,
    /// Food sensing (taste, attractant odour) -> dopamine.
    pub aarnn_neuromod_food_dopamine_gain: f32,
    /// Food sensing -> serotonin (feeding state; C. elegans NSM).
    pub aarnn_neuromod_food_serotonin_gain: f32,
    /// Energy-reserve (satiety / battery) sensing -> serotonin.
    pub aarnn_neuromod_energy_serotonin_gain: f32,
    /// Light sensing -> serotonin.
    pub aarnn_neuromod_light_serotonin_gain: f32,
    /// Heat sensing -> noradrenaline (arousal).
    pub aarnn_neuromod_heat_noradrenaline_gain: f32,
    /// Noxious / repellent sensing -> noradrenaline.
    pub aarnn_neuromod_noxious_noradrenaline_gain: f32,
    /// Motor output activity -> dopamine (vigour).
    pub aarnn_neuromod_activity_dopamine_gain: f32,
    /// Sensory novelty (change of sensory activity from its slow mean) -> noradrenaline.
    pub aarnn_neuromod_novelty_noradrenaline_gain: f32,
    /// Modulatory cells (dopaminergic, serotonergic, noradrenergic /
    /// octopaminergic, cholinergic by type or region name) -> their pool,
    /// per unit fraction of the pool's cells active.
    pub aarnn_neuromod_cell_release_gain: f32,
    /// Slow mean time constant for sensory novelty (ms).
    pub aarnn_neuromod_novelty_tau_ms: f32,
    /// Presynaptic (bouton) release-probability sensitivity to dopamine (depth >= 2).
    pub aarnn_neuromod_presynaptic_dopamine: f32,
    /// Presynaptic release sensitivity to serotonin (5-HT1B autoreceptor depression).
    pub aarnn_neuromod_presynaptic_serotonin: f32,
    /// Presynaptic release sensitivity to noradrenaline.
    pub aarnn_neuromod_presynaptic_noradrenaline: f32,
    /// Bounds of the postsynaptic efficacy and presynaptic release factors.
    pub aarnn_neuromod_efficacy_min: f32,
    pub aarnn_neuromod_efficacy_max: f32,
    /// Optional per-sensory-neuron modality tags (`light`, `heat`, `food`,
    /// `noxious`, `energy`, `other`) written by network builders; when empty
    /// the runner classifies sensory cells from their region / type names.
    pub aarnn_sensory_modalities: Vec<String>,
    /// Rate (Hz per cell) at which a motor or modulatory population counts as
    /// fully driving its modulator (drives are rate / this, at most 1).
    pub aarnn_neuromod_ref_rate_hz: f32,
    /// Rate (Hz per cell) at which a sensory population counts as fully
    /// driving its modulator (sensory transducers fire up to ~500 events/s).
    pub aarnn_neuromod_sensory_ref_rate_hz: f32,
    /// Thermosensors report temperature (mid-range = the temperature the body
    /// is adapted to): heat drives noradrenaline by its deviation from a slow
    /// adapted mean with this time constant (ms), as AFD-like cells adapt.
    pub aarnn_neuromod_thermal_adapt_tau_ms: f32,
    /// Time constants (ms) with which each pool follows its environmental and
    /// cellular drive (biological release and clearance: phasic dopamine
    /// ~200 ms, serotonin ~1 s, noradrenaline ~300 ms, acetylcholine ~100 ms).
    pub aarnn_neuromod_tau_dopamine_ms: f32,
    pub aarnn_neuromod_tau_serotonin_ms: f32,
    pub aarnn_neuromod_tau_noradrenaline_ms: f32,
    pub aarnn_neuromod_tau_acetylcholine_ms: f32,
    /// Fraction of presynaptic neurons treated as inhibitory for Dale-style sign constraints (0..1).
    pub aarnn_inhibitory_fraction: f32,
    /// Strength of Dale-style sign enforcement on synapses (0 = disabled, 1 = strict).
    pub aarnn_dale_strictness: f32,
    /// Electrical coupling strength between neurons in the same hidden layer (gap-junction-like).
    pub aarnn_gap_junction_strength: f32,
    /// Neuron topology of cells without a per-type entry (`None`: the
    /// biomimicry profile's class, e.g. unipolar for the fly).
    pub aarnn_neuron_topology_default: Option<NeuronTopology>,
    /// Neuron topology per cell type name (imported circuits infer it from
    /// each type's reconstructed morphologies).
    pub aarnn_neuron_topologies: std::collections::BTreeMap<String, NeuronTopologySpec>,
    /// Locality radius for electrical coupling in normalized space; if <= 0, falls back to layer-mean coupling.
    pub aarnn_gap_junction_radius: f32,
    /// If true, electrical coupling is applied only among inhibitory-like neuron types.
    pub aarnn_gap_junction_inhibitory_only: bool,
    /// Slope (per mV) of the legacy NMDA input sigmoid centred at -40 mV.
    /// Used only when `aarnn_nmda_gate_model` is `legacy_input_sigmoid`
    /// (0 disables that gate); the Mg2+ block ignores it. Kept in presets and
    /// snapshots so the legacy form reproduces them unchanged.
    pub aarnn_nmda_voltage_sensitivity: f32,
    /// Voltage dependence of the NMDA branch: `legacy_input_sigmoid`
    /// (the default; see [`NmdaGateModel`]), `mg_block` or `ungated`.
    pub aarnn_nmda_gate_model: NmdaGateModel,
    /// Extracellular Mg2+ for the NMDA Mg2+ block (mM). Default 1.0 (Jahr &
    /// Stevens 1990); bounded to 0..10 mM when used. Lower values unblock
    /// more NMDA current at rest.
    pub aarnn_nmda_mg_mm: f64,
    /// Voltage slope of the Mg2+ block (per mV). Default 0.062 (Jahr &
    /// Stevens 1990); bounded to 0.03..0.12 per mV when used.
    pub aarnn_nmda_mg_slope_per_mv: f64,
    /// NMDA reversal potential (mV). Default 0; bounded to -10..10 mV when
    /// used.
    pub aarnn_nmda_e_rev_mv: f64,
    /// How excitatory and inhibitory synaptic input reach the membrane:
    /// `net` (the default, legacy) or `separate` (separate receptor channels,
    /// conductance-based); see [`SynapticIntegration`].
    pub aarnn_synaptic_integration: SynapticIntegration,
    /// Enable neuromodulator volume transmission (diffusive local field).
    pub volume_transmission_enabled: bool,
    /// Spatial radius for local neuromodulator diffusion.
    pub volume_transmission_radius: f32,
    /// Gain applied to local volume-transmission modulation.
    pub volume_transmission_strength: f32,
    /// Additional potentiation gain for triplet-like STDP modulation.
    pub aarnn_triplet_ltp_gain: f32,
    /// Additional depression gain for triplet-like STDP modulation.
    pub aarnn_triplet_ltd_gain: f32,
    /// Strength of per-neuron synaptic scaling after plastic updates.
    pub aarnn_synaptic_scaling_strength: f32,
    /// Target summed absolute incoming synaptic strength used by synaptic scaling.
    pub aarnn_synaptic_scaling_target: f32,
    /// Relative scale for apical trunk length (from soma) when building dendritic arbors.
    pub aarnn_apical_trunk_scale: f32,
    /// Relative scale for basal trunk length (from soma) when building dendritic arbors.
    pub aarnn_basal_trunk_scale: f32,
    /// Gain applied to forward propagation through apical dendritic boutons.
    pub aarnn_apical_forward_gain: f32,
    /// Gain applied to forward propagation through basal dendritic boutons.
    pub aarnn_basal_forward_gain: f32,
    /// Gain applied to backpropagating AP (bAP) coupling on apical dendritic boutons.
    pub aarnn_apical_bap_gain: f32,
    /// Gain applied to backpropagating AP (bAP) coupling on basal dendritic boutons.
    pub aarnn_basal_bap_gain: f32,
    /// Hebbian mixing factor (0..1) for apical dendritic boutons (spines).
    pub aarnn_apical_hebbian_mix: f32,
    /// Hebbian mixing factor (0..1) for basal dendritic boutons (spines).
    pub aarnn_basal_hebbian_mix: f32,
    /// Global gain for the Hebbian component in dendritic bouton plasticity.
    pub aarnn_bouton_hebbian_gain: f32,
    /// Global gain for the non-Hebbian component in dendritic bouton plasticity.
    pub aarnn_bouton_non_hebbian_gain: f32,
    /// Per-unit-length attenuation factor for morphology-aware transmission.
    pub aarnn_distance_attenuation_per_unit: f32,
    /// Per-synapse release-probability heterogeneity around `p_release_default` (0..1).
    pub aarnn_release_prob_heterogeneity: f32,
    /// Enable activity-dependent myelination / demyelination of conduction.
    pub aarnn_myelination_enabled: bool,
    /// Myelin growth rate per ms above the activity target (of an axon's
    /// segments, or of a synapse in the legacy model).
    pub aarnn_myelination_rate: f32,
    /// Myelin decay rate per ms below the activity target.
    pub aarnn_demyelination_rate: f32,
    /// Activity target above which myelin tends to increase: the axon's
    /// presynaptic spike trace per segment, the pre x post trace product
    /// per synapse in the legacy model.
    pub aarnn_myelination_activity_target: f32,
    /// Minimum conduction gain for poorly myelinated pathways.
    pub aarnn_myelin_min_conduction_gain: f32,
    /// Maximum conduction gain for highly myelinated pathways.
    pub aarnn_myelin_max_conduction_gain: f32,
    /// Myelin in [0,1] at the onset of myelination: of every myelinatable
    /// axon segment ([`MyelinModel::PerSegment`]), or of every synapse
    /// ([`MyelinModel::PerSynapseLegacy`]).
    pub aarnn_myelin_initial: f32,
    /// Enable deterministic topology-aware sparse rewiring when importing snapshots.
    pub aarnn_import_topology_rewire_enabled: bool,
    /// Fraction of compatibility-scored synapses retained during import rewiring (0,1].
    pub aarnn_import_topology_rewire_keep_fraction: f32,
    /// Strength of region/type compatibility bias during import rewiring.
    pub aarnn_import_topology_rewire_region_bias: f32,
    /// Factor by which local activity stabilizes and strengthens a synapse.
    pub synaptic_stabilization_strength: f32,
    /// Maximum distance between a dendrite bouton and an axon for synapse formation.
    pub axon_contact_dist: f32,
    /// Rate at which component activity (and physical size) decays when inactive.
    pub component_decay_rate: f32,
    /// Growth rate of the main dendritic trunk.
    pub trunk_growth_rate: f32,
    /// Growth rate of dendritic branches.
    pub branch_growth_rate: f32,
    /// Growth rate of synaptic boutons.
    pub bouton_growth_rate: f32,
    /// Maximum physical length for a single segment (axon or dendrite).
    pub max_segment_length: f32,
    /// Strength of repulsion forces between different neurons/components.
    pub spatial_repulsion_strength: f32,
    /// Strength of attractive "clumping" force between neurons.
    pub spatial_clumping_strength: f32,
    /// Enable columnar organization forces (AARNN).
    pub columnar_enabled: bool,
    /// Column spacing in the lateral (column) plane of the laminar layout.
    pub columnar_spacing: f32,
    /// Axis that carries hidden-layer depth in the default AARNN layout.
    /// See [`AarnnLaminarAxis`]. Absent from configs and snapshots written
    /// before 3 Dec 2026, which resolve to [`AarnnLaminarAxis::Auto`].
    #[serde(default, skip_serializing_if = "AarnnLaminarAxis::is_auto")]
    pub aarnn_laminar_axis: AarnnLaminarAxis,
    /// One-shot relayout of an imported legacy-layout topology (default
    /// off). When a snapshot whose layers lie along x
    /// ([`AarnnLaminarAxis::LegacyX`]) is imported with this set, every
    /// hidden cell keeps its identity, layer, synapses and weights, but moves
    /// to the dorsoventral laminar layout: each layer then spans both
    /// hemispheres, and region and area labels are recomputed. A topology
    /// already on [`AarnnLaminarAxis::DepthZ`] is left alone, so the flag is
    /// safe to leave set.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub aarnn_relayout_laminae_on_import: bool,
    /// Column attraction strength.
    pub columnar_strength: f32,
    /// Column center jitter (0..1) as a fraction of spacing.
    pub columnar_jitter: f32,
    /// Target neuron density the network tries to maintain through spatial forces.
    pub density_target: f32,
    /// Proportional gain for the skull-membrane PID controller.
    pub skull_pid_kp: f32,
    /// Integral gain for the skull-membrane PID controller.
    pub skull_pid_ki: f32,
    /// Derivative gain for the skull-membrane PID controller.
    pub skull_pid_kd: f32,
    /// Frequency of spontaneous neuron generation in the hidden layers (ms).
    pub spontaneous_neuron_interval_ms: f32,
    /// Delay (ms) before a "dead" neuron (no connections) is removed from the simulation.
    pub neuron_removal_delay_ms: f32,
    /// Minimum interval (ms) between pruning/shrinkage scans.
    pub development_pruning_interval_ms: f32,
    /// Minimum interval (ms) between sensory/output interface formation passes.
    pub development_io_formation_interval_ms: f32,
    /// One-shot target used when importing a persisted snapshot. If non-zero,
    /// the runner grows the imported topology to at least this many biological
    /// neurons before the snapshot is made live, then clears the request.
    #[serde(default)]
    pub growth_bootstrap_target_neurons: usize,
    /// Capacity limit for the number of connections a sensory neuron can maintain.
    pub max_sensory_connections: usize,
    /// Capacity limit for the number of connections an output neuron can receive.
    pub max_output_connections: usize,

    // --- AARNN Synaptic Dynamics & Search Optimization ---
    /// Threshold below which a synapse or segment is pruned.
    pub component_pruning_threshold: f32,
    /// Initial weight for newly formed synapses.
    pub initial_synaptic_weight: f64,
    /// Center point for growth vs shrinkage (stimuli - growth_threshold).
    pub synaptic_growth_threshold: f32,
    /// Factor for synaptic consolidation (slows decay for active synapses).
    pub synaptic_consolidation_factor: f32,

    // --- AARNN Multi-scale Detail ---
    /// Depth level for AARNN simulation detail (0 = macro, higher = more micro-detail).
    pub aarnn_layer_depth: usize,
    /// Long-term synaptic plasticity (STDP/Hebb/Oja and the dendritic bouton
    /// overlay). Imported adult connectomes disable it so the measured wiring
    /// is not rewritten online; growth-based networks keep the default `true`.
    pub aarnn_plasticity_enabled: bool,
    /// Graded (non-spiking) cells take part in long-term plasticity: their
    /// expected spikes per step (release x release_max_hz x dt) stand in for
    /// spikes in the plasticity terms and traces, so analogue circuits (the
    /// FPAA candidates) learn under the same STDP/Hebb/Oja rules. Off by
    /// default: spiking networks are unchanged either way.
    pub aarnn_graded_plasticity_enabled: bool,
    /// Homeostatic counterweight to long-term plasticity (0 = off): every cell
    /// defends a firing-rate set point by multiplicatively scaling the
    /// synapses onto it - excitation down and inhibition up when it fires
    /// above the set point, the reverse below it (synaptic scaling,
    /// Turrigiano et al. 1998; inhibition scales the opposite way, Kilman et
    /// al. 2002; Hebbian learning needs such compensatory processes, Zenke &
    /// Gerstner 2017). Runs only while long-term plasticity is enabled.
    /// Without it, rate-driven STDP ran away into whole-network lock-step
    /// synchrony. Per scaling step the log-weight moves by
    /// `gain * dt / aarnn_rate_homeostasis_tau_ms * error`, error in [-1, 1].
    pub aarnn_rate_homeostasis_gain: f32,
    /// Scaling time constant and firing-rate averaging window (ms).
    pub aarnn_rate_homeostasis_tau_ms: f32,
    /// Common set point (Hz) for every cell; 0 = each cell keeps the rate it
    /// had over the warm-up (individual set points, as in vivo; Hengen et
    /// al. 2016).
    pub aarnn_rate_homeostasis_target_hz: f32,
    /// Rate-averaging time before a cell's set point is taken and scaling
    /// starts (ms).
    pub aarnn_rate_homeostasis_warmup_ms: f32,
    /// Let the rate homeostat set each cell's row-sum synaptic-scaling
    /// target (on by default). Row-sum scaling
    /// (`aarnn_synaptic_scaling_strength`) then holds every input row of a
    /// cell at `aarnn_synaptic_scaling_target` times the cell's homeostatic
    /// budget (`RateHomeostat::budget`) instead of at the fixed target, so
    /// it redistributes what learning wrote into a row without cancelling
    /// the homeostat. Off restores the fixed target, under which a cell
    /// whose fixed summed input cannot reach threshold stays silent however
    /// far below its set point it fires.
    pub aarnn_homeostatic_scaling_budget: bool,
    /// Lowest firing-rate set point (Hz) that the output (motor) population
    /// defends under rate homeostasis; 0 = each output keeps the set point
    /// it took over the warm-up (at least `MIN_SET_POINT_HZ`). An output
    /// silent during its warm-up otherwise defends only 1 Hz.
    pub aarnn_output_min_rate_hz: f32,
    /// Which cells learn. Disabled (the default) = every cell. Enabled: only
    /// synapses onto the marked cells take part in long-term plasticity and
    /// its homeostatic counterweight; every other cell keeps its built
    /// (connectome or designed, i.e. genetically specified) synapses - the
    /// innate rhythm generators of locomotion stay fixed while specialised
    /// circuits learn, as in C. elegans, where locomotion runs on motor
    /// circuit rhythm generators and learning sits at identified
    /// sensory-interneuron synapses.
    pub aarnn_plastic_cells: PlasticCellMask,
    /// Learning rate of long-term plasticity for this network (0 = the
    /// runtime's STDP default). A parameter only: every network runs the
    /// same plasticity algorithm.
    pub aarnn_plasticity_eta: f64,
    /// Largest magnitude a learning synapse may reach in this network (0 =
    /// the runtime's STDP clamp, 1.0). Designed circuits are calibrated in
    /// mV/ms (~0.09 per mV/ms at synaptic gain 100), so the default clamp
    /// lets one learned synapse deliver ~11 mV/ms: body-state synapses onto
    /// a righting entry cell grew 43x in 50 s and latched it (24 Nov).
    pub aarnn_plasticity_w_max: f64,
    /// Long-term rule of the matrix (point-cell) synapses for this network:
    /// "" (default) the runtime's rule for its learning mode (STDP for
    /// AARNN), or "hebb" / "oja" / "stdp". With graded cells active for
    /// seconds, STDP's depression term balanced or beat its potentiation, and
    /// the teacher-gated sonar -> learning-turn synapses of the point-cell NAO
    /// and Freenove hexapod learners depressed to the floor (24 Nov); the
    /// spatial NAO learned through the dendritic-bouton Hebbian/Oja path.
    /// Oja: Hebbian growth with a decay that bounds each synapse.
    pub aarnn_matrix_plasticity_rule: String,
    /// How learning synapses are bounded: the runtime's global clamp (the
    /// default) or relative to each synapse's own reference efficacy (see
    /// [`PlasticityBound`]).
    pub aarnn_plasticity_bound: PlasticityBound,
    /// Dopamine-gated plasticity sites (see [`DopamineGatedSite`]); empty by
    /// default.
    pub aarnn_dopamine_gated_sites: Vec<DopamineGatedSite>,
    /// With dopamine-gated sites: only their synapses learn, and the
    /// network's generic long-term rule is off everywhere else (the fly's
    /// long-term plasticity sits at identified modulated synapses; most of
    /// its circuits are fixed by development).
    pub aarnn_plasticity_sites_only: bool,
    /// Teacher-gated (three-factor) plasticity: cells that release a
    /// neuromodulator. Disabled (the default) = plasticity is not gated.
    /// Enabled: the marked cells' activity, cleared with
    /// `aarnn_modulator_tau_ms`, sets a modulator level, and long-term
    /// plasticity runs only in proportion to it (eta x level /
    /// `aarnn_modulator_ref_hz`, at most 3x). Co-activity alone then leaves
    /// synapses unchanged; it is written into them when the teacher - a
    /// reflex, a punishment or reward signal - activates the modulatory
    /// cells, as dopaminergic or noradrenergic neurons gate synaptic
    /// plasticity in conditioning (three-factor learning rules). The
    /// homeostatic counterweight is not gated.
    pub aarnn_modulatory_cells: PlasticCellMask,
    /// Clearance time constant of the released modulator (ms).
    pub aarnn_modulator_tau_ms: f32,
    /// Modulatory-cell release rate (Hz, mean over the marked cells) that
    /// gives the full learning rate.
    pub aarnn_modulator_ref_hz: f32,
    /// Teacher-gated plasticity by a global neuromodulator pool instead of
    /// marked cells: "" (default, off), "dopamine", "serotonin",
    /// "noradrenaline" or "acetylcholine". Used when no modulatory cells are
    /// marked and the pools run (neuromodulation on, depth >= 1). The gate is
    /// (level - `aarnn_modulator_pool_threshold`) / `aarnn_modulator_pool_ref`,
    /// clamped to 0..3: plasticity runs only while the pool is raised, as
    /// when food raises dopamine. Imported connectomes whose dopaminergic
    /// cells have no food input (the C. elegans CEP / ADE / PDE sense
    /// bacteria mechanically, which the habitat does not model) learn from
    /// the pool the food senses drive.
    pub aarnn_modulator_pool: String,
    /// Pool level at which pool-gated plasticity starts.
    pub aarnn_modulator_pool_threshold: f32,
    /// Pool level above the threshold that gives the full learning rate.
    pub aarnn_modulator_pool_ref: f32,
    /// Legacy automatic output gain control: whenever the output source layer
    /// spikes, rescale every output current so the largest reaches a profile
    /// peak (up to 512x). It erases relative motor drive and amplifies
    /// inhibition, so faithful connectome imports disable it.
    pub aarnn_output_gain_floor_enabled: bool,
    /// Biologically motivated AARNN parameters (gated by `aarnn_layer_depth`).
    pub aarnn_bio: AarnnBioParams,

    // --- External Spike I/O ---
    /// Declarative encoder/profile/decoder selection for external spike I/O boundaries.
    pub spike_io: SpikeIoConfig,

    // --- Optional FPAA Offload ---
    /// Host-side FPAA detection, verification, and kernel-routing policy.
    pub fpaa: FpaaConfig,

    // --- Deployment Topology ---
    /// Execution placement, sharding, grouping, and federation intent for this network.
    pub deployment: DeploymentConfig,

    // --- Weight storage ---
    /// Dense or row-sparse weight matrices ([`WeightStorage`]). Absent from
    /// a document (and not written while dense): dense.
    #[serde(default, skip_serializing_if = "WeightStorage::is_dense")]
    pub weight_storage: WeightStorage,
    /// Under [`WeightStorage::Auto`], the dense size (bytes) above which a
    /// recurrent matrix is stored sparse (default 2 GiB).
    #[serde(
        default = "weight_storage_dense_max_bytes_default",
        skip_serializing_if = "weight_storage_dense_max_bytes_is_default"
    )]
    pub weight_storage_dense_max_bytes: u64,

    // --- UI Configuration ---
    /// Target frame rate for the visualization engine.
    pub ui_target_fps: f32,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        let mut cfg = Self {
            num_sensory_neurons: 0,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 1,
            num_output_neurons: 0,
            io_channels_are_biological: true,
            max_total_neurons: 0,
            p_in: 0.15,
            p_hidden: 0.10,
            p_out: 0.15,
            ga_stall_timeout_secs: 60,
            sensory_target_layer: None,
            output_source_layer: None,
            brain_regions: Vec::new(),
            clumping_design: ClumpingDesign::None,
            neuron_types: Vec::new(),
            growth_io_ratio_policy: GrowthIoRatioPolicy::human_cns(),
            growth_enabled: true,
            max_layers: 6,
            saturation_threshold: 0.5,
            saturation_window_ms: 200.0,
            growth_cooldown_ms: 500.0,
            spawn_radius: 0.1,
            migrate_in_prob: 0.5,
            migrate_out_prob: 0.5,
            new_edge_prob: 0.05,
            growth_new_synapse_scale: 1.0,
            growth_placement_mode: "high".to_string(),
            growth_io_floor_enabled: true,
            growth_newborn_type: String::new(),
            growth_new_input_synapse_scale: -1.0,
            growth_inherit_sensory_inputs: false,
            growth_parent_cells: Vec::new(),
            growth_newborn_inherit_type: false,
            layer_split_threshold: 32,
            global_growth_cooldown_ms: 150.0,
            development_growth_interval_ms: 10.0,
            development_stage_mode: DevelopmentStageMode::Auto,
            development_stage: DevelopmentStage::AxonPathfinding,
            development_stage_dendrite_start_ms: 15_000.0,
            development_stage_synaptogenesis_start_ms: 45_000.0,
            development_stage_refinement_start_ms: 120_000.0,
            development_stage_myelination_start_ms: 240_000.0,
            proximity_degree_cap: 4,
            use_morphology: true,
            aarnn_velocity: 10.0, // fast default → ~0-1 step delay at unit length
            axon_velocity: 20.0,
            dend_velocity: 5.0,
            p_release_default: 0.7,
            use_aarnn_delays: true,
            bouton_latency_ms: 0.5,
            bouton_jitter_ms: 0.1,
            axon_delay_model: None,
            myelin_model: None,
            // Geometry defaults (conservative; normalized scene units ~ [-1,1])
            enforce_unique_geometry: true,
            min_node_sep: 0.02,
            min_segment_sep: 0.01,
            synapse_offset: 0.0125,
            max_place_tries: 16,
            relax_iters: 2,
            relax_step: 0.004,
            // Geometry collision defaults
            seg_eps: 0.0015,
            max_reroute_tries: 6,
            use_mid_bends: true,
            morpho_growth_enabled: true,
            morpho_synapse_migration_enabled: true,
            synaptic_energy_window_ms: 1000.0,
            energy_attraction_radius: 0.4,
            energy_kernel_k: 2.0,
            dendrite_sprout_prob: 0.01,
            aarnn_synaptic_energy_randomness: 0.1,
            perceptual_loop_enabled: false,
            perceptual_prediction_lr: 0.05,
            perceptual_prediction_decay: 0.0,
            perceptual_prediction_threshold: 0.5,
            perceptual_error_gain: 5.0,
            perceptual_feedback_gain: 0.5,
            world_model_enabled: false,
            world_model_dim: 8,
            world_model_decay: 0.05,
            sleep_enabled: false,
            sleep_cycle_ms: 60000.0,
            sleep_duration_ms: 5000.0,
            sleep_dream_replay_prob: 0.7,
            sleep_dream_threshold: 0.5,
            sleep_consolidation_gain: 0.5,
            theta_rhythm_enabled: false,
            theta_rhythm_hz: 6.0,
            theta_rhythm_duty: 0.2,
            theta_rhythm_drive: 10.0,
            theta_rhythm_phase_jitter: 0.0,
            thalamic_gating_enabled: false,
            thalamic_gate_hz: 6.0,
            thalamic_gate_duty: 0.3,
            thalamic_gate_floor: 0.1,
            aarnn_ambient_energy_level: 0.05,
            aarnn_resonance_gain: 0.0,
            aarnn_resonance_decay: 0.1,
            aarnn_neuromod_baseline_dopamine: 1.0,
            aarnn_neuromod_baseline_ach: 1.0,
            aarnn_neuromod_baseline_serotonin: 1.0,
            aarnn_neuromod_dopamine_signal: NeuromodSignal::PerceptualError,
            aarnn_neuromod_ach_signal: NeuromodSignal::SensorySpikes,
            aarnn_neuromod_serotonin_signal: NeuromodSignal::Stability,
            aarnn_reward_proxy: 0.0,
            aarnn_neuromod_decay: 0.05,
            aarnn_neuromod_error_gain: 0.0,
            aarnn_neuromod_activity_gain: 0.0,
            aarnn_neuromod_stability_gain: 0.0,
            aarnn_neuromod_transmission_enabled: true,
            aarnn_neuromod_baseline_noradrenaline: 1.0,
            aarnn_neuromod_env_enabled: true,
            aarnn_neuromod_reward_dopamine_gain: 1.0,
            aarnn_neuromod_food_dopamine_gain: 0.5,
            aarnn_neuromod_food_serotonin_gain: 0.5,
            aarnn_neuromod_energy_serotonin_gain: 0.5,
            aarnn_neuromod_light_serotonin_gain: 0.5,
            aarnn_neuromod_heat_noradrenaline_gain: 0.5,
            aarnn_neuromod_noxious_noradrenaline_gain: 0.5,
            aarnn_neuromod_activity_dopamine_gain: 0.3,
            aarnn_neuromod_novelty_noradrenaline_gain: 0.5,
            aarnn_neuromod_cell_release_gain: 1.0,
            aarnn_neuromod_novelty_tau_ms: 2000.0,
            aarnn_neuromod_presynaptic_dopamine: 0.3,
            aarnn_neuromod_presynaptic_serotonin: -0.3,
            aarnn_neuromod_presynaptic_noradrenaline: 0.2,
            aarnn_neuromod_efficacy_min: 0.25,
            aarnn_neuromod_efficacy_max: 3.0,
            aarnn_sensory_modalities: Vec::new(),
            aarnn_neuromod_ref_rate_hz: 50.0,
            aarnn_neuromod_sensory_ref_rate_hz: 250.0,
            aarnn_neuromod_thermal_adapt_tau_ms: 30000.0,
            aarnn_neuromod_tau_dopamine_ms: 200.0,
            aarnn_neuromod_tau_serotonin_ms: 1000.0,
            aarnn_neuromod_tau_noradrenaline_ms: 300.0,
            aarnn_neuromod_tau_acetylcholine_ms: 100.0,
            aarnn_inhibitory_fraction: 0.2,
            aarnn_dale_strictness: 0.0,
            aarnn_gap_junction_strength: 0.0,
            aarnn_neuron_topology_default: None,
            aarnn_neuron_topologies: std::collections::BTreeMap::new(),
            aarnn_gap_junction_radius: 0.0,
            aarnn_gap_junction_inhibitory_only: false,
            aarnn_nmda_voltage_sensitivity: 0.0,
            aarnn_nmda_gate_model: NmdaGateModel::LegacyInputSigmoid,
            aarnn_nmda_mg_mm: 1.0,
            aarnn_nmda_mg_slope_per_mv: 0.062,
            aarnn_nmda_e_rev_mv: 0.0,
            aarnn_synaptic_integration: SynapticIntegration::Net,
            volume_transmission_enabled: false,
            volume_transmission_radius: 0.3,
            volume_transmission_strength: 0.0,
            aarnn_triplet_ltp_gain: 0.0,
            aarnn_triplet_ltd_gain: 0.0,
            aarnn_synaptic_scaling_strength: 0.0,
            aarnn_synaptic_scaling_target: 1.0,
            aarnn_apical_trunk_scale: 1.35,
            aarnn_basal_trunk_scale: 0.75,
            aarnn_apical_forward_gain: 0.85,
            aarnn_basal_forward_gain: 1.10,
            aarnn_apical_bap_gain: 1.25,
            aarnn_basal_bap_gain: 0.95,
            aarnn_apical_hebbian_mix: 0.35,
            aarnn_basal_hebbian_mix: 0.70,
            aarnn_bouton_hebbian_gain: 1.0,
            aarnn_bouton_non_hebbian_gain: 1.0,
            aarnn_distance_attenuation_per_unit: 0.0,
            aarnn_release_prob_heterogeneity: 0.0,
            aarnn_myelination_enabled: false,
            aarnn_myelination_rate: 0.0,
            aarnn_demyelination_rate: 0.0,
            aarnn_myelination_activity_target: 0.1,
            aarnn_myelin_min_conduction_gain: 1.0,
            aarnn_myelin_max_conduction_gain: 1.0,
            aarnn_myelin_initial: 0.0,
            aarnn_import_topology_rewire_enabled: false,
            aarnn_import_topology_rewire_keep_fraction: 1.0,
            aarnn_import_topology_rewire_region_bias: 0.0,
            synaptic_stabilization_strength: 0.05,
            axon_contact_dist: 0.03,
            component_decay_rate: 0.99,
            trunk_growth_rate: 0.005,
            branch_growth_rate: 0.02,
            bouton_growth_rate: 0.1,
            max_segment_length: 5.0,
            spatial_repulsion_strength: 0.01,
            spatial_clumping_strength: 0.005,
            columnar_enabled: false,
            columnar_spacing: 0.2,
            aarnn_laminar_axis: AarnnLaminarAxis::Auto,
            aarnn_relayout_laminae_on_import: false,
            columnar_strength: 0.02,
            columnar_jitter: 0.15,
            density_target: 0.05,
            skull_pid_kp: 0.05,
            skull_pid_ki: 0.001,
            skull_pid_kd: 0.01,
            spontaneous_neuron_interval_ms: 1000.0,
            neuron_removal_delay_ms: 180000.0,
            development_pruning_interval_ms: 50.0,
            development_io_formation_interval_ms: 500.0,
            growth_bootstrap_target_neurons: 0,
            max_sensory_connections: 4,
            max_output_connections: 4,
            component_pruning_threshold: 0.01,
            initial_synaptic_weight: 0.05,
            synaptic_growth_threshold: 0.6,
            synaptic_consolidation_factor: 0.1,
            aarnn_layer_depth: 5,
            aarnn_plasticity_enabled: true,
            aarnn_graded_plasticity_enabled: false,
            aarnn_rate_homeostasis_gain: 1.0,
            aarnn_rate_homeostasis_tau_ms: 1000.0,
            aarnn_rate_homeostasis_target_hz: 0.0,
            aarnn_rate_homeostasis_warmup_ms: 2000.0,
            aarnn_homeostatic_scaling_budget: true,
            aarnn_output_min_rate_hz: OUTPUT_MIN_RATE_HZ_DEFAULT,
            aarnn_plastic_cells: PlasticCellMask::default(),
            aarnn_plasticity_eta: 0.0,
            aarnn_plasticity_w_max: 0.0,
            aarnn_matrix_plasticity_rule: String::new(),
            aarnn_plasticity_bound: PlasticityBound::default(),
            aarnn_dopamine_gated_sites: Vec::new(),
            aarnn_plasticity_sites_only: false,
            aarnn_modulatory_cells: PlasticCellMask::default(),
            aarnn_modulator_tau_ms: 1000.0,
            aarnn_modulator_ref_hz: 10.0,
            aarnn_modulator_pool: String::new(),
            aarnn_modulator_pool_threshold: 1.3,
            aarnn_modulator_pool_ref: 0.3,
            aarnn_output_gain_floor_enabled: true,
            aarnn_bio: AarnnBioParams::default(),
            spike_io: SpikeIoConfig::default(),
            fpaa: FpaaConfig::default(),
            deployment: DeploymentConfig::default(),
            weight_storage: WeightStorage::Dense,
            weight_storage_dense_max_bytes: WEIGHT_STORAGE_DENSE_MAX_BYTES_DEFAULT,
            ui_target_fps: 60.0,
        };
        apply_aarnn_human_biomimicry_defaults(&mut cfg);
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::PlasticCellMask;

    /// Removing a hidden cell shifts the mask entries of the cells after it,
    /// so each surviving cell keeps its own plasticity (the mask used to keep
    /// the removed cell's entry and shift every later cell's onto the wrong
    /// cell).
    #[test]
    fn plastic_cell_mask_follows_hidden_cell_removal() {
        let mut m = PlasticCellMask {
            enabled: true,
            hidden: vec![vec![false, true, false, true]],
            pre_hidden: vec![vec![true, false, true, false]],
            ..Default::default()
        };
        m.remove_hidden(0, 1);
        assert_eq!(m.hidden[0], vec![false, false, true]);
        assert_eq!(m.pre_hidden[0], vec![true, true, false]);
        assert!(!m.hidden_learns(0, 1) && m.hidden_learns(0, 2));
        m.remove_hidden(3, 0);
        m.remove_hidden(0, 9);
        assert_eq!(m.hidden[0].len(), 3);
    }

    use super::*;

    #[test]
    fn plastic_mask_newborns_flag_covers_cells_past_the_mask() {
        let mut m = PlasticCellMask {
            enabled: true,
            hidden: vec![vec![false, true]],
            outputs: vec![false],
            newborns: false,
            pre_hidden: Vec::new(),
            newborn_outputs: false,
        };
        assert!(!m.hidden_learns(0, 0));
        assert!(m.hidden_learns(0, 1));
        assert!(!m.hidden_learns(0, 5), "newborn frozen by default");
        m.newborns = true;
        assert!(m.hidden_learns(0, 5), "newborn learns when enabled");
        assert!(!m.hidden_learns(0, 0), "designed cells keep their mask");
        let old: PlasticCellMask =
            serde_json::from_str(r#"{"enabled":true,"hidden":[[true]],"outputs":[]}"#).unwrap();
        assert!(!old.newborns, "older networks keep frozen newborns");
        assert!(
            old.hidden_pre_learns(0, 3),
            "no presynaptic mask: every input learns"
        );
        m.pre_hidden = vec![vec![true, false]];
        assert!(m.hidden_pre_learns(0, 0));
        assert!(
            !m.hidden_pre_learns(0, 1),
            "designed control input stays fixed"
        );
        assert!(
            !m.hidden_pre_learns(0, 7),
            "newborn outputs fixed unless newborn_outputs"
        );
        m.newborn_outputs = true;
        assert!(
            m.hidden_pre_learns(0, 7),
            "newborn outputs learn when newborn_outputs is set"
        );
    }

    #[test]
    fn test_lif_params_default() {
        let p = LIFParams::default();
        assert_eq!(p.tau_m, 20.0);
        assert_eq!(p.v_th, 1.0);
        assert_eq!(p.v_reset, 0.0);
    }

    #[test]
    fn test_izhikevich_presets() {
        let p_rs = IzhikevichParams::from_preset("RS", 1.0);
        assert_eq!(p_rs.recovery_time_constant_a, 0.02);
        assert_eq!(p_rs.recovery_sensitivity_b, 0.2);
        assert_eq!(p_rs.membrane_reset_potential_c, -65.0);
        assert_eq!(p_rs.recovery_increment_d, 8.0);

        let p_fs = IzhikevichParams::from_preset("FS", 1.0);
        assert_eq!(p_fs.recovery_time_constant_a, 0.1);
        assert_eq!(p_fs.recovery_sensitivity_b, 0.2);
        assert_eq!(p_fs.membrane_reset_potential_c, -65.0);
        assert_eq!(p_fs.recovery_increment_d, 2.0);

        let p_default = IzhikevichParams::from_preset("UNKNOWN", 1.0);
        assert_eq!(p_default.recovery_time_constant_a, 0.02);
    }

    #[test]
    fn test_stdp_params_default() {
        let p = STDPParams::default();
        assert_eq!(p.tau_pre, 20.0);
        assert_eq!(p.tau_post, 20.0);
        assert!(p.eta > 0.0);
    }

    #[test]
    fn test_network_config_default() {
        let cfg = NetworkConfig::default();
        assert_eq!(cfg.num_sensory_neurons, 0);
        assert!(cfg.num_hidden_layers > 0);
        assert!(cfg.num_hidden_per_layer_initial > 0);
        assert_eq!(cfg.num_output_neurons, 0);
        assert_eq!(cfg.clumping_design, ClumpingDesign::HumanBrain);
        assert!(!cfg.brain_regions.is_empty());
        assert!(!cfg.neuron_types.is_empty());
        assert!(cfg.growth_enabled);
        assert!(cfg.growth_io_ratio_policy.enabled);
        assert_eq!(
            cfg.growth_io_ratio_policy.sensory_per_interneuron,
            GrowthIoRatioPolicy::HUMAN_SENSORY_PER_INTERNEURON
        );
        assert_eq!(
            cfg.growth_io_ratio_policy.motor_per_interneuron,
            GrowthIoRatioPolicy::HUMAN_MOTOR_PER_INTERNEURON
        );
        assert!(cfg.use_morphology);
        assert!(cfg.development_growth_interval_ms > 0.0);
        assert!(cfg.development_pruning_interval_ms > 0.0);
        assert!(cfg.development_io_formation_interval_ms > 0.0);
        assert_eq!(cfg.development_stage_mode, DevelopmentStageMode::Auto);
        assert_eq!(cfg.development_stage, DevelopmentStage::AxonPathfinding);
        assert!(cfg.development_stage_dendrite_start_ms > 0.0);
        assert!(
            cfg.development_stage_synaptogenesis_start_ms > cfg.development_stage_dendrite_start_ms
        );
        assert!(
            cfg.development_stage_refinement_start_ms
                > cfg.development_stage_synaptogenesis_start_ms
        );
        assert!(
            cfg.development_stage_myelination_start_ms > cfg.development_stage_refinement_start_ms
        );
        assert!(cfg.use_aarnn_delays);
        assert_eq!(cfg.aarnn_layer_depth, 5);
        assert!(cfg.aarnn_bio.stp_enabled);
        assert!(cfg.aarnn_bio.neuromodulation_enabled);
        assert!(cfg.aarnn_bio.dendritic_active_enabled);
        assert!(cfg.aarnn_bio.dendritic_plateau_gain > 0.0);
        assert_eq!(cfg.aarnn_dale_strictness, 0.75);
        assert_eq!(cfg.aarnn_gap_junction_strength, 0.02);
        assert_eq!(cfg.aarnn_gap_junction_radius, 0.2);
        assert!(cfg.aarnn_gap_junction_inhibitory_only);
        assert_eq!(cfg.aarnn_nmda_voltage_sensitivity, 0.04);
        assert!(cfg.volume_transmission_enabled);
        assert_eq!(cfg.volume_transmission_radius, 0.35);
        assert_eq!(cfg.volume_transmission_strength, 0.1);
        assert!(cfg.neuron_types.iter().any(|t| t.name == "PV_Interneuron"));
        assert!(cfg.neuron_types.iter().any(|t| t.name == "SOM_Interneuron"));
        assert!(cfg.neuron_types.iter().any(|t| t.name == "VIP_Interneuron"));
        assert!(cfg.neuron_types.iter().any(|t| t.name == "L2_3_Pyramidal"));
        assert!(
            cfg.neuron_types
                .iter()
                .any(|t| t.name == "L4_SpinyStellate")
        );
        assert!(cfg.neuron_types.iter().any(|t| t.name == "L5_Pyramidal"));
        assert!(
            cfg.neuron_types
                .iter()
                .any(|t| t.name == "L6_Corticothalamic")
        );
        assert!(cfg.aarnn_myelination_enabled);
        assert!(cfg.aarnn_myelination_rate > 0.0);
        assert!(cfg.aarnn_demyelination_rate > 0.0);
        assert!(cfg.aarnn_myelin_max_conduction_gain > cfg.aarnn_myelin_min_conduction_gain);
        assert_eq!(cfg.num_hidden_layers, 6);
    }

    #[test]
    fn human_growth_population_ratios_ramp_without_early_io_overload() {
        let policy = GrowthIoRatioPolicy::human_cns();
        assert_eq!(policy.targets_for_interneurons(1), (0, 0));
        assert_eq!(policy.targets_for_interneurons(8_599), (0, 0));
        assert_eq!(policy.targets_for_interneurons(8_600), (1, 0));
        assert_eq!(policy.targets_for_interneurons(172_000), (20, 1));

        let final_counts = policy.population_for_total_volume(86_000_000_000);
        assert_eq!(final_counts.total(), 86_000_000_000);
        assert_eq!(final_counts.interneurons, 85_989_501_282);
        assert_eq!(final_counts.sensory, 9_998_779);
        assert_eq!(final_counts.motor, 499_939);
    }

    #[test]
    fn mapped_profiles_use_their_canonical_io_ratios() {
        let mut cfg = NetworkConfig::default();
        apply_aarnn_celegans_biomimicry_defaults(&mut cfg);
        assert_eq!(
            cfg.growth_io_ratio_policy.targets_for_interneurons(302),
            (24, 96)
        );

        apply_aarnn_drosophila_biomimicry_defaults(&mut cfg);
        assert_eq!(
            cfg.growth_io_ratio_policy.targets_for_interneurons(20_000),
            (418, 48)
        );

        apply_aarnn_zebrafish_biomimicry_defaults(&mut cfg);
        assert_eq!(
            cfg.growth_io_ratio_policy.targets_for_interneurons(2_000),
            (32, 32)
        );

        apply_aarnn_hexapod_biomimicry_defaults(&mut cfg);
        assert_eq!(
            cfg.growth_io_ratio_policy,
            GrowthIoRatioPolicy::drosophila()
        );
    }

    #[test]
    fn growth_ratio_view_reports_exact_ratio_and_mature_targets() {
        let view = GrowthIoRatioPolicy::human_cns().view(17_200, 1, 0, true);
        assert_eq!(view.profile, "Human CNS / NAO");
        assert_eq!(view.target_sensory, 2);
        assert_eq!(view.target_motor, 0);
        assert_eq!(view.sensory_ratio_text(), "1 sensory : 8,600 interneurons");
        assert_eq!(view.motor_ratio_text(), "1 motor : 172,000 interneurons");
        assert!(
            view.population_text()
                .contains("mature interneurons: 17,200")
        );
    }

    #[test]
    fn growth_ratio_view_keeps_legacy_human_policy_label() {
        let mut policy = GrowthIoRatioPolicy::human_cns();
        policy.sensory_ratio_numerator = 0;
        policy.sensory_ratio_denominator = 0;
        policy.motor_ratio_numerator = 0;
        policy.motor_ratio_denominator = 0;
        assert_eq!(policy.profile_label(), "Human CNS / NAO");
    }

    #[test]
    fn growth_ratio_view_marks_external_connectome_io() {
        let view = GrowthIoRatioPolicy::celegans().view(302, 24, 96, false);
        assert_eq!(view.profile, "C. elegans");
        assert!(!view.io_channels_are_biological);
        assert_eq!(view.target_sensory, 24);
        assert_eq!(view.target_motor, 96);
        assert_eq!(
            view.sensory_ratio_text(),
            "24/302 sensory / interneurons (1 sensory : 12.58 interneurons)"
        );
    }

    #[test]
    fn unknown_network_average_is_not_human_only() {
        let policy = GrowthIoRatioPolicy::unknown_network_average();
        assert_eq!(policy.sensory_per_interneuron, 35);
        assert_eq!(policy.motor_per_interneuron, 12);
        assert_ne!(policy, GrowthIoRatioPolicy::human_cns());

        let mut cfg = NetworkConfig::default();
        apply_clumping_design(&mut cfg, ClumpingDesign::None);
        assert_eq!(cfg.growth_io_ratio_policy, policy);
    }

    #[test]
    fn test_default_hidden_layers_for_clumping_mapping() {
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::HumanBrain),
            Some(6)
        );
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::FruitFly),
            Some(10)
        );
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::FruitFlyLarva),
            Some(10)
        );
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::NematodeWorm),
            Some(1)
        );
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::Hexapod),
            Some(6)
        );
        assert_eq!(
            default_hidden_layers_for_clumping(ClumpingDesign::None),
            None
        );
    }

    #[test]
    fn test_apply_clumping_design_sets_layers_and_clamps_io_overrides() {
        let mut cfg = NetworkConfig::default();
        cfg.sensory_target_layer = Some(15);
        cfg.output_source_layer = Some(22);
        cfg.max_layers = 4;

        apply_clumping_design(&mut cfg, ClumpingDesign::FruitFly);
        assert_eq!(cfg.num_hidden_layers, 10);
        assert_eq!(cfg.max_layers, 10);
        assert_eq!(cfg.sensory_target_layer, Some(9));
        assert_eq!(cfg.output_source_layer, Some(9));
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Drosophila);

        apply_clumping_design(&mut cfg, ClumpingDesign::HumanBrain);
        assert_eq!(cfg.num_hidden_layers, 6);
        assert_eq!(cfg.max_layers, 10);
        assert_eq!(cfg.sensory_target_layer, Some(5));
        assert_eq!(cfg.output_source_layer, Some(5));
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Generic);

        apply_clumping_design(&mut cfg, ClumpingDesign::Hexapod);
        assert_eq!(cfg.num_hidden_layers, 6);
        assert_eq!(cfg.max_layers, 10);
        assert_eq!(cfg.sensory_target_layer, Some(5));
        assert_eq!(cfg.output_source_layer, Some(5));
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Hexapod);
    }

    #[test]
    fn test_celegans_biomimicry_profile() {
        let mut cfg = NetworkConfig::default();
        apply_aarnn_celegans_biomimicry_defaults(&mut cfg);
        assert_eq!(cfg.clumping_design, ClumpingDesign::NematodeWorm);
        assert_eq!(cfg.num_hidden_layers, 1);
        assert!(cfg.growth_enabled);
        assert!(cfg.use_morphology);
        assert!(cfg.morpho_growth_enabled);
        assert!((cfg.development_growth_interval_ms - 6.0).abs() < 1.0e-6);
        assert!((cfg.development_pruning_interval_ms - 30.0).abs() < 1.0e-6);
        assert!((cfg.development_io_formation_interval_ms - 350.0).abs() < 1.0e-6);
        assert_eq!(cfg.development_stage_mode, DevelopmentStageMode::Auto);
        assert!((cfg.development_stage_dendrite_start_ms - 2_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_synaptogenesis_start_ms - 8_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_refinement_start_ms - 30_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_myelination_start_ms - 60_000.0).abs() < 1.0e-6);
        assert_eq!(cfg.aarnn_layer_depth, 3);
        assert!(!cfg.aarnn_myelination_enabled);
        assert!(cfg.aarnn_import_topology_rewire_enabled);
        assert!(cfg.aarnn_import_topology_rewire_keep_fraction < 1.0);
        assert!(!cfg.brain_regions.is_empty());
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Celegans);
    }

    #[test]
    fn test_drosophila_biomimicry_profile() {
        let mut cfg = NetworkConfig::default();
        apply_aarnn_drosophila_biomimicry_defaults(&mut cfg);
        assert_eq!(cfg.clumping_design, ClumpingDesign::FruitFly);
        assert_eq!(cfg.num_hidden_layers, 10);
        assert!(cfg.growth_enabled);
        assert!(cfg.use_morphology);
        assert!(cfg.morpho_growth_enabled);
        assert!((cfg.development_growth_interval_ms - 8.0).abs() < 1.0e-6);
        assert!((cfg.development_pruning_interval_ms - 40.0).abs() < 1.0e-6);
        assert!((cfg.development_io_formation_interval_ms - 400.0).abs() < 1.0e-6);
        assert_eq!(cfg.development_stage_mode, DevelopmentStageMode::Auto);
        assert!((cfg.development_stage_dendrite_start_ms - 5_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_synaptogenesis_start_ms - 18_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_refinement_start_ms - 80_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_myelination_start_ms - 160_000.0).abs() < 1.0e-6);
        assert_eq!(cfg.aarnn_layer_depth, 4);
        assert!(!cfg.aarnn_myelination_enabled);
        assert!(cfg.sleep_enabled);
        assert!(cfg.aarnn_import_topology_rewire_enabled);
        assert!(cfg.aarnn_import_topology_rewire_keep_fraction < 1.0);
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Drosophila);
        assert!(!cfg.brain_regions.is_empty());
    }

    #[test]
    fn test_hexapod_biomimicry_profile() {
        let mut cfg = NetworkConfig::default();
        apply_aarnn_hexapod_biomimicry_defaults(&mut cfg);
        assert_eq!(cfg.clumping_design, ClumpingDesign::Hexapod);
        assert_eq!(cfg.num_hidden_layers, 6);
        assert!(cfg.growth_enabled);
        assert!(cfg.use_morphology);
        assert!(cfg.morpho_growth_enabled);
        assert!((cfg.development_growth_interval_ms - 7.0).abs() < 1.0e-6);
        assert!((cfg.development_pruning_interval_ms - 34.0).abs() < 1.0e-6);
        assert!((cfg.development_io_formation_interval_ms - 320.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_dendrite_start_ms - 4_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_synaptogenesis_start_ms - 14_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_refinement_start_ms - 60_000.0).abs() < 1.0e-6);
        assert!((cfg.development_stage_myelination_start_ms - 130_000.0).abs() < 1.0e-6);
        assert_eq!(cfg.aarnn_layer_depth, 4);
        assert!(!cfg.aarnn_myelination_enabled);
        assert!(cfg.aarnn_import_topology_rewire_enabled);
        assert!(cfg.aarnn_import_topology_rewire_keep_fraction < 1.0);
        assert_eq!(cfg.spike_io.profile, NetworkIoProfileSelector::Hexapod);
        assert!(!cfg.brain_regions.is_empty());
    }

    #[test]
    fn test_profile_hint_parsing() {
        assert_eq!(
            AarnnBiomimicryProfile::from_hint("C. elegans connectome"),
            Some(AarnnBiomimicryProfile::Celegans)
        );
        assert_eq!(
            AarnnBiomimicryProfile::from_hint("FAFB v783"),
            Some(AarnnBiomimicryProfile::Drosophila)
        );
        assert_eq!(
            AarnnBiomimicryProfile::from_hint("NAO reverse engineered"),
            Some(AarnnBiomimicryProfile::Human)
        );
        assert_eq!(
            AarnnBiomimicryProfile::from_hint("Freenove Big Hexapod"),
            Some(AarnnBiomimicryProfile::Hexapod)
        );
        assert_eq!(AarnnBiomimicryProfile::from_hint(""), None);
    }

    #[test]
    fn test_infer_biomimicry_profile_from_config() {
        let mut cfg = NetworkConfig::default();
        cfg.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::Celegans;
        assert_eq!(
            infer_biomimicry_profile(&cfg),
            AarnnBiomimicryProfile::Celegans
        );

        cfg.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::Generic;
        cfg.clumping_design = ClumpingDesign::FruitFly;
        assert_eq!(
            infer_biomimicry_profile(&cfg),
            AarnnBiomimicryProfile::Drosophila
        );

        cfg.clumping_design = ClumpingDesign::HumanBrain;
        assert_eq!(
            infer_biomimicry_profile(&cfg),
            AarnnBiomimicryProfile::Human
        );

        cfg.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::Hexapod;
        assert_eq!(
            infer_biomimicry_profile(&cfg),
            AarnnBiomimicryProfile::Hexapod
        );

        cfg.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::Generic;
        cfg.clumping_design = ClumpingDesign::Hexapod;
        assert_eq!(
            infer_biomimicry_profile(&cfg),
            AarnnBiomimicryProfile::Hexapod
        );
    }

    #[test]
    fn test_backfill_profile_preserves_present_fields() {
        let mut cfg = NetworkConfig::default();
        cfg.growth_enabled = false;
        cfg.aarnn_import_topology_rewire_enabled = false;
        cfg.aarnn_import_topology_rewire_keep_fraction = 1.0;
        cfg.aarnn_import_topology_rewire_region_bias = 0.0;

        let present = HashSet::from([
            "growth_enabled".to_string(),
            "aarnn_import_topology_rewire_enabled".to_string(),
        ]);
        backfill_aarnn_biomimicry_profile_missing_fields(
            &mut cfg,
            AarnnBiomimicryProfile::Drosophila,
            &present,
        );

        // Explicitly-present fields remain authoritative.
        assert!(!cfg.growth_enabled);
        assert!(!cfg.aarnn_import_topology_rewire_enabled);

        // Missing fields are filled from profile defaults.
        assert!((cfg.aarnn_import_topology_rewire_keep_fraction - 0.78).abs() < 1.0e-6);
        assert!((cfg.aarnn_import_topology_rewire_region_bias - 0.24).abs() < 1.0e-6);
    }

    /// Configs and snapshots written before the gate model existed still
    /// deserialise: they take the legacy gate and keep their sensitivity.
    /// (The loaders then convert the retuned families; see
    /// `aarnn::nmda_retune`.)
    #[test]
    fn nmda_gate_model_defaults_and_old_configs() {
        let cfg = NetworkConfig::default();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::LegacyInputSigmoid);
        assert_eq!(NmdaGateModel::default(), NmdaGateModel::LegacyInputSigmoid);
        assert_eq!(cfg.aarnn_nmda_mg_mm, 1.0);
        assert_eq!(cfg.aarnn_nmda_mg_slope_per_mv, 0.062);
        assert_eq!(cfg.aarnn_nmda_e_rev_mv, 0.0);

        let old: NetworkConfig =
            serde_json::from_str(r#"{"aarnn_nmda_voltage_sensitivity": 0.04}"#).unwrap();
        assert_eq!(old.aarnn_nmda_gate_model, NmdaGateModel::LegacyInputSigmoid);
        assert_eq!(old.aarnn_nmda_voltage_sensitivity, 0.04);
        assert_eq!(old.aarnn_nmda_mg_mm, 1.0);

        for (text, model) in [
            ("\"mg_block\"", NmdaGateModel::MgBlock),
            ("\"mg\"", NmdaGateModel::MgBlock),
            (
                "\"legacy_input_sigmoid\"",
                NmdaGateModel::LegacyInputSigmoid,
            ),
            ("\"legacy\"", NmdaGateModel::LegacyInputSigmoid),
            ("\"ungated\"", NmdaGateModel::Ungated),
            ("\"none\"", NmdaGateModel::Ungated),
        ] {
            let parsed: NmdaGateModel = serde_json::from_str(text).unwrap();
            assert_eq!(parsed, model, "{text}");
        }
        let json = serde_json::to_value(NetworkConfig::default()).unwrap();
        assert_eq!(json["aarnn_nmda_gate_model"], "legacy_input_sigmoid");
    }
}
