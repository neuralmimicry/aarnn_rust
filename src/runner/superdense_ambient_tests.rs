// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The configured ambient drive (`aarnn_ambient_energy_level`) reaches a
//! direct `Runner::step` in a build with `superdense_executor` as it
//! reaches the executor path ([`crate::superdense::SuperdenseController`]),
//! the production reference of that build.
//!
//! [`direct_and_executor_hashes`] also prints the hashes of both paths
//! (`NM_SD_AMBIENT_RECORD=1`) so a build of `origin/main` running this file
//! shows that the executor path, and every path of a build without the
//! feature, is unchanged.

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
}

const STEPS: usize = 300;
const WIDTH: usize = 6;

/// The growth-heavy network (morphology, so a skull membrane the ambient
/// field acts through) with ambient level `ambient`. The two paths derive
/// the global neuromodulator and resonance fields at different points of a
/// tick (the kernel during it, the executor as next-tick field events), so
/// the parity runs hold those fields constant (`neuromod_decay` 0, no
/// resonance drive): only the ambient drive could then differ.
fn network(ambient: f32, constant_globals: bool) -> Runner {
    let mut r = runner_from_snapshot(&growth_heavy_snapshot(), None);
    r.net.aarnn_ambient_energy_level = ambient;
    if constant_globals {
        r.net.aarnn_neuromod_decay = 0.0;
        r.net.aarnn_resonance_gain = 0.0;
    }
    r
}

/// How the run is stepped.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Path {
    /// `Runner::step`.
    Direct,
    /// `SuperdenseController::step`.
    #[cfg(feature = "superdense_executor")]
    Executor,
}

/// Hash of every step's spikes and ambient field, then the weights,
/// membranes, receptor states and population sizes; and each step's
/// `ambient_field_drive`. The run has its own morphology evolve state,
/// fresh as at process start, so runs of tests in parallel do not adapt
/// each other's contact search
/// ([`crate::morphology::with_private_evolve_state`]).
fn run(r: Runner, path: Path) -> (u64, Vec<f32>) {
    crate::morphology::with_private_evolve_state(|| hash_run(r, path))
}

fn hash_run(mut r: Runner, path: Path) -> (u64, Vec<f32>) {
    #[cfg(feature = "superdense_executor")]
    let mut controller = crate::superdense::SuperdenseController::new();
    fastrand::seed(0x5eed);
    let mut h = Fnv::new();
    let mut ambient = Vec::with_capacity(STEPS);
    for step in 0..STEPS {
        let sensory = drive(step, WIDTH);
        let out = match path {
            Path::Direct => r.step(Some(&sensory)),
            #[cfg(feature = "superdense_executor")]
            Path::Executor => controller
                .step(&mut r, Some(&sensory))
                .expect("executor step"),
        };
        for spikes in &out.spk_h {
            for s in spikes.iter() {
                h.eat(*s as u8 as u64);
            }
        }
        for s in out.spk_o.iter() {
            h.eat(*s as u8 as u64);
        }
        h.eat(u64::from(r.ambient_field_drive.to_bits()));
        ambient.push(r.ambient_field_drive);
    }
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
    h.eat(r.morph.synapses.len() as u64);
    h.eat(r.total_neurons() as u64);
    (h.0, ambient)
}

/// The paths this build has.
fn paths() -> Vec<Path> {
    let mut paths = vec![Path::Direct];
    #[cfg(feature = "superdense_executor")]
    paths.push(Path::Executor);
    paths
}

/// The hashes of every path of this build on the growth-heavy network as
/// configured and with the global fields held constant, printed for
/// comparison with another build of the same feature set
/// (`NM_SD_AMBIENT_RECORD=1` prints them only) and deterministic within the
/// build.
#[test]
fn direct_and_executor_hashes() {
    for constant_globals in [false, true] {
        for path in paths() {
            let a = run(network(0.25, constant_globals), path).0;
            eprintln!(
                "[sd-ambient] superdense_executor={} constant_globals={constant_globals} \
                 {path:?}: {a:#018x}",
                cfg!(feature = "superdense_executor"),
            );
            if std::env::var_os("NM_SD_AMBIENT_RECORD").is_none() {
                assert_eq!(a, run(network(0.25, constant_globals), path).0);
            }
        }
    }
}

/// A direct step admits the configured ambient before every AARNN tick, as
/// the executor does; other neuron models get none, as from the executor.
#[cfg(feature = "superdense_executor")]
#[test]
fn a_direct_step_admits_the_configured_ambient_every_tick() {
    for path in [Path::Direct, Path::Executor] {
        let (_, ambient) = run(network(0.25, false), path);
        assert!(
            ambient.iter().all(|&a| a == 0.25),
            "{path:?}: {:?}",
            &ambient[..4]
        );
    }
    let mut lif = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Lif,
        Learning::Stdp,
    );
    lif.net.aarnn_ambient_energy_level = 0.25;
    lif.step(None);
    assert_eq!(lif.ambient_field_drive, 0.0);
}

/// With the global fields held constant, a run of direct steps is the
/// executor's run bit for bit; and the ambient drive changes that run (the
/// comparison is not vacuous).
#[cfg(feature = "superdense_executor")]
#[test]
fn direct_steps_reproduce_the_executor_path() {
    let executor = run(network(0.25, true), Path::Executor).0;
    let direct = run(network(0.25, true), Path::Direct).0;
    assert_eq!(direct, executor, "{direct:#018x} != {executor:#018x}");
    let without_ambient = run(network(0.0, true), Path::Executor).0;
    assert_ne!(
        without_ambient, executor,
        "the ambient drive does not reach this network"
    );
}

/// A configured level the field event refuses (out of range) is skipped
/// and counted; the step still runs.
#[cfg(feature = "superdense_executor")]
#[test]
fn an_unusable_ambient_level_is_skipped_and_counted() {
    let mut r = network(0.0, false);
    r.net.aarnn_ambient_energy_level = 2.0e6;
    let before = r.t;
    // Its own evolve state: this level would otherwise adapt the
    // process-wide contact search of the tests running alongside.
    crate::morphology::with_private_evolve_state(|| r.step(Some(&drive(0, WIDTH))));
    assert_eq!(r.t, before + 1);
    assert_eq!(r.ambient_field_drive, 0.0);
    assert_eq!(r.ambient_field_rejections, 1);
}
