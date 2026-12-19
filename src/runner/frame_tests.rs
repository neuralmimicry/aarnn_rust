// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Coordinate frames: a network without one (every designed and legacy
//! network) runs bit-identically, whatever the frame-gated code does.

use super::ownership_tests::{drive, growth_heavy_snapshot, runner_from_snapshot};
use super::*;

/// FNV-1a over every weight's bits, the morphology synapse count and the
/// neuron count (the plasticity-branch regression hash, as on
/// feat/sparse-recurrent-weights).
fn legacy_weights_hash(r: &Runner) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |x: u64| {
        for b in x.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mats = std::iter::once(&r.w_in)
        .chain(r.w_hh_fwd.iter())
        .chain(r.w_hh_bwd.iter())
        .chain(r.w_hh_rec.iter())
        .chain(std::iter::once(&r.w_out));
    for m in mats {
        eat(m.nrows() as u64);
        eat(m.ncols() as u64);
        for w in m.iter() {
            eat(w.to_bits());
        }
    }
    eat(r.morph.synapses.len() as u64);
    eat(r.total_neurons() as u64);
    h
}

/// The growth-heavy network (growth, morphology, pruning, plasticity,
/// homeostat, neuromodulation) after 400 steps on `origin/main` 5680885e.
const MAIN_GROWTH_HEAVY_HASH: u64 = 0x2c2b_4b64_f137_136f;

/// The designed NAO body network (configs/networks/nao_webots_body.network.json:
/// growth, morphology, volume transmission, 25 `Neuromodulatory` cells)
/// with `rng_seed` 7, after [`NAO_STEPS`] serial steps, before coordinate
/// frames reached the runner.
const NAO_HASH: u64 = 0x40ee_3009_45ad_32fa;
const NAO_STEPS: usize = 100;

/// Serial stepping on this thread until dropped. Whether a step's branches
/// run on Rayon depends on the host's live CPU and memory, and the matrix
/// passes (plasticity, maintenance) do not promise the serial result bit for
/// bit, so a pinned hash of a network this size needs the serial branches.
struct Serial(Option<SimParallelStatus>);

impl Serial {
    fn new() -> Self {
        Self(FORCED_SIM_PARALLEL.with(|f| f.replace(Some(SimParallelStatus::default()))))
    }
}

impl Drop for Serial {
    fn drop(&mut self) {
        FORCED_SIM_PARALLEL.with(|f| f.set(self.0));
    }
}

#[test]
fn growth_heavy_network_is_bit_identical_to_main() {
    let json = growth_heavy_snapshot();
    let mut r = runner_from_snapshot(&json, None);
    assert!(r.topo.coordinate_frame.is_none());
    for step in 0..400 {
        r.step(Some(&drive(step, 6)));
    }
    let hash = legacy_weights_hash(&r);
    eprintln!("[frame] growth-heavy 400-step weights hash {hash:#018x}");
    assert_eq!(hash, MAIN_GROWTH_HEAVY_HASH);
}

#[test]
fn designed_nao_network_is_bit_identical() {
    let file = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/configs/networks/nao_webots_body.network.json"
    ))
    .expect("NAO network");
    // The file names no seed, so its growth and morphology draw from
    // unseeded generators; a fixed `rng_seed` (the bytes are otherwise the
    // file's) seeds the runner's and the import's generators.
    let json = format!(
        "{{\"rng_seed\":7,{}",
        file.trim_start().strip_prefix('{').expect("a JSON object")
    );
    let _serial = Serial::new();
    let run = || {
        let mut r = runner_from_snapshot(&json, None);
        assert!(r.topo.coordinate_frame.is_none());
        let inputs = r.net.num_sensory_neurons;
        for step in 0..NAO_STEPS {
            r.step(Some(&drive(step, inputs)));
        }
        legacy_weights_hash(&r)
    };
    let hash = run();
    eprintln!("[frame] NAO {NAO_STEPS}-step serial weights hash {hash:#018x}");
    // Reproducible in one process (fresh runners, fresh hash maps) ...
    assert_eq!(run(), hash, "NAO serial run is not reproducible");
    // ... and the value before coordinate frames reached the runner.
    assert_eq!(hash, NAO_HASH);
}
