// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Default-identity regression for the synaptic integration: the default
//! (`net`) integration must stay bit-identical to the runtime before the
//! separate excitatory / inhibitory channels existed.
//!
//! This file uses only API that exists on `origin/main` at 5b2a5e41 (where
//! the test-only `morphology::with_private_evolve_state` is a no-op: the
//! morphology evolve state is the network's own), so the same scenarios ran
//! there to record the pinned hashes (see [`main_hashes`]).
//!
//! The hashes depend on whether the build has `superdense_executor` (part
//! of `--all-features`, which CI and the container images build), so each
//! build compares against main's hashes from a build with the same choice
//! (see [`MAIN_HASHES`]). The feature changes what a direct `Runner::step`
//! does with the global ambient and resonance drives
//! (`run_legacy_biological_kernel`, the `ambient` and `resonance_gain`
//! blocks): with it the configured `aarnn_ambient_energy_level` reaches the
//! membrane as an `AmbientDrive` field event, which a direct step admits
//! itself (`admit_configured_ambient`), and both drives are deterministic
//! instead of stochastic kicks, so the random stream differs as well.
//!
//! The growth-heavy scenarios restore a JSON snapshot, so the hashes also
//! assume that JSON floats parse exactly, which every build does since
//! serde_json's `float_roundtrip` is on for the main crate (#181); the
//! test checks it ([`json_floats_round_trip`]) rather than pinning
//! hashes for a build that can no longer occur.

use super::ownership_tests::{drive, growth_heavy_snapshot, runner_from_snapshot};
use super::*;

/// FNV-1a accumulator.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn eat(&mut self, x: u64) {
        for b in x.to_le_bytes() {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn f64s<'a>(&mut self, xs: impl IntoIterator<Item = &'a f64>) {
        for x in xs {
            self.eat(x.to_bits());
        }
    }

    fn i8s<'a>(&mut self, xs: impl IntoIterator<Item = &'a i8>) {
        let mut n = 0u64;
        for x in xs {
            self.eat(*x as u8 as u64);
            n += 1;
        }
        self.eat(n);
    }
}

/// How a scenario's steps choose between the serial and the Rayon branches.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Branches {
    /// The runtime decision (load-dependent; the parity tests hold it
    /// bit-identical to the serial reference).
    Runtime,
    /// Every neuron-population branch (current accumulation, the neuron
    /// update, growth rates) parallel whatever the population size; the
    /// matrix passes stay serial, as in the parity tests' reference.
    Parallel,
}

/// Forces the per-step parallelism decision on this thread until dropped.
struct ForcedBranches(Option<SimParallelStatus>);

impl ForcedBranches {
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
        Self(FORCED_SIM_PARALLEL.with(|forced| forced.replace(Some(status))))
    }
}

impl Drop for ForcedBranches {
    fn drop(&mut self) {
        FORCED_SIM_PARALLEL.with(|forced| forced.set(self.0));
    }
}

/// Hash of every step's hidden and output spikes, then every weight, the
/// membranes, the receptor states and the population sizes at the end.
/// The run has its own morphology evolve state, fresh as at process start,
/// so tests running alongside do not adapt its contact search
/// ([`crate::morphology::with_private_evolve_state`]).
fn run_hash(r: Runner, steps: usize, width: usize, branches: Branches) -> u64 {
    crate::morphology::with_private_evolve_state(|| hash_steps(r, steps, width, branches))
}

fn hash_steps(mut r: Runner, steps: usize, width: usize, branches: Branches) -> u64 {
    // morphology evolves on the stepping thread: the background worker
    // (the `ui` feature's default) lands its result whenever it finishes
    r.set_morpho_async(false);
    let forced = (branches == Branches::Parallel).then(ForcedBranches::parallel);
    PARALLEL_ACCUMULATION_ENTRIES.with(std::cell::Cell::take);
    // any draw from the thread-local generator is reproducible too
    fastrand::seed(0x5eed);
    let mut h = Fnv::new();
    for step in 0..steps {
        let out = r.step(Some(&drive(step, width)));
        for s in &out.spk_h {
            h.i8s(s.iter());
        }
        h.i8s(out.spk_o.iter());
    }
    // without the `parallel` feature there is no such branch: the same steps
    // run on the calling thread and must give the same hash
    if forced.is_some() && cfg!(feature = "parallel") {
        let entries = PARALLEL_ACCUMULATION_ENTRIES.with(std::cell::Cell::take);
        assert!(
            entries.layer0 > 0 && entries.hidden > 0 && entries.readout > 0,
            "the parallel branches did not run: {entries:?}"
        );
    }
    drop(forced);
    let mats = std::iter::once(&r.w_in)
        .chain(r.w_hh_fwd.iter())
        .chain(r.w_hh_bwd.iter())
        .chain(r.w_hh_rec.iter())
        .chain(std::iter::once(&r.w_out));
    for m in mats {
        h.eat(m.nrows() as u64);
        h.eat(m.ncols() as u64);
        h.f64s(m.iter());
    }
    for layer in &r.v_h {
        h.f64s(layer.iter());
    }
    h.f64s(r.v_o.iter());
    for states in [&r.syn_ampa_h, &r.syn_nmda_h, &r.syn_gaba_h] {
        for layer in states {
            h.f64s(layer.iter());
        }
    }
    h.f64s(r.syn_ampa_o.iter());
    h.f64s(r.syn_nmda_o.iter());
    h.f64s(r.syn_gaba_o.iter());
    h.eat(r.morph.synapses.len() as u64);
    h.eat(r.total_neurons() as u64);
    h.0
}

/// The growth-heavy network at runtime depth `depth`, optionally frozen
/// (no growth, morphology growth, pruning or plasticity: the designed
/// circuits' form).
fn heavy_at(depth: usize, frozen: bool) -> Runner {
    let mut r = runner_from_snapshot(&growth_heavy_snapshot(), None);
    r.net.aarnn_layer_depth = depth;
    if frozen {
        r.net.growth_enabled = false;
        r.net.morpho_growth_enabled = false;
        r.net.aarnn_plasticity_enabled = false;
        r.net.development_pruning_interval_ms = 1.0e12;
        r.stdp.eta = 0.0;
    }
    r
}

/// Hidden layers and cells per layer of the wide scenarios.
const WIDE_LAYERS: usize = 3;
const WIDE_WIDTH: usize = 48;

/// Deterministic pseudo-random sequence in [-1, 1).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}

/// A frozen, typed network at runtime depth `depth`, run on the parallel
/// branches (forced: [`Branches::Parallel`], each layer split over two
/// workers): graded cells (and a graded readout), tonic currents
/// (depolarising and hyperpolarising), connectome electrical synapses
/// (`w_gap`, the implicit gap routes), the stochastic and output-feedback
/// drives (synaptic-energy randomness, resonance, thalamic gating, the
/// perceptual loop) and mixed-sign weights at every site. Built in place
/// like the shard fixture (`layer_shard::tests::snapshot_with_shape`) but
/// not exported and re-imported: an import without a stored reconstruction
/// rebuilds the point-only morphology, which takes minutes for this many
/// dense connections in a debug build.
fn wide_at(depth: usize) -> Runner {
    fastrand::seed(0x5eed_0000 + depth as u64);
    let mut net = NetworkConfig::default();
    net.clumping_design = crate::config::ClumpingDesign::None;
    net.brain_regions = Vec::new();
    net.num_sensory_neurons = 6;
    net.num_hidden_layers = WIDE_LAYERS;
    net.num_hidden_per_layer_initial = WIDE_WIDTH;
    net.num_output_neurons = 5;
    net.growth_enabled = false;
    net.morpho_growth_enabled = false;
    net.use_morphology = false;
    net.use_aarnn_delays = false;
    net.aarnn_ambient_energy_level = 0.0;
    net.theta_rhythm_enabled = false;
    net.aarnn_layer_depth = depth;
    net.sensory_target_layer = Some(0);
    net.output_source_layer = Some(WIDE_LAYERS - 1);
    net.io_channels_are_biological = false;
    // brain-wide stochastic and output-feedback drives
    net.aarnn_synaptic_energy_randomness = 0.02;
    net.aarnn_resonance_gain = 0.2;
    net.thalamic_gating_enabled = true;
    net.perceptual_loop_enabled = true;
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
    let mut spiking = r.net.aarnn_bio.clone();
    if depth > 0 {
        spiking.tonic_current = 5.0;
    }
    let mut graded = spiking.clone();
    graded.graded_enabled = true;
    graded.graded_release_max_hz = 500.0;
    let mut tonic = spiking.clone();
    tonic.tonic_current = 12.0;
    let mut inhibited = spiking.clone();
    inhibited.tonic_current = -20.0;
    let mut graded_tonic = graded.clone();
    graded_tonic.tonic_current = 1.5;
    let types = [
        ("Spiking", spiking),
        ("Graded", graded),
        ("Tonic", tonic),
        ("GradedTonic", graded_tonic),
        ("Inhibited", inhibited),
    ];
    r.net.neuron_types = types
        .into_iter()
        .map(|(name, bio_params)| crate::config::NeuronTypeConfig {
            name: name.into(),
            bio_params,
        })
        .collect();
    for layer in r.topo.layers.iter_mut() {
        for (j, node) in layer.iter_mut().enumerate() {
            let kind = match j % 5 {
                0 => "GradedTonic",
                1 => "Graded",
                2 => "Tonic",
                3 => "Inhibited",
                _ => "Spiking",
            };
            node.type_name = Some(kind.into());
        }
    }
    for node in r.topo.output_nodes.iter_mut() {
        node.type_name = Some("GradedTonic".into());
    }
    r.sync_bio_from_topo();
    let mut rng = Lcg(0x5eed_0000 + depth as u64);
    // kinetic synapses (depth >= 1) deliver less charge per spike
    let k = if depth == 0 { 1.0 } else { 15.0 };
    let mut fill = |m: &mut ndarray::Array2<f64>, density: f64, gain: f64| {
        for w in m.iter_mut() {
            let keep = rng.next().abs() < density;
            let value = rng.next();
            *w = if keep {
                gain * (0.25 + value.abs()) * value.signum()
            } else {
                0.0
            };
        }
    };
    fill(&mut r.w_in, 0.7, 9.0 * k);
    for m in r.w_hh_fwd.iter_mut() {
        fill(m, 0.6, 8.0 * k);
    }
    for m in r.w_hh_bwd.iter_mut() {
        fill(m, 0.4, 3.0 * k);
    }
    for m in r.w_hh_rec.iter_mut() {
        fill(m, 0.3, 3.0 * k);
    }
    fill(&mut r.w_out, 0.7, 8.0 * k);
    // excitatory-biased so activity crosses every layer
    for m in r.w_hh_fwd.iter_mut() {
        m.mapv_inplace(|w| if w < 0.0 { 0.3 * w } else { w });
    }
    r.w_in.mapv_inplace(f64::abs);
    // `Runner::new` grew its morphology (the synapse indices behind the
    // routes, delays and release draws) from randomly drawn weights, and
    // the draws left the thread-local generator in an arbitrary state:
    // regrow it from these weights, from a fixed generator state
    fastrand::seed(0x5eed_1000 + depth as u64);
    r.rebuild_morphology();
    // a ring of electrical synapses in every layer
    r.w_gap = (0..WIDE_LAYERS)
        .map(|_| {
            let mut g = ndarray::Array2::<f64>::zeros((WIDE_WIDTH, WIDE_WIDTH));
            for j in 0..WIDE_WIDTH {
                let k = (j + 1) % WIDE_WIDTH;
                g[(j, k)] = 0.4;
                g[(k, j)] = 0.4;
            }
            g
        })
        .collect();
    r.rebuild_gap_routes().expect("gap routes");
    r.rng = fastrand::Rng::with_seed(0x5eed);
    r
}

/// One scenario: `(name, its runner, steps, sensory width, branches)`.
/// Runners are built one at a time, when their scenario runs.
type Scenario = (&'static str, fn() -> Runner, usize, usize, Branches);

/// The scenarios.
fn scenarios() -> Vec<Scenario> {
    use Branches::{Parallel, Runtime};
    vec![
        // growth, morphology, pruning, plasticity, neuromodulation
        (
            "growth_heavy",
            || runner_from_snapshot(&growth_heavy_snapshot(), None),
            400,
            6,
            Runtime,
        ),
        // the same network at depth 0 (instantaneous synaptic charge), 1, 2
        (
            "growth_heavy_depth0",
            || heavy_at(0, false),
            400,
            6,
            Runtime,
        ),
        (
            "growth_heavy_depth1",
            || heavy_at(1, false),
            300,
            6,
            Runtime,
        ),
        (
            "growth_heavy_depth2",
            || heavy_at(2, false),
            300,
            6,
            Runtime,
        ),
        // frozen (designed-circuit form) at depth 0 and 1
        ("frozen_depth0", || heavy_at(0, true), 300, 6, Runtime),
        ("frozen_depth1", || heavy_at(1, true), 300, 6, Runtime),
        // wide typed networks on the parallel branches, depth 0 and 1
        ("wide_parallel_depth0", || wide_at(0), 200, 6, Parallel),
        ("wide_parallel_depth1", || wide_at(1), 200, 6, Parallel),
    ]
}

/// Whether this build parses JSON floats exactly. The growth-heavy
/// scenarios restore a JSON snapshot, and serde_json's default parser is
/// best-effort (it can land one unit in the last place off); its
/// `float_roundtrip` feature, on for the main crate, parses exactly.
fn json_floats_round_trip() -> bool {
    let mut rng = Lcg(0x0f10_a7f1);
    (0..4096).all(|_| {
        let x = rng.next() * libm::pow(10.0, (rng.next() * 12.0).round());
        let text = serde_json::to_string(&x).expect("float to JSON");
        serde_json::from_str::<f64>(&text).expect("float from JSON") == x
    })
}

/// Hashes of [`scenarios`] on `origin/main` 5b2a5e41 (before separate
/// synaptic integration), recorded by running this file there
/// (`NM_EI_IDENTITY_RECORD=1`, two processes each, identical), without
/// `superdense_executor` (`--features growth3d,morpho`) and with it
/// (`--all-features`, as CI and the container images build).
///
/// `growth_heavy` (morphology evolving at the network's own depth) was
/// re-recorded when synapse elimination moved to an hours time constant,
/// waits for the refinement stage, keeps a cell's last afferent contact and
/// keeps weights on contacts (main had 0xc02d_4cc5_6a81_38e8 without and
/// 0xb5d8_ba5f_fbf2_38bf with `superdense_executor`). The other scenarios
/// did not move.
const MAIN_HASHES: [(bool, [(&str, u64); 8]); 2] = [
    (
        false,
        [
            ("growth_heavy", 0x0122_95c6_05d8_efb4),
            ("growth_heavy_depth0", 0x0143_1f22_bd05_8f7c),
            ("growth_heavy_depth1", 0x56d5_6926_75b0_24cd),
            ("growth_heavy_depth2", 0x992b_b2ce_1205_8e34),
            ("frozen_depth0", 0xc5f2_2ccb_48e3_dafc),
            ("frozen_depth1", 0x025c_393d_ef47_636b),
            ("wide_parallel_depth0", 0x73b7_8af4_07cb_9e48),
            ("wide_parallel_depth1", 0xa591_ae1c_1e0b_6203),
        ],
    ),
    (
        true,
        [
            ("growth_heavy", 0x2679_a6ee_a20b_a35b),
            ("growth_heavy_depth0", 0x2b0e_d6fd_4df8_04bd),
            ("growth_heavy_depth1", 0x7d06_100c_b3b0_1f9a),
            ("growth_heavy_depth2", 0x4b04_686f_4ec3_a37d),
            ("frozen_depth0", 0xe4ef_95ef_4307_9a0f),
            ("frozen_depth1", 0x80ed_7cd9_f8ae_fb0c),
            ("wide_parallel_depth0", 0x08ec_ce02_f32c_ec9d),
            ("wide_parallel_depth1", 0x5816_8fb4_4c53_2ab4),
        ],
    ),
];

/// Main's hashes for this build (see the module note).
fn main_hashes() -> &'static [(&'static str, u64); 8] {
    let superdense = cfg!(feature = "superdense_executor");
    &MAIN_HASHES
        .iter()
        .find(|(k, _)| *k == superdense)
        .expect("both builds have a table")
        .1
}

/// The default synaptic integration reproduces the runtime before it
/// existed, bit for bit: every step's spikes and every weight, membrane
/// and receptor state of a growth-heavy run at its own depth and at depths
/// 0, 1 and 2, of the same network frozen at depths 0 and 1, and of a wide
/// typed network (graded cells, tonic currents, gap routes) on the
/// parallel branches at depths 0 and 1. A build without the `parallel`
/// feature must reach the same hashes one cell after another.
#[test]
fn default_synaptic_integration_is_bit_identical_to_main() {
    assert!(
        json_floats_round_trip(),
        "JSON floats must parse exactly (serde_json `float_roundtrip`): \
         the pinned hashes assume it"
    );
    let superdense = cfg!(feature = "superdense_executor");
    let mut report = Vec::new();
    for (name, build, steps, width, branches) in scenarios() {
        let start = std::time::Instant::now();
        let r = build();
        let built = start.elapsed();
        let hash = run_hash(r, steps, width, branches);
        eprintln!(
            "[ei-identity] superdense_executor={superdense} {name}: {hash:#018x} \
             (built {:.1} s, ran {:.1} s)",
            built.as_secs_f64(),
            (start.elapsed() - built).as_secs_f64()
        );
        report.push((name, hash));
    }
    if std::env::var_os("NM_EI_IDENTITY_RECORD").is_some() {
        return;
    }
    let want = main_hashes();
    assert_eq!(report.len(), want.len());
    for ((name, hash), (want_name, want)) in report.iter().zip(want) {
        assert_eq!(name, want_name);
        assert_eq!(hash, want, "{name}: {hash:#018x} != main {want:#018x}");
    }
}

/// The scenarios are deterministic within one build (a vacuous hash would
/// change between runs).
#[test]
fn identity_scenarios_are_deterministic() {
    let a: Vec<u64> = scenarios()
        .into_iter()
        .map(|(_, r, s, w, b)| run_hash(r(), s / 4, w, b))
        .collect();
    let b: Vec<u64> = scenarios()
        .into_iter()
        .map(|(_, r, s, w, b)| run_hash(r(), s / 4, w, b))
        .collect();
    assert_eq!(a, b);
}
