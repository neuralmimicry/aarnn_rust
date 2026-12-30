// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN current-domain kernels.
//!
//! These functions describe how spike-driven synaptic currents are shaped before they
//! reach the membrane integrator. The software version is intentionally explicit and
//! deterministic so it can serve as a golden model for later analog replacements.
//!
//! FPAA replacement notes:
//! - Synaptic filtering maps naturally to OTA-C or switched-capacitor low-pass stages
//!   with separate AMPA/NMDA/GABA branches and current summation at the neuron input.
//! - Gap-junction coupling corresponds to programmable transconductance/resistive links
//!   between nearby membrane nodes.
//! - Volume transmission can be approximated by diffusor meshes or slow bias fields.
//! - Active dendritic compartments match reconfigurable cable/dendrite blocks plus a
//!   comparator-like plateau trigger and a controllable current gain stage.

use ndarray::Array1;
use std::collections::HashMap;

use crate::config::{
    AarnnBioParams, DendriticPicParams, InhibitoryWeightReference, IzhikevichParams, NetworkConfig,
    NmdaGateModel,
};
use crate::neuron_kernels::izh_resting_state;

/// Precomputed exponential decays and derived gains for one biological parameter set.
///
/// The runner evaluates these coefficients once per time step configuration and then
/// reuses them throughout the inner loop. This keeps the simulation stable and makes
/// it obvious which continuous-time effects could be realized by analog RC/OTA time
/// constants instead of re-evaluated exponentials.
#[derive(Clone, Copy, Debug)]
pub struct AarnnDecays {
    /// Exponential recovery factor for the STP resource pool.
    pub stp_rec_decay: f64,
    /// Exponential relaxation factor for the STP utilization state.
    pub stp_facil_decay: f64,
    /// AMPA-like synaptic decay.
    pub syn_decay_ampa: f64,
    /// NMDA-like synaptic decay.
    pub syn_decay_nmda: f64,
    /// GABA-like synaptic decay.
    pub syn_decay_gaba: f64,
    /// Adaptive-threshold relaxation.
    pub thr_decay: f64,
    /// Homeostatic firing-rate EMA decay.
    pub homeo_decay: f64,
    /// Per-step target rate used by threshold homeostasis.
    pub base_homeo_target: f64,
    /// Refractory duration converted into integer simulation steps.
    pub izh_refractory_steps: i32,
    /// Plasticity gain implied by the neuromodulator baseline ratios.
    pub neuromod_plasticity_gain: f64,
    /// Excitability gain implied by acetylcholine-like modulation.
    pub neuromod_excitability_gain: f64,
    /// Izhikevich parameters derived from the selected preset and time step.
    pub izh_params: IzhikevichParams,
}

/// Small copyable bundle of the per-site values needed by the synaptic filter.
///
/// Keeping only the directly used fields here makes the filter a clean module
/// boundary. A future FPAA implementation would typically receive the same values as
/// programmable bias currents or floating-gate memories attached to a reusable synapse
/// macrocell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SynapticDriveParams {
    /// Fraction of excitatory charge routed into the slow NMDA branch.
    pub nmda_ratio: f64,
    /// Base gain applied after AMPA/NMDA/GABA combination.
    pub synaptic_gain: f64,
    /// AMPA branch decay factor.
    pub decay_ampa: f64,
    /// NMDA branch decay factor.
    pub decay_nmda: f64,
    /// GABA branch decay factor.
    pub decay_gaba: f64,
    /// Additional excitability gain from neuromodulation.
    pub neuromod_excitability_gain: f64,
}

impl SynapticDriveParams {
    /// Build the filter parameters for one site from the configured biology and the
    /// already precomputed decays.
    pub fn from_bio(bio: &AarnnBioParams, decays: AarnnDecays) -> Self {
        Self {
            nmda_ratio: bio.nmda_ratio,
            synaptic_gain: bio.synaptic_gain,
            decay_ampa: decays.syn_decay_ampa,
            decay_nmda: decays.syn_decay_nmda,
            decay_gaba: decays.syn_decay_gaba,
            neuromod_excitability_gain: decays.neuromod_excitability_gain,
        }
    }
}

/// Minimal 3D position used by field and coupling kernels.
///
/// The full topology stores richer metadata, but these kernels only need geometry.
/// That makes the numerical part easy to replace by an FPAA floorplan-aware mapper
/// that binds logical neurons onto nearby analog tiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialPoint3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

/// Structure-dependent side-channel used by the active dendrite model.
///
/// `local_stimulus` acts like a slow trophic or structural support signal, while
/// `branching_gain` captures the extra nonlinear leverage of richer branching. An FPAA
/// realization could source these terms from a bias DAC, floating-gate memory, or a
/// slow envelope circuit tied to a reconfigurable dendrite network.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DendriteStructureSignal {
    pub local_stimulus: f64,
    pub branching_gain: f64,
}

/// Parameters required by the active dendritic compartment update.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveDendriteSpec {
    pub enabled: bool,
    pub calcium_tau_ms: f64,
    pub plateau_tau_ms: f64,
    pub calcium_influx_gain: f64,
    pub plateau_threshold: f64,
    pub plateau_gain: f64,
}

impl ActiveDendriteSpec {
    /// Extract only the dendrite-specific values from the full biological profile.
    pub fn from_bio(bio: &AarnnBioParams) -> Self {
        Self {
            enabled: bio.dendritic_active_enabled,
            calcium_tau_ms: bio.dendritic_ca_tau_ms,
            plateau_tau_ms: bio.dendritic_plateau_tau_ms,
            calcium_influx_gain: bio.dendritic_ca_influx_gain,
            plateau_threshold: bio.dendritic_plateau_threshold,
            plateau_gain: bio.dendritic_plateau_gain,
        }
    }
}

/// Precompute all exponential decays and derived gains for one AARNN site.
///
/// This is the software analogue of configuring an FPAA tile with time constants,
/// bias currents, and preset neuron parameters before streaming activity through it.
pub fn precalculate_decays(dt_ms: f64, bio: &AarnnBioParams) -> AarnnDecays {
    AarnnDecays {
        stp_rec_decay: libm::exp(-(dt_ms / bio.stp_tau_rec_ms.max(1e-6))),
        stp_facil_decay: libm::exp(-(dt_ms / bio.stp_tau_facil_ms.max(1e-6))),
        syn_decay_ampa: libm::exp(-(dt_ms / bio.ampa_tau_ms.max(1e-6))),
        syn_decay_nmda: libm::exp(-(dt_ms / bio.nmda_tau_ms.max(1e-6))),
        syn_decay_gaba: libm::exp(-(dt_ms / bio.gaba_tau_ms.max(1e-6))),
        thr_decay: libm::exp(-(dt_ms / bio.adaptive_threshold_tau_ms.max(1e-6))),
        homeo_decay: libm::exp(-(dt_ms / bio.homeostasis_tau_ms.max(1e-6))),
        base_homeo_target: bio.homeostasis_target_rate_hz * dt_ms / 1000.0,
        izh_refractory_steps: (bio.izh_refractory_ms / dt_ms.max(1e-6)).round() as i32,
        neuromod_plasticity_gain: if bio.neuromodulation_enabled {
            (bio.dopamine_gain / bio.serotonin_gain.max(1e-6)).max(0.0)
        } else {
            1.0
        },
        neuromod_excitability_gain: if bio.neuromodulation_enabled {
            bio.acetylcholine_gain.max(0.0)
        } else {
            1.0
        },
        izh_params: izh_params_for(bio, dt_ms),
    }
}

/// The Izhikevich parameters of a cell type: its preset with its synaptic
/// reversal potentials (None for both by default: the legacy current-based
/// integration, unchanged) and, when the type sets a measured resting
/// potential (`AarnnBioParams::izh_rest_mv`), the shift of its intrinsic
/// voltage frame that puts its rest there.
pub fn izh_params_for(bio: &AarnnBioParams, dt_ms: f64) -> IzhikevichParams {
    let mut p = IzhikevichParams::from_preset(&bio.izh_preset, dt_ms);
    p.inh_reversal_mv = bio.inhibitory_reversal_mv;
    p.exc_reversal_mv = bio.excitatory_reversal_mv;
    p.inh_weight_reference = bio.inhibitory_weight_reference;
    if let Some(rest) = bio.izh_rest_mv.filter(|r| r.is_finite())
        && let Some(root) =
            crate::neuron_kernels::izh_resting_root_mv(p, izh_resting_threshold_offset(bio))
    {
        p.v_shift_mv = rest - root;
        p.rest_mv = Some(rest);
    }
    p
}

/// The threshold offset an unstimulated cell of type `bio` settles at: the
/// adaptive offset decays towards 0 and is held inside
/// `[adaptive_threshold_min, adaptive_threshold_max]` (a class offset is its
/// floor), and it is 0 with the adaptive threshold off.
pub fn izh_resting_threshold_offset(bio: &AarnnBioParams) -> f64 {
    if bio.adaptive_threshold_enabled {
        0.0f64
            .max(bio.adaptive_threshold_min)
            .min(bio.adaptive_threshold_max)
    } else {
        0.0
    }
}

/// Dissociation constant of the NMDA Mg2+ block at 0 mV (mM), Jahr & Stevens (1990).
pub const NMDA_MG_KD_MM: f64 = 3.57;

/// Peak inward drive `B(V) (E - V)` of the reference block
/// ([`MgBlock::JAHR_STEVENS`]: 1 mM Mg2+, 0.062 per mV, E = 0 mV), in mV.
///
/// The Mg2+-block current is divided by this constant, so a fully conducting
/// NMDA state carries at most its own value (at [`NMDA_MG_PEAK_MV`]), as the
/// legacy gate did when open. The constant is fixed rather than recomputed
/// for each parameter set: lowering [Mg2+] or moving the reversal then
/// changes the current as it does in a neuron, instead of being renormalised
/// away.
pub const NMDA_MG_PEAK_DRIVE_MV: f64 = 10.826_154_443_360_835;

/// Membrane potential of the reference block's peak inward drive (mV).
pub const NMDA_MG_PEAK_MV: f64 = -26.955_186_458_068_88;

/// Bounds applied to the configured extracellular Mg2+ (mM). 0 is Mg2+-free
/// saline; 10 mM covers high-Mg2+ salines and invertebrate haemolymph.
pub const NMDA_MG_MM_BOUNDS: (f64, f64) = (0.0, 10.0);

/// Bounds applied to the configured block slope (per mV). Woodhull fits put
/// the slope at `2 delta F / RT` with an electrical distance `delta` of about
/// 0.5-1.0, i.e. 0.04-0.08 per mV near body temperature.
pub const NMDA_MG_SLOPE_BOUNDS_PER_MV: (f64, f64) = (0.03, 0.12);

/// Bounds applied to the configured NMDA reversal potential (mV).
pub const NMDA_E_REV_BOUNDS_MV: (f64, f64) = (-10.0, 10.0);

/// Membrane potentials are clamped to this range (mV) before the block is
/// evaluated, so the exponential stays finite.
pub const NMDA_V_EVAL_BOUNDS_MV: (f64, f64) = (-200.0, 200.0);

/// Membrane potential used by the Mg2+ block when the caller passes none
/// (mV): the resting state of the regular-spiking Izhikevich cell.
pub const NMDA_DEFAULT_REST_MV: f64 = -70.0;

/// Mg2+ block of the NMDA receptor channel (Jahr & Stevens 1990).
///
/// `B(V) = 1 / (1 + [Mg2+] / 3.57 exp(-k V))` is the unblocked fraction of
/// the channels, and the current per unit conductance is `B(V) (E - V)`. It
/// peaks near -27 mV, falls to 0 at the reversal potential and turns outward
/// above it. Between rest and the peak the current-voltage curve has the
/// negative slope that makes NMDA spikes and plateaus regenerative.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MgBlock {
    /// Extracellular Mg2+ (mM).
    pub mg_mm: f64,
    /// Voltage slope `k` (per mV).
    pub slope_per_mv: f64,
    /// Reversal potential `E` (mV).
    pub e_rev_mv: f64,
}

impl MgBlock {
    /// 1 mM Mg2+, 0.062 per mV, E = 0 mV: half the channels unblocked at
    /// -20.5 mV.
    pub const JAHR_STEVENS: Self = Self {
        mg_mm: 1.0,
        slope_per_mv: 0.062,
        e_rev_mv: 0.0,
    };

    /// Build a block from configured values, clamped to the biological
    /// bounds above. A non-finite value takes the reference value.
    pub fn bounded(mg_mm: f64, slope_per_mv: f64, e_rev_mv: f64) -> Self {
        let pick = |v: f64, reference: f64, (lo, hi): (f64, f64)| {
            if v.is_finite() {
                v.clamp(lo, hi)
            } else {
                reference
            }
        };
        let r = Self::JAHR_STEVENS;
        Self {
            mg_mm: pick(mg_mm, r.mg_mm, NMDA_MG_MM_BOUNDS),
            slope_per_mv: pick(slope_per_mv, r.slope_per_mv, NMDA_MG_SLOPE_BOUNDS_PER_MV),
            e_rev_mv: pick(e_rev_mv, r.e_rev_mv, NMDA_E_REV_BOUNDS_MV),
        }
    }

    /// `[Mg2+] / K_d`, the factor device kernels receive.
    #[inline]
    pub fn mg_over_kd(&self) -> f64 {
        self.mg_mm / NMDA_MG_KD_MM
    }

    /// Unblocked fraction `B(V)` at `v_mv`.
    ///
    /// `libm::exp`, not `f64::exp`: the device kernels port libm's exp step
    /// for step, so CPU and GPU give bit-identical results (the platform's
    /// exp may differ in the last bit, and between platforms).
    #[inline]
    pub fn unblocked_fraction(&self, v_mv: f64) -> f64 {
        1.0 / (1.0 + self.mg_over_kd() * libm::exp(-self.slope_per_mv * v_mv))
    }

    /// Current per unit conductance `B(V) (E - V)` (mV); positive is inward
    /// (depolarising).
    #[inline]
    pub fn drive_mv(&self, v_mv: f64) -> f64 {
        self.unblocked_fraction(v_mv) * (self.e_rev_mv - v_mv)
    }

    /// The drive in units of the reference peak: the factor that turns the
    /// NMDA state into its current. 1 at the reference peak (about -27 mV),
    /// 0.29 at -70 mV, 0 at the reversal potential, negative above it.
    #[inline]
    pub fn conductance_gate(&self, v_mv: f64) -> f64 {
        let v = v_mv.clamp(NMDA_V_EVAL_BOUNDS_MV.0, NMDA_V_EVAL_BOUNDS_MV.1);
        self.drive_mv(v) / NMDA_MG_PEAK_DRIVE_MV
    }

    /// The factor the synaptic filter applies to the NMDA state over one
    /// integration step that starts at `v_mv`: [`Self::conductance_gate`]
    /// without its outward part, i.e. 0 at and above the reversal potential.
    ///
    /// The filter evaluates the block once, at the potential the step starts
    /// from, and the membrane holds that current for the whole step. The
    /// only potentials above the reversal (0 mV) a spiking cell reaches are
    /// spike upstrokes, which pass the +30 mV peak in a fraction of a
    /// millisecond. Held for the full step, the upstroke's outward current
    /// of a large NMDA state aborted spikes and then drove the membrane far
    /// past the reversal potential, to the integrator's -150 to -185 mV
    /// floor within one step, which a conductance cannot do: its current
    /// vanishes at its reversal potential. Found by the NMDA Mg-block retune
    /// QA (amendment 2, `docs/qa/nmda-mg-block-retune.md`).
    #[inline]
    pub fn step_gate(&self, v_mv: f64) -> f64 {
        self.conductance_gate(v_mv).max(0.0)
    }

    /// Membrane potential at which half the channels are unblocked (mV).
    pub fn half_block_mv(&self) -> f64 {
        libm::log(self.mg_mm / NMDA_MG_KD_MM) / self.slope_per_mv
    }
}

impl Default for MgBlock {
    fn default() -> Self {
        Self::JAHR_STEVENS
    }
}

/// The legacy NMDA input gate: `1 / (1 + exp(-s (V + 40)))`, or 1 when
/// `s <= 0`. `libm::exp`, bit-identical with the device kernels.
#[inline]
pub fn legacy_nmda_input_gate(sensitivity: f64, v_mv: f64) -> f64 {
    if sensitivity > 0.0 {
        let x = (sensitivity * (v_mv + 40.0)).clamp(-60.0, 60.0);
        1.0 / (1.0 + libm::exp(-x))
    } else {
        1.0
    }
}

/// Voltage dependence of the NMDA branch of [`apply_synaptic_filter`].
///
/// - [`NmdaGate::MgBlock`] (`NmdaGate::default()`; a network selects it by
///   naming `mg_block`, see [`NmdaGateModel`]): the NMDA state integrates the
///   ungated excitatory input, and each step its current is the state times
///   [`MgBlock::step_gate`] at that step's membrane potential (the block's
///   current, with no outward current on a step that starts above the
///   reversal potential). A depolarisation after the input still raises the
///   current, as in neurons.
/// - [`NmdaGate::InputSigmoid`] (legacy): each deposit is scaled once, at the
///   step it arrives, by [`legacy_nmda_input_gate`]; the current is the
///   state. A sensitivity of 0 is the ungated branch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NmdaGate {
    MgBlock {
        block: MgBlock,
        /// Potential used when the caller passes no membrane potential or a
        /// non-finite one (mV): the cell's resting potential. The legacy
        /// fallback of 0 mV would be the reversal potential here and silence
        /// the NMDA current.
        v_rest_mv: f64,
    },
    InputSigmoid {
        /// Slope per mV around -40 mV; 0 disables the gate. Without a
        /// membrane potential the legacy form evaluates the gate at 0 mV,
        /// as it always did.
        sensitivity: f64,
    },
}

impl Default for NmdaGate {
    fn default() -> Self {
        Self::MgBlock {
            block: MgBlock::JAHR_STEVENS,
            v_rest_mv: NMDA_DEFAULT_REST_MV,
        }
    }
}

impl NmdaGate {
    /// The gate a network is configured with. The Mg2+ block uses the
    /// bounded block parameters and the resting state of the network's
    /// Izhikevich preset as its fallback potential.
    pub fn from_network(net: &NetworkConfig) -> Self {
        match net.aarnn_nmda_gate_model {
            NmdaGateModel::MgBlock => Self::MgBlock {
                block: MgBlock::bounded(
                    net.aarnn_nmda_mg_mm,
                    net.aarnn_nmda_mg_slope_per_mv,
                    net.aarnn_nmda_e_rev_mv,
                ),
                v_rest_mv: resting_potential_mv(&net.aarnn_bio),
            },
            NmdaGateModel::LegacyInputSigmoid => Self::InputSigmoid {
                sensitivity: f64::from(net.aarnn_nmda_voltage_sensitivity.max(0.0)),
            },
            NmdaGateModel::Ungated => Self::ungated(),
        }
    }

    /// The legacy input sigmoid with slope `sensitivity` (per mV).
    pub fn legacy(sensitivity: f64) -> Self {
        Self::InputSigmoid {
            sensitivity: sensitivity.max(0.0),
        }
    }

    /// No voltage dependence.
    pub fn ungated() -> Self {
        Self::InputSigmoid { sensitivity: 0.0 }
    }

    /// The factor applied to the NMDA charge of an event at a constant
    /// membrane potential `vm` (`None`: the form's fallback potential).
    pub fn charge_factor(&self, vm: Option<f64>) -> f64 {
        match *self {
            Self::MgBlock { block, v_rest_mv } => block.step_gate(finite_or(vm, v_rest_mv)),
            Self::InputSigmoid { sensitivity } => {
                legacy_nmda_input_gate(sensitivity, vm.unwrap_or(0.0))
            }
        }
    }

    /// Flat arguments for the device `syn_filter` kernels.
    pub fn device_args(&self) -> NmdaGateDeviceArgs {
        match *self {
            Self::MgBlock { block, v_rest_mv } => NmdaGateDeviceArgs {
                model: NmdaGateDeviceArgs::MODEL_MG_BLOCK,
                sensitivity: 0.0,
                mg_over_kd: block.mg_over_kd(),
                slope_per_mv: block.slope_per_mv,
                e_rev_mv: block.e_rev_mv,
                peak_drive_mv: NMDA_MG_PEAK_DRIVE_MV,
                v_rest_mv,
            },
            Self::InputSigmoid { sensitivity } => NmdaGateDeviceArgs {
                model: NmdaGateDeviceArgs::MODEL_INPUT_SIGMOID,
                sensitivity,
                mg_over_kd: 0.0,
                slope_per_mv: 0.0,
                e_rev_mv: 0.0,
                peak_drive_mv: 1.0,
                v_rest_mv: 0.0,
            },
        }
    }
}

/// [`NmdaGate`] as the scalar arguments of the device `syn_filter` kernels
/// (`src/cl_compute.rs`), in the order the kernels declare them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NmdaGateDeviceArgs {
    pub model: i32,
    pub sensitivity: f64,
    pub mg_over_kd: f64,
    pub slope_per_mv: f64,
    pub e_rev_mv: f64,
    pub peak_drive_mv: f64,
    pub v_rest_mv: f64,
}

impl NmdaGateDeviceArgs {
    pub const MODEL_INPUT_SIGMOID: i32 = 0;
    pub const MODEL_MG_BLOCK: i32 = 1;
}

/// Resting potential of the Izhikevich cell `bio` configures (mV).
pub fn resting_potential_mv(bio: &AarnnBioParams) -> f64 {
    let (v, _) = izh_resting_state(IzhikevichParams::from_preset(&bio.izh_preset, 1.0));
    if v.is_finite() {
        v
    } else {
        NMDA_DEFAULT_REST_MV
    }
}

#[inline]
fn finite_or(v: Option<f64>, fallback: f64) -> f64 {
    match v {
        Some(x) if x.is_finite() => x,
        _ => fallback,
    }
}

/// Apply AMPA/NMDA/GABA filtering to a raw synaptic current vector.
///
/// Each index is updated independently so callers can provide either one shared site
/// configuration or a different configuration per neuron. The three state vectors are
/// updated in-place and the combined current is returned. `nmda_gate` selects how the
/// membrane potential acts on the NMDA branch (see [`NmdaGate`]); `vmem` is the
/// membrane potential at this step in mV.
///
/// An FPAA implementation would typically realize this block as three parallel analog
/// filters with weighted injection into a summing node. With the Mg2+ block the NMDA
/// section holds the ungated conductance and the block multiplies its output, so the
/// voltage dependence can sit on the host after the readout (AMES `bio/host`).
pub fn apply_synaptic_filter<F>(
    raw: &Array1<f64>,
    ampa: &mut Array1<f64>,
    nmda: &mut Array1<f64>,
    gaba: &mut Array1<f64>,
    vmem: Option<&Array1<f64>>,
    nmda_gate: NmdaGate,
    mut params_for_index: F,
) -> Array1<f64>
where
    F: FnMut(usize) -> SynapticDriveParams,
{
    let mut out = Array1::<f64>::zeros(raw.len());
    for i in 0..raw.len() {
        let params = params_for_index(i);
        let val = raw[i];
        let exc = val.max(0.0);
        let inh = (-val).max(0.0);
        let vm = vmem.and_then(|v| v.get(i)).copied();
        ampa[i] = ampa[i] * params.decay_ampa + exc * (1.0 - params.nmda_ratio);
        let nmda_current = match nmda_gate {
            NmdaGate::InputSigmoid { sensitivity } => {
                let gate = legacy_nmda_input_gate(sensitivity, vm.unwrap_or(0.0));
                nmda[i] = nmda[i] * params.decay_nmda + exc * params.nmda_ratio * gate;
                nmda[i]
            }
            NmdaGate::MgBlock { block, v_rest_mv } => {
                nmda[i] = nmda[i] * params.decay_nmda + exc * params.nmda_ratio;
                nmda[i] * block.step_gate(finite_or(vm, v_rest_mv))
            }
        };
        gaba[i] = gaba[i] * params.decay_gaba + inh;
        out[i] = (ampa[i] + nmda_current - gaba[i])
            * params.synaptic_gain
            * params.neuromod_excitability_gain;
    }
    out
}

/// Depth-0 synaptic current carrying the same charge per event as the
/// AMPA/NMDA/GABA filter, delivered within the current step.
///
/// The filtered path holds a state that decays by `d` per step, so a unit
/// excitatory sample deposits `(1 - r) / (1 - d_ampa) + r g / (1 - d_nmda)`
/// step-currents in total and a unit inhibitory sample `1 / (1 - d_gaba)`.
/// `g` is [`NmdaGate::charge_factor`] at the present membrane potential: the
/// legacy gate of the deposit, or the Mg2+ block, which the filtered path
/// applies at every step of the kernel and which equals this when the
/// potential holds still over the kernel. Without this scaling an unfiltered
/// (depth 0) synapse carried only `dt` worth of charge per spike, ~14x less
/// than the same weight at depth >= 1 with default time constants, so the
/// detail levels did not approximate the same synapse.
pub fn instantaneous_synaptic_charge<F>(
    raw: &Array1<f64>,
    vmem: Option<&Array1<f64>>,
    nmda_gate: NmdaGate,
    mut params_for_index: F,
) -> Array1<f64>
where
    F: FnMut(usize) -> SynapticDriveParams,
{
    let mut out = Array1::<f64>::zeros(raw.len());
    for i in 0..raw.len() {
        let params = params_for_index(i);
        let val = raw[i];
        let exc = val.max(0.0);
        let inh = (-val).max(0.0);
        let nmda_factor = nmda_gate.charge_factor(vmem.and_then(|v| v.get(i)).copied());
        let sum = |d: f64| 1.0 / (1.0 - d.clamp(0.0, 1.0 - 1.0e-9));
        let charge = exc
            * ((1.0 - params.nmda_ratio) * sum(params.decay_ampa)
                + params.nmda_ratio * nmda_factor * sum(params.decay_nmda))
            - inh * sum(params.decay_gaba);
        out[i] = charge * params.synaptic_gain * params.neuromod_excitability_gain;
    }
    out
}

/// Default reversal potential of the excitatory channel under separate
/// integration (mV): AMPA / kainate and nicotinic ACh receptors are
/// non-selective cation channels that reverse near 0 mV (Jonas & Sakmann
/// 1992, hippocampal AMPA receptors at about 0 mV).
pub const DEFAULT_EXCITATORY_REVERSAL_MV: f64 = 0.0;

/// Default reversal potential of the inhibitory channel under separate
/// integration (mV): the Cl- reversal of GABA-A / glycine (and invertebrate
/// GluCl) receptors, about -70 to -80 mV in mature neurons (Kaila 1994).
pub const DEFAULT_INHIBITORY_REVERSAL_MV: f64 = -75.0;

/// Smallest driving force (mV) a channel's reversal must have at the cell
/// type's synaptic reference potential (its intrinsic rest, see
/// `neuron_kernels::izh_synaptic_reference_mv`). A weight is the current
/// its synapse carries there, so a reversal at (or beyond) the reference
/// cannot carry it: such a configuration is refused when the network is
/// built or loaded (`runner::synaptic_reversal_refusal`), never moved. (A
/// depolarising Cl- reversal, as in immature neurons, or purely shunting
/// inhibition with the reversal at rest, needs a conductance-valued weight
/// the current-at-rest weights cannot express.)
pub const MIN_DRIVING_FORCE_MV: f64 = 1.0;

/// One cell's chemical synaptic input of one step, accumulated over its
/// presynaptic events (`acc += w * atten * stp`).
///
/// `split = false` (net integration, the default): every term is added to
/// `exc` in order, so `exc` is bit-identical to the legacy `let mut acc =
/// 0.0; acc += x` sum and `inh` stays 0. `split = true` (separate
/// integration): the term of a negative-weight (inhibitory) synapse is added
/// to `inh` instead, which is therefore a negative sum (`exc + inh` is the
/// net sum up to rounding). Attenuation and STP scales are >= 0, so the sign
/// of a term is the sign of its weight.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EiSum {
    /// Excitatory sum (the net sum when `split` is false).
    pub exc: f64,
    /// Inhibitory sum (<= 0; always 0 when `split` is false).
    pub inh: f64,
    /// Keep inhibitory terms apart.
    pub split: bool,
}

impl EiSum {
    /// An empty sum.
    #[inline(always)]
    pub fn new(split: bool) -> Self {
        Self {
            exc: 0.0,
            inh: 0.0,
            split,
        }
    }

    /// Add the sum into cell `j` of the excitatory (net) vector and, when
    /// `inh` holds a cell `j` (separate integration), of the inhibitory one.
    #[inline(always)]
    pub fn add_into(self, exc: &mut Array1<f64>, inh: &mut Array1<f64>, j: usize) {
        exc[j] += self.exc;
        if let Some(x) = inh.get_mut(j) {
            *x += self.inh;
        }
    }
}

impl std::ops::AddAssign<f64> for EiSum {
    #[inline(always)]
    fn add_assign(&mut self, x: f64) {
        if self.split && x < 0.0 {
            self.inh += x;
        } else {
            self.exc += x;
        }
    }
}

/// A sparse row walk adds each synapse's term exactly as the dense loop's
/// `acc += x` does, so a sparse layer splits its drive like a dense one.
impl crate::aarnn::sparse::DriveAccumulator for EiSum {
    #[inline(always)]
    fn add_synapse(&mut self, _w: f64, x: f64) {
        *self += x;
    }
}

/// Add `x` to cell `j` of an inhibitory sum vector that is empty under the
/// net integration (no-op then).
#[inline(always)]
pub fn add_inh(inh: &mut Array1<f64>, j: usize, x: f64) {
    if let Some(v) = inh.get_mut(j) {
        *v += x;
    }
}

/// Synaptic drive of one cell for one step under separate integration: one
/// value per receptor channel, after the receptor kinetics.
///
/// The excitatory and inhibitory channels are given as the current (mV/ms,
/// the Izhikevich current unit) they carry at the cell type's synaptic
/// reference potential, its intrinsic resting potential, so a weight means
/// the same at rest under either integration. The membrane model turns
/// them into conductances with that reference and its reversals
/// (`neuron_kernels`): `g = drive / |E - V_ref|`, current `g (E - V)`. The
/// conductance belongs to the synapse: it does not depend on the cell's
/// tonic input or any other state of the cell. The NMDA channel under the
/// Mg2+ block is a conductance already, `B(V0)` at the step's starting
/// potential, with its own reversal.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SynapticChannels {
    /// AMPA / nicotinic drive (and the NMDA state under the legacy input
    /// sigmoid, which has no driving force of its own), >= 0.
    pub exc: f64,
    /// NMDA conductance under the Mg2+ block (per ms), >= 0.
    pub g_nmda: f64,
    /// NMDA reversal potential (mV).
    pub e_nmda: f64,
    /// GABA-A / GluCl drive, as the magnitude of its current at rest, >= 0.
    pub inh: f64,
}

impl SynapticChannels {
    /// Scale every channel (a postsynaptic efficacy factor such as
    /// neuromodulated transmission or volume transmission).
    #[inline]
    pub fn scale(&mut self, f: f64) {
        self.exc *= f;
        self.g_nmda *= f;
        self.inh *= f;
    }

    /// The legacy scalar view: the current the channels carry with every
    /// excitatory channel at its resting-potential drive, the NMDA channel
    /// at `v_mv` and inhibition subtracted (what the net filter would have
    /// returned from these channel states).
    #[inline]
    pub fn rest_equivalent_net(&self, v_mv: f64) -> f64 {
        self.exc + self.g_nmda * (self.e_nmda - v_mv).max(0.0) - self.inh
    }

    /// Non-finite channels become 0 and every channel is held inside the
    /// envelope of [`sanitize_current_value`] (the NMDA conductance so that
    /// its reference peak drive stays inside it).
    #[inline]
    pub fn sanitize(&mut self) {
        let lim = |x: f64, hi: f64| if x.is_finite() { x.clamp(0.0, hi) } else { 0.0 };
        self.exc = lim(self.exc, I_ABS_LIMIT);
        self.inh = lim(self.inh, I_ABS_LIMIT);
        self.g_nmda = lim(self.g_nmda, I_ABS_LIMIT / NMDA_MG_PEAK_DRIVE_MV);
        if !self.e_nmda.is_finite() {
            self.e_nmda = MgBlock::JAHR_STEVENS.e_rev_mv;
        }
    }

    /// Synaptic conductance and conductance-weighted reversal `(G, GE)` of
    /// the channels for a cell with synaptic reference potential `ref_mv`
    /// (where each channel's drive is its current) and excitatory and
    /// inhibitory reversals `e_exc` / `e_inh` (mV): the synaptic current is
    /// `GE - G V`. The reversals are used as given. A configuration with a
    /// driving force below [`MIN_DRIVING_FORCE_MV`] at the reference is
    /// refused before any step runs; the floor here only keeps a channel
    /// finite should one reach the kernel anyway (it bounds the
    /// conductance, it never moves the reversal).
    #[inline]
    pub fn conductance(&self, ref_mv: f64, e_exc: f64, e_inh: f64) -> (f64, f64) {
        self.conductance_with(
            ref_mv,
            e_exc,
            e_inh,
            InhibitoryWeightReference::DrivingForce,
        )
    }

    /// [`Self::conductance`] with the inhibitory weight referred as
    /// `inh_ref` says ([`InhibitoryWeightReference`]): the default divides
    /// it by its own driving force at the reference, `V_ref - E_inh`;
    /// `EqualConductance` by the excitatory one, `E_exc - V_ref`, so one unit
    /// of weight is the same conductance on both channels; `GeometricMean`
    /// by the geometric mean of the two. The excitatory and NMDA channels
    /// and every reversal are the same in all three.
    #[inline]
    pub fn conductance_with(
        &self,
        ref_mv: f64,
        e_exc: f64,
        e_inh: f64,
        inh_ref: InhibitoryWeightReference,
    ) -> (f64, f64) {
        let exc_force = (e_exc - ref_mv).max(MIN_DRIVING_FORCE_MV);
        let inh_force = (ref_mv - e_inh).max(MIN_DRIVING_FORCE_MV);
        let g_e = self.exc / exc_force;
        let g_i = self.inh
            / match inh_ref {
                InhibitoryWeightReference::DrivingForce => inh_force,
                InhibitoryWeightReference::EqualConductance => exc_force,
                InhibitoryWeightReference::GeometricMean => libm::sqrt(exc_force * inh_force),
            };
        (
            g_e + self.g_nmda + g_i,
            g_e * e_exc + self.g_nmda * self.e_nmda + g_i * e_inh,
        )
    }
}

/// Split a cell's excitatory and inhibitory step input into channel inputs
/// `(exc >= 0, inh >= 0)`. `inh` is the negative sum of [`EiSum`]; a
/// negative remainder in `exc` (a net source that was not split) is
/// inhibition too and is not lost.
#[inline]
fn channel_inputs(exc: f64, inh: f64) -> (f64, f64) {
    let e = if exc.is_finite() { exc } else { 0.0 };
    let i = if inh.is_finite() { inh } else { 0.0 };
    (e.max(0.0), (-i).max(0.0) + (-e).max(0.0))
}

/// [`apply_synaptic_filter`] with separate channels: the excitatory input
/// `exc` feeds the AMPA and NMDA states and the inhibitory input `inh` (a
/// negative sum, see [`EiSum`]) the GABA state, each on its own, so
/// simultaneous excitation and inhibition no longer cancel before the
/// receptor kinetics. Each state follows its own kernel exactly as in the
/// net filter; the channels are returned for conductance-based integration
/// (see [`SynapticChannels`]) instead of being combined into one current.
///
/// With the Mg2+ block the NMDA channel is the conductance `state B(V0) /
/// NMDA_MG_PEAK_DRIVE_MV`: at `V0` its current `g (E - V0)` is the net
/// filter's NMDA current, and the membrane integrates the driving force
/// implicitly, so it needs no outward-current cut above the reversal.
#[allow(clippy::too_many_arguments)]
pub fn apply_synaptic_filter_channels<F>(
    exc: &Array1<f64>,
    inh: &Array1<f64>,
    ampa: &mut Array1<f64>,
    nmda: &mut Array1<f64>,
    gaba: &mut Array1<f64>,
    vmem: Option<&Array1<f64>>,
    nmda_gate: NmdaGate,
    mut params_for_index: F,
) -> Vec<SynapticChannels>
where
    F: FnMut(usize) -> SynapticDriveParams,
{
    (0..exc.len())
        .map(|i| {
            let params = params_for_index(i);
            let (e_in, i_in) = channel_inputs(exc[i], inh.get(i).copied().unwrap_or(0.0));
            let vm = vmem.and_then(|v| v.get(i)).copied();
            ampa[i] = ampa[i] * params.decay_ampa + e_in * (1.0 - params.nmda_ratio);
            let (exc_drive, g_nmda, e_nmda) = match nmda_gate {
                NmdaGate::InputSigmoid { sensitivity } => {
                    let gate = legacy_nmda_input_gate(sensitivity, vm.unwrap_or(0.0));
                    nmda[i] = nmda[i] * params.decay_nmda + e_in * params.nmda_ratio * gate;
                    (ampa[i] + nmda[i], 0.0, MgBlock::JAHR_STEVENS.e_rev_mv)
                }
                NmdaGate::MgBlock { block, v_rest_mv } => {
                    nmda[i] = nmda[i] * params.decay_nmda + e_in * params.nmda_ratio;
                    let b = block.unblocked_fraction(
                        finite_or(vm, v_rest_mv)
                            .clamp(NMDA_V_EVAL_BOUNDS_MV.0, NMDA_V_EVAL_BOUNDS_MV.1),
                    );
                    (ampa[i], nmda[i] * b / NMDA_MG_PEAK_DRIVE_MV, block.e_rev_mv)
                }
            };
            gaba[i] = gaba[i] * params.decay_gaba + i_in;
            let gain = params.synaptic_gain * params.neuromod_excitability_gain;
            SynapticChannels {
                exc: exc_drive * gain,
                g_nmda: g_nmda * gain,
                e_nmda,
                inh: gaba[i] * gain,
            }
        })
        .collect()
}

/// Largest magnitude of one current sample (mV/ms); see
/// [`sanitize_current_value`].
pub const I_ABS_LIMIT: f64 = 250.0;

/// Clamp one current sample into a numerically stable range.
///
/// In the software model this avoids runaway states and NaNs. In hardware the same
/// role would be performed by supply rails, source degeneration, or explicit limiter
/// cells, so this function defines the numerical envelope the digital model expects.
#[inline]
pub fn sanitize_current_value(i: f64) -> f64 {
    if !i.is_finite() {
        0.0
    } else {
        i.clamp(-I_ABS_LIMIT, I_ABS_LIMIT)
    }
}

/// Clamp every entry of a current vector with [`sanitize_current_value`].
#[inline]
pub fn sanitize_current_array(curr: &mut Array1<f64>) {
    for v in curr.iter_mut() {
        *v = sanitize_current_value(*v);
    }
}

/// Apply a mean-field gap-junction term using the layer-average membrane potential.
///
/// This is the cheapest fallback when no explicit geometry is available. It behaves
/// like a resistive coupling from each membrane node toward the layer mean.
pub fn apply_gap_junction_mean_field(curr: &mut Array1<f64>, v: &Array1<f64>, strength: f64) {
    if strength <= 0.0 || curr.len() < 2 || v.len() != curr.len() {
        return;
    }
    let mean_v = v.iter().sum::<f64>() / (v.len() as f64);
    for j in 0..curr.len() {
        curr[j] += strength * (mean_v - v[j]);
    }
}

/// Apply a locality-aware gap-junction term using explicit 3D positions.
///
/// Returns `true` if local coupling was applied and `false` if the caller should fall
/// back to a coarser approximation. The optional mask lets the caller restrict the
/// coupling network to inhibitory or otherwise special subpopulations.
///
/// Uses a spatial hash grid (cell side = `radius`) so each neuron only examines the
/// 27 neighbouring cells instead of all N neurons, reducing the cost from O(N²) to
/// O(N × k) where k is the average number of neurons within one radius.
///
/// In an FPAA this block could be implemented by short programmable resistive links or
/// transconductance couplers between neighboring cells that share a local routing island.
pub fn apply_local_gap_junction_coupling<P>(
    curr: &mut Array1<f64>,
    v: &Array1<f64>,
    strength: f64,
    radius: f64,
    inhibitory_mask: Option<&[bool]>,
    mut position_of: P,
) -> bool
where
    P: FnMut(usize) -> SpatialPoint3,
{
    if strength <= 0.0 || radius <= 0.0 || curr.len() < 2 || v.len() != curr.len() {
        return false;
    }

    let n = curr.len();

    // Collect all positions eagerly so we can reference them without re-calling
    // the closure (which may mutate external state).
    let positions: Vec<SpatialPoint3> = (0..n).map(|i| position_of(i)).collect();

    // Build a spatial hash grid with cell side = radius so that all neurons
    // reachable from j are in j's cell or one of its 26 face/edge/corner neighbours.
    let inv_r = 1.0 / radius;
    let cell_key = |p: &SpatialPoint3| -> (i64, i64, i64) {
        (
            (p.x * inv_r).floor() as i64,
            (p.y * inv_r).floor() as i64,
            (p.z * inv_r).floor() as i64,
        )
    };

    let mut grid: HashMap<(i64, i64, i64), Vec<usize>> = HashMap::new();
    for i in 0..n {
        if inhibitory_mask
            .and_then(|mask| mask.get(i))
            .copied()
            .is_some_and(|flag| !flag)
        {
            continue;
        }
        grid.entry(cell_key(&positions[i])).or_default().push(i);
    }

    let mut delta = vec![0.0f64; n];
    let mut local_edges = 0usize;
    let r2 = radius * radius;

    for j in 0..n {
        if inhibitory_mask
            .and_then(|mask| mask.get(j))
            .copied()
            .is_some_and(|flag| !flag)
        {
            continue;
        }
        let pj = &positions[j];
        let (cx, cy, cz) = cell_key(pj);
        let mut sum = 0.0f64;
        let mut wsum = 0.0f64;

        // Only examine the 3×3×3 = 27 cells that can contain neurons within `radius`.
        for ddz in -1i64..=1 {
            for ddy in -1i64..=1 {
                for ddx in -1i64..=1 {
                    let Some(candidates) = grid.get(&(cx + ddx, cy + ddy, cz + ddz)) else {
                        continue;
                    };
                    for &i in candidates {
                        if i == j {
                            continue;
                        }
                        let pi = &positions[i];
                        let dx = pi.x - pj.x;
                        let dy = pi.y - pj.y;
                        let dz = pi.z - pj.z;
                        let d2 = dx * dx + dy * dy + dz * dz;
                        if d2 <= r2 && d2 > 1.0e-18 {
                            let d = d2.sqrt();
                            let w = (1.0 - d / radius).max(0.0);
                            sum += w * (v[i] - v[j]);
                            wsum += w;
                            local_edges += 1;
                        }
                    }
                }
            }
        }
        if wsum > 1.0e-9 {
            delta[j] = strength * (sum / wsum);
        }
    }

    if local_edges == 0 {
        return false;
    }
    for j in 0..n {
        curr[j] += delta[j];
    }
    true
}

/// Compute a multiplicative volume-transmission field for one layer.
///
/// `sources` should contain the positions of active neuromodulatory neurons. The
/// returned vector is initialized to 1.0 so callers can multiply it directly into the
/// synaptic current. Analog arrays can approximate this behavior with slow diffusive
/// fields, shared bias lines, or subthreshold diffusor networks.
pub fn volume_transmission_factors_for_layer<P>(
    neuron_count: usize,
    radius: f64,
    strength: f64,
    tone: f64,
    sources: &[SpatialPoint3],
    mut position_of: P,
) -> Array1<f64>
where
    P: FnMut(usize) -> SpatialPoint3,
{
    // Collect positions once so the inner loop can be parallelised.
    let positions: Vec<SpatialPoint3> = (0..neuron_count).map(|j| position_of(j)).collect();
    volume_transmission_factors_from_positions(radius, strength, tone, sources, &positions)
}

/// Parallel-friendly variant that takes pre-computed positions.
pub fn volume_transmission_factors_from_positions(
    radius: f64,
    strength: f64,
    tone: f64,
    sources: &[SpatialPoint3],
    positions: &[SpatialPoint3],
) -> Array1<f64> {
    let neuron_count = positions.len();
    let mut factors = Array1::from_elem(neuron_count, 1.0);
    if neuron_count == 0 || radius <= 0.0 || strength <= 0.0 || sources.is_empty() {
        return factors;
    }

    let tone_scale = tone.clamp(0.0, 3.0) / 3.0;
    let two_sigma2 = 2.0 * radius * radius;
    let r2 = radius * radius;

    #[cfg(feature = "parallel")]
    {
        use rayon::prelude::*;
        // Use as_slice_mut() to get a standard &mut [f64] so we can zip with rayon.
        if let Some(slice) = factors.as_slice_mut() {
            slice
                .par_iter_mut()
                .zip(positions.par_iter())
                .for_each(|(f, p)| {
                    let mut field = 0.0f64;
                    for src in sources {
                        let dx = p.x - src.x;
                        let dy = p.y - src.y;
                        let dz = p.z - src.z;
                        let d2 = dx * dx + dy * dy + dz * dz;
                        if d2 <= r2 {
                            field += libm::exp(-(d2 / two_sigma2));
                        }
                    }
                    *f = (1.0 + strength * tone_scale * field).clamp(0.5, 2.5);
                });
        } else {
            // Non-contiguous layout fallback (rare).
            for (f, p) in factors.iter_mut().zip(positions.iter()) {
                let mut field = 0.0f64;
                for src in sources {
                    let dx = p.x - src.x;
                    let dy = p.y - src.y;
                    let dz = p.z - src.z;
                    let d2 = dx * dx + dy * dy + dz * dz;
                    if d2 <= r2 {
                        field += libm::exp(-(d2 / two_sigma2));
                    }
                }
                *f = (1.0 + strength * tone_scale * field).clamp(0.5, 2.5);
            }
        }
    }
    #[cfg(not(feature = "parallel"))]
    for (f, p) in factors.iter_mut().zip(positions.iter()) {
        let mut field = 0.0f64;
        for src in sources {
            let dx = p.x - src.x;
            let dy = p.y - src.y;
            let dz = p.z - src.z;
            let d2 = dx * dx + dy * dy + dz * dz;
            if d2 <= r2 {
                field += libm::exp(-(d2 / two_sigma2));
            }
        }
        *f = (1.0 + strength * tone_scale * field).clamp(0.5, 2.5);
    }
    factors
}

/// Update one active dendritic compartment and reshape the local current.
///
/// The caller owns the calcium and plateau state variables. This function updates them
/// in place and multiplies the current if the compartment enters a plateau-like state.
/// A future FPAA macrocell could implement the same behavior using a leaky integrator,
/// threshold element, and a programmable current-gain path placed between dendrite and
/// soma summing node.
pub fn apply_active_dendritic_compartment(
    curr: &mut f64,
    calcium_state: &mut f64,
    plateau_state: &mut f64,
    dt_ms: f64,
    spec: ActiveDendriteSpec,
    structure: DendriteStructureSignal,
) {
    if let Some(gain) = update_active_dendritic_compartment(
        *curr,
        calcium_state,
        plateau_state,
        dt_ms,
        spec,
        structure,
    ) {
        if *curr >= 0.0 {
            *curr *= gain;
        } else {
            *curr *= 1.0 + 0.25 * (gain - 1.0);
        }
    }
}

/// The state update of [`apply_active_dendritic_compartment`] driven by
/// `drive` (the net synaptic current): advances the calcium and plateau
/// states and returns the plateau gain for depolarising input (`None` when
/// the compartment is off; hyperpolarising input gets
/// `1 + 0.25 (gain - 1)`).
pub fn update_active_dendritic_compartment(
    drive_current: f64,
    calcium_state: &mut f64,
    plateau_state: &mut f64,
    dt_ms: f64,
    spec: ActiveDendriteSpec,
    structure: DendriteStructureSignal,
) -> Option<f64> {
    if !spec.enabled {
        return None;
    }
    let tau_ca = spec.calcium_tau_ms.max(1.0);
    let tau_plateau = spec.plateau_tau_ms.max(1.0);
    let ca_decay = libm::exp(-dt_ms.max(0.001) / tau_ca);
    let plateau_decay = libm::exp(-dt_ms.max(0.001) / tau_plateau);
    let ca_influx = spec.calcium_influx_gain.max(0.0);
    let plateau_threshold = spec.plateau_threshold.max(0.0);
    let plateau_gain = spec.plateau_gain.max(0.0);
    if ca_influx <= 0.0 || plateau_gain <= 0.0 {
        return None;
    }

    let branch_factor = structure.branching_gain.clamp(1.0, 3.0);
    let exc = drive_current.max(0.0);
    let drive = 0.75 * exc + 0.25 * structure.local_stimulus.max(0.0) * branch_factor;
    let ca = (*calcium_state * ca_decay + ca_influx * drive).clamp(0.0, 1.0e6);
    *calcium_state = ca;

    let over = (ca - plateau_threshold).max(0.0);
    let trigger = over / (1.0 + over);
    let plateau =
        (*plateau_state * plateau_decay + trigger * (1.0 - plateau_decay)).clamp(0.0, 1.0);
    *plateau_state = plateau;

    Some((1.0 + plateau_gain * plateau * branch_factor).clamp(1.0, 3.0))
}

/// Input conductance (per ms) of a canonical Izhikevich cell
/// (`v' = 0.04 v^2 + 5 v + 140 - u + I`, `u' = a (b v - u)`) at its intrinsic
/// rest: with `u = b v` the rest is the lower root of
/// `0.04 v^2 + (5 - b) v + 140`, where the slope of the steady-state current
/// is `-sqrt((5 - b)^2 - 4 * 0.04 * 140)`. `None` when the cell has no rest.
pub fn izh_rest_input_conductance(recovery_sensitivity_b: f64) -> Option<f64> {
    let k = 5.0 - recovery_sensitivity_b;
    let disc = k * k - 4.0 * 0.04 * 140.0;
    (disc > 0.0).then(|| disc.sqrt())
}

/// One step of a passive neurite's low-pass
/// ([`AarnnBioParams::neurite_filter_tau_ms`]): the current reaching the
/// spike initiation zone, `state`, relaxes toward the cell's `input` with
/// time constant `tau_ms` (exact exponential step, unit DC gain) and is
/// returned. A state that is not finite (a cell that has not been filtered
/// before) starts at the input, so switching the filter on adds no
/// transient. A `tau_ms` that is not positive and finite passes the input
/// through.
pub fn neurite_lowpass_step(state: &mut f64, input: f64, dt_ms: f64, tau_ms: f64) -> f64 {
    if !state.is_finite() || !(tau_ms.is_finite() && tau_ms > 0.0) {
        *state = input;
        return input;
    }
    let a = 1.0 - libm::exp(-dt_ms.max(0.0) / tau_ms);
    *state += (input - *state) * a;
    *state
}

/// One step of a dendritic persistent inward current ([`DendriticPicParams`]):
/// advances the activation `m` toward `m_inf(V)` (rising with `tau_on_ms`,
/// falling with `tau_off_ms`) and returns the current it adds to the cell,
/// `r g_input m (E - V)`, in the cell's current units (`g_input` from
/// [`izh_rest_input_conductance`]).
pub fn dendritic_pic_step(
    v_mv: f64,
    activation: &mut f64,
    dt_ms: f64,
    pic: &DendriticPicParams,
    g_input: f64,
) -> f64 {
    let slope = pic.slope_mv.max(1e-6);
    let m_inf = 1.0 / (1.0 + libm::exp((pic.v_half_mv - v_mv) / slope));
    let tau = if m_inf > *activation {
        pic.tau_on_ms
    } else {
        pic.tau_off_ms
    }
    .max(1e-6);
    let a = 1.0 - libm::exp(-dt_ms.max(0.0) / tau);
    *activation = (*activation + (m_inf - *activation) * a).clamp(0.0, 1.0);
    pic.somatic_ratio() * g_input.max(0.0) * *activation * (pic.reversal_mv - v_mv)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ndarray::arr1;

    #[test]
    fn izh_rest_input_conductance_matches_the_rs_cell() {
        // RS (b 0.2): (5 - 0.2)^2 - 22.4 = 0.64.
        let g = izh_rest_input_conductance(0.2).unwrap();
        assert!((g - 0.8).abs() < 1e-12, "{g}");
        // b past the saddle-node point: no rest.
        assert!(izh_rest_input_conductance(0.3).is_none());
    }

    #[test]
    fn dendritic_pic_somatic_ratio_is_the_published_table() {
        // Kurian et al. 2011 Table 1: g_CaP 0.25, g_L 0.51, g_c 0.1, p 0.1.
        let r = DendriticPicParams::SPINAL_MOTONEURON.somatic_ratio();
        let want = (0.25 * 0.9 / 0.51) * (0.1 / (0.1 + 0.51 * 0.9));
        assert!((r - want).abs() < 1e-12 && (r - 0.0789).abs() < 1e-3, "{r}");
    }

    #[test]
    fn neurite_lowpass_has_its_time_constant_and_unit_dc_gain() {
        // A step of input: after one time constant the SIZ current has
        // covered 1 - 1/e of the step, and it settles on the input.
        let (dt, tau) = (0.25, 34.0);
        let mut x = 0.0;
        let steps = (tau / dt) as usize;
        for _ in 0..steps {
            neurite_lowpass_step(&mut x, 1.0, dt, tau);
        }
        assert!((x - (1.0 - (-1.0f64).exp())).abs() < 1e-9, "{x}");
        for _ in 0..40 * steps {
            neurite_lowpass_step(&mut x, 1.0, dt, tau);
        }
        assert!((x - 1.0).abs() < 1e-12, "{x}");
        // A new cell starts at its input; no positive time constant passes
        // the input through.
        let mut fresh = f64::NAN;
        assert_eq!(neurite_lowpass_step(&mut fresh, 3.5, dt, tau), 3.5);
        let mut y = 0.0;
        assert_eq!(neurite_lowpass_step(&mut y, -2.0, dt, 0.0), -2.0);
        // A fast fluctuation is attenuated: a 1 ms pulse of 10 reaches
        // under a tenth of its height through a 34 ms neurite.
        let mut z = 0.0;
        for _ in 0..4 {
            neurite_lowpass_step(&mut z, 10.0, dt, tau);
        }
        assert!(z < 1.0 && z > 0.0, "{z}");
    }

    #[test]
    fn dendritic_pic_is_voltage_gated_with_measured_kinetics() {
        let pic = DendriticPicParams::SPINAL_MOTONEURON;
        let g = izh_rest_input_conductance(0.2).unwrap();
        let full = |v: f64| pic.somatic_ratio() * g * (pic.reversal_mv - v);
        // At rest (-70 mV) the activation settles at m_inf(-70) = 1 / (1 + e^(30/7)):
        // after 2 s (8 tau_on) within e^-8 of it.
        let mut m = 0.0;
        let mut i = 0.0;
        for _ in 0..20_000 {
            i = dendritic_pic_step(-70.0, &mut m, 0.1, &pic, g);
        }
        let m_rest = 1.0 / (1.0 + (30.0f64 / 7.0).exp());
        assert!(
            (m / m_rest - 1.0).abs() < 1e-3 && i / full(-70.0) < 0.02,
            "{m} {i}"
        );
        // A step to -20 mV opens it with tau_on (250 ms): 1 - 1/e of the way at 250 ms.
        let m_inf = 1.0 / (1.0 + (-20.0f64 / 7.0).exp());
        let mut m = 0.0;
        for _ in 0..2_500 {
            dendritic_pic_step(-20.0, &mut m, 0.1, &pic, g);
        }
        assert!((m / m_inf - (1.0 - (-1.0f64).exp())).abs() < 1e-3, "{m}");
        // Back at rest it closes with tau_off (300 ms), slower than it opened.
        let m0 = m;
        for _ in 0..3_000 {
            dendritic_pic_step(-70.0, &mut m, 0.1, &pic, g);
        }
        let want = m_rest + (m0 - m_rest) * (-1.0f64).exp();
        assert!((m - want).abs() < 1e-3, "{m} {want}");
    }

    fn nmda_only(d_nmda: f64) -> SynapticDriveParams {
        SynapticDriveParams {
            nmda_ratio: 1.0,
            synaptic_gain: 1.0,
            decay_ampa: 0.5,
            decay_nmda: d_nmda,
            decay_gaba: 0.5,
            neuromod_excitability_gain: 1.0,
        }
    }

    /// NMDA charge of one unit input at step 50 over 400 steps, with the
    /// membrane potential `vm(step)` (all of the input is NMDA).
    fn nmda_probe_charge(gate: NmdaGate, vm: impl Fn(usize) -> f64) -> f64 {
        let p = nmda_only((-1.0f64 / 100.0).exp());
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let mut charge = 0.0;
        for step in 0..400 {
            let raw = Array1::from(vec![if step == 50 { 1.0 } else { 0.0 }]);
            let v = Array1::from(vec![vm(step)]);
            charge += apply_synaptic_filter(&raw, &mut a, &mut n, &mut g, Some(&v), gate, |_| p)[0];
        }
        charge
    }

    #[test]
    fn mg_block_matches_jahr_stevens() {
        let b = MgBlock::JAHR_STEVENS;
        // B(V) = 1 / (1 + [Mg] / 3.57 exp(-0.062 V)), [Mg] = 1 mM.
        let expect = |v: f64| 1.0 / (1.0 + (1.0 / 3.57) * libm::exp(-0.062 * v));
        assert!((b.unblocked_fraction(-70.0) - 0.044_470_7).abs() < 1e-6);
        assert!((b.unblocked_fraction(-70.0) - expect(-70.0)).abs() < 1e-15);
        assert!((b.unblocked_fraction(-20.5) - 0.5).abs() < 1e-3);
        assert!((b.half_block_mv() - (-20.525)).abs() < 1e-3);
        assert!((b.unblocked_fraction(b.half_block_mv()) - 0.5).abs() < 1e-12);
        // At 0 mV: 3.57 / 4.57.
        assert!((b.unblocked_fraction(0.0) - 3.57 / 4.57).abs() < 1e-15);
        // More Mg2+ blocks more; a steeper slope unblocks faster.
        let high = MgBlock::bounded(2.0, 0.062, 0.0);
        assert!(high.unblocked_fraction(-60.0) < b.unblocked_fraction(-60.0));
        assert!(high.half_block_mv() > b.half_block_mv());
    }

    #[test]
    fn mg_block_driving_force_and_normalisation() {
        let b = MgBlock::JAHR_STEVENS;
        // The current reverses at E = 0 mV and is outward above it.
        assert_eq!(b.conductance_gate(0.0), 0.0);
        assert!(b.conductance_gate(10.0) < 0.0);
        assert!(b.conductance_gate(30.0) < b.conductance_gate(10.0));
        assert!(b.conductance_gate(-10.0) > 0.0);
        let shifted = MgBlock::bounded(1.0, 0.062, 5.0);
        assert!(shifted.conductance_gate(4.0) > 0.0);
        assert!(shifted.conductance_gate(6.0) < 0.0);
        assert!(shifted.conductance_gate(5.0).abs() < 1e-15);
        // Normalised to the reference peak: 1 at about -27 mV, never above
        // it, 0.288 at -70 mV (AMES kernel-nmda-gate finding 4).
        assert!((b.conductance_gate(NMDA_MG_PEAK_MV) - 1.0).abs() < 1e-12);
        assert!((b.conductance_gate(-70.0) - 0.287_54).abs() < 1e-4);
        let mut best = (f64::NEG_INFINITY, 0.0);
        for i in 0..=200_000 {
            let v = -100.0 + f64::from(i) * 0.0005;
            let g = b.conductance_gate(v);
            assert!(g <= 1.0 + 1e-12, "{v} mV: {g}");
            if g > best.0 {
                best = (g, v);
            }
        }
        assert!(
            (best.1 - NMDA_MG_PEAK_MV).abs() < 1e-3,
            "peak at {}",
            best.1
        );
        // The negative-slope region: the inward current grows with
        // depolarisation from rest up to the peak.
        assert!(b.conductance_gate(-60.0) > b.conductance_gate(-70.0));
        assert!(b.conductance_gate(-40.0) > b.conductance_gate(-60.0));
        // Lower Mg2+ unblocks more current at rest, above the reference.
        let low = MgBlock::bounded(0.5, 0.062, 0.0);
        assert!(low.conductance_gate(-70.0) > b.conductance_gate(-70.0));
        // Extreme or non-finite inputs stay finite.
        for v in [-1.0e9, 1.0e9, -200.0, 200.0] {
            assert!(b.conductance_gate(v).is_finite(), "{v}");
        }
    }

    #[test]
    fn mg_block_parameters_are_bounded() {
        let b = MgBlock::bounded(50.0, 1.0, -40.0);
        assert_eq!(b.mg_mm, NMDA_MG_MM_BOUNDS.1);
        assert_eq!(b.slope_per_mv, NMDA_MG_SLOPE_BOUNDS_PER_MV.1);
        assert_eq!(b.e_rev_mv, NMDA_E_REV_BOUNDS_MV.0);
        let b = MgBlock::bounded(-1.0, 0.0, 40.0);
        assert_eq!(b.mg_mm, 0.0);
        assert_eq!(b.slope_per_mv, NMDA_MG_SLOPE_BOUNDS_PER_MV.0);
        assert_eq!(b.e_rev_mv, NMDA_E_REV_BOUNDS_MV.1);
        let b = MgBlock::bounded(f64::NAN, f64::INFINITY, f64::NAN);
        assert_eq!(b, MgBlock::JAHR_STEVENS);
        // Mg2+-free: every channel conducts.
        assert_eq!(
            MgBlock::bounded(0.0, 0.062, 0.0).unblocked_fraction(-90.0),
            1.0
        );
    }

    #[test]
    fn network_config_selects_the_gate() {
        let mut net = NetworkConfig {
            aarnn_nmda_voltage_sensitivity: 0.04,
            ..NetworkConfig::default()
        };
        // Default: the legacy input sigmoid at the stored sensitivity.
        assert_eq!(
            NmdaGate::from_network(&net),
            NmdaGate::InputSigmoid {
                sensitivity: f64::from(0.04f32)
            }
        );
        net.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;
        match NmdaGate::from_network(&net) {
            NmdaGate::MgBlock { block, v_rest_mv } => {
                assert_eq!(block, MgBlock::JAHR_STEVENS);
                // Regular-spiking Izhikevich rest.
                assert!((v_rest_mv - (-70.0)).abs() < 1e-9, "{v_rest_mv}");
            }
            other => panic!("mg_block gate is {other:?}"),
        }
        net.aarnn_nmda_gate_model = NmdaGateModel::LegacyInputSigmoid;
        assert_eq!(
            NmdaGate::from_network(&net),
            NmdaGate::InputSigmoid {
                sensitivity: f64::from(0.04f32)
            }
        );
        net.aarnn_nmda_gate_model = NmdaGateModel::Ungated;
        assert_eq!(NmdaGate::from_network(&net), NmdaGate::ungated());
        net.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;
        net.aarnn_nmda_mg_mm = 1.5;
        net.aarnn_bio.izh_preset = "CH".into();
        match NmdaGate::from_network(&net) {
            NmdaGate::MgBlock { block, v_rest_mv } => {
                assert_eq!(block.mg_mm, 1.5);
                assert!(v_rest_mv < -50.0 && v_rest_mv > -80.0, "{v_rest_mv}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// The legacy form is the engine function as it was before the Mg2+
    /// block, bit for bit.
    #[test]
    fn legacy_gate_reproduces_the_old_filter_exactly() {
        fn old_filter(
            raw: f64,
            st: &mut [f64; 3],
            vm: Option<f64>,
            s: f64,
            p: SynapticDriveParams,
        ) -> f64 {
            let exc = raw.max(0.0);
            let inh = (-raw).max(0.0);
            let nmda_gate = if s > 0.0 {
                let vm = vm.unwrap_or(0.0);
                let x = (s * (vm + 40.0)).clamp(-60.0, 60.0);
                1.0 / (1.0 + libm::exp(-x))
            } else {
                1.0
            };
            st[0] = st[0] * p.decay_ampa + exc * (1.0 - p.nmda_ratio);
            st[1] = st[1] * p.decay_nmda + exc * p.nmda_ratio * nmda_gate;
            st[2] = st[2] * p.decay_gaba + inh;
            (st[0] + st[1] - st[2]) * p.synaptic_gain * p.neuromod_excitability_gain
        }
        let p = SynapticDriveParams {
            nmda_ratio: 0.25,
            synaptic_gain: 1.3,
            decay_ampa: (-1.0f64 / 5.0).exp(),
            decay_nmda: (-1.0f64 / 100.0).exp(),
            decay_gaba: (-1.0f64 / 10.0).exp(),
            neuromod_excitability_gain: 0.9,
        };
        for s in [0.0, 0.02, 0.04, 0.15] {
            for with_vm in [true, false] {
                let mut st = [0.0; 3];
                let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
                for step in 0..300 {
                    let raw = [1.5, 0.0, -0.7, 0.3, 0.0, 2.0][step % 6];
                    let vm = -80.0 + (step as f64 * 0.37) % 90.0;
                    let vm_opt = with_vm.then_some(vm);
                    let want = old_filter(raw, &mut st, vm_opt, s, p);
                    let v = Array1::from(vec![vm]);
                    let got = apply_synaptic_filter(
                        &Array1::from(vec![raw]),
                        &mut a,
                        &mut n,
                        &mut g,
                        with_vm.then_some(&v),
                        NmdaGate::legacy(s),
                        |_| p,
                    )[0];
                    assert_eq!(got.to_bits(), want.to_bits(), "s {s} step {step}");
                    assert_eq!(n[0].to_bits(), st[1].to_bits());
                }
            }
        }
    }

    /// The NMDA state integrates the ungated input; the block multiplies
    /// the current at every step.
    #[test]
    fn mg_block_gates_the_current_not_the_deposit() {
        let p = nmda_only(0.9);
        let gate = NmdaGate::default();
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let raw = Array1::from(vec![2.0]);
        let v = Array1::from(vec![-70.0]);
        let out = apply_synaptic_filter(&raw, &mut a, &mut n, &mut g, Some(&v), gate, |_| p)[0];
        assert_eq!(n[0], 2.0, "state holds the ungated deposit");
        let b = MgBlock::JAHR_STEVENS;
        assert!((out - 2.0 * b.conductance_gate(-70.0)).abs() < 1e-15);
        // The same state read at another potential on the next step.
        let zero = Array1::from(vec![0.0]);
        let v = Array1::from(vec![-30.0]);
        let out = apply_synaptic_filter(&zero, &mut a, &mut n, &mut g, Some(&v), gate, |_| p)[0];
        assert!((out - 2.0 * 0.9 * b.conductance_gate(-30.0)).abs() < 1e-15);
        // At the reversal the NMDA current is zero, and a step that starts
        // above it (a spike upstroke) carries no outward NMDA current.
        let v = Array1::from(vec![0.0]);
        let out = apply_synaptic_filter(&zero, &mut a, &mut n, &mut g, Some(&v), gate, |_| p)[0];
        assert_eq!(out, 0.0);
        assert!(
            b.conductance_gate(15.0) < 0.0,
            "the block's current is outward there"
        );
        for v in [0.5, 15.0, 29.0, 60.0] {
            let v = Array1::from(vec![v]);
            let out =
                apply_synaptic_filter(&zero, &mut a, &mut n, &mut g, Some(&v), gate, |_| p)[0];
            assert_eq!(out, 0.0);
        }
        assert_eq!(gate.charge_factor(Some(15.0)), 0.0);
        assert!((gate.charge_factor(Some(-70.0)) - b.conductance_gate(-70.0)).abs() < 1e-15);
        // AMPA and GABA are unchanged by the form.
        let mixed = SynapticDriveParams {
            nmda_ratio: 0.0,
            ..p
        };
        let mut st = [Array1::zeros(1), Array1::zeros(1), Array1::zeros(1)];
        let mut st2 = st.clone();
        let raw = Array1::from(vec![1.0]);
        let v = Array1::from(vec![-55.0]);
        let [a1, n1, g1] = &mut st;
        let [a2, n2, g2] = &mut st2;
        let x = apply_synaptic_filter(&raw, a1, n1, g1, Some(&v), gate, |_| mixed)[0];
        let y = apply_synaptic_filter(&raw, a2, n2, g2, Some(&v), NmdaGate::legacy(0.04), |_| {
            mixed
        })[0];
        assert_eq!(x, y);
    }

    /// Without a membrane potential the block is evaluated at the cell's
    /// resting potential, not at 0 mV (its reversal, where it would carry
    /// nothing).
    #[test]
    fn mg_block_without_vmem_uses_rest() {
        let p = nmda_only(0.9);
        let gate = NmdaGate::MgBlock {
            block: MgBlock::JAHR_STEVENS,
            v_rest_mv: -65.0,
        };
        let raw = Array1::from(vec![1.0]);
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let none = apply_synaptic_filter(&raw, &mut a, &mut n, &mut g, None, gate, |_| p)[0];
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let rest = Array1::from(vec![-65.0]);
        let at_rest =
            apply_synaptic_filter(&raw, &mut a, &mut n, &mut g, Some(&rest), gate, |_| p)[0];
        assert_eq!(none, at_rest);
        assert!(none > 0.3);
        // A non-finite potential falls back to rest too.
        let (mut a, mut n, mut g) = (Array1::zeros(1), Array1::zeros(1), Array1::zeros(1));
        let bad = Array1::from(vec![f64::NAN]);
        let nan = apply_synaptic_filter(&raw, &mut a, &mut n, &mut g, Some(&bad), gate, |_| p)[0];
        assert_eq!(nan, at_rest);
        // Depth 0 follows the same rule.
        assert_eq!(
            instantaneous_synaptic_charge(&raw, None, gate, |_| p)[0],
            instantaneous_synaptic_charge(&raw, Some(&rest), gate, |_| p)[0]
        );
    }

    /// Coincidence detection: a depolarisation 25 ms AFTER the input raises
    /// the NMDA charge under the Mg2+ block (x1.72 for 50 ms at -20 mV with
    /// a 100 ms NMDA time constant; the AMES biology gives x1.71) and does
    /// nothing under the legacy input gate. Before the input both raise it.
    #[test]
    fn depolarisation_after_the_input_increases_nmda_drive() {
        let rest = |_: usize| -70.0;
        let after = |t: usize| if (75..125).contains(&t) { -20.0 } else { -70.0 };
        let before = |t: usize| if (25..75).contains(&t) { -20.0 } else { -70.0 };

        let mg = NmdaGate::default();
        let base = nmda_probe_charge(mg, rest);
        let gain_after = nmda_probe_charge(mg, after) / base;
        let gain_before = nmda_probe_charge(mg, before) / base;
        assert!((gain_after - 1.7156).abs() < 1e-3, "after x{gain_after}");
        assert!((gain_before - 1.5165).abs() < 1e-3, "before x{gain_before}");
        // Causal order (input, then depolarisation) gains the most.
        assert!(gain_after > gain_before);

        let legacy = NmdaGate::legacy(0.04);
        let base = nmda_probe_charge(legacy, rest);
        let gain_after = nmda_probe_charge(legacy, after) / base;
        let gain_before = nmda_probe_charge(legacy, before) / base;
        assert!(
            (gain_after - 1.0).abs() < 1e-12,
            "legacy after x{gain_after}"
        );
        assert!(
            (gain_before - 2.9808).abs() < 1e-3,
            "legacy before x{gain_before}"
        );
    }

    /// Depth 0 uses the same factor as one step of the filtered path, and
    /// its charge equals the filtered integral at a constant potential.
    #[test]
    fn depth0_charge_follows_the_gate() {
        let p = SynapticDriveParams {
            nmda_ratio: 0.3,
            synaptic_gain: 1.0,
            decay_ampa: (-1.0f64 / 5.0).exp(),
            decay_nmda: (-1.0f64 / 100.0).exp(),
            decay_gaba: (-1.0f64 / 10.0).exp(),
            neuromod_excitability_gain: 1.0,
        };
        let raw = Array1::from(vec![0.8, -0.5, 0.8]);
        let v = Array1::from(vec![-62.0, -62.0, -35.0]);
        for gate in [
            NmdaGate::default(),
            NmdaGate::legacy(0.04),
            NmdaGate::ungated(),
        ] {
            let instant = instantaneous_synaptic_charge(&raw, Some(&v), gate, |_| p);
            let (mut a, mut n, mut g) = (Array1::zeros(3), Array1::zeros(3), Array1::zeros(3));
            let mut total = Array1::<f64>::zeros(3);
            let mut input = raw.clone();
            for _ in 0..20_000 {
                total +=
                    &apply_synaptic_filter(&input, &mut a, &mut n, &mut g, Some(&v), gate, |_| p);
                input.fill(0.0);
            }
            for i in 0..3 {
                assert!(
                    (instant[i] - total[i]).abs() < 1e-6 * total[i].abs().max(1.0),
                    "{gate:?} {i}: {} vs {}",
                    instant[i],
                    total[i]
                );
            }
        }
        // The depolarised site gets more NMDA charge under the block.
        let instant = instantaneous_synaptic_charge(&raw, Some(&v), NmdaGate::default(), |_| p);
        assert!(instant[2] > instant[0]);
    }

    #[test]
    fn reference_peak_constant_is_the_maximum() {
        // Golden-section search on the reference drive.
        let b = MgBlock::JAHR_STEVENS;
        let (mut lo, mut hi) = (-60.0f64, 0.0f64);
        let r = (5.0f64.sqrt() - 1.0) / 2.0;
        for _ in 0..200 {
            let c = hi - r * (hi - lo);
            let d = lo + r * (hi - lo);
            if b.drive_mv(c) > b.drive_mv(d) {
                hi = d;
            } else {
                lo = c;
            }
        }
        let v = 0.5 * (lo + hi);
        assert!((v - NMDA_MG_PEAK_MV).abs() < 1e-6, "{v}");
        assert!((b.drive_mv(v) - NMDA_MG_PEAK_DRIVE_MV).abs() < 1e-12);
    }

    #[test]
    fn device_args_carry_the_gate() {
        let a = NmdaGate::default().device_args();
        assert_eq!(a.model, NmdaGateDeviceArgs::MODEL_MG_BLOCK);
        assert_eq!(a.mg_over_kd, 1.0 / NMDA_MG_KD_MM);
        assert_eq!(a.slope_per_mv, 0.062);
        assert_eq!(a.peak_drive_mv, NMDA_MG_PEAK_DRIVE_MV);
        assert_eq!(a.v_rest_mv, NMDA_DEFAULT_REST_MV);
        let a = NmdaGate::legacy(0.05).device_args();
        assert_eq!(a.model, NmdaGateDeviceArgs::MODEL_INPUT_SIGMOID);
        assert_eq!(a.sensitivity, 0.05);
    }

    #[test]
    fn test_local_gap_coupling_prefers_neighbors() {
        let mut curr = Array1::zeros(3);
        let v = Array1::from(vec![1.0, 0.0, 0.0]);
        let applied =
            apply_local_gap_junction_coupling(&mut curr, &v, 1.0, 0.2, None, |idx| match idx {
                0 => SpatialPoint3 {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                },
                1 => SpatialPoint3 {
                    x: 0.05,
                    y: 0.0,
                    z: 0.0,
                },
                _ => SpatialPoint3 {
                    x: 1.0,
                    y: 0.0,
                    z: 0.0,
                },
            });
        assert!(applied);
        assert!(curr[1] > curr[2]);
    }

    #[test]
    fn test_active_dendrite_increases_excitation() {
        let mut curr = 1.0;
        let mut ca = 0.0;
        let mut plateau = 0.0;
        apply_active_dendritic_compartment(
            &mut curr,
            &mut ca,
            &mut plateau,
            1.0,
            ActiveDendriteSpec {
                enabled: true,
                calcium_tau_ms: 10.0,
                plateau_tau_ms: 20.0,
                calcium_influx_gain: 2.0,
                plateau_threshold: 0.1,
                plateau_gain: 1.0,
            },
            DendriteStructureSignal {
                local_stimulus: 1.0,
                branching_gain: 2.0,
            },
        );
        assert!(curr >= 1.0);
        assert!(ca > 0.0);
    }

    /// Filter parameters with distinct AMPA / NMDA / GABA kernels.
    fn ei_params() -> SynapticDriveParams {
        SynapticDriveParams {
            nmda_ratio: 0.25,
            synaptic_gain: 1.5,
            decay_ampa: (-1.0f64 / 5.0).exp(),
            decay_nmda: (-1.0f64 / 80.0).exp(),
            decay_gaba: (-1.0f64 / 10.0).exp(),
            neuromod_excitability_gain: 1.0,
        }
    }

    /// `EiSum` in net mode is the legacy sequential `f64` sum bit for bit;
    /// in separate mode it keeps the two signs apart.
    #[test]
    fn ei_sum_net_mode_is_the_legacy_sum() {
        let mut rng = fastrand::Rng::with_seed(7);
        for _ in 0..200 {
            let terms: Vec<f64> = (0..rng.usize(1..40))
                .map(|_| (rng.f64() - 0.45) * 10f64.powi(rng.i32(-3..3)))
                .collect();
            let mut legacy = 0.0f64;
            let mut net = EiSum::new(false);
            let mut split = EiSum::new(true);
            for &x in &terms {
                legacy += x;
                net += x;
                split += x;
            }
            assert_eq!(net.exc.to_bits(), legacy.to_bits());
            assert_eq!(net.inh, 0.0);
            // in-order folds from +0.0, as the accumulator (`Sum` for f64
            // starts from -0.0, a different bit pattern when a sign is absent)
            let pos = terms.iter().filter(|x| **x >= 0.0).fold(0.0, |a, x| a + x);
            let neg = terms.iter().filter(|x| **x < 0.0).fold(0.0, |a, x| a + x);
            assert_eq!(split.exc.to_bits(), pos.to_bits());
            assert_eq!(split.inh.to_bits(), neg.to_bits());
        }
        let (mut exc, mut inh) = (Array1::zeros(2), Array1::zeros(0));
        let mut s = EiSum::new(false);
        s += 2.0;
        s += -0.5;
        s.add_into(&mut exc, &mut inh, 1);
        assert_eq!(exc[1], 1.5);
    }

    /// Excitation and inhibition arriving in the same step no longer cancel
    /// before the receptor kinetics: the net filter sees 0 and leaves every
    /// state empty, the separate filter puts each into its own receptor
    /// state exactly as if it had arrived alone.
    #[test]
    fn simultaneous_excitation_and_inhibition_do_not_cancel() {
        let p = ei_params();
        for gate in [NmdaGate::legacy(0.04), NmdaGate::default()] {
            let vm = arr1(&[-62.0]);
            let z = || Array1::<f64>::zeros(1);
            // net: +1 and -1 in one step cancel to 0
            let (mut a, mut n, mut g) = (z(), z(), z());
            let out = apply_synaptic_filter(
                &arr1(&[0.0]),
                &mut a,
                &mut n,
                &mut g,
                Some(&vm),
                gate,
                |_| p,
            );
            assert_eq!((out[0], a[0], n[0], g[0]), (0.0, 0.0, 0.0, 0.0));
            // separate: both act
            let (mut a, mut n, mut g) = (z(), z(), z());
            let both = apply_synaptic_filter_channels(
                &arr1(&[1.0]),
                &arr1(&[-1.0]),
                &mut a,
                &mut n,
                &mut g,
                Some(&vm),
                gate,
                |_| p,
            )[0];
            let (mut a1, mut n1, mut g1) = (z(), z(), z());
            let exc_only = apply_synaptic_filter_channels(
                &arr1(&[1.0]),
                &arr1(&[0.0]),
                &mut a1,
                &mut n1,
                &mut g1,
                Some(&vm),
                gate,
                |_| p,
            )[0];
            let (mut a2, mut n2, mut g2) = (z(), z(), z());
            let inh_only = apply_synaptic_filter_channels(
                &arr1(&[0.0]),
                &arr1(&[-1.0]),
                &mut a2,
                &mut n2,
                &mut g2,
                Some(&vm),
                gate,
                |_| p,
            )[0];
            assert!(both.exc > 0.0 && both.inh > 0.0, "{both:?}");
            assert_eq!((a[0], n[0]), (a1[0], n1[0]));
            assert_eq!(g[0], g2[0]);
            assert_eq!(both.exc, exc_only.exc);
            assert_eq!(both.g_nmda, exc_only.g_nmda);
            assert_eq!(both.inh, inh_only.inh);
            // the net depth-0 charge cancels too
            let net0 = instantaneous_synaptic_charge(&arr1(&[0.0]), Some(&vm), gate, |_| p);
            assert_eq!(net0[0], 0.0);
        }
    }

    /// Each channel's charge per event follows its own kernel: after one
    /// excitatory and one simultaneous inhibitory event, the summed AMPA
    /// drive is `(1 - r) g / (1 - d_ampa)`, the NMDA current at a held
    /// potential `r B(V)(E - V) / peak g / (1 - d_nmda)` and the GABA drive
    /// `g / (1 - d_gaba)`, and each equals the net form's depth-0 charge of
    /// its sign alone.
    #[test]
    fn each_channel_charge_follows_its_own_kernel() {
        let p = ei_params();
        let v = -58.0;
        let vm = arr1(&[v]);
        let block = MgBlock::JAHR_STEVENS;
        let gate = NmdaGate::MgBlock {
            block,
            v_rest_mv: -70.0,
        };
        let z = || Array1::<f64>::zeros(1);
        let (mut a, mut n, mut g) = (z(), z(), z());
        let (mut q_ampa, mut q_nmda, mut q_gaba) = (0.0, 0.0, 0.0);
        let steps = 4000;
        for step in 0..steps {
            let (e, i) = if step == 0 { (1.0, -1.0) } else { (0.0, 0.0) };
            let c = apply_synaptic_filter_channels(
                &arr1(&[e]),
                &arr1(&[i]),
                &mut a,
                &mut n,
                &mut g,
                Some(&vm),
                gate,
                |_| p,
            )[0];
            q_ampa += c.exc;
            q_nmda += c.g_nmda * (c.e_nmda - v);
            q_gaba += c.inh;
        }
        let gain = p.synaptic_gain;
        let want_ampa = (1.0 - p.nmda_ratio) * gain / (1.0 - p.decay_ampa);
        let want_nmda =
            p.nmda_ratio * block.drive_mv(v) / NMDA_MG_PEAK_DRIVE_MV * gain / (1.0 - p.decay_nmda);
        let want_gaba = gain / (1.0 - p.decay_gaba);
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-9 * b.abs().max(1.0);
        assert!(close(q_ampa, want_ampa), "{q_ampa} {want_ampa}");
        assert!(close(q_nmda, want_nmda), "{q_nmda} {want_nmda}");
        assert!(close(q_gaba, want_gaba), "{q_gaba} {want_gaba}");
        // the charges per event equal the net form's depth-0 charge of each
        // sign alone (the kernel step sums), so a weight means the same
        let net_e = instantaneous_synaptic_charge(&arr1(&[1.0]), Some(&vm), gate, |_| p)[0];
        let net_i = instantaneous_synaptic_charge(&arr1(&[-1.0]), Some(&vm), gate, |_| p)[0];
        assert!(close(q_ampa + q_nmda, net_e), "{} {net_e}", q_ampa + q_nmda);
        assert!(close(-q_gaba, net_i), "{q_gaba} {net_i}");
    }

    /// The conductance form: rest-equivalent drive carries its current at
    /// the reference potential, and every reversal is used as configured.
    #[test]
    fn channel_conductance_is_normalised_at_rest() {
        let c = SynapticChannels {
            exc: 7.0,
            inh: 3.0,
            ..Default::default()
        };
        let rest = -70.0;
        let (g, ge) = c.conductance(rest, 0.0, -75.0);
        // current at rest = exc - inh
        assert!(((ge - g * rest) - 4.0).abs() < 1e-12);
        // each channel relaxes towards its own configured reversal
        for (e_inh, inh) in [(-75.0, 3.0), (-90.0, 3.0), (-71.0, 0.5)] {
            let (g2, ge2) = SynapticChannels {
                inh,
                ..Default::default()
            }
            .conductance(rest, 0.0, e_inh);
            assert!(((ge2 - g2 * rest) + inh).abs() < 1e-12);
            assert!((ge2 / g2 - e_inh).abs() < 1e-12, "{} != {e_inh}", ge2 / g2);
        }
        let mut bad = SynapticChannels {
            exc: f64::NAN,
            g_nmda: 1e9,
            e_nmda: f64::NAN,
            inh: -1.0,
        };
        bad.sanitize();
        assert_eq!(bad.exc, 0.0);
        assert_eq!(bad.inh, 0.0);
        assert!(bad.g_nmda.is_finite() && bad.e_nmda == 0.0);
    }

    /// The inhibitory weight reference: the default is `conductance`
    /// bit for bit; equal conductance gives one unit of inhibitory weight
    /// the excitatory channel's conductance per unit weight (E_inh kept);
    /// the geometric mean sits between the two.
    #[test]
    fn inhibitory_weight_reference_forms() {
        let c = SynapticChannels {
            exc: 7.0,
            g_nmda: 0.01,
            e_nmda: 0.0,
            inh: 3.0,
        };
        let (rest, e_exc, e_inh) = (-70.0, 0.0, -75.0);
        assert_eq!(
            c.conductance(rest, e_exc, e_inh),
            c.conductance_with(rest, e_exc, e_inh, InhibitoryWeightReference::DrivingForce)
        );
        let g_i = |r| {
            let only = SynapticChannels {
                inh: 3.0,
                ..Default::default()
            };
            let (g, ge) = only.conductance_with(rest, e_exc, e_inh, r);
            assert!((ge / g - e_inh).abs() < 1e-12, "reversal kept");
            g
        };
        let g_e = 1.0 / 70.0;
        assert!((g_i(InhibitoryWeightReference::DrivingForce) - 3.0 / 5.0).abs() < 1e-12);
        assert!((g_i(InhibitoryWeightReference::EqualConductance) - 3.0 * g_e).abs() < 1e-12);
        let mid = g_i(InhibitoryWeightReference::GeometricMean);
        assert!((mid - 3.0 / (350.0f64).sqrt()).abs() < 1e-12, "{mid}");
        assert!(InhibitoryWeightReference::default().is_default());
        let bio: AarnnBioParams = serde_json::from_str("{}").unwrap();
        assert_eq!(
            bio.inhibitory_weight_reference,
            InhibitoryWeightReference::DrivingForce
        );
        let text = serde_json::to_string(&bio).unwrap();
        assert!(
            !text.contains("inhibitory_weight_reference"),
            "default not written"
        );
        let mut eq = bio.clone();
        eq.inhibitory_weight_reference = InhibitoryWeightReference::EqualConductance;
        let text = serde_json::to_string(&eq).unwrap();
        assert!(text.contains("\"inhibitory_weight_reference\":\"equal_conductance\""));
        assert_eq!(
            izh_params_for(&eq, 1.0).inh_weight_reference,
            InhibitoryWeightReference::EqualConductance
        );
    }
}
