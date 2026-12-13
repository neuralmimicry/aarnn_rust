// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Seed configuration of the regrown shared brain.
//!
//! The production shared brain (`neuralmimicry-shared-snn`) is to be regrown
//! beside the running one, on the same distributed engine, and take over
//! from it only once it passes its own criteria
//! (docs/execplans/shared-brain-regrow-alongside.md). This module builds the
//! new network's starting configuration; the committed copy is
//! [`SEED_CONFIG_PATH`], declared to the orchestrator as a startup network
//! (`NM_ORCHESTRATOR_NETWORK_SPECS`, `config_path`).
//!
//! The seed is today's human profile (`NetworkConfig::default()`: the
//! HumanBrain regions and cell types, growth and morphology on) with:
//! - the old brain's I/O contract, 32 sensory and 16 output channels, so the
//!   shadow feed gives both networks the same input channel for channel;
//! - two hidden layers, each started from one founder neuron. A distributed
//!   (layer-sliced) runner grows neurons inside its layers but cannot add a
//!   layer, so the layer count is fixed here; two is the old brain's.
//!   (A configuration with one hidden layer is expanded to the HumanBrain
//!   default of six layers by the orchestrator's startup loader.)
//! - the Mg2+ block (`mg_block`) with NMDA ratios set by the operating-band
//!   rule ([`band_rule_nmda_ratio`]): under the block each type's synapses
//!   pass the glutamatergic charge per event that the human profile's ratio
//!   passes under the legacy gate it was tuned with;
//! - an explicit laminar axis (depth along z, both hemispheres in every
//!   layer) and an explicit distributed, sharded policy with one shard, so
//!   the startup loader never rewrites the file (`migrate_legacy_import`).
//!
//! Growth stays on and no kernel is simplified: the seed only fixes the
//! starting shape, the I/O contract and the NMDA gate.

use crate::aarnn::dynamics::{MgBlock, legacy_nmda_input_gate};
use crate::config::{
    AarnnBioParams, AarnnLaminarAxis, ClumpingDesign, IzhikevichParams, NetworkConfig,
    NmdaGateModel,
};
use crate::deployment::{ExecutionMode, ExecutionScope};

/// Proposed network id of the regrown shared brain (an owner decision).
pub const REGROW_NETWORK_ID: &str = "shared-brain-gen2";

/// Committed seed, relative to the repository root.
pub const SEED_CONFIG_PATH: &str = "configs/networks/shared_brain_gen2.seed.json";

/// Sensory channels: the old brain's I/O contract (NAO 32/16 mapping).
pub const SEED_SENSORY_CHANNELS: usize = 32;

/// Output channels: the old brain's I/O contract.
pub const SEED_OUTPUT_CHANNELS: usize = 16;

/// Hidden layers, fixed for the network's life on a distributed runner.
pub const SEED_HIDDEN_LAYERS: usize = 2;

/// Founder neurons per hidden layer.
pub const SEED_FOUNDERS_PER_LAYER: usize = 1;

/// AARNN depth tier the seed is configured for (the tenant template's).
pub const SEED_AARNN_DEPTH: usize = 6;

/// Span of NMDA/AMPA ratios across the biological reference types the
/// platform ships (NAO fleet 0.1375-0.3333, C. elegans 0.2069-0.3176,
/// zebrafish 0.2142-0.2811; docs/qa/nmda-mg-block-retune.md). Every type of
/// the seed must lie inside it.
pub const BIOLOGICAL_NMDA_RATIO_SPAN: (f64, f64) = (0.1375, 0.3333);

/// Evaluation points of the gate averages over an operating band.
const BAND_POINTS: usize = 401;

/// The regrown shared brain's seed configuration.
pub fn regrow_seed_config() -> NetworkConfig {
    let mut cfg = NetworkConfig::default();
    debug_assert_eq!(cfg.clumping_design, ClumpingDesign::HumanBrain);

    cfg.num_sensory_neurons = SEED_SENSORY_CHANNELS;
    cfg.num_output_neurons = SEED_OUTPUT_CHANNELS;
    cfg.num_hidden_layers = SEED_HIDDEN_LAYERS;
    cfg.num_hidden_per_layer_initial = SEED_FOUNDERS_PER_LAYER;
    cfg.max_layers = cfg.max_layers.max(SEED_HIDDEN_LAYERS);
    // As the old brain: sensory input enters the first hidden layer and the
    // output stage reads the last (model defaults).
    cfg.sensory_target_layer = None;
    cfg.output_source_layer = None;

    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.morpho_growth_enabled = true;
    cfg.use_aarnn_delays = true;
    cfg.aarnn_layer_depth = SEED_AARNN_DEPTH;
    cfg.aarnn_laminar_axis = AarnnLaminarAxis::DepthZ;

    // The block replaces the legacy gate; the ratios keep the profile's
    // charge per event (see the module notes).
    let sensitivity = f64::from(cfg.aarnn_nmda_voltage_sensitivity);
    let block = MgBlock::bounded(
        cfg.aarnn_nmda_mg_mm,
        cfg.aarnn_nmda_mg_slope_per_mv,
        cfg.aarnn_nmda_e_rev_mv,
    );
    for neuron_type in &mut cfg.neuron_types {
        neuron_type.bio_params.nmda_ratio =
            band_rule_nmda_ratio(&neuron_type.bio_params, sensitivity, block);
    }
    cfg.aarnn_bio.nmda_ratio = band_rule_nmda_ratio(&cfg.aarnn_bio, sensitivity, block);
    cfg.aarnn_nmda_gate_model = NmdaGateModel::MgBlock;

    cfg.deployment.modes.clear();
    cfg.deployment.add_mode(ExecutionMode::Distributed);
    cfg.deployment.add_mode(ExecutionMode::Sharded);
    cfg.deployment.scope = ExecutionScope::Cluster;
    cfg.deployment.desired_shards = 1;
    cfg.deployment.normalize();
    cfg
}

/// The seed as the committed JSON (pretty, newline-terminated).
pub fn regrow_seed_json() -> String {
    let mut json = serde_json::to_string_pretty(&regrow_seed_config())
        .expect("a network configuration always serialises");
    json.push('\n');
    json
}

/// Membrane potentials (mV) over which a type's NMDA input decides whether
/// it fires: for a spiking type, from its resting potential to the
/// potential where it starts to fire (the two fixed points of the
/// Izhikevich model with the type's preset and tonic current); for a graded
/// type, from rest to half-maximal release.
pub fn operating_band_mv(bio: &AarnnBioParams) -> (f64, f64) {
    if bio.graded_enabled {
        // A graded cell: from rest to half-maximal release.
        let (rest, top) = (bio.graded_v_rest_mv, bio.graded_release_v_half_mv);
        return if rest.is_finite() && top.is_finite() && top > rest {
            (rest, top)
        } else {
            (-70.0, -50.0)
        };
    }
    let preset = IzhikevichParams::from_preset(&bio.izh_preset, 1.0);
    let k = 5.0 - preset.recovery_sensitivity_b;
    let tonic = if bio.tonic_current.is_finite() {
        bio.tonic_current
    } else {
        0.0
    };
    let discriminant = k * k - 4.0 * 0.04 * (140.0 + tonic);
    if discriminant > 1.0e-9 && k.is_finite() {
        let root = discriminant.sqrt();
        ((-k - root) / 0.08, (-k + root) / 0.08)
    } else {
        let apex = -k / 0.08;
        if apex.is_finite() {
            (apex - 20.0, apex)
        } else {
            (-70.0, -50.0)
        }
    }
}

/// The NMDA ratio that gives `bio`'s synapses under `block` the
/// glutamatergic charge per event they have under the legacy gate at
/// `sensitivity` with their current ratio, averaged over the type's
/// operating band ([`operating_band_mv`]).
///
/// The charge of one event per unit weight is
/// `Q = (1 - r) tau_AMPA + r g tau_NMDA`, with `g` the mean gate factor over
/// the band, so `r' = (Q_legacy - tau_AMPA) / (g_mg tau_NMDA - tau_AMPA)`.
/// This is the rule of the NMDA retune (draft PR #136) for a network with no
/// measured operating point; a regrown network has none. Bounded to [0, 1];
/// a type without NMDA keeps 0.
pub fn band_rule_nmda_ratio(bio: &AarnnBioParams, sensitivity: f64, block: MgBlock) -> f64 {
    let r = bio.nmda_ratio;
    if !(r.is_finite() && r > 0.0) {
        return r;
    }
    let (lo, hi) = operating_band_mv(bio);
    let s = sensitivity.max(0.0);
    let (mut g_legacy, mut g_mg) = (0.0, 0.0);
    for k in 0..BAND_POINTS {
        let v = lo + (hi - lo) * k as f64 / (BAND_POINTS - 1) as f64;
        g_legacy += legacy_nmda_input_gate(s, v);
        g_mg += block.conductance_gate(v);
    }
    g_legacy /= BAND_POINTS as f64;
    g_mg /= BAND_POINTS as f64;
    let tau_a = bio.ampa_tau_ms.max(1.0e-6);
    let tau_n = bio.nmda_tau_ms.max(1.0e-6);
    let q_legacy = (1.0 - r) * tau_a + r * g_legacy * tau_n;
    let denominator = g_mg * tau_n - tau_a;
    if !(denominator.is_finite() && denominator > 0.0) {
        return r;
    }
    ((q_legacy - tau_a) / denominator).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{LIFParams, STDPParams};
    use crate::runner::Runner;
    use crate::sim::{Learning, NeuronModel};

    fn committed_seed_path() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(SEED_CONFIG_PATH)
    }

    /// The fields that define the seed. The rest of the committed file is
    /// the profile as it was when the seed was written; a later change of a
    /// default does not invalidate it.
    fn assert_same_seed(committed: &NetworkConfig, built: &NetworkConfig) {
        assert_eq!(committed.num_sensory_neurons, built.num_sensory_neurons);
        assert_eq!(committed.num_output_neurons, built.num_output_neurons);
        assert_eq!(committed.num_hidden_layers, built.num_hidden_layers);
        assert_eq!(
            committed.num_hidden_per_layer_initial,
            built.num_hidden_per_layer_initial
        );
        assert_eq!(committed.sensory_target_layer, built.sensory_target_layer);
        assert_eq!(committed.output_source_layer, built.output_source_layer);
        assert_eq!(committed.clumping_design, built.clumping_design);
        assert_eq!(committed.brain_regions, built.brain_regions);
        assert_eq!(committed.neuron_types, built.neuron_types);
        assert_eq!(committed.growth_enabled, built.growth_enabled);
        assert_eq!(committed.use_morphology, built.use_morphology);
        assert_eq!(committed.aarnn_layer_depth, built.aarnn_layer_depth);
        assert_eq!(committed.aarnn_laminar_axis, built.aarnn_laminar_axis);
        assert_eq!(committed.aarnn_nmda_gate_model, built.aarnn_nmda_gate_model);
        assert_eq!(committed.aarnn_bio, built.aarnn_bio);
        assert_eq!(committed.deployment, built.deployment);
    }

    /// `AARNN_UPDATE_SEED=1 cargo test --lib shared_brain_seed` rewrites the
    /// committed seed from the builder.
    #[test]
    fn the_committed_seed_is_the_builder_output() {
        let path = committed_seed_path();
        if std::env::var_os("AARNN_UPDATE_SEED").is_some() {
            std::fs::write(&path, regrow_seed_json()).expect("write the seed");
        }
        let committed = std::fs::read_to_string(&path).expect("read the committed seed");
        let committed: NetworkConfig =
            serde_json::from_str(&committed).expect("the seed is a network configuration");
        assert_same_seed(&committed, &regrow_seed_config());
    }

    /// The orchestrator's startup loader (`load_network_config_or_snapshot`
    /// in main.rs) expands a clumped configuration with at most one hidden
    /// layer to the design's default and rewrites a file whose deployment is
    /// not yet distributed and sharded. Neither may happen to the seed: the
    /// orchestrator registers `num_hidden_layers + 1` execution layers from
    /// it, and its file is read-only in the tenant.
    #[test]
    fn the_startup_loader_keeps_the_seed_as_written() {
        let mut cfg = regrow_seed_config();
        assert!(cfg.clumping_design != ClumpingDesign::None);
        assert!(
            cfg.num_hidden_layers > 1,
            "one hidden layer would be expanded to the HumanBrain default"
        );
        assert!(
            !cfg.deployment.migrate_legacy_import(),
            "the loader would rewrite the seed file"
        );
        assert_eq!(cfg, regrow_seed_config());
        let round_trip: NetworkConfig =
            serde_json::from_str(&regrow_seed_json()).expect("parse the seed");
        assert_eq!(round_trip, regrow_seed_config());
    }

    #[test]
    fn every_type_has_a_biological_nmda_ratio_under_the_block() {
        let cfg = regrow_seed_config();
        assert_eq!(cfg.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
        let (lo, hi) = BIOLOGICAL_NMDA_RATIO_SPAN;
        assert!(!cfg.neuron_types.is_empty());
        for neuron_type in &cfg.neuron_types {
            let r = neuron_type.bio_params.nmda_ratio;
            assert!(
                (lo..=hi).contains(&r),
                "{}: NMDA ratio {r:.4} outside the biological span {lo}-{hi}",
                neuron_type.name
            );
        }
        let r = cfg.aarnn_bio.nmda_ratio;
        assert!((lo..=hi).contains(&r), "network default {r:.4}");
        // The region types of the HumanBrain design all carry a ratio.
        for region in &cfg.brain_regions {
            for (name, _) in &region.type_distribution {
                assert!(
                    cfg.neuron_types.iter().any(|t| &t.name == name),
                    "region {} names unknown type {name}",
                    region.name
                );
            }
        }
    }

    /// The band rule matches the charge per event of the legacy gate: with
    /// the converted ratio under the block, `Q_mg(r') = Q_legacy(r)`.
    #[test]
    fn the_band_rule_keeps_the_charge_per_event() {
        let profile = NetworkConfig::default();
        let s = f64::from(profile.aarnn_nmda_voltage_sensitivity);
        assert!(s > 0.0, "the human profile tunes the legacy gate");
        let block = MgBlock::default();
        for neuron_type in &profile.neuron_types {
            let bio = &neuron_type.bio_params;
            let r = bio.nmda_ratio;
            let r2 = band_rule_nmda_ratio(bio, s, block);
            let (lo, hi) = operating_band_mv(bio);
            assert!(lo < hi, "{}: band {lo}..{hi}", neuron_type.name);
            let mean = |f: &dyn Fn(f64) -> f64| {
                (0..BAND_POINTS)
                    .map(|k| f(lo + (hi - lo) * k as f64 / (BAND_POINTS - 1) as f64))
                    .sum::<f64>()
                    / BAND_POINTS as f64
            };
            let g_legacy = mean(&|v| legacy_nmda_input_gate(s, v));
            let g_mg = mean(&|v| block.conductance_gate(v));
            let charge =
                |ratio: f64, g: f64| (1.0 - ratio) * bio.ampa_tau_ms + ratio * g * bio.nmda_tau_ms;
            let (q_legacy, q_mg) = (charge(r, g_legacy), charge(r2, g_mg));
            assert!(
                (q_mg / q_legacy - 1.0).abs() < 1.0e-9,
                "{}: legacy {q_legacy} block {q_mg} (r {r} -> {r2})",
                neuron_type.name
            );
        }
        // The regular-spiking band runs from rest (-70 mV) to threshold.
        let rs = AarnnBioParams {
            izh_preset: "RS".to_owned(),
            ..AarnnBioParams::default()
        };
        let (rest, top) = operating_band_mv(&rs);
        assert!((rest + 70.0).abs() < 0.5 && (top + 50.0).abs() < 0.5);
    }

    /// The runner builds the seed as two hidden layers of one founder each,
    /// with the 32/16 I/O contract and the HumanBrain regions, growth on.
    #[test]
    fn the_runner_builds_two_founders_and_the_io_contract() {
        let cfg = regrow_seed_config();
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        assert_eq!(runner.net.num_hidden_layers, SEED_HIDDEN_LAYERS);
        assert_eq!(runner.v_h.len(), SEED_HIDDEN_LAYERS);
        for layer in &runner.v_h {
            assert_eq!(layer.len(), SEED_FOUNDERS_PER_LAYER);
        }
        assert_eq!(runner.w_in.ncols(), SEED_SENSORY_CHANNELS);
        assert_eq!(runner.v_o.len(), SEED_OUTPUT_CHANNELS);
        assert_eq!(runner.net.brain_regions.len(), 5);
        assert!(runner.net.growth_enabled);
        assert_eq!(runner.net.aarnn_nmda_gate_model, NmdaGateModel::MgBlock);
    }

    /// Driven like the shadow feed drives it (every sensory channel at
    /// 20 Hz), the seed grows hidden neurons from its two founders with the
    /// profile's growth parameters (a spontaneous neuron every 1000 ms).
    #[cfg(feature = "growth3d")]
    #[test]
    fn the_seed_grows_from_its_founders_under_input() {
        let cfg = regrow_seed_config();
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            cfg,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        let founders: usize = runner.v_h.iter().map(|layer| layer.len()).sum();
        assert_eq!(founders, SEED_HIDDEN_LAYERS * SEED_FOUNDERS_PER_LAYER);
        // Deterministic Bernoulli input, p = 0.02 per 1 ms step.
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut input = vec![0i8; SEED_SENSORY_CHANNELS];
        let steps = 2_500;
        for _ in 0..steps {
            for spike in &mut input {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let uniform = (state >> 11) as f64 / (1u64 << 53) as f64;
                *spike = i8::from(uniform < 0.02);
            }
            runner.step(Some(&input));
        }
        let grown: usize = runner.v_h.iter().map(|layer| layer.len()).sum();
        eprintln!(
            "seed growth: {founders} -> {grown} hidden neurons ({:?} per layer) in {steps} steps",
            runner
                .v_h
                .iter()
                .map(|layer| layer.len())
                .collect::<Vec<_>>()
        );
        assert_eq!(runner.v_h.len(), SEED_HIDDEN_LAYERS, "no layer is added");
        assert!(
            grown > founders,
            "{grown} hidden neurons after {steps} steps from {founders} founders"
        );
    }
}
