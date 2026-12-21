// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Separate excitatory / inhibitory synaptic integration through the whole
//! runner step: every accumulation site keeps the two signs apart.

use super::*;
use crate::config::SynapticIntegration;

/// Three cells per hidden layer, two layers, one output, every weight 0
/// except: hidden cell 2 of layer 0 gets +w from cell 0 and -w from cell 1
/// (recurrent), hidden cell 2 of layer 1 the same from layer 0's cells 0 and
/// 1 (feed-forward), and output 0 the same from layer 1's cells 0 and 1.
/// Cells 0 and 1 of each layer are identical and tonically driven, so they
/// spike together and their two synapses arrive in the same step.
fn paired_runner(depth: usize, mode: SynapticIntegration) -> Runner {
    let mut net = NetworkConfig::default();
    net.clumping_design = crate::config::ClumpingDesign::None;
    net.brain_regions = Vec::new();
    net.num_sensory_neurons = 2;
    net.num_hidden_layers = 2;
    net.num_hidden_per_layer_initial = 3;
    net.num_output_neurons = 1;
    net.growth_enabled = false;
    net.morpho_growth_enabled = false;
    net.use_morphology = false;
    net.use_aarnn_delays = false;
    net.aarnn_synaptic_energy_randomness = 0.0;
    net.theta_rhythm_enabled = false;
    net.thalamic_gating_enabled = false;
    net.perceptual_loop_enabled = false;
    net.aarnn_resonance_gain = 0.0;
    net.aarnn_ambient_energy_level = 0.0;
    net.aarnn_output_gain_floor_enabled = false;
    net.aarnn_layer_depth = depth;
    net.sensory_target_layer = Some(0);
    net.output_source_layer = Some(1);
    net.aarnn_synaptic_integration = mode;
    // keep the hand-set signs and sizes: no Dale pass (it would read the
    // default type as excitatory and clamp the inhibitory synapse) and no
    // row scaling
    net.aarnn_dale_strictness = 0.0;
    net.aarnn_synaptic_scaling_strength = 0.0;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.stdp.eta = 0.0;
    r.net.aarnn_plasticity_enabled = false;
    r.net.aarnn_bio.tonic_current = 20.0;
    // every spike releases its whole weight (no short-term depression state
    // to tell the two presynaptic cells apart)
    r.net.aarnn_bio.stp_enabled = false;
    #[cfg(feature = "growth3d")]
    {
        for layer in r.topo.layers.iter_mut() {
            for node in layer.iter_mut() {
                node.type_name = None;
            }
        }
        r.sync_bio_from_topo();
    }
    r.w_in.fill(0.0);
    for m in r.w_hh_fwd.iter_mut().chain(r.w_hh_bwd.iter_mut()) {
        m.fill(0.0);
    }
    for m in r.w_hh_rec.iter_mut() {
        m.fill(0.0);
    }
    r.w_out.fill(0.0);
    let w = 3.0;
    r.w_hh_rec[0][(2, 0)] = w;
    r.w_hh_rec[0][(2, 1)] = -w;
    r.w_hh_fwd[0][(2, 0)] = w;
    r.w_hh_fwd[0][(2, 1)] = -w;
    r.w_out[(0, 0)] = w;
    r.w_out[(0, 1)] = -w;
    r
}

/// AMPA and GABA states of the three paired targets.
fn paired_states(r: &Runner) -> [(f64, f64); 3] {
    [
        (r.syn_ampa_h[0][2], r.syn_gaba_h[0][2]),
        (r.syn_ampa_h[1][2], r.syn_gaba_h[1][2]),
        (r.syn_ampa_o[0], r.syn_gaba_o[0]),
    ]
}

/// Recurrent (layer 0), feed-forward (layer 1) and readout synapses of
/// opposite sign arriving in the same step: the net integration cancels
/// them before the kinetics (the targets' receptor states hold only the
/// remainder the two synapses' transmission differences leave), the
/// separate integration feeds AMPA and GABA both, each with a whole
/// synapse's input.
#[test]
fn simultaneous_opposite_synapses_reach_both_receptor_states() {
    let none = [0i8; 2];
    let mut net = paired_runner(1, SynapticIntegration::Net);
    let mut sep = paired_runner(1, SynapticIntegration::Separate);
    let mut paired_spikes = 0;
    for _ in 0..40 {
        net.step(Some(&none));
        sep.step(Some(&none));
        for r in [&net, &sep] {
            for l in 0..2 {
                assert_eq!(
                    r.last_spk_h[l][0], r.last_spk_h[l][1],
                    "cells 0 and 1 in sync"
                );
            }
        }
        paired_spikes += usize::from(net.last_spk_h[0][0] != 0);
    }
    assert!(paired_spikes > 0, "presynaptic pair never fired");
    for (i, ((n_ampa, n_gaba), (ampa, gaba))) in paired_states(&net)
        .into_iter()
        .zip(paired_states(&sep))
        .enumerate()
    {
        assert!(
            ampa > 0.0 && gaba > 0.0,
            "target {i}: AMPA {ampa} GABA {gaba}"
        );
        assert!(
            n_ampa + n_gaba <= 0.1 * ampa.min(gaba),
            "target {i}: net remainder {n_ampa} + {n_gaba} against {ampa} / {gaba}"
        );
    }
    assert_ne!(sep.v_h[0][2], net.v_h[0][2]);
}

/// The same at depth 0: under the net integration the paired synapses
/// almost cancel (the target stays within a fraction of a mV of a twin run
/// without them); under separate integration both act on the target.
#[test]
fn depth0_keeps_simultaneous_opposite_synapses_apart() {
    let none = [0i8; 2];
    let mut net = paired_runner(0, SynapticIntegration::Net);
    let mut net_alone = paired_runner(0, SynapticIntegration::Net);
    net_alone.w_hh_rec[0][(2, 0)] = 0.0;
    net_alone.w_hh_rec[0][(2, 1)] = 0.0;
    let mut sep = paired_runner(0, SynapticIntegration::Separate);
    let (mut dev_net, mut dev_sep) = (0.0f64, 0.0f64);
    for _ in 0..60 {
        net.step(Some(&none));
        net_alone.step(Some(&none));
        sep.step(Some(&none));
        dev_net = dev_net.max((net.v_h[0][2] - net_alone.v_h[0][2]).abs());
        dev_sep = dev_sep.max((sep.v_h[0][2] - net_alone.v_h[0][2]).abs());
    }
    assert!(
        dev_net < 0.5 && dev_sep > 4.0 * dev_net && dev_sep > 0.05,
        "net {dev_net} mV, separate {dev_sep} mV"
    );
}

/// Separate integration refuses the OpenCL core pipeline (no device
/// kernel) instead of running the net form on it.
#[cfg(feature = "opencl")]
#[test]
fn separate_integration_blocks_the_device_core() {
    let r = paired_runner(1, SynapticIntegration::Separate);
    assert_eq!(r.device_blocker(), Some("separate_synaptic_integration"));
    assert!(!r.aarnn_gpu_transition_supported());
    let r = paired_runner(1, SynapticIntegration::Net);
    assert_ne!(r.device_blocker(), Some("separate_synaptic_integration"));
}

/// The batch simulator has no separate channels: it refuses them with the
/// reason, without simulating.
#[test]
fn batch_simulator_refuses_separate_integration() {
    let mut cfg = NetworkConfig::default();
    cfg.aarnn_synaptic_integration = SynapticIntegration::Separate;
    let msg = run_batch(&cfg, NeuronModel::Aarnn).expect_err("refused");
    assert!(
        msg.contains("separate") && msg.contains("not implemented by the batch simulator"),
        "{msg}"
    );
    // another model does not use the AARNN channels
    assert!(run_batch(&cfg, NeuronModel::Lif).is_ok());
}

/// One batch run of `cfg` as a `model` network.
fn run_batch(cfg: &NetworkConfig, model: NeuronModel) -> Result<crate::sim::SimOut, String> {
    use rand::SeedableRng;
    let built = crate::network::build_network(cfg, &mut rand::rngs::StdRng::seed_from_u64(1));
    let spikes = Array2::<i8>::zeros((2, cfg.num_sensory_neurons));
    let learning = match model {
        NeuronModel::Aarnn => Learning::Aarnn,
        _ => Learning::Stdp,
    };
    crate::sim::run_snn(
        2.0,
        &LIFParams::default(),
        &STDPParams::default(),
        cfg,
        built,
        &spikes,
        model,
        learning,
    )
}

/// The mode survives a snapshot round trip and defaults to `net` for a
/// snapshot written before it existed.
#[test]
fn integration_mode_round_trips_and_defaults_to_net() {
    let r = paired_runner(1, SynapticIntegration::Separate);
    let json = r.export_network_json().unwrap();
    assert!(json.contains("\"aarnn_synaptic_integration\": \"separate\""));
    let mut back = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    back.import_network_json(&json).unwrap();
    assert_eq!(
        back.net.aarnn_synaptic_integration,
        SynapticIntegration::Separate
    );
    let old = json.replace("\"aarnn_synaptic_integration\": \"separate\",", "");
    back.import_network_json(&old).unwrap();
    assert_eq!(
        back.net.aarnn_synaptic_integration,
        SynapticIntegration::Net
    );
}

/// Per-type biology a build cannot honour is reported, never silently
/// dropped: without `growth3d` a network whose neuron types differ from the
/// default `aarnn_bio` is named; with it nothing is reported.
#[test]
fn per_type_biology_without_growth3d_is_reported() {
    let mut net = NetworkConfig::default();
    net.neuron_types = vec![crate::config::NeuronTypeConfig {
        name: "fast_spiking_interneuron".to_string(),
        bio_params: crate::config::AarnnBioParams {
            inhibitory_reversal_mv: Some(-75.0),
            ..net.aarnn_bio.clone()
        },
    }];
    let report = per_type_biology_ignored(&net);
    if cfg!(feature = "growth3d") {
        assert_eq!(report, None);
    } else {
        let msg = report.expect("per-type biology reported");
        assert!(msg.contains("fast_spiking_interneuron") && msg.contains("growth3d"));
    }
    // identical per-type biology loses nothing
    net.neuron_types[0].bio_params = net.aarnn_bio.clone();
    assert_eq!(per_type_biology_ignored(&net), None);
}

/// A reversal that cannot carry a weight's current at the cell type's
/// intrinsic rest refuses the network instead of being moved; the cell's
/// tonic current plays no part (it changes the potential, not the
/// synapse).
#[test]
fn reversals_without_driving_force_at_rest_are_refused() {
    let mut net = NetworkConfig::default();
    net.aarnn_bio.izh_preset = "RS".into();
    // the net integration's default (current-based) inhibition: nothing to check
    assert_eq!(synaptic_reversal_refusal(&net), None);
    // RS rests at -70 mV: -75 mV leaves 5 mV, -69.5 mV is above rest
    net.aarnn_bio.inhibitory_reversal_mv = Some(-75.0);
    for tonic in [0.0, -20.0, -116.0, 3.0] {
        net.aarnn_bio.tonic_current = tonic;
        assert_eq!(synaptic_reversal_refusal(&net), None, "tonic {tonic}");
    }
    net.aarnn_bio.inhibitory_reversal_mv = Some(-69.5);
    let msg = synaptic_reversal_refusal(&net).expect("refused");
    assert!(msg.contains("inhibitory reversal -69.5") && msg.contains("never moved"));
    net.aarnn_bio.inhibitory_reversal_mv = Some(f64::NAN);
    assert!(synaptic_reversal_refusal(&net).is_some());
    // the pacemaker P is referred to -50 mV
    net.aarnn_bio.izh_preset = "P".into();
    net.aarnn_bio.inhibitory_reversal_mv = Some(-55.0);
    assert_eq!(synaptic_reversal_refusal(&net), None);
    net.aarnn_bio.izh_preset = "RS".into();
    net.aarnn_bio.inhibitory_reversal_mv = None;
    // separate channels check both reversals, defaults included
    net.aarnn_synaptic_integration = SynapticIntegration::Separate;
    assert_eq!(synaptic_reversal_refusal(&net), None);
    net.aarnn_bio.excitatory_reversal_mv = Some(-71.0);
    let msg = synaptic_reversal_refusal(&net).expect("refused");
    assert!(msg.contains("excitatory reversal -71"), "{msg}");
    net.aarnn_bio.excitatory_reversal_mv = None;
    // and a graded cell's against its graded rest
    net.aarnn_bio.graded_enabled = true;
    assert_eq!(synaptic_reversal_refusal(&net), None);
    net.aarnn_bio.graded_e_inh_mv = net.aarnn_bio.graded_v_rest_mv + 0.5;
    let msg = synaptic_reversal_refusal(&net).expect("refused");
    assert!(msg.contains("graded_e_inh_mv"), "{msg}");
    // the net integration's graded input is its own model: unchecked
    net.aarnn_synaptic_integration = SynapticIntegration::Net;
    assert_eq!(synaptic_reversal_refusal(&net), None);
}

/// A cell type's own reversal is checked against its own preset (in a
/// build that honours per-type biology).
#[cfg(feature = "growth3d")]
#[test]
fn a_typed_reversal_is_checked_against_its_own_rest() {
    let mut net = NetworkConfig::default();
    net.aarnn_synaptic_integration = SynapticIntegration::Separate;
    net.neuron_types = vec![crate::config::NeuronTypeConfig {
        name: "Inhibited".to_string(),
        bio_params: crate::config::AarnnBioParams {
            izh_preset: "RZ".into(),
            tonic_current: -20.0,
            // RZ rests at -62.5 mV
            inhibitory_reversal_mv: Some(-62.0),
            ..net.aarnn_bio.clone()
        },
    }];
    let msg = synaptic_reversal_refusal(&net).expect("refused");
    assert!(msg.contains("`Inhibited`") && msg.contains("RZ"), "{msg}");
    net.neuron_types[0].bio_params.inhibitory_reversal_mv = Some(-75.0);
    assert_eq!(synaptic_reversal_refusal(&net), None);
}

/// Every way in refuses such a network: a new runner (`Runner::new`
/// panics with the reason, `Runner::try_new` returns it), a JSON
/// configuration, a snapshot and a live configuration change (which keeps
/// the running one).
#[test]
fn every_entry_point_refuses_reversals_without_driving_force() {
    let bad = rs_with_reversal_above_rest();
    let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            bad.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        )
    }));
    assert!(built.is_err(), "Runner::new accepted the configuration");
    let refused = Runner::try_new(
        LIFParams::default(),
        STDPParams::default(),
        bad.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
    .err()
    .expect("Runner::try_new accepted the configuration");
    assert!(refused.to_string().contains("refused"), "{refused}");
    let mut r = paired_runner(1, SynapticIntegration::Net);
    let json = serde_json::to_string(&bad).unwrap();
    assert!(r.import_config_json(&json).is_err());
    assert_eq!(r.net.aarnn_bio.inhibitory_reversal_mv, None);
    let mut snap = r.snapshot();
    snap.net = bad.clone();
    assert!(r.import_snapshot(snap).is_err());
    assert_eq!(r.net.aarnn_bio.inhibitory_reversal_mv, None);
    assert!(
        !r.apply_config(bad),
        "apply_config accepted the configuration"
    );
    assert_eq!(r.net.aarnn_bio.inhibitory_reversal_mv, None);
}

/// An RS network (rest -70 mV) with an inhibitory reversal of -60 mV,
/// above its rest: the AARNN model refuses it.
fn rs_with_reversal_above_rest() -> NetworkConfig {
    let mut net = NetworkConfig::default();
    net.aarnn_bio.izh_preset = "RS".into();
    net.aarnn_bio.inhibitory_reversal_mv = Some(-60.0);
    net
}

/// The one rule for every way in: the reversals are refused where they are
/// used, by the AARNN model. A LIF runner does not use them, so it builds
/// such a network (reporting them), restores its own snapshot and takes the
/// configuration again; switching that runner to AARNN is refused and
/// leaves it as it was, and an AARNN runner refuses the snapshot.
#[test]
fn a_lif_runner_restores_a_network_only_aarnn_refuses() {
    let bad = rs_with_reversal_above_rest();
    let lif = |net: NetworkConfig| {
        Runner::try_new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Lif,
            Learning::Stdp,
        )
    };
    let mut r = lif(bad.clone()).expect("a LIF runner builds it");
    let snapshot = r.export_network_json().expect("snapshot");
    let mut restored = lif(NetworkConfig::default()).expect("LIF runner");
    restored
        .import_network_json(&snapshot)
        .expect("a LIF runner restores its own snapshot");
    assert_eq!(restored.net.aarnn_bio.inhibitory_reversal_mv, Some(-60.0));
    restored
        .import_config_json(&serde_json::to_string(&bad).unwrap())
        .expect("and its configuration");
    assert!(r.apply_config(bad.clone()), "and applies it");
    assert_eq!(r.net.aarnn_bio.inhibitory_reversal_mv, Some(-60.0));
    assert!(!r.set_model(NeuronModel::Aarnn), "AARNN uses the reversal");
    assert!(matches!(r.neuron_model, NeuronModel::Lif));
    let mut aarnn = paired_runner(1, SynapticIntegration::Net);
    assert!(aarnn.import_network_json(&snapshot).is_err());
    assert_eq!(aarnn.net.aarnn_bio.inhibitory_reversal_mv, None);
}

/// A reason is logged once per process, however often a runner is built
/// for the same network (warm-copy refreshes rebuild one every few
/// seconds).
#[test]
fn each_report_is_logged_once() {
    let msg = format!("report-{}", fastrand::u64(..));
    assert!(first_report(&msg));
    assert!(!first_report(&msg));
    assert!(first_report(&format!("{msg}-other")));
}

/// The net integration's conductance-based inhibition acts on synaptic
/// inhibition only. With `inhibitory_reversal_mv = -75` a tonic current of
/// -116 mV/ms holds every cell exactly where it holds it without the
/// reversal (a current, far below -75 mV), not shunted to -75 mV; and a
/// strong inhibitory synapse onto a tonically driven cell, which as a
/// current drives it far below the reversal, holds it near -75 mV (the
/// recovery variable's after-hyperpolarisation can still take it a little
/// lower, as a K+ current below E_Cl does).
#[test]
fn net_reversal_shunts_only_synaptic_inhibition() {
    let none = [0i8; 2];
    let run = |rev: Option<f64>, tonic: f64, w_inh: f64| {
        let mut r = paired_runner(1, SynapticIntegration::Net);
        r.net.aarnn_bio.inhibitory_reversal_mv = rev;
        r.net.aarnn_bio.tonic_current = tonic;
        #[cfg(feature = "growth3d")]
        r.sync_bio_from_topo();
        r.w_hh_rec[0][(2, 0)] = 0.0;
        r.w_hh_rec[0][(2, 1)] = w_inh;
        let mut v_min = f64::MAX;
        for _ in 0..400 {
            r.step(Some(&none));
            v_min = v_min.min(r.v_h[0][2]);
        }
        (
            r.v_h.iter().flat_map(|l| l.to_vec()).collect::<Vec<_>>(),
            v_min,
        )
    };
    let (legacy, _) = run(None, -116.0, 0.0);
    let (with_reversal, _) = run(Some(-75.0), -116.0, 0.0);
    assert_eq!(legacy, with_reversal, "a tonic current is not shunted");
    assert!(
        with_reversal.iter().all(|v| *v < -90.0),
        "{with_reversal:?}"
    );
    let (_, current_min) = run(None, 20.0, -60.0);
    let (_, shunted_min) = run(Some(-75.0), 20.0, -60.0);
    eprintln!("current-based min {current_min:.2} mV, conductance-based min {shunted_min:.2} mV");
    assert!(
        current_min < -85.0,
        "current-based inhibition: {current_min}"
    );
    assert!(shunted_min > -78.0, "conductance-based: {shunted_min}");
}

/// Nor does it have conductance-based inhibition: a reversal refuses too.
/// A cell type's own reversal counts only where the build honours per-type
/// biology (`growth3d`), as for the runner.
#[test]
fn batch_simulator_refuses_inhibitory_reversals() {
    let mut cfg = NetworkConfig::default();
    cfg.aarnn_bio.inhibitory_reversal_mv = Some(-75.0);
    let msg = run_batch(&cfg, NeuronModel::Aarnn).expect_err("refused");
    assert!(
        msg.contains("inhibitory_reversal_mv (conductance-based inhibition) is not implemented"),
        "{msg}"
    );
    cfg.aarnn_bio.inhibitory_reversal_mv = None;
    cfg.neuron_types = vec![crate::config::NeuronTypeConfig {
        name: "Inhibited".to_string(),
        bio_params: crate::config::AarnnBioParams {
            inhibitory_reversal_mv: Some(-75.0),
            ..cfg.aarnn_bio.clone()
        },
    }];
    assert_eq!(
        crate::sim::batch_simulator_refusal(&cfg, NeuronModel::Aarnn).is_some(),
        cfg!(feature = "growth3d")
    );
}

/// Separate channels and synaptic reversals are AARNN features: another
/// neuron model asked for them is reported (it runs the net form), the
/// AARNN model is not.
#[test]
fn other_neuron_models_report_unsupported_synaptic_integration() {
    let mut net = NetworkConfig::default();
    let izh = NeuronModel::Izh(crate::config::IzhikevichParams::from_preset("RS", 1.0));
    for model in [NeuronModel::Lif, izh, NeuronModel::Aarnn] {
        assert_eq!(synaptic_integration_unsupported(&net, model), None);
    }
    net.aarnn_synaptic_integration = SynapticIntegration::Separate;
    let msg = synaptic_integration_unsupported(&net, NeuronModel::Lif).expect("reported");
    assert!(
        msg.contains("separate") && msg.contains("net, current-based"),
        "{msg}"
    );
    assert!(synaptic_integration_unsupported(&net, izh).is_some());
    assert_eq!(
        synaptic_integration_unsupported(&net, NeuronModel::Aarnn),
        None
    );
    net.aarnn_synaptic_integration = SynapticIntegration::Net;
    let mut p = crate::config::IzhikevichParams::from_preset("RS", 1.0);
    p.inh_reversal_mv = Some(-75.0);
    let msg = synaptic_integration_unsupported(&net, NeuronModel::Izh(p)).expect("reported");
    assert!(msg.contains("reversal"), "{msg}");
}

/// A separately integrating network of two hidden layers of `cells` cells
/// at `depth` (`graded`: with graded cells), as snapshot JSON. A third of
/// the recurrent and readout synapses are made inhibitory, so both signs
/// meet on most cells.
fn separate_network(depth: usize, cells: usize, graded: bool) -> String {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = 2;
    net.max_layers = 2;
    net.num_hidden_per_layer_initial = cells;
    net.p_hidden = 0.3;
    net.use_morphology = false;
    net.morpho_growth_enabled = false;
    net.growth_enabled = false;
    net.aarnn_plasticity_enabled = false;
    net.aarnn_layer_depth = depth;
    net.aarnn_synaptic_integration = SynapticIntegration::Separate;
    net.aarnn_bio.graded_enabled = graded;
    // keep the signs set below (no Dale pass, no row scaling)
    net.aarnn_dale_strictness = 0.0;
    net.aarnn_synaptic_scaling_strength = 0.0;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.rng = fastrand::Rng::with_seed(0x5eed);
    for m in r.w_hh_rec.iter_mut().chain(std::iter::once(&mut r.w_out)) {
        for (k, w) in m.iter_mut().enumerate() {
            if k % 3 == 0 {
                *w = -w.abs();
            }
        }
    }
    serde_json::to_string(&r.snapshot()).expect("snapshot")
}

/// A runner restored from `json` with its weights stored as `storage`.
fn storage_twin(json: &str, storage: crate::config::WeightStorage) -> Runner {
    let mut v: serde_json::Value = serde_json::from_str(json).expect("snapshot json");
    v["net"]["weight_storage"] = serde_json::to_value(storage).expect("storage");
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.import_network_json(&v.to_string()).expect("import twin");
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    r.set_morpho_async(false);
    r
}

/// Sparse weight storage keeps the two signs apart as dense storage does:
/// a sparse twin of a separately integrating network steps bit for bit
/// like the dense one (spikes, membranes, both receptor states), at depths
/// 0 and 1, on the serial branches and on the parallel ones (forced), and
/// with graded cells, whose split drive matches too.
#[test]
fn sparse_storage_integrates_separately_like_dense() {
    use crate::config::WeightStorage;
    /// Forces the parallel branches on this thread while alive.
    struct Forced(Option<SimParallelStatus>);
    impl Forced {
        fn parallel() -> Self {
            let status = SimParallelStatus {
                enabled: true,
                worker_budget: 2,
                max_workers: 2,
                ramp_ratio: 1.0,
                health_ratio: 1.0,
                light_neuron_threshold: 1,
                heavy_neuron_threshold: 1,
                matrix_ops_threshold: usize::MAX,
            };
            Self(FORCED_SIM_PARALLEL.with(|f| f.replace(Some(status))))
        }
    }
    impl Drop for Forced {
        fn drop(&mut self) {
            FORCED_SIM_PARALLEL.with(|f| f.set(self.0));
        }
    }
    let bits = |xs: &[Array1<f64>]| -> Vec<Vec<u64>> {
        xs.iter()
            .map(|v| v.iter().map(|x| x.to_bits()).collect())
            .collect()
    };
    let split_bits = |d: Option<(Array1<f64>, Array1<f64>)>| {
        d.map(|(e, i)| {
            let e: Vec<u64> = e.iter().map(|x| x.to_bits()).collect();
            let i: Vec<u64> = i.iter().map(|x| x.to_bits()).collect();
            (e, i)
        })
    };
    for (depth, parallel, graded) in [
        (0, false, false),
        (1, false, false),
        (0, true, false),
        (1, true, false),
        (1, false, true),
    ] {
        let json = separate_network(depth, 24, graded);
        let mut d = storage_twin(&json, WeightStorage::Dense);
        let mut s = storage_twin(&json, WeightStorage::Sparse);
        assert!(!d.any_sparse_weights());
        assert!(
            s.any_sparse_weights() && s.sparse_out.is_some(),
            "the sparse twin stores its recurrence and readout sparse"
        );
        let case = format!("depth {depth}, parallel {parallel}, graded {graded}");
        let forced = parallel.then(Forced::parallel);
        PARALLEL_ACCUMULATION_ENTRIES.with(std::cell::Cell::take);
        let mut gaba = 0.0f64;
        for step in 0..40 {
            let x: Vec<i8> = (0..6)
                .map(|i| i8::from((step * 7 + i * 3) % 5 < 2))
                .collect();
            if graded {
                for l in 0..2 {
                    assert_eq!(
                        split_bits(d.graded_drive_hidden_ei(l, true)),
                        split_bits(s.graded_drive_hidden_ei(l, true)),
                        "{case}: graded drive of layer {l} at step {step}"
                    );
                }
                assert_eq!(
                    split_bits(d.graded_drive_output_ei(1, true)),
                    split_bits(s.graded_drive_output_ei(1, true)),
                    "{case}: graded readout drive at step {step}"
                );
            }
            d.step(Some(&x));
            s.step(Some(&x));
            assert_eq!(d.last_spk_h, s.last_spk_h, "{case}: spikes at step {step}");
            assert_eq!(d.last_spk_o, s.last_spk_o, "{case}: readout at {step}");
            assert_eq!(bits(&d.v_h), bits(&s.v_h), "{case}: membranes at {step}");
            assert_eq!(
                bits(&d.syn_ampa_h),
                bits(&s.syn_ampa_h),
                "{case}: AMPA at step {step}"
            );
            assert_eq!(
                bits(&d.syn_gaba_h),
                bits(&s.syn_gaba_h),
                "{case}: GABA at step {step}"
            );
            assert_eq!(
                d.syn_gaba_o.mapv(f64::to_bits),
                s.syn_gaba_o.mapv(f64::to_bits),
                "{case}: readout GABA at step {step}"
            );
            gaba = s
                .syn_gaba_h
                .iter()
                .flat_map(|v| v.iter().copied())
                .fold(gaba, f64::max);
        }
        if parallel && cfg!(feature = "parallel") {
            let entries = PARALLEL_ACCUMULATION_ENTRIES.with(std::cell::Cell::take);
            assert!(
                entries.layer0 > 0 && entries.hidden > 0 && entries.readout > 0,
                "{case}: the parallel branches did not run: {entries:?}"
            );
        }
        drop(forced);
        assert!(
            gaba > 0.0,
            "{case}: no inhibitory receptor state was driven"
        );
    }
}
