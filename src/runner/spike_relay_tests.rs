// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! One-to-one spike relays and inhibition of release. Fixed-topology unit
//! checks: growth is off, so cell counts and spike counts are exact.

use super::*;
use crate::config::SynapticIntegration;

/// Relay weight of the imported fly connectomes (`transduction_weight`,
/// `nmj_weight`).
const RELAY_WEIGHT: f64 = 20.0;
/// The largest reduction of an afferent's EPSP by presynaptic inhibition
/// (Burrows & Matheson 1994, doi:10.1523/JNEUROSCI.14-01-00272.1994).
const MAX: f64 = 0.5;

/// Which switches a test network sets.
#[derive(Clone, Copy, Default)]
struct Switches {
    /// The motor neuron's output unit is a relay.
    motor: bool,
    /// The afferent's cell is a relay of its channel.
    afferent: bool,
    /// The afferent's inhibitory input acts on its release.
    presynaptic: Option<f64>,
}

/// The two one-to-one links of an imported fly network in five cells.
/// Hidden: 0 the afferent of channel 0; 1 the motor neuron, driven by
/// channel 1; 2 a target of the afferent; 3 an inhibitory cell driven by
/// channel 2, onto the afferent; 4 an afferent shared by channels 0 and 3
/// at half weight each. Output 0 is the motor neuron's effector unit. Cells
/// 1 and 3 are always relays of their channel, so a test sets their spike
/// times.
fn relay_runner(sw: Switches) -> Runner {
    let mut net = NetworkConfig::default();
    net.clumping_design = crate::config::ClumpingDesign::None;
    net.brain_regions = Vec::new();
    net.neuron_types.clear();
    net.num_sensory_neurons = 4;
    net.num_hidden_layers = 1;
    net.num_hidden_per_layer_initial = 5;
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
    net.aarnn_gap_junction_strength = 0.0;
    net.aarnn_rate_homeostasis_gain = 0.0;
    net.sensory_target_layer = Some(0);
    net.output_source_layer = Some(0);
    net.aarnn_synaptic_integration = SynapticIntegration::Separate;
    net.aarnn_dale_strictness = 0.0;
    net.aarnn_synaptic_scaling_strength = 0.0;
    net.aarnn_bio.dendritic_active_enabled = false;
    let base = net.aarnn_bio.clone();
    assert!(base.stp_enabled && base.stp_u == 0.2 && base.adaptive_threshold_enabled);
    let mut named = |name: &str, relay: bool, presynaptic: Option<f64>| {
        let mut bio = base.clone();
        bio.spike_relay = relay;
        bio.presynaptic_inhibition_max = presynaptic;
        net.neuron_types.push(crate::config::NeuronTypeConfig {
            name: name.to_string(),
            bio_params: bio.clone(),
        });
        bio
    };
    let source = named("Source", true, None);
    let afferent = named("Sensory", sw.afferent, sw.presynaptic);
    let effector = named("Effector", sw.motor, None);
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.net.aarnn_plasticity_enabled = false;
    assert_eq!((r.v_h[0].len(), r.v_o.len()), (5, 1));
    r.bio_h[0] = vec![afferent.clone(), source.clone(), base, source, afferent];
    r.bio_o[0] = effector;
    r.w_in.fill(0.0);
    r.w_hh_rec[0].fill(0.0);
    r.w_out.fill(0.0);
    r.w_in[(0, 0)] = RELAY_WEIGHT;
    r.w_in[(1, 1)] = RELAY_WEIGHT;
    r.w_in[(3, 2)] = RELAY_WEIGHT;
    r.w_in[(4, 0)] = 0.5 * RELAY_WEIGHT;
    r.w_in[(4, 3)] = 0.5 * RELAY_WEIGHT;
    r.w_hh_rec[0][(2, 0)] = 4.0;
    r.w_hh_rec[0][(0, 3)] = -30.0;
    r.w_out[(0, 1)] = RELAY_WEIGHT;
    r
}

/// Spikes of a run in which channel `i` fires every `period[i]` steps
/// (0: never).
#[derive(Default, Debug, PartialEq)]
struct Counts {
    channels: [usize; 4],
    hidden: [usize; 5],
    output: usize,
}

fn drive(r: &mut Runner, period: [usize; 4], steps: usize) -> Counts {
    let mut n = Counts::default();
    for t in 0..steps {
        let input: [i8; 4] = std::array::from_fn(|i| {
            i8::from(period[i] > 0 && t % period[i] == (3 + i) % period[i])
        });
        let out = r.step(Some(&input));
        for i in 0..4 {
            n.channels[i] += usize::from(input[i] != 0);
        }
        for j in 0..5 {
            n.hidden[j] += usize::from(out.spk_h[0][j] != 0);
        }
        n.output += usize::from(out.spk_o[0] != 0);
    }
    n
}

/// Spike periods (ms) of 1, 5, 20, 50, 100, 200 and 250 Hz.
const PERIODS: [usize; 7] = [1000, 200, 50, 20, 10, 5, 4];

/// Every motor neuron spike reaches the effector unit from 1 to 250 Hz;
/// without the switch the depressing synapse and the unit's own adaptation
/// lose most of them.
#[test]
fn a_motor_relay_passes_every_spike_from_1_to_250_hz() {
    for period in PERIODS {
        let mut r = relay_runner(Switches {
            motor: true,
            ..Default::default()
        });
        let n = drive(&mut r, [0, period, 0, 0], 4000);
        assert_eq!(n.hidden[1], 4000 / period, "{period} ms");
        assert_eq!(n.output, n.hidden[1], "{period} ms");
        assert!(r.relay_phase_o.is_empty());
    }
    let mut off = relay_runner(Switches::default());
    let n = drive(&mut off, [0, 10, 0, 0], 4000);
    assert_eq!(n.hidden[1], 400);
    assert!(
        n.output * 2 < n.hidden[1],
        "the link without the switch passes {} of 400 spikes at 100 Hz",
        n.output
    );
}

/// Every spike of an afferent's channel is a spike of its cell from 1 to
/// 250 Hz, also under strong inhibition; without the switch adaptation and
/// inhibition take spikes away.
#[test]
fn an_afferent_relay_passes_every_spike_from_1_to_250_hz_under_inhibition() {
    for inhibition in [0, 5] {
        for period in PERIODS {
            let mut r = relay_runner(Switches {
                afferent: true,
                ..Default::default()
            });
            let n = drive(&mut r, [period, 0, inhibition, 0], 4000);
            assert_eq!(n.channels[0], 4000 / period);
            assert_eq!(n.hidden[0], n.channels[0], "{period} ms, {inhibition}");
        }
    }
    let mut off = relay_runner(Switches::default());
    let free = drive(&mut off, [4, 0, 0, 0], 4000).hidden[0];
    let mut off = relay_runner(Switches::default());
    let inhibited = drive(&mut off, [4, 0, 5, 0], 4000).hidden[0];
    assert!(free * 2 < 1000, "{free} of 1000 spikes at 250 Hz");
    assert!(
        inhibited < free,
        "{inhibited} under inhibition, {free} without"
    );
}

/// An afferent whose receptor is not resolved between two channels fires at
/// the mean of their rates, never above either; its accumulator survives a
/// snapshot, so a restored run goes on as the original.
#[test]
fn a_relay_of_two_channels_fires_at_their_mean_rate() {
    let on = Switches {
        afferent: true,
        ..Default::default()
    };
    // both at 50 Hz, never in the same step
    let mut r = relay_runner(on);
    assert_eq!(drive(&mut r, [20, 0, 0, 20], 4000).hidden[4], 200);
    // 100 and 20 Hz: mean 60
    let mut r = relay_runner(on);
    assert_eq!(drive(&mut r, [10, 0, 0, 50], 4000).hidden[4], 240);
    // one channel alone counts for its half
    let mut r = relay_runner(on);
    let n = drive(&mut r, [100, 0, 0, 0], 300);
    assert_eq!((n.channels[0], n.hidden[4]), (3, 1));
    assert_eq!(r.relay_phase_h, vec![(4, 0.5)]);
    let state = r.snapshot_runtime_state();
    assert_eq!(state.relay_phase_h, r.relay_phase_h);
    let json = serde_json::to_string(&state).unwrap();
    assert!(json.contains("relay_phase_h") && !json.contains("relay_phase_o"));
    // removing an earlier cell moves the accumulator with its cell
    r.relay_phase_remove_cell(0, 2);
    assert_eq!(r.relay_phase_h, vec![(3, 0.5)]);
    r.relay_phase_remove_cell(0, 3);
    assert!(r.relay_phase_h.is_empty());
}

/// A newborn synapse beside a one-to-one link takes none of its spikes. A
/// second motor neuron at half the weight adds half its spikes.
#[test]
fn a_grown_synapse_beside_the_link_takes_no_spike() {
    let on = Switches {
        motor: true,
        afferent: true,
        ..Default::default()
    };
    for period in PERIODS {
        let mut r = relay_runner(on);
        r.w_in[(0, 3)] = 5.0e-4;
        r.w_out[(0, 2)] = 5.0e-4;
        let n = drive(&mut r, [period, period, 0, 0], 4000);
        assert_eq!(n.hidden[0], 4000 / period, "{period} ms");
        assert_eq!(n.output, 4000 / period, "{period} ms");
    }
    let mut r = relay_runner(on);
    r.w_out[(0, 3)] = 0.5 * RELAY_WEIGHT;
    let n = drive(&mut r, [0, 20, 40, 0], 4000);
    assert_eq!((n.hidden[1], n.hidden[3]), (200, 100));
    assert_eq!(n.output, 250);
}

/// Inhibition of an afferent's terminals lowers the release of its spikes,
/// between `1 - max` and 1, and takes no spike away.
#[test]
fn presynaptic_inhibition_lowers_release_and_blocks_no_spike() {
    let on = |m| Switches {
        presynaptic: Some(m),
        ..Default::default()
    };
    // 10 Hz: the cell follows its channel without inhibition.
    let mut control = relay_runner(on(MAX));
    let free = drive(&mut control, [100, 0, 0, 0], 4000);
    assert_eq!(control.presynaptic_release_factor(0, 0), 1.0);
    for max in [0.12, MAX] {
        let mut r = relay_runner(on(max));
        let n = drive(&mut r, [100, 0, 5, 0], 4000);
        assert_eq!(n.hidden[0], free.hidden[0], "no spike is lost");
        let f = r.presynaptic_release_factor(0, 0);
        assert!(f > 1.0 - max && f < 1.0 - 0.25 * max, "factor {f} at {max}");
        // The target gets less from the same spikes, and not because the
        // terminals ran down: the vesicle pool is the control's (to a few per
        // cent: the inhibitory cell's own spikes move the network's
        // neuromodulators, which act on release).
        let pool = r.stp_x_h[0][0] / control.stp_x_h[0][0];
        assert!((pool - 1.0).abs() < 0.05, "pool {pool} at {max}");
        let got = r.syn_nmda_h[0][2] / control.syn_nmda_h[0][2];
        assert!(
            got > 0.95 * (1.0 - max) && got < 1.0 - 0.2 * max,
            "drive {got} at {max}, factor {f}"
        );
        // a cell of another type is not touched
        assert_eq!(r.presynaptic_release_factor(0, 2), 1.0);
    }
    // Half of `max` where inhibition equals the resting conductance: RS 0.8,
    // at 5 mV of driving force (-70 against -75 mV) a state of 4.
    let mut r = relay_runner(on(MAX));
    r.syn_gaba_h[0][0] = 4.0;
    assert!((r.presynaptic_release_factor(0, 0) - 0.75).abs() < 1e-12);
    // Without the switch the same inhibition takes spikes.
    let mut off = relay_runner(Switches::default());
    let n = drive(&mut off, [100, 0, 5, 0], 4000);
    assert!(n.hidden[0] < free.hidden[0], "{n:?}");
}

/// A network without the switches runs bit for bit as before: a relay type
/// that no cell has changes no state, no key is written, and only the
/// flagged cells differ in a network that sets one.
#[test]
fn networks_without_the_switches_are_bit_identical() {
    let bits = |r: &Runner| {
        let mut v: Vec<u64> = Vec::new();
        for a in r.v_h.iter().chain(&r.syn_ampa_h).chain(&r.syn_gaba_h) {
            v.extend(a.iter().map(|x| x.to_bits()));
        }
        for a in r.stp_u_h.iter().chain(&r.stp_x_h).chain(&r.thr_offset_h) {
            v.extend(a.iter().map(|x| x.to_bits()));
        }
        v.extend(r.v_o.iter().map(|x| x.to_bits()));
        v
    };
    // Cells 1 and 3 integrate their channels here: no cell is flagged.
    let plain = |keep_types: bool| {
        let mut r = relay_runner(Switches::default());
        let base = r.bio_h[0][2].clone();
        r.bio_h[0] = vec![base; 5];
        if !keep_types {
            r.net.neuron_types.clear();
        }
        r
    };
    let (mut with, mut without) = (plain(true), plain(false));
    assert!(with.spike_relay_configured() && !without.spike_relay_configured());
    for _ in 0..10 {
        let period = [7, 11, 13, 17];
        assert_eq!(
            drive(&mut with, period, 100),
            drive(&mut without, period, 100)
        );
        assert_eq!(bits(&with), bits(&without));
    }
    assert_eq!(
        without.presynaptic_release_factor(0, 0).to_bits(),
        1.0f64.to_bits()
    );
    let json = serde_json::to_string(&NetworkConfig::default()).unwrap();
    assert!(!json.contains("spike_relay") && !json.contains("presynaptic_inhibition_max"));
    // The motor relay reaches the hidden cells by one way only: the output
    // units' rate drives the network's dopamine (motor activity, vigour).
    // Without that drive it changes the effector unit alone.
    let run = |motor: bool, vigour: bool| {
        let mut r = relay_runner(Switches {
            motor,
            ..Default::default()
        });
        assert!(r.net.aarnn_neuromod_activity_dopamine_gain > 0.0);
        if !vigour {
            r.net.aarnn_neuromod_activity_dopamine_gain = 0.0;
        }
        let n = drive(&mut r, [7, 11, 13, 17], 1000);
        let mut hidden = bits(&r);
        hidden.truncate(hidden.len() - r.v_o.len());
        (n, hidden, r.neuromod_dopamine)
    };
    let ((a, on, _), (b, off, _)) = (run(true, false), run(false, false));
    assert_ne!(a.output, b.output);
    assert_eq!((a.hidden, on), (b.hidden, off));
    assert!(run(true, true).2 > run(false, true).2);
}

/// The keys survive a round trip through JSON, are counted for the import
/// log, and are refused where they cannot run.
#[test]
fn relay_keys_round_trip_and_are_refused_where_they_cannot_run() {
    let all = Switches {
        motor: true,
        afferent: true,
        presynaptic: Some(MAX),
    };
    let r = relay_runner(all);
    assert!(r.spike_relay_refusal().is_none());
    assert!(r.presynaptic_inhibition_refusal().is_none());
    // two afferents and two sources; one effector; two afferents
    assert_eq!(r.spike_relay_counts(), (4, 1, 2));
    let json = serde_json::to_string(&r.bio_h[0][0]).unwrap();
    assert!(json.contains("\"spike_relay\":true"));
    assert!(json.contains("\"presynaptic_inhibition_max\":0.5"));
    let back: AarnnBioParams = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r.bio_h[0][0]);

    let refused = |change: fn(&mut Runner), says: &str| {
        let mut r = relay_runner(all);
        change(&mut r);
        let msg = r
            .spike_relay_refusal()
            .or_else(|| r.presynaptic_inhibition_refusal())
            .unwrap_or_default();
        assert!(msg.contains(says), "`{msg}` does not say `{says}`");
    };
    refused(|r| r.net.use_aarnn_delays = true, "axonal delays");
    refused(|r| r.net.use_morphology = true, "axonal delays");
    refused(|r| r.w_in[(0, 0)] = -1.0, "channel 0 inhibits");
    refused(|r| r.w_out[(0, 1)] = -1.0, "hidden cell 1 inhibits");
    refused(|r| r.bio_h[0][0].graded_enabled = true, "graded");
    refused(
        |r| r.net.neuron_types[1].bio_params.presynaptic_inhibition_max = Some(1.0),
        "not in [0, 1)",
    );
    refused(
        |r| r.net.aarnn_synaptic_integration = SynapticIntegration::Net,
        "separate inhibitory channel",
    );
    refused(
        |r| r.net.aarnn_bio.stp_enabled = false,
        "short-term plasticity",
    );
    refused(
        |r| r.bio_o[0].presynaptic_inhibition_max = Some(MAX),
        "output cell 0",
    );
    // the batch simulator runs neither
    let msg = crate::sim::batch_simulator_refusal(&r.net, NeuronModel::Aarnn).unwrap();
    assert!(msg.contains("spike_relay") && msg.contains("presynaptic_inhibition_max"));
}
