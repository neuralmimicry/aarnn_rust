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
//! The default gate is now the Jahr-Stevens Mg2+ block, `B(V) (E - V)`,
//! applied to the NMDA conductance at every step. Over the subthreshold range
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
//! The operating point of a type is the band of membrane potentials its NMDA
//! input arrives at, from [`operating_range_mv`]: from below the resting
//! potential, where synaptic inhibition holds quiet cells, up to the
//! potential where the cell starts to fire (spiking types) or releases
//! transmitter half-maximally (graded types). The gate factors are averaged
//! over that band.
//!
//! # When it runs
//!
//! A network configuration that has no `aarnn_nmda_gate_model` field was
//! written before the field existed, so it was tuned (and, for a snapshot,
//! trained) under the legacy gate with its stored
//! `aarnn_nmda_voltage_sensitivity`. [`migrate_legacy_nmda_tuning`] converts
//! such a configuration once, at load: it rewrites the NMDA ratios and sets
//! the gate to the Mg2+ block, and the next save writes the field, so the
//! conversion never repeats. A configuration that names its gate is never
//! touched, whichever gate it names.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::aarnn::dynamics::{MgBlock, legacy_nmda_input_gate};
use crate::config::{AarnnBioParams, IzhikevichParams, NetworkConfig, NmdaGateModel};

/// Top-level `NetworkConfig` field whose absence marks a configuration tuned
/// under the legacy NMDA gate.
pub const NMDA_GATE_FIELD: &str = "aarnn_nmda_gate_model";

/// Depth (mV) below the resting potential that the operating band of a type
/// starts at: the hyperpolarisation synaptic inhibition holds quiet cells at
/// in a driven network.
pub const OPERATING_BAND_BELOW_REST_MV: f64 = 0.0;

/// Number of evaluation points of the gate averages over the operating band.
const BAND_POINTS: usize = 401;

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
    /// Mean legacy and Mg2+-block gate factors over the operating band.
    pub g_legacy: f64,
    pub g_mg: f64,
    /// The operating band (mV).
    pub band_mv: (f64, f64),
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
        format!(
            "legacy NMDA gate (s={:.3}/mV) -> Mg2+ block; NMDA ratio {}",
            self.sensitivity,
            if parts.is_empty() {
                "unchanged".to_string()
            } else {
                parts.join(", ")
            }
        )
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
        crate::nm_log!("[info] NMDA gate migration: {summary}");
        logged.push(summary);
    }
}

fn convert(
    bio: &mut AarnnBioParams,
    name: Option<&str>,
    sensitivity: f64,
    block: MgBlock,
) -> NmdaRatioChange {
    let from = bio.nmda_ratio;
    let (g_legacy, g_mg) = mean_gate_factors(bio, sensitivity, block);
    let to = mg_equivalent_nmda_ratio(bio, sensitivity, block);
    bio.nmda_ratio = to;
    NmdaRatioChange {
        cell_type: name.map(str::to_string),
        from,
        to,
        g_legacy,
        g_mg,
        band_mv: operating_range_mv(bio),
    }
}

/// Convert a configuration tuned under the legacy NMDA gate to its Mg2+-block
/// equivalent (see the module documentation).
///
/// `present_net_fields` are the keys the configuration's JSON object had.
/// Runs only when [`NMDA_GATE_FIELD`] is missing from them and the conversion
/// is enabled; the network default biology and every cell type get their
/// Mg2+-block NMDA ratio, the gate becomes [`NmdaGateModel::MgBlock`], and the
/// changes are returned. Returns `None` (nothing changed) otherwise.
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
    if present_net_fields.contains(NMDA_GATE_FIELD) || !enabled {
        return None;
    }
    let sensitivity = f64::from(cfg.aarnn_nmda_voltage_sensitivity).max(0.0);
    let block = MgBlock::bounded(
        cfg.aarnn_nmda_mg_mm,
        cfg.aarnn_nmda_mg_slope_per_mv,
        cfg.aarnn_nmda_e_rev_mv,
    );
    let mut changes = vec![convert(&mut cfg.aarnn_bio, None, sensitivity, block)];
    for t in &mut cfg.neuron_types {
        let name = t.name.clone();
        changes.push(convert(&mut t.bio_params, Some(&name), sensitivity, block));
    }
    cfg.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;
    Some(NmdaGateMigration {
        sensitivity,
        changes,
    })
}

/// NMDA ratio the built-in profiles and default cell types were tuned with
/// under the legacy gate (`AarnnBioParams::default`).
pub const LEGACY_PROFILE_NMDA_RATIO: f64 = 0.25;

/// Give a freshly applied biomimicry profile its Mg2+-block NMDA ratios.
///
/// The profiles were designed under the legacy gate at their own sensitivity
/// (`aarnn_nmda_voltage_sensitivity`: 0.04 human, 0.03 fly, 0.028 hexapod,
/// 0.025 zebrafish, 0.02 C. elegans) with every cell type at
/// [`LEGACY_PROFILE_NMDA_RATIO`]. The network default biology and every cell
/// type still at that ratio get its Mg2+-block equivalent at the profile's
/// sensitivity; types with another ratio (set on purpose) are kept. The
/// sensitivity stays as it is: it is the legacy gate's parameter, used only
/// when that gate is selected. A configuration that selects the legacy gate
/// keeps the legacy ratios.
pub fn retune_profile_nmda_for_mg_block(cfg: &mut NetworkConfig) {
    if cfg.aarnn_nmda_gate_model != NmdaGateModel::MgBlock {
        return;
    }
    let sensitivity = f64::from(cfg.aarnn_nmda_voltage_sensitivity).max(0.0);
    let block = MgBlock::bounded(
        cfg.aarnn_nmda_mg_mm,
        cfg.aarnn_nmda_mg_slope_per_mv,
        cfg.aarnn_nmda_e_rev_mv,
    );
    let retune = |bio: &mut AarnnBioParams| {
        if bio.nmda_ratio == LEGACY_PROFILE_NMDA_RATIO {
            bio.nmda_ratio = mg_equivalent_nmda_ratio(bio, sensitivity, block);
        }
    };
    retune(&mut cfg.aarnn_bio);
    for t in &mut cfg.neuron_types {
        retune(&mut t.bio_params);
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

    fn legacy_config(s: f32) -> serde_json::Value {
        let mut cfg = NetworkConfig::default();
        cfg.aarnn_nmda_voltage_sensitivity = s;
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
        let v = legacy_config(0.04);
        let mut cfg = network_config_from_json_str(&v.to_string()).unwrap();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let pyr = &cfg.neuron_types[0].bio_params;
        let som = &cfg.neuron_types[1].bio_params;
        // The block passes more current than the s = 0.04 sigmoid over the
        // subthreshold band, so the NMDA share goes down.
        assert!(
            pyr.nmda_ratio < 0.25 && pyr.nmda_ratio > 0.05,
            "{}",
            pyr.nmda_ratio
        );
        assert!(som.nmda_ratio < 0.25, "{}", som.nmda_ratio);
        assert_eq!(cfg.neuron_types[2].bio_params.nmda_ratio, 0.0);
        assert_eq!(cfg.aarnn_bio.nmda_ratio, pyr.nmda_ratio);
        // Saved and loaded again: the field is present, nothing changes.
        let saved = serde_json::to_string(&cfg).unwrap();
        let again = network_config_from_json_str(&saved).unwrap();
        assert_eq!(again, cfg);
        cfg.aarnn_nmda_gate_model = NmdaGateModel::LegacyInputSigmoid;
        let explicit = serde_json::to_string(&cfg).unwrap();
        let kept = network_config_from_json_str(&explicit).unwrap();
        assert_eq!(kept, cfg);
    }

    #[test]
    fn ungated_legacy_networks_gain_nmda_share() {
        // s = 0: the legacy branch carried the full NMDA current at every
        // potential; the block passes ~30-60 % of it below threshold.
        let r = mg_equivalent_nmda_ratio(&AarnnBioParams::default(), 0.0, MgBlock::JAHR_STEVENS);
        assert!(r > 0.25 && r <= 1.0, "{r}");
    }

    #[test]
    fn migration_can_be_switched_off() {
        let v = legacy_config(0.04);
        let present: HashSet<String> = v.as_object().unwrap().keys().cloned().collect();
        let mut cfg: NetworkConfig = serde_json::from_value(v).unwrap();
        let before = cfg.clone();
        assert!(migrate_legacy_nmda_tuning_if(&mut cfg, &present, false).is_none());
        assert_eq!(cfg, before);
        assert!(legacy_nmda_migration_enabled());
    }
}
