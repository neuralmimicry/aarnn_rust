// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Retuning of NMDA synapses tuned under the legacy input-sigmoid gate for
//! the Mg2+ block.
//!
//! Until December 2026 the engine gated NMDA input with a phenomenological
//! sigmoid, `1 / (1 + exp(-s (V + 40)))`, applied once to each excitatory
//! deposit. Every network tuned before then (cell-type NMDA ratios, synaptic
//! gains, learned weights, homeostatic set points) was tuned with that gate.
//! The Jahr-Stevens Mg2+ block (#105), `B(V) (E - V)`, applied to the NMDA
//! conductance at every step, replaces it family by family as each family's
//! retune is validated (see "Which networks" below; the legacy gate stays
//! the default for everything else). Over the subthreshold range
//! the block passes more current than the sigmoid did at the sensitivities
//! the profiles use (0.02-0.06 per mV), and less below about -90 mV, so a
//! legacy-tuned network loaded unchanged runs too excitable (the shared brain
//! fired 32 % faster; `docs/qa/nmda-mg-block-recheck.md`).
//!
//! # What is retuned, and why
//!
//! Each cell type's NMDA share of its glutamatergic conductance
//! (`AarnnBioParams::nmda_ratio`, the NMDA/AMPA ratio of its synapses) is
//! reset so that one presynaptic event carries the same glutamatergic charge
//! under the block as it did under the legacy gate, at that type's own
//! operating point. Nothing else changes: [Mg2+] stays physiological (the
//! network's `aarnn_nmda_mg_mm`, 1 mM by default), the block keeps its
//! Jahr-Stevens voltage dependence, AMPA and NMDA keep their kinetics, GABA
//! and every weight stay as learned.
//!
//! The charge of one event per unit weight is
//! `Q = (1 - r) tau_AMPA + r g tau_NMDA`, where `r` is the NMDA ratio and `g`
//! the mean gate factor over the membrane potentials the type operates at.
//! Under the legacy gate `g` is the sigmoid; under the block it is
//! `B(V) (E - V)` in units of the reference peak. Solving
//! `Q_mg(r') = Q_legacy(r)` gives
//! `r' = (Q_legacy - tau_AMPA) / (g_mg tau_NMDA - tau_AMPA)`.
//! Biologically this is a change in the NMDA/AMPA receptor ratio of the
//! type's synapses (the fraction of postsynaptic glutamate receptors that are
//! NMDA receptors), which varies several-fold between cell types and with
//! development and experience in real neurons; it is the parameter through
//! which neurons themselves set how much NMDA current their synapses carry.
//!
//! The operating point of a type is the band of membrane potentials over
//! which its NMDA input decides whether it fires, from
//! [`operating_range_mv`]: from the resting potential up to the potential
//! where the cell starts to fire (spiking types) or releases transmitter
//! half-maximally (graded types). The gate factors are averaged over that
//! band. The band is where the two gates differ in what matters: the block
//! acts on the NMDA conductance at every step, so its current grows as an
//! EPSP depolarises the cell toward threshold (the regenerative NMDA boost of
//! real neurons), while the legacy gate fixed each deposit's share when it
//! arrived. Matching the charge over the band from rest to threshold matched
//! the production shared brain's legacy firing (input layer within 2.3 %);
//! matching it over the potentials the cells spend most time at (at and below
//! rest) left the network 14 % too excitable (`docs/qa/nmda-mg-block-retune.md`,
//! fit record).
//!
//! # Measured operating points
//!
//! The band is an assumption about where a type operates, and it was wrong
//! for cells driven near saturation (the NAO fleet network lost 21 % of its
//! input-layer firing) and for output stages that rest between volleys. For
//! the network families the platform ships, the conversion therefore uses
//! the operating point measured on a legacy-gate run of the network
//! ([`MEASURED_OPERATING_POINTS`], amendments 3 and 4 of the QA record): the
//! NMDA charge each type receives under the legacy gate and under the
//! block, and `r' = r q_legacy / q_mg`, times a correction, keeps it.
//! - A type that fires counts the charge that led up to its spikes,
//!   weighted by how closely it preceded them over a window of the type's
//!   own interspike interval: the whole interval of a cell firing near
//!   200 Hz (including its after-hyperpolarisation, where the block passes
//!   little), and the approach to threshold of a slowly firing cell.
//! - A type that rarely fires (a resting output stage) counts its whole
//!   subthreshold charge.
//! - The charges are first measured on the legacy run's voltage trajectory.
//!   Under the block the trajectory moves (a saturated cell's
//!   after-hyperpolarisation deepens and its recurrent input falls). For the
//!   NAO fleet and C. elegans, two damped steps of a closed loop then match
//!   the charge the block passes on its own trajectory. For the zebrafish,
//!   where matching each type in isolation upset the balance between its
//!   layer and its output stage, one factor per role group (excitatory,
//!   inhibitory) is fitted jointly to the network's layer rate, output rate
//!   and output drive.
//!
//! A type of a measured family with no entry of its own takes the family's
//! pooled point; a retuned family that was not measured (the designed
//! circuits) keeps the band. A biomimicry profile applied to a new network
//! under the block ([`retune_profile_nmda_for_mg_block`]) takes the same
//! ratios as a legacy network of its family.
//!
//! # Which networks
//!
//! Only the families in [`RETUNED_FAMILIES`] are converted: those whose
//! networks passed the pre-registered validation (QA record, amendment 4):
//! the NAO fleet, the zebrafish, C. elegans and the designed circuits.
//! Every other family keeps the legacy gate and its stored ratios, exactly
//! as before the retune. In particular the production shared brain's family
//! ([`SHARED_BRAIN_FAMILY`], the human profile at 0.04 per mV, which is also
//! `NetworkConfig::default()` and the tenant startup template) is **not**
//! retuned: its network-level fit passed only lenient noise-calibrated
//! criteria with a weak output stage, and the owner decided (12 Dec 2026) to
//! regrow the shared brain from a single neuron rather than convert it; the
//! regrown brain's NMDA ratios are a separate design. Unvalidated families
//! (the fruit fly and hexapod profiles among them) wait for their own
//! validation.
//!
//! # When it runs
//!
//! A network configuration that has no `aarnn_nmda_gate_model` field was
//! written before the field existed, so it was tuned (and, for a snapshot,
//! trained) under the legacy gate with its stored
//! `aarnn_nmda_voltage_sensitivity`. [`migrate_legacy_nmda_tuning`] handles
//! such a configuration once, at load: a retuned family gets its new NMDA
//! ratios and the Mg2+ block, any other family the legacy gate with its
//! ratios unchanged. The next save writes the field, so this never repeats.
//! A configuration that names its gate is never touched, whichever gate it
//! names.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::aarnn::dynamics::{MgBlock, legacy_nmda_input_gate};
use crate::config::{
    AarnnBioParams, ClumpingDesign, IzhikevichParams, NetworkConfig, NmdaGateModel,
};

/// Top-level `NetworkConfig` field whose absence marks a configuration tuned
/// under the legacy NMDA gate.
pub const NMDA_GATE_FIELD: &str = "aarnn_nmda_gate_model";

/// Depth (mV) below the resting potential that the operating band of a type
/// starts at. Fitted on the production shared brain (11 Dec 2026, candidates
/// 0, 10 and 40 mV): 0, the band starts at rest.
pub const OPERATING_BAND_BELOW_REST_MV: f64 = 0.0;

/// Number of evaluation points of the gate averages over the operating band.
const BAND_POINTS: usize = 401;

/// Name under which [`MEASURED_OPERATING_POINTS`] lists the network default
/// biology (`aarnn_bio`), which cells without a cell type use.
pub const NETWORK_DEFAULT_TYPE: &str = "<default>";

/// Name under which [`MEASURED_OPERATING_POINTS`] lists a family's operating
/// point pooled over all its cell types and populations. It stands in for a
/// type of the family that has no entry of its own (no cells, or too little
/// input in the measured run to fit it).
pub const FAMILY_WIDE_TYPE: &str = "*";

/// How a [`MeasuredOperatingPoint`] counts a type's NMDA charge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OperatingBasis {
    /// The charge that led up to the type's spikes, per spike: each step's
    /// current counts with weight `sum over the cell's later spikes of
    /// exp(-(t_spike - t) / window_ms)`.
    SpikeTriggered,
    /// The whole charge, per cell-step: for a type that fired too few spikes
    /// in the measured run (fewer than 20), whose firing its subthreshold
    /// charge decides.
    AllSteps,
}

/// Measured operating point of one cell type of a network family.
///
/// The NMDA charge the type received on a legacy-gate run of the network,
/// per unit `nmda_ratio`, pooled over every population the type occurs in,
/// counted as [`OperatingBasis`] says:
/// - `legacy_nmda_charge`: under the legacy gate, which scaled each deposit
///   once by the sigmoid at the potential it arrived at;
/// - `mg_nmda_charge`: what the Mg2+ block ([`MgBlock::step_gate`]) passes
///   on the same voltage trajectory, applied at every step of each
///   deposit's decay.
///
/// Steps that start on a spike upstroke and cross the spike peak are left
/// out: the cell is reset within the step, so their current never reaches
/// the membrane, whichever gate.
///
/// `window_ms` is the type's interspike interval (the spike-weighted
/// geometric mean over its populations, bounded to the 2-50 ms the probe
/// records): it covers the whole interval of a cell firing near saturation
/// (including its after-hyperpolarisation, where the block passes little)
/// and the approach to threshold of a slowly firing cell.
///
/// `correction` scales the open-loop ratio, for the trajectory moving
/// under the block:
/// - HumanBrain 0.06 (NAO) and NematodeWorm 0.02 (C. elegans): the closed
///   loop. Two runs of the network under the block, each followed by a half
///   step `r <- r (Q_legacy / Q_mg)^(1/2)` that matches the charge the
///   block passes on its own trajectory (`Q_mg`) to the legacy charge
///   (`Q_legacy`); the final ratio over the open-loop one (amendment 3).
/// - ZebraFish 0.025: one factor per role group (excitatory, inhibitory),
///   fitted jointly so that the network's layer rate, output rate and
///   output drive match its legacy runs; 1 for `*` (amendment 4). The same
///   fit was made for the shared brain (HumanBrain 0.04); it is not shipped
///   (see [`SHARED_BRAIN_FAMILY`]).
///
/// The measurement is `examples/output_silence_probe` (`pre_spike`,
/// `fit_sums`), fit seed 99, and the fit is
/// `docs/qa/nmda-mg-block-retune/scripts/isi_fit.py`; the network-level
/// factors come from `network_fit.py` on fit seeds 101-103. Both are
/// recorded in `docs/qa/nmda-mg-block-retune.md` (amendments 3 and 4; the
/// scripts and data are on the record branch `qa/nmda-amend4-prereg`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeasuredOperatingPoint {
    /// Clumping design of the network family.
    pub design: ClumpingDesign,
    /// Legacy gate sensitivity the family was tuned with (per mV).
    pub sensitivity: f32,
    /// Cell type, or [`NETWORK_DEFAULT_TYPE`], or [`FAMILY_WIDE_TYPE`].
    pub cell_type: &'static str,
    pub basis: OperatingBasis,
    /// Spike-triggered window (ms); 0 for [`OperatingBasis::AllSteps`].
    pub window_ms: f64,
    pub legacy_nmda_charge: f64,
    pub mg_nmda_charge: f64,
    pub correction: f64,
}

impl MeasuredOperatingPoint {
    /// The NMDA ratio that gives a type with legacy ratio `legacy_ratio` the
    /// same NMDA charge under the block as under the legacy gate:
    /// `r' = r (q_legacy / q_mg) correction`. Bounded to [0, 1]; `None`
    /// when the block passes no charge here.
    ///
    /// The gate change acts on the NMDA conductance only, so it is the NMDA
    /// charge that is kept; the AMPA share changes with the ratio by
    /// `(1 - r') / (1 - r)`. (Keeping the AMPA + NMDA sum instead is
    /// ill-conditioned over a short window, where the two are of similar
    /// size and the ratio barely changes their sum.)
    pub fn equivalent_ratio(&self, legacy_ratio: f64) -> Option<f64> {
        let (q_legacy, q_mg) = (self.legacy_nmda_charge, self.mg_nmda_charge);
        if !(legacy_ratio.is_finite()
            && q_legacy.is_finite()
            && q_mg.is_finite()
            && q_mg > 0.0
            && self.correction.is_finite()
            && self.correction > 0.0)
        {
            return None;
        }
        let r = legacy_ratio * q_legacy / q_mg * self.correction;
        r.is_finite().then(|| r.clamp(0.0, 1.0))
    }
}

#[allow(clippy::too_many_arguments)]
const fn point(
    design: ClumpingDesign,
    sensitivity: f32,
    cell_type: &'static str,
    basis: OperatingBasis,
    window_ms: f64,
    legacy_nmda_charge: f64,
    mg_nmda_charge: f64,
    correction: f64,
) -> MeasuredOperatingPoint {
    MeasuredOperatingPoint {
        design,
        sensitivity,
        cell_type,
        basis,
        window_ms,
        legacy_nmda_charge,
        mg_nmda_charge,
        correction,
    }
}

use OperatingBasis::{AllSteps, SpikeTriggered};

/// Legacy operating points measured on the networks the platform ships
/// (see [`MeasuredOperatingPoint`]). A cell type of a family listed here is
/// converted from its measured operating point (its own entry, else the
/// family's pooled [`FAMILY_WIDE_TYPE`] entry); a retuned family that is not
/// listed keeps the operating band ([`mg_equivalent_nmda_ratio`]).
///
/// Legacy-gate runs of `examples/output_silence_probe`, pattern `uniform`
/// (20 Hz), fit seed 99. Types with too little NMDA input in the measured
/// runs are pooled into `*` only. The charges are generated by
/// `docs/qa/nmda-mg-block-retune/scripts/isi_fit.py --legacy ... --block0
/// ... --block1 ... --rust-family DESIGN:SENSITIVITY` (amendment 3). The
/// last column is the correction: for HumanBrain 0.06 and NematodeWorm
/// 0.02 the closed loop of two runs per network under the block
/// (amendment 3); for ZebraFish 0.025 the group factors of the
/// network-level fit, `network_fit.py` on fit seeds 101-103, and 1 for `*`
/// (amendment 4). The shared brain's family (HumanBrain 0.04) was measured
/// and fitted too but is deliberately absent: it keeps the legacy gate
/// ([`SHARED_BRAIN_FAMILY`]). The families:
/// - HumanBrain 0.06: the NAO fleet network (`nao_0`, `nao_webots_body`,
///   `nao_plus_body`, pooled);
/// - ZebraFish 0.025: `zebrafish_0`;
/// - NematodeWorm 0.02: `celegans_0` and the frozen depth-study network,
///   pooled.
#[rustfmt::skip]
pub const MEASURED_OPERATING_POINTS: &[MeasuredOperatingPoint] = &[
    // HumanBrain, legacy sensitivity 0.06
    point(ClumpingDesign::HumanBrain, 0.06, "*", SpikeTriggered, 4.858, 543.147, 735.89, 1.045092),
    point(ClumpingDesign::HumanBrain, 0.06, "Interneuron", SpikeTriggered, 3.753, 377.94, 669.744, 1.072424),
    point(ClumpingDesign::HumanBrain, 0.06, "Motor", SpikeTriggered, 3.942, 555.714, 998.18, 0.987932),
    point(ClumpingDesign::HumanBrain, 0.06, "Neuromodulatory", SpikeTriggered, 5.550, 661.452, 1066.61, 1.002796),
    point(ClumpingDesign::HumanBrain, 0.06, "Pyramidal", SpikeTriggered, 5.935, 696.44, 646.997, 1.118182),
    point(ClumpingDesign::HumanBrain, 0.06, "Sensory", SpikeTriggered, 6.170, 745.209, 633.739, 1.133793),
    // ZebraFish, legacy sensitivity 0.025
    point(ClumpingDesign::ZebraFish, 0.025, "*", SpikeTriggered, 5.364, 733.363, 776.457, 1.000000),
    point(ClumpingDesign::ZebraFish, 0.025, "Interneuron", SpikeTriggered, 3.441, 509.168, 671.521, 1.130000),
    point(ClumpingDesign::ZebraFish, 0.025, "Motor", SpikeTriggered, 6.576, 894.971, 879.996, 1.000000),
    point(ClumpingDesign::ZebraFish, 0.025, "Sensory", SpikeTriggered, 6.660, 940.448, 836.339, 1.000000),
    // NematodeWorm, legacy sensitivity 0.02
    point(ClumpingDesign::NematodeWorm, 0.02, "*", SpikeTriggered, 50.000, 28.5997, 29.5563, 1.019265),
    point(ClumpingDesign::NematodeWorm, 0.02, "Interneuron:acetylcholine", SpikeTriggered, 50.000, 47.6523, 47.226, 0.956565),
    point(ClumpingDesign::NematodeWorm, 0.02, "Interneuron:glutamate", SpikeTriggered, 50.000, 46.6964, 46.1015, 0.989389),
    point(ClumpingDesign::NematodeWorm, 0.02, "Interneuron:neuropeptide", AllSteps, 0.000, 0.239609, 0.224254, 1.067083),
    point(ClumpingDesign::NematodeWorm, 0.02, "Motor:GABA", SpikeTriggered, 50.000, 76.0648, 91.3467, 1.139511),
    point(ClumpingDesign::NematodeWorm, 0.02, "Motor:acetylcholine", SpikeTriggered, 50.000, 46.9206, 46.8994, 1.043700),
    point(ClumpingDesign::NematodeWorm, 0.02, "Muscle:body_wall", SpikeTriggered, 50.000, 2.70053, 2.84305, 1.156787),
    point(ClumpingDesign::NematodeWorm, 0.02, "Neuromodulatory:dopamine", SpikeTriggered, 50.000, 72.1163, 70.2905, 1.031054),
    point(ClumpingDesign::NematodeWorm, 0.02, "Neuromodulatory:serotonin", SpikeTriggered, 50.000, 99.6149, 93.014, 1.055157),
    point(ClumpingDesign::NematodeWorm, 0.02, "Pharyngeal:acetylcholine", SpikeTriggered, 50.000, 12.9788, 13.5779, 0.865955),
    point(ClumpingDesign::NematodeWorm, 0.02, "Pharyngeal:glutamate", SpikeTriggered, 50.000, 24.8213, 26.5373, 0.891209),
    point(ClumpingDesign::NematodeWorm, 0.02, "Pharyngeal:unknown", AllSteps, 0.000, 0.344923, 0.290654, 1.070452),
    point(ClumpingDesign::NematodeWorm, 0.02, "Sensory:acetylcholine", AllSteps, 0.000, 0.186693, 0.162083, 1.041413),
    point(ClumpingDesign::NematodeWorm, 0.02, "Sensory:glutamate", SpikeTriggered, 50.000, 40.614, 39.6934, 0.977332),
];

/// The measured operating point of `cell_type` (`None`: the network default)
/// in the family of `design` tuned at legacy `sensitivity`: the type's own
/// entry, else the family-wide one ([`FAMILY_WIDE_TYPE`]); `None` for a
/// family that was not measured.
pub fn measured_operating_point(
    design: ClumpingDesign,
    sensitivity: f32,
    cell_type: Option<&str>,
) -> Option<&'static MeasuredOperatingPoint> {
    let name = cell_type.unwrap_or(NETWORK_DEFAULT_TYPE);
    let in_family = |p: &&MeasuredOperatingPoint| {
        p.design == design && (p.sensitivity - sensitivity).abs() <= 1.0e-6
    };
    let mut family = MEASURED_OPERATING_POINTS.iter().filter(in_family);
    family
        .clone()
        .find(|p| p.cell_type == name)
        .or_else(|| family.find(|p| p.cell_type == FAMILY_WIDE_TYPE))
}

/// A network family: its clumping design and the legacy gate sensitivity
/// (per mV) it was tuned with.
pub type NetworkFamily = (ClumpingDesign, f32);

/// The production shared brain's family (`neuralmimicry-shared-snn`): the
/// human profile at 0.04 per mV. `NetworkConfig::default()`, the repository
/// `config.json` and the tenant startup template belong to it too.
///
/// It is **not** in [`RETUNED_FAMILIES`]: a legacy-tuned network of this
/// family keeps the legacy gate and its stored NMDA ratios. Its
/// network-level fit (amendment 4) passed only noise-calibrated criteria
/// that cannot tell a silent output stage from legacy, with the output
/// firing at a fraction of legacy's rate and one ratio below the range of
/// the biologically grounded networks; the owner decided (12 Dec 2026) to
/// regrow the shared brain from a single neuron instead, with its own NMDA
/// design later.
pub const SHARED_BRAIN_FAMILY: NetworkFamily = (ClumpingDesign::HumanBrain, 0.04);

/// Families whose legacy-tuned networks [`migrate_legacy_nmda_tuning`] (and
/// whose profiles [`retune_profile_nmda_for_mg_block`]) move to the Mg2+
/// block: those whose networks passed the pre-registered validation (QA
/// record, amendment 4).
/// - HumanBrain 0.06: the NAO fleet (`nao_0`, `nao_webots_body`,
///   `nao_plus_body`), from [`MEASURED_OPERATING_POINTS`];
/// - ZebraFish 0.025: `zebrafish_0`, measured;
/// - NematodeWorm 0.02: `celegans_0` and the frozen depth-study network,
///   measured;
/// - None 0.02: the designed circuits (`nao_teach_1`, VX-001 `d1_mod`,
///   `d1_nonmod`, `gnatc`, the Webots designs), from the operating band.
///
/// Every other family keeps the legacy gate: [`SHARED_BRAIN_FAMILY`] by
/// decision, the rest (e.g. FruitFly 0.03, Hexapod 0.028) until validated.
pub const RETUNED_FAMILIES: &[NetworkFamily] = &[
    (ClumpingDesign::HumanBrain, 0.06),
    (ClumpingDesign::ZebraFish, 0.025),
    (ClumpingDesign::NematodeWorm, 0.02),
    (ClumpingDesign::None, 0.02),
];

/// Whether the family of `design` tuned at legacy `sensitivity` is in
/// [`RETUNED_FAMILIES`].
pub fn is_retuned_family(design: ClumpingDesign, sensitivity: f32) -> bool {
    RETUNED_FAMILIES
        .iter()
        .any(|&(d, s)| d == design && (s - sensitivity).abs() <= 1.0e-6)
}

static MIGRATION_ENABLED: AtomicBool = AtomicBool::new(true);

/// Switch the load-time conversion on or off for this process. It is on by
/// default; measurement tools switch it off to load a legacy-tuned network
/// with its original values (for example to run it under the legacy gate as
/// the reference arm of a comparison).
pub fn set_legacy_nmda_migration_enabled(enabled: bool) {
    MIGRATION_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether the load-time conversion is on (see
/// [`set_legacy_nmda_migration_enabled`]).
pub fn legacy_nmda_migration_enabled() -> bool {
    MIGRATION_ENABLED.load(Ordering::Relaxed)
}

/// Band of membrane potentials (mV) a cell type's NMDA input arrives at:
/// `(low, high)` with `low < high`.
///
/// - Spiking (Izhikevich) types: from [`OPERATING_BAND_BELOW_REST_MV`] below
///   the stable resting potential to the spike threshold, the two fixed
///   points of `0.04 v^2 + (5 - b) v + 140 + I = 0` at the type's tonic
///   current `I`. A type driven past rheobase by its tonic current has no
///   rest; its band is the 20 mV below the threshold-free minimum of `dv/dt`.
/// - Graded types: from the same depth below the graded resting potential to
///   the half-release potential.
pub fn operating_range_mv(bio: &AarnnBioParams) -> (f64, f64) {
    let (rest, top) = if bio.graded_enabled {
        let rest = bio.graded_v_rest_mv;
        let top = bio.graded_release_v_half_mv;
        if rest.is_finite() && top.is_finite() && top > rest {
            (rest, top)
        } else {
            (-70.0, -50.0)
        }
    } else {
        let p = IzhikevichParams::from_preset(&bio.izh_preset, 1.0);
        let k = 5.0 - p.recovery_sensitivity_b;
        let i = if bio.tonic_current.is_finite() {
            bio.tonic_current
        } else {
            0.0
        };
        let disc = k * k - 4.0 * 0.04 * (140.0 + i);
        if disc > 1.0e-9 && k.is_finite() {
            let root = disc.sqrt();
            ((-k - root) / 0.08, (-k + root) / 0.08)
        } else {
            let apex = -k / 0.08;
            if apex.is_finite() {
                (apex - 20.0, apex)
            } else {
                (-70.0, -50.0)
            }
        }
    };
    (rest - OPERATING_BAND_BELOW_REST_MV, top)
}

/// Mean factor of each gate over a type's operating band:
/// `(legacy sigmoid at sensitivity s, Mg2+ block)`.
pub fn mean_gate_factors(bio: &AarnnBioParams, sensitivity: f64, block: MgBlock) -> (f64, f64) {
    let (lo, hi) = operating_range_mv(bio);
    let s = sensitivity.max(0.0);
    let (mut gl, mut gm) = (0.0, 0.0);
    for k in 0..BAND_POINTS {
        let v = lo + (hi - lo) * k as f64 / (BAND_POINTS - 1) as f64;
        gl += legacy_nmda_input_gate(s, v);
        gm += block.conductance_gate(v);
    }
    let n = BAND_POINTS as f64;
    (gl / n, gm / n)
}

/// The NMDA ratio that gives `bio`'s synapses under `block` the
/// glutamatergic charge per event they had under the legacy gate at
/// `sensitivity`, over the type's operating band. Bounded to [0, 1]; a type
/// without NMDA (ratio 0) keeps 0.
pub fn mg_equivalent_nmda_ratio(bio: &AarnnBioParams, sensitivity: f64, block: MgBlock) -> f64 {
    let r = bio.nmda_ratio;
    if !(r.is_finite() && r > 0.0) {
        return r;
    }
    let (g_legacy, g_mg) = mean_gate_factors(bio, sensitivity, block);
    let tau_a = bio.ampa_tau_ms.max(1.0e-6);
    let tau_n = bio.nmda_tau_ms.max(1.0e-6);
    let q_legacy = (1.0 - r) * tau_a + r * g_legacy * tau_n;
    let denominator = g_mg * tau_n - tau_a;
    if !(denominator.is_finite() && denominator > 0.0) {
        return r;
    }
    ((q_legacy - tau_a) / denominator).clamp(0.0, 1.0)
}

/// One cell type's NMDA ratio before and after the conversion.
#[derive(Clone, Debug, PartialEq)]
pub struct NmdaRatioChange {
    /// Cell type name; `None` for the network default (`aarnn_bio`).
    pub cell_type: Option<String>,
    pub from: f64,
    pub to: f64,
    /// Operating band: the mean legacy and Mg2+-block gate factors over the
    /// band. Measured operating point: the NMDA charge per spike that led up
    /// to the type's spikes under each gate (see [`MeasuredOperatingPoint`]).
    pub g_legacy: f64,
    pub g_mg: f64,
    /// The operating band (mV).
    pub band_mv: (f64, f64),
    /// Whether the ratio comes from the type's measured operating point
    /// ([`MEASURED_OPERATING_POINTS`]); otherwise from the operating band.
    pub measured: bool,
}

/// What [`migrate_legacy_nmda_tuning`] changed.
#[derive(Clone, Debug, PartialEq)]
pub struct NmdaGateMigration {
    /// Legacy gate sensitivity the network was tuned with (per mV).
    pub sensitivity: f64,
    pub changes: Vec<NmdaRatioChange>,
}

impl NmdaGateMigration {
    /// One-line summary for logs.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        for c in &self.changes {
            let name = c.cell_type.as_deref().unwrap_or("<default>");
            if c.from == c.to {
                continue;
            }
            parts.push(format!("{name} {:.4}->{:.4}", c.from, c.to));
        }
        let measured = self.changes.iter().filter(|c| c.measured).count();
        let mut summary = format!(
            "legacy NMDA gate (s={:.3}/mV) -> Mg2+ block ({measured} of {} from measured \
             operating points); NMDA ratio {}",
            self.sensitivity,
            self.changes.len(),
            if parts.is_empty() {
                "unchanged".to_string()
            } else {
                parts.join(", ")
            }
        );
        if self.removes_nmda() {
            summary.push_str(
                "; WARNING: this legacy gate passed less charge below threshold than the \
                 block passes with AMPA alone, so the conversion leaves no NMDA share; \
                 rebuild the network for the Mg2+ block",
            );
        }
        summary
    }

    /// True when a cell type that had NMDA receptors ends with none: the
    /// legacy gate was so steep (s >= ~0.12 per mV) that below threshold it
    /// delivered less glutamatergic charge per event than AMPA alone does.
    /// No NMDA share reproduces that under the block; the network has to be
    /// rebuilt (or retuned by other means) rather than converted.
    pub fn removes_nmda(&self) -> bool {
        self.changes.iter().any(|c| c.from > 0.0 && c.to <= 0.0)
    }

    /// Log [`Self::summary`] the first time this process converts a network
    /// this way. Control-plane code decodes the same held snapshot
    /// repeatedly; the conversion is logged once, not on every decode.
    pub fn log_once(&self) {
        static LOGGED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let summary = self.summary();
        let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
        if logged.contains(&summary) {
            return;
        }
        let level = if self.removes_nmda() { "warn" } else { "info" };
        crate::nm_log!("[{level}] NMDA gate migration: {summary}");
        logged.push(summary);
    }
}

fn convert(
    bio: &mut AarnnBioParams,
    name: Option<&str>,
    family: (ClumpingDesign, f32),
    sensitivity: f64,
    block: MgBlock,
) -> NmdaRatioChange {
    let from = bio.nmda_ratio;
    let measured = measured_operating_point(family.0, family.1, name).and_then(|p| {
        if !(from.is_finite() && from > 0.0) {
            return None;
        }
        p.equivalent_ratio(from)
            .map(|to| (to, p.legacy_nmda_charge, p.mg_nmda_charge))
    });
    let (to, g_legacy, g_mg, is_measured) = match measured {
        Some((to, gl, gm)) => (to, gl, gm, true),
        None => {
            let (gl, gm) = mean_gate_factors(bio, sensitivity, block);
            (
                mg_equivalent_nmda_ratio(bio, sensitivity, block),
                gl,
                gm,
                false,
            )
        }
    };
    bio.nmda_ratio = to;
    NmdaRatioChange {
        cell_type: name.map(str::to_string),
        from,
        to,
        g_legacy,
        g_mg,
        band_mv: operating_range_mv(bio),
        measured: is_measured,
    }
}

/// Convert a configuration tuned under the legacy NMDA gate to its Mg2+-block
/// equivalent (see the module documentation).
///
/// `present_net_fields` are the keys the configuration's JSON object had.
/// Runs only when [`NMDA_GATE_FIELD`] is missing from them and the conversion
/// is enabled. For a family in [`RETUNED_FAMILIES`] the network default
/// biology and every cell type get their Mg2+-block NMDA ratio, the gate
/// becomes [`NmdaGateModel::MgBlock`], and the changes are returned. Any
/// other family (the shared brain's, [`SHARED_BRAIN_FAMILY`], included) gets
/// [`NmdaGateModel::LegacyInputSigmoid`] with its ratios unchanged, and
/// `None` is returned, as it is when nothing applies.
pub fn migrate_legacy_nmda_tuning(
    cfg: &mut NetworkConfig,
    present_net_fields: &HashSet<String>,
) -> Option<NmdaGateMigration> {
    migrate_legacy_nmda_tuning_if(cfg, present_net_fields, legacy_nmda_migration_enabled())
}

fn migrate_legacy_nmda_tuning_if(
    cfg: &mut NetworkConfig,
    present_net_fields: &HashSet<String>,
    enabled: bool,
) -> Option<NmdaGateMigration> {
    if present_net_fields.contains(NMDA_GATE_FIELD) {
        return None;
    }
    restore_omitted_legacy_ratios(cfg, present_net_fields);
    if !enabled {
        return None;
    }
    if !is_retuned_family(cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity) {
        cfg.aarnn_nmda_gate_model = NmdaGateModel::LegacyInputSigmoid;
        log_kept_legacy_once(cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity);
        return None;
    }
    let sensitivity = f64::from(cfg.aarnn_nmda_voltage_sensitivity).max(0.0);
    let block = MgBlock::bounded(
        cfg.aarnn_nmda_mg_mm,
        cfg.aarnn_nmda_mg_slope_per_mv,
        cfg.aarnn_nmda_e_rev_mv,
    );
    let family = (cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity);
    let mut changes = vec![convert(
        &mut cfg.aarnn_bio,
        None,
        family,
        sensitivity,
        block,
    )];
    for t in &mut cfg.neuron_types {
        let name = t.name.clone();
        changes.push(convert(
            &mut t.bio_params,
            Some(&name),
            family,
            sensitivity,
            block,
        ));
    }
    cfg.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;
    Some(NmdaGateMigration {
        sensitivity,
        changes,
    })
}

/// Log, once per family and process, that a legacy-tuned network of a family
/// outside [`RETUNED_FAMILIES`] keeps the legacy gate.
fn log_kept_legacy_once(design: ClumpingDesign, sensitivity: f32) {
    static LOGGED: std::sync::Mutex<Vec<(ClumpingDesign, u32)>> = std::sync::Mutex::new(Vec::new());
    let key = (design, sensitivity.to_bits());
    let mut logged = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if logged.contains(&key) {
        return;
    }
    crate::nm_log!(
        "[info] NMDA gate: {design:?} network tuned at s={sensitivity:.3}/mV keeps the legacy \
         gate and its NMDA ratios (family not retuned for the Mg2+ block)"
    );
    logged.push(key);
}

/// NMDA ratio the built-in profiles and default cell types were tuned with
/// under the legacy gate (`AarnnBioParams::default`).
pub const LEGACY_PROFILE_NMDA_RATIO: f64 = 0.25;

/// A legacy document that left out `aarnn_bio` or `neuron_types` got them
/// from `NetworkConfig::default()`. Under the legacy release those defaults
/// were [`LEGACY_PROFILE_NMDA_RATIO`]; make sure that is what they hold
/// (whatever the current default profile gives) so the conversion starts
/// from what the network ran with.
fn restore_omitted_legacy_ratios(cfg: &mut NetworkConfig, present_net_fields: &HashSet<String>) {
    if !present_net_fields.contains("aarnn_bio") {
        cfg.aarnn_bio.nmda_ratio = LEGACY_PROFILE_NMDA_RATIO;
    }
    if !present_net_fields.contains("neuron_types") {
        for t in &mut cfg.neuron_types {
            t.bio_params.nmda_ratio = LEGACY_PROFILE_NMDA_RATIO;
        }
    }
}

/// First step of loading a snapshot header that may predate the gate field,
/// run right after deserialisation and before any profile backfill. A
/// document without [`NMDA_GATE_FIELD`] gets the legacy defaults for the NMDA
/// ratios it left out and, while the conversion is enabled, the legacy gate,
/// so that profile code applied before [`migrate_legacy_nmda_tuning`] treats
/// it as the legacy network it is (no profile retune, no inherited ratios).
/// With the conversion disabled the gate stays the deserialised default.
pub fn prepare_legacy_nmda_fields(cfg: &mut NetworkConfig, present_net_fields: &HashSet<String>) {
    if present_net_fields.contains(NMDA_GATE_FIELD) {
        return;
    }
    restore_omitted_legacy_ratios(cfg, present_net_fields);
    if legacy_nmda_migration_enabled() {
        cfg.aarnn_nmda_gate_model = NmdaGateModel::LegacyInputSigmoid;
    }
}

/// Give a freshly applied biomimicry profile its Mg2+-block NMDA ratios.
///
/// The profiles were designed under the legacy gate at their own sensitivity
/// (`aarnn_nmda_voltage_sensitivity`: 0.04 human, 0.03 fly, 0.028 hexapod,
/// 0.025 zebrafish, 0.02 C. elegans) with every cell type at
/// [`LEGACY_PROFILE_NMDA_RATIO`]. The network default biology and every cell
/// type still at that ratio get its Mg2+-block equivalent, by the same rule
/// as the load-time conversion: from the measured operating point when the
/// profile's family (clumping design and sensitivity) is listed in
/// [`MEASURED_OPERATING_POINTS`], else from the operating band at the
/// profile's sensitivity. A new network built from a profile thus gets the
/// ratios a legacy network of its family is converted to. Types with another
/// ratio (set on purpose) are kept. The sensitivity stays as it is: it is the
/// legacy gate's parameter, used only when that gate is selected. A
/// configuration that selects the legacy gate keeps the legacy ratios, and
/// so does a family outside [`RETUNED_FAMILIES`] (the shared brain's human
/// profile included) even under the block.
pub fn retune_profile_nmda_for_mg_block(cfg: &mut NetworkConfig) {
    if cfg.aarnn_nmda_gate_model != NmdaGateModel::MgBlock
        || !is_retuned_family(cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity)
    {
        return;
    }
    let sensitivity = f64::from(cfg.aarnn_nmda_voltage_sensitivity).max(0.0);
    let block = MgBlock::bounded(
        cfg.aarnn_nmda_mg_mm,
        cfg.aarnn_nmda_mg_slope_per_mv,
        cfg.aarnn_nmda_e_rev_mv,
    );
    let family = (cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity);
    if cfg.aarnn_bio.nmda_ratio == LEGACY_PROFILE_NMDA_RATIO {
        convert(&mut cfg.aarnn_bio, None, family, sensitivity, block);
    }
    for t in &mut cfg.neuron_types {
        if t.bio_params.nmda_ratio == LEGACY_PROFILE_NMDA_RATIO {
            convert(&mut t.bio_params, Some(&t.name), family, sensitivity, block);
        }
    }
}

/// Parse a bare `NetworkConfig` JSON document. A document without
/// [`NMDA_GATE_FIELD`] is converted by [`migrate_legacy_nmda_tuning`].
pub fn network_config_from_json_str(payload: &str) -> serde_json::Result<NetworkConfig> {
    network_config_from_json_value(serde_json::from_str(payload)?)
}

/// [`network_config_from_json_str`] for a payload held as bytes.
pub fn network_config_from_json_slice(payload: &[u8]) -> serde_json::Result<NetworkConfig> {
    network_config_from_json_value(serde_json::from_slice(payload)?)
}

/// Serde `deserialize_with` for a `NetworkConfig` embedded in another
/// document (e.g. a workspace manifest's engine spec): the same conversion
/// as [`network_config_from_json_str`].
pub fn deserialize_network_config<'de, D>(deserializer: D) -> Result<NetworkConfig, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;
    let value = serde_json::Value::deserialize(deserializer)?;
    network_config_from_json_value(value).map_err(serde::de::Error::custom)
}

fn network_config_from_json_value(value: serde_json::Value) -> serde_json::Result<NetworkConfig> {
    let present: HashSet<String> = value
        .as_object()
        .map(|object| object.keys().cloned().collect())
        .unwrap_or_default();
    let mut cfg: NetworkConfig = serde_json::from_value(value)?;
    if let Some(migration) = migrate_legacy_nmda_tuning(&mut cfg, &present) {
        migration.log_once();
    }
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aarnn::dynamics::{NmdaGate, SynapticDriveParams, instantaneous_synaptic_charge};
    use crate::config::NeuronTypeConfig;
    use ndarray::Array1;

    /// Block-equivalent ratio of `bio`'s cell with the legacy 0.25 ratio.
    fn legacy_equivalent(bio: &AarnnBioParams, s: f64) -> f64 {
        let legacy = AarnnBioParams {
            nmda_ratio: LEGACY_PROFILE_NMDA_RATIO,
            ..bio.clone()
        };
        mg_equivalent_nmda_ratio(&legacy, s, MgBlock::JAHR_STEVENS)
    }

    /// Block ratio of a type `name` (`None`: the network default) that had
    /// the legacy 0.25 in the family (`design`, `s`): its measured operating
    /// point where the family was measured, else its operating band.
    fn family_equivalent(
        design: ClumpingDesign,
        s: f32,
        name: Option<&str>,
        bio: &AarnnBioParams,
    ) -> f64 {
        measured_operating_point(design, s, name)
            .and_then(|p| p.equivalent_ratio(LEGACY_PROFILE_NMDA_RATIO))
            .unwrap_or_else(|| legacy_equivalent(bio, f64::from(s)))
    }

    fn legacy_config(s: f32) -> serde_json::Value {
        let mut cfg = NetworkConfig::default();
        cfg.aarnn_nmda_voltage_sensitivity = s;
        cfg.aarnn_bio.nmda_ratio = LEGACY_PROFILE_NMDA_RATIO;
        cfg.neuron_types = vec![
            NeuronTypeConfig {
                name: "Pyramidal".into(),
                bio_params: AarnnBioParams::default(),
            },
            NeuronTypeConfig {
                name: "SOM".into(),
                bio_params: AarnnBioParams {
                    izh_preset: "LTS".into(),
                    ..AarnnBioParams::default()
                },
            },
            NeuronTypeConfig {
                name: "Relay".into(),
                bio_params: AarnnBioParams {
                    nmda_ratio: 0.0,
                    ..AarnnBioParams::default()
                },
            },
        ];
        let mut v = serde_json::to_value(&cfg).unwrap();
        v.as_object_mut().unwrap().remove(NMDA_GATE_FIELD);
        v
    }

    #[test]
    fn operating_band_of_regular_spiking_is_rest_to_threshold() {
        let (lo, hi) = operating_range_mv(&AarnnBioParams::default());
        assert!(
            (lo - (-70.0 - OPERATING_BAND_BELOW_REST_MV)).abs() < 1e-9,
            "{lo}"
        );
        assert!((hi + 50.0).abs() < 1e-9, "{hi}");
        let lts = AarnnBioParams {
            izh_preset: "LTS".into(),
            ..AarnnBioParams::default()
        };
        let (lo, hi) = operating_range_mv(&lts);
        assert!(
            lo > -70.0 - OPERATING_BAND_BELOW_REST_MV && hi < -50.0,
            "{lo} {hi}"
        );
        let graded = AarnnBioParams {
            graded_enabled: true,
            ..AarnnBioParams::default()
        };
        assert_eq!(
            operating_range_mv(&graded),
            (-70.0 - OPERATING_BAND_BELOW_REST_MV, -50.0)
        );
    }

    #[test]
    fn retuned_ratio_restores_the_legacy_charge_per_event() {
        // The depth-0 synaptic charge is the per-event charge of the filter;
        // averaged over the operating band it must be the same under the
        // legacy gate with r and under the block with r'.
        for s in [0.0, 0.02, 0.03, 0.04, 0.06] {
            let bio = AarnnBioParams::default();
            let block = MgBlock::JAHR_STEVENS;
            let r2 = mg_equivalent_nmda_ratio(&bio, s, block);
            let (lo, hi) = operating_range_mv(&bio);
            let charge = |gate: NmdaGate, r: f64| {
                let mut q = 0.0;
                for k in 0..BAND_POINTS {
                    let v = lo + (hi - lo) * k as f64 / (BAND_POINTS - 1) as f64;
                    let vm = Array1::from_elem(1, v);
                    let raw = Array1::from_elem(1, 1.0);
                    let out = instantaneous_synaptic_charge(&raw, Some(&vm), gate, |_| {
                        SynapticDriveParams {
                            nmda_ratio: r,
                            synaptic_gain: 1.0,
                            decay_ampa: (-1.0f64 / bio.ampa_tau_ms).exp(),
                            decay_nmda: (-1.0f64 / bio.nmda_tau_ms).exp(),
                            decay_gaba: (-1.0f64 / bio.gaba_tau_ms).exp(),
                            neuromod_excitability_gain: 1.0,
                        }
                    });
                    q += out[0];
                }
                q / BAND_POINTS as f64
            };
            let q_legacy = charge(NmdaGate::legacy(s), bio.nmda_ratio);
            let q_mg = charge(NmdaGate::default(), r2);
            // Discrete kernel sums differ from tau by < 1 % at dt = 1 ms.
            assert!(
                (q_mg / q_legacy - 1.0).abs() < 0.01,
                "s={s}: legacy {q_legacy} mg {q_mg} (r'={r2})"
            );
        }
    }

    #[test]
    fn legacy_tuned_config_is_converted_once() {
        let v = legacy_config(0.06);
        let mut cfg = network_config_from_json_str(&v.to_string()).unwrap();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        // A human-profile network at 0.06 (the NAO fleet): a retuned,
        // measured family.
        assert_eq!(cfg.clumping_design, ClumpingDesign::HumanBrain);
        let pyr = &cfg.neuron_types[0].bio_params;
        let som = &cfg.neuron_types[1].bio_params;
        let want = |name, bio| family_equivalent(ClumpingDesign::HumanBrain, 0.06, name, bio);
        assert!((pyr.nmda_ratio - want(Some("Pyramidal"), pyr)).abs() < 1e-12);
        assert!(
            pyr.nmda_ratio > 0.05 && pyr.nmda_ratio < 1.0,
            "{}",
            pyr.nmda_ratio
        );
        // SOM has no point of its own, nor has the network default: both
        // take the family-wide point, where the block passes more NMDA
        // charge ahead of the spikes than the s = 0.06 sigmoid did, so the
        // NMDA share goes down.
        assert!((som.nmda_ratio - want(Some("SOM"), som)).abs() < 1e-12);
        assert!(som.nmda_ratio < 0.25, "{}", som.nmda_ratio);
        let default_bio = &cfg.aarnn_bio;
        assert!((default_bio.nmda_ratio - want(None, default_bio)).abs() < 1e-12);
        assert_ne!(pyr.nmda_ratio, som.nmda_ratio);
        assert_eq!(cfg.neuron_types[2].bio_params.nmda_ratio, 0.0);
        // Saved and loaded again: the field is present, nothing changes. (The
        // reference is the same text read without the conversion: serde_json
        // may read a float back one ulp off.)
        let plain = |text: &str| serde_json::from_str::<NetworkConfig>(text).unwrap();
        let saved = serde_json::to_string(&cfg).unwrap();
        let again = network_config_from_json_str(&saved).unwrap();
        assert_eq!(again, plain(&saved));
        assert!((again.neuron_types[0].bio_params.nmda_ratio - pyr.nmda_ratio).abs() < 1e-12);
        cfg.aarnn_nmda_gate_model = NmdaGateModel::LegacyInputSigmoid;
        let explicit = serde_json::to_string(&cfg).unwrap();
        let kept = network_config_from_json_str(&explicit).unwrap();
        assert_eq!(kept, plain(&explicit));
        assert_eq!(
            kept.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
    }

    #[test]
    fn ungated_legacy_networks_gain_nmda_share() {
        // s = 0: the legacy branch carried the full NMDA current at every
        // potential; the block passes ~30-60 % of it below threshold.
        let r = mg_equivalent_nmda_ratio(&AarnnBioParams::default(), 0.0, MgBlock::JAHR_STEVENS);
        assert!(r > 0.25 && r <= 1.0, "{r}");
    }

    #[test]
    fn clumping_types_added_after_conversion_take_the_converted_ratio() {
        // A template config (no types yet) converted at load: the clumping
        // design adds its types later, at the network's converted ratio.
        let mut cfg = network_config_from_json_str(
            r#"{"clumping_design": "HumanBrain", "aarnn_nmda_voltage_sensitivity": 0.06,
                "neuron_types": []}"#,
        )
        .unwrap();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let r = cfg.aarnn_bio.nmda_ratio;
        let want = family_equivalent(
            ClumpingDesign::HumanBrain,
            0.06,
            None,
            &AarnnBioParams::default(),
        );
        assert!((r - want).abs() < 1e-12, "{r}");
        assert_ne!(r, LEGACY_PROFILE_NMDA_RATIO);
        crate::config::apply_clumping_design(&mut cfg, crate::config::ClumpingDesign::HumanBrain);
        assert!(!cfg.neuron_types.is_empty());
        for t in &cfg.neuron_types {
            assert_eq!(t.bio_params.nmda_ratio, r, "{}", t.name);
        }
    }

    /// A species profile applied with `mg_block` selected.
    fn profile_under_block(apply: fn(&mut NetworkConfig)) -> NetworkConfig {
        let mut cfg = NetworkConfig {
            aarnn_nmda_gate_model: NmdaGateModel::MgBlock,
            neuron_types: Vec::new(),
            ..NetworkConfig::default()
        };
        apply(&mut cfg);
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        cfg
    }

    fn all_ratios_legacy(cfg: &NetworkConfig) -> bool {
        cfg.aarnn_bio.nmda_ratio == LEGACY_PROFILE_NMDA_RATIO
            && cfg
                .neuron_types
                .iter()
                .all(|t| t.bio_params.nmda_ratio == LEGACY_PROFILE_NMDA_RATIO)
    }

    #[test]
    fn profiles_give_block_equivalent_ratios_only_under_the_block() {
        // The retuned profiles under the block: the ratios a legacy network
        // of their family is converted to.
        use crate::config::{
            apply_aarnn_celegans_biomimicry_defaults, apply_aarnn_drosophila_biomimicry_defaults,
            apply_aarnn_hexapod_biomimicry_defaults, apply_aarnn_zebrafish_biomimicry_defaults,
        };
        for (apply, design) in [
            (
                apply_aarnn_celegans_biomimicry_defaults as fn(&mut NetworkConfig),
                ClumpingDesign::NematodeWorm,
            ),
            (
                apply_aarnn_zebrafish_biomimicry_defaults,
                ClumpingDesign::ZebraFish,
            ),
        ] {
            let cfg = profile_under_block(apply);
            let s = cfg.aarnn_nmda_voltage_sensitivity;
            assert_eq!(cfg.clumping_design, design);
            assert!(is_retuned_family(design, s));
            let point = measured_operating_point(design, s, None).expect("measured family");
            let want = point.equivalent_ratio(LEGACY_PROFILE_NMDA_RATIO).unwrap();
            assert!(
                (cfg.aarnn_bio.nmda_ratio - want).abs() < 1e-12,
                "{design:?}"
            );
        }
        // Profiles of families that were not validated keep the legacy
        // ratios even under the block.
        for apply in [
            apply_aarnn_drosophila_biomimicry_defaults as fn(&mut NetworkConfig),
            apply_aarnn_hexapod_biomimicry_defaults,
        ] {
            let cfg = profile_under_block(apply);
            assert!(!is_retuned_family(
                cfg.clumping_design,
                cfg.aarnn_nmda_voltage_sensitivity
            ));
            assert!(all_ratios_legacy(&cfg), "{:?}", cfg.clumping_design);
        }
        // Under the legacy gate (the default) every profile keeps them.
        let mut legacy = NetworkConfig {
            neuron_types: Vec::new(),
            ..NetworkConfig::default()
        };
        assert_eq!(
            legacy.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
        apply_aarnn_celegans_biomimicry_defaults(&mut legacy);
        assert!(all_ratios_legacy(&legacy));
    }

    #[test]
    fn omitted_ratios_convert_from_the_legacy_defaults() {
        // A legacy header that leaves out aarnn_bio and neuron_types ran with
        // 0.25 everywhere; the result must match an explicit 0.25 header.
        let bare =
            network_config_from_json_str(r#"{"aarnn_nmda_voltage_sensitivity": 0.06}"#).unwrap();
        assert_eq!(bare.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let design = bare.clumping_design;
        let expected = family_equivalent(design, 0.06, None, &bare.aarnn_bio);
        assert!((bare.aarnn_bio.nmda_ratio - expected).abs() < 1e-12);
        assert!(!bare.neuron_types.is_empty());
        for t in &bare.neuron_types {
            let want = family_equivalent(design, 0.06, Some(&t.name), &t.bio_params);
            assert!((t.bio_params.nmda_ratio - want).abs() < 1e-12, "{}", t.name);
        }
    }

    #[test]
    fn engine_spec_converts_its_embedded_network() {
        let spec: crate::engine::EngineSpec = serde_json::from_value(serde_json::json!({
            "net": legacy_config(0.06),
        }))
        .unwrap();
        assert_eq!(spec.net.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let pyr = &spec.net.neuron_types[0].bio_params;
        let want = family_equivalent(ClumpingDesign::HumanBrain, 0.06, Some("Pyramidal"), pyr);
        assert!((pyr.nmda_ratio - want).abs() < 1e-12);
    }

    #[test]
    fn migration_can_be_switched_off() {
        let v = legacy_config(0.06);
        let present: HashSet<String> = v.as_object().unwrap().keys().cloned().collect();
        let mut cfg: NetworkConfig = serde_json::from_value(v).unwrap();
        let before = cfg.clone();
        assert!(migrate_legacy_nmda_tuning_if(&mut cfg, &present, false).is_none());
        assert_eq!(cfg, before);
        assert!(legacy_nmda_migration_enabled());
    }

    #[test]
    fn designed_circuits_convert_from_the_operating_band() {
        // ClumpingDesign::None at 0.02 (the designed circuits): retuned, not
        // measured, so every type takes the operating-band ratio.
        let mut v = legacy_config(0.02);
        v["clumping_design"] = serde_json::json!("None");
        let cfg = network_config_from_json_str(&v.to_string()).unwrap();
        assert_eq!(cfg.clumping_design, ClumpingDesign::None);
        assert!(measured_operating_point(ClumpingDesign::None, 0.02, None).is_none());
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let check = |bio: &AarnnBioParams, name: &str| {
            let want = legacy_equivalent(bio, f64::from(0.02f32));
            assert!((bio.nmda_ratio - want).abs() < 1e-12, "{name}");
        };
        check(&cfg.aarnn_bio, "<default>");
        check(&cfg.neuron_types[0].bio_params, "Pyramidal");
        check(&cfg.neuron_types[1].bio_params, "SOM");
        assert_eq!(cfg.neuron_types[2].bio_params.nmda_ratio, 0.0);
    }

    /// The decision of 12 Dec 2026: the production shared brain is regrown,
    /// not converted, so its family keeps the legacy gate and its ratios.
    #[test]
    fn shared_brain_family_is_not_retuned() {
        let (design, s) = SHARED_BRAIN_FAMILY;
        assert_eq!(design, ClumpingDesign::HumanBrain);
        assert_eq!(s, 0.04);
        assert!(!RETUNED_FAMILIES.contains(&SHARED_BRAIN_FAMILY));
        assert!(!is_retuned_family(design, s));
        // Nor is its measured operating point shipped.
        assert!(measured_operating_point(design, s, None).is_none());
        assert!(measured_operating_point(design, s, Some("Pyramidal")).is_none());
        assert!(
            MEASURED_OPERATING_POINTS
                .iter()
                .all(|p| !(p.design == design && (p.sensitivity - s).abs() <= 1.0e-6))
        );
        // NetworkConfig::default() (the human profile, which new tenant
        // brains start from) is this family, on the legacy gate with the
        // legacy ratios.
        let cfg = NetworkConfig::default();
        assert_eq!(
            (cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity),
            SHARED_BRAIN_FAMILY
        );
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::LegacyInputSigmoid);
        assert!(!cfg.neuron_types.is_empty());
        assert!(all_ratios_legacy(&cfg));
        // The human profile keeps the legacy ratios even with the block
        // selected explicitly.
        let blocked = profile_under_block(crate::config::apply_aarnn_human_biomimicry_defaults);
        assert!(!blocked.neuron_types.is_empty());
        assert!(all_ratios_legacy(&blocked));
    }

    #[test]
    fn shared_brain_legacy_config_keeps_the_legacy_gate() {
        let v = legacy_config(0.04);
        let text = v.to_string();
        let plain: NetworkConfig = serde_json::from_str(&text).unwrap();
        let cfg = network_config_from_json_str(&text).unwrap();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::LegacyInputSigmoid);
        assert_eq!(cfg, plain);
        assert_eq!(cfg.aarnn_bio.nmda_ratio, LEGACY_PROFILE_NMDA_RATIO);
        assert_eq!(
            cfg.neuron_types[0].bio_params.nmda_ratio,
            LEGACY_PROFILE_NMDA_RATIO
        );
        assert_eq!(
            cfg.neuron_types[1].bio_params.nmda_ratio,
            LEGACY_PROFILE_NMDA_RATIO
        );
        assert_eq!(cfg.neuron_types[2].bio_params.nmda_ratio, 0.0);
        // The next save names the legacy gate, so it stays legacy for good.
        let saved = serde_json::to_value(&cfg).unwrap();
        assert_eq!(saved[NMDA_GATE_FIELD], "legacy_input_sigmoid");
        let again = network_config_from_json_str(&saved.to_string()).unwrap();
        assert_eq!(
            again.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
        assert_eq!(
            again,
            serde_json::from_value::<NetworkConfig>(saved.clone()).unwrap()
        );
        // Even if the serde default ever became the block, the loader puts
        // this family back on the legacy gate without touching its ratios.
        let present: HashSet<String> = v.as_object().unwrap().keys().cloned().collect();
        let mut flipped = plain.clone();
        flipped.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;
        assert!(migrate_legacy_nmda_tuning_if(&mut flipped, &present, true).is_none());
        assert_eq!(flipped, plain);
        // A bare header that leaves the ratios out ran with the legacy ones.
        let bare =
            network_config_from_json_str(r#"{"aarnn_nmda_voltage_sensitivity": 0.04}"#).unwrap();
        assert_eq!(
            bare.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
        assert!(!bare.neuron_types.is_empty());
        assert!(all_ratios_legacy(&bare));
    }

    #[test]
    fn shared_brain_stays_legacy_on_every_load_path() {
        let legacy = legacy_config(0.04);
        let plain: NetworkConfig = serde_json::from_value(legacy.clone()).unwrap();
        // A workspace manifest's engine spec.
        let spec: crate::engine::EngineSpec =
            serde_json::from_value(serde_json::json!({ "net": legacy.clone() })).unwrap();
        assert_eq!(
            spec.net.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
        assert_eq!(spec.net, plain);
        // A snapshot header (profile backfill included).
        let snapshot = serde_json::json!({ "net": legacy }).to_string();
        let meta =
            crate::runner::decode_snapshot_metadata_with_profile_backfill(&snapshot).unwrap();
        assert_eq!(
            meta.net.aarnn_nmda_gate_model,
            NmdaGateModel::LegacyInputSigmoid
        );
        assert_eq!(meta.net.aarnn_bio.nmda_ratio, LEGACY_PROFILE_NMDA_RATIO);
        for t in &meta.net.neuron_types {
            let want = if t.name == "Relay" {
                0.0
            } else {
                LEGACY_PROFILE_NMDA_RATIO
            };
            assert_eq!(t.bio_params.nmda_ratio, want, "{}", t.name);
        }
        // The same header of a retuned family is converted.
        let nao = serde_json::json!({ "net": legacy_config(0.06) }).to_string();
        let meta = crate::runner::decode_snapshot_metadata_with_profile_backfill(&nao).unwrap();
        assert_eq!(meta.net.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
    }

    /// Every network configuration in the repository of a retuned family
    /// names the block (with its converted ratios written out); the shared
    /// brain's names the legacy gate; any other family that names no gate
    /// loads on the legacy gate.
    #[test]
    fn repository_configs_name_their_gate_by_family() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut paths: Vec<std::path::PathBuf> = ["config.json", "nao_config.json"]
            .iter()
            .map(|p| root.join(p))
            .collect();
        for entry in std::fs::read_dir(root.join("webots_world/configs")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|e| e == "json") {
                paths.push(path);
            }
        }
        let (mut retuned, mut shared) = (0, 0);
        for path in &paths {
            let text = std::fs::read_to_string(path).unwrap();
            let raw: serde_json::Value = serde_json::from_str(&text).unwrap();
            let Some(object) = raw.as_object() else {
                continue;
            };
            if !object.contains_key("clumping_design")
                && !object.contains_key("aarnn_nmda_voltage_sensitivity")
            {
                continue;
            }
            let name = path.display();
            let cfg = network_config_from_json_str(&text).unwrap();
            let family = (cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity);
            if is_retuned_family(family.0, family.1) {
                retuned += 1;
                assert_eq!(raw[NMDA_GATE_FIELD], "mg_block", "{name}");
            } else if family == SHARED_BRAIN_FAMILY {
                shared += 1;
                assert_eq!(raw[NMDA_GATE_FIELD], "legacy_input_sigmoid", "{name}");
            } else if raw.get(NMDA_GATE_FIELD).is_none() {
                assert_eq!(
                    cfg.aarnn_nmda_gate_model,
                    NmdaGateModel::LegacyInputSigmoid,
                    "{name}"
                );
            }
        }
        assert!(retuned >= 39, "{retuned}");
        assert!(shared >= 1, "{shared}");
    }

    /// The repository `config.json` is a shared-brain configuration; it names
    /// the legacy gate, so no loader can move it to the block.
    #[test]
    fn repository_config_names_the_legacy_gate() {
        let text = include_str!("../../config.json");
        let raw: serde_json::Value = serde_json::from_str(text).unwrap();
        assert_eq!(raw[NMDA_GATE_FIELD], "legacy_input_sigmoid");
        let cfg = network_config_from_json_str(text).unwrap();
        assert_eq!(
            (cfg.clumping_design, cfg.aarnn_nmda_voltage_sensitivity),
            SHARED_BRAIN_FAMILY
        );
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::LegacyInputSigmoid);
    }

    #[test]
    fn measured_ratio_keeps_the_nmda_charge_ahead_of_spikes() {
        let p = MeasuredOperatingPoint {
            design: ClumpingDesign::HumanBrain,
            sensitivity: 0.04,
            cell_type: "Pyramidal",
            basis: OperatingBasis::SpikeTriggered,
            window_ms: 10.0,
            legacy_nmda_charge: 27.0,
            mg_nmda_charge: 31.0,
            correction: 1.0,
        };
        let r = 0.25;
        let r2 = p.equivalent_ratio(r).unwrap();
        assert!((r * p.legacy_nmda_charge - r2 * p.mg_nmda_charge).abs() < 1e-12);
        assert!(r2 < r);
        // The correction scales the open-loop ratio.
        let looped = MeasuredOperatingPoint {
            correction: 1.1,
            ..p
        };
        assert!((looped.equivalent_ratio(r).unwrap() - 1.1 * r2).abs() < 1e-12);
        let broken = MeasuredOperatingPoint {
            correction: f64::NAN,
            ..p
        };
        assert_eq!(broken.equivalent_ratio(r), None);
        // A block that passes less ahead of the spikes needs a larger ratio,
        // bounded to 1.
        let weak = MeasuredOperatingPoint {
            mg_nmda_charge: 20.0,
            ..p
        };
        assert!(weak.equivalent_ratio(r).unwrap() > r);
        let tiny = MeasuredOperatingPoint {
            mg_nmda_charge: 1.0,
            ..p
        };
        assert_eq!(tiny.equivalent_ratio(r), Some(1.0));
        // No block charge, or no legacy ratio: no answer.
        let none = MeasuredOperatingPoint {
            mg_nmda_charge: 0.0,
            ..p
        };
        assert_eq!(none.equivalent_ratio(r), None);
        assert_eq!(p.equivalent_ratio(f64::NAN), None);
    }

    #[test]
    fn measured_operating_points_are_well_formed() {
        // Every measured family has a family-wide entry; spike-triggered
        // windows lie in the 2-50 ms the probe records; all-step entries have
        // none; the correction is a finite positive factor; no entry is
        // listed twice.
        let mut seen = HashSet::new();
        for p in MEASURED_OPERATING_POINTS {
            assert!(
                seen.insert((
                    format!("{:?}", p.design),
                    p.sensitivity.to_bits(),
                    p.cell_type
                )),
                "{} listed twice",
                p.cell_type
            );
            assert!(
                measured_operating_point(p.design, p.sensitivity, Some("<no such type>"))
                    .is_some_and(|q| q.cell_type == FAMILY_WIDE_TYPE)
            );
            match p.basis {
                OperatingBasis::SpikeTriggered => {
                    assert!((2.0..=50.0).contains(&p.window_ms), "{}", p.cell_type)
                }
                OperatingBasis::AllSteps => assert_eq!(p.window_ms, 0.0),
            }
            assert!(p.correction.is_finite() && p.correction > 0.0);
            assert!(
                is_retuned_family(p.design, p.sensitivity),
                "{:?} {} measured but not retuned",
                p.design,
                p.sensitivity
            );
            let r = p.equivalent_ratio(LEGACY_PROFILE_NMDA_RATIO).unwrap();
            assert!(r > 0.0 && r < 1.0, "{} {r}", p.cell_type);
        }
    }

    #[test]
    fn measured_families_convert_from_their_operating_points() {
        // Every listed operating point converts its type in a legacy config
        // of its family; a type of the family that is not listed takes the
        // family-wide point (or the operating band without one), and the
        // same types in an unretuned family are left alone.
        for p in MEASURED_OPERATING_POINTS {
            let mut cfg = NetworkConfig {
                clumping_design: p.design,
                aarnn_nmda_voltage_sensitivity: p.sensitivity,
                ..NetworkConfig::default()
            };
            cfg.aarnn_bio.nmda_ratio = LEGACY_PROFILE_NMDA_RATIO;
            let unlisted = "<type that no table lists>";
            cfg.neuron_types = vec![NeuronTypeConfig {
                name: unlisted.into(),
                bio_params: AarnnBioParams::default(),
            }];
            if p.cell_type != NETWORK_DEFAULT_TYPE {
                cfg.neuron_types.push(NeuronTypeConfig {
                    name: p.cell_type.into(),
                    bio_params: AarnnBioParams::default(),
                });
            }
            let present: HashSet<String> = ["aarnn_bio", "neuron_types"]
                .iter()
                .map(|s| s.to_string())
                .collect();
            let mut other = cfg.clone();
            let m = migrate_legacy_nmda_tuning_if(&mut cfg, &present, true).unwrap();
            let want = p.equivalent_ratio(LEGACY_PROFILE_NMDA_RATIO).unwrap();
            let name = (p.cell_type != NETWORK_DEFAULT_TYPE).then_some(p.cell_type);
            let change = m.changes.iter().find(|c| c.cell_type.as_deref() == name);
            let change = change.expect("listed type converted");
            assert!(change.measured, "{}", p.cell_type);
            assert!(
                (change.to - want).abs() < 1e-12,
                "{} {}",
                p.cell_type,
                change.to
            );
            // The unlisted type takes the family-wide point, or the band
            // when the family has none.
            let fallback = m
                .changes
                .iter()
                .find(|c| c.cell_type.as_deref() == Some(unlisted));
            let fallback = fallback.unwrap();
            let family_wide = MEASURED_OPERATING_POINTS.iter().find(|q| {
                q.design == p.design
                    && q.sensitivity == p.sensitivity
                    && q.cell_type == FAMILY_WIDE_TYPE
            });
            let want = match family_wide {
                Some(q) => q.equivalent_ratio(LEGACY_PROFILE_NMDA_RATIO).unwrap(),
                None => legacy_equivalent(&AarnnBioParams::default(), f64::from(p.sensitivity)),
            };
            assert_eq!(fallback.measured, family_wide.is_some());
            assert!((fallback.to - want).abs() < 1e-12);
            // Another clumping design at the same sensitivity is not this
            // family, and not a retuned one: it keeps the legacy gate and
            // its ratios.
            other.clumping_design = ClumpingDesign::Hexapod;
            assert!(!is_retuned_family(other.clumping_design, p.sensitivity));
            let before = other.clone();
            assert!(migrate_legacy_nmda_tuning_if(&mut other, &present, true).is_none());
            assert_eq!(
                other.aarnn_nmda_gate_model,
                NmdaGateModel::LegacyInputSigmoid
            );
            assert_eq!(other.aarnn_bio, before.aarnn_bio);
            assert_eq!(other.neuron_types, before.neuron_types);
        }
    }
}
