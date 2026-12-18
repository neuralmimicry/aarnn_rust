// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Default-identity regression for the synaptic integration: the default
//! (`net`) integration must stay bit-identical to the runtime before the
//! separate excitatory / inhibitory channels existed.
//!
//! This file uses only API that exists on `origin/main` at 641cb08f, so the
//! same scenarios ran there to record the pinned hashes (see
//! [`MAIN_HASHES`]).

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

/// Hash of every step's hidden and output spikes, then every weight, the
/// membranes, the receptor states and the population sizes at the end.
fn run_hash(mut r: Runner, steps: usize, width: usize) -> u64 {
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

/// The scenarios, each `(name, runner, steps, sensory width)`.
fn scenarios() -> Vec<(&'static str, Runner, usize, usize)> {
    vec![
        // growth, morphology, pruning, plasticity, neuromodulation
        (
            "growth_heavy",
            runner_from_snapshot(&growth_heavy_snapshot(), None),
            400,
            6,
        ),
        // the same network at depth 0 (instantaneous synaptic charge), 1, 2
        ("growth_heavy_depth0", heavy_at(0, false), 400, 6),
        ("growth_heavy_depth1", heavy_at(1, false), 300, 6),
        ("growth_heavy_depth2", heavy_at(2, false), 300, 6),
        // frozen (designed-circuit form) at depth 0 and 1
        ("frozen_depth0", heavy_at(0, true), 300, 6),
        ("frozen_depth1", heavy_at(1, true), 300, 6),
    ]
}

/// Hashes of [`scenarios`] on `origin/main` 641cb08f (before separate
/// synaptic integration), recorded by running this file there
/// (`NM_EI_IDENTITY_RECORD=1`, two processes, identical).
const MAIN_HASHES: [(&str, u64); 6] = [
    ("growth_heavy", 0x5a60_6b56_1bde_9ce7),
    ("growth_heavy_depth0", 0x0143_1f22_bd05_8f7c),
    ("growth_heavy_depth1", 0x56d5_6926_75b0_24cd),
    ("growth_heavy_depth2", 0x992b_b2ce_1205_8e34),
    ("frozen_depth0", 0xc5f2_2ccb_48e3_dafc),
    ("frozen_depth1", 0x05a3_6df3_a6f1_585c),
];

/// The default synaptic integration reproduces the runtime before it
/// existed, bit for bit: every step's spikes and every weight, membrane
/// and receptor state of a growth-heavy run at its own depth and at depths
/// 0, 1 and 2, and of the same network frozen at depths 0 and 1.
#[test]
fn default_synaptic_integration_is_bit_identical_to_main() {
    let mut report = Vec::new();
    for (name, r, steps, width) in scenarios() {
        let hash = run_hash(r, steps, width);
        eprintln!("[ei-identity] {name}: {hash:#018x}");
        report.push((name, hash));
    }
    if std::env::var_os("NM_EI_IDENTITY_RECORD").is_some() {
        return;
    }
    for ((name, hash), (want_name, want)) in report.iter().zip(MAIN_HASHES) {
        assert_eq!(*name, want_name);
        assert_eq!(*hash, want, "{name}: {hash:#018x} != main {want:#018x}");
    }
}

/// The scenarios are deterministic within one build (a vacuous hash would
/// change between runs).
#[test]
fn identity_scenarios_are_deterministic() {
    let a: Vec<u64> = scenarios()
        .into_iter()
        .map(|(_, r, s, w)| run_hash(r, s / 4, w))
        .collect();
    let b: Vec<u64> = scenarios()
        .into_iter()
        .map(|(_, r, s, w)| run_hash(r, s / 4, w))
        .collect();
    assert_eq!(a, b);
}
