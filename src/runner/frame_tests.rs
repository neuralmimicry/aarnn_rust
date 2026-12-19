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
/// homeostat, neuromodulation) after 400 steps on `origin/main` d068d34b and
/// 3e63242b.
/// It was 0x2c2b_4b64_f137_136f before #177 refreshed route lengths when
/// arbor geometry changes.
const MAIN_GROWTH_HEAVY_HASH: u64 = 0x4097_b4b5_9b6b_4bff;

/// The designed NAO body network (configs/networks/nao_webots_body.network.json:
/// growth, morphology, volume transmission, 25 `Neuromodulatory` cells)
/// with `rng_seed` 7, after [`NAO_STEPS`] serial steps, on `origin/main`
/// 3e63242b, before coordinate frames reached the runner. It was
/// 0x40ee_3009_45ad_32fa before #177 and 0x33bd_17a3_637e_086b before #181.
const NAO_HASH: u64 = 0xf575_558f_7caa_382c;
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

fn small_runner() -> Runner {
    let mut net = NetworkConfig::default();
    net.growth_enabled = true;
    Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
}

fn frame(um_per_unit: f64) -> crate::topology::CoordinateFrame {
    crate::topology::CoordinateFrame {
        units: "normalised".into(),
        um_per_unit,
        ..Default::default()
    }
}

fn units() -> crate::config::PhysicalUnits {
    crate::config::PhysicalUnits {
        volume_transmission_radius_um: Some(10.0),
        gap_junction_radius_um: Some(2.0),
        spawn_radius_um: Some(5.0),
        min_node_sep_um: Some(3.0),
        axon_contact_dist_um: Some(1.0),
        aarnn_velocity_m_per_s: Some(1.0),
        axon_velocity_m_per_s: Some(2.0),
        dend_velocity_m_per_s: Some(0.5),
    }
}

/// The spatial fields the physical units replace.
fn spatial(net: &NetworkConfig) -> [f32; 8] {
    [
        net.volume_transmission_radius,
        net.aarnn_gap_junction_radius,
        net.spawn_radius,
        net.min_node_sep,
        net.axon_contact_dist,
        net.aarnn_velocity,
        net.axon_velocity,
        net.dend_velocity,
    ]
}

/// Physical units are written into the normalised fields through the
/// topology's frame (length / um_per_unit, velocity x 1000 / um_per_unit),
/// on load and on a configuration change, and are ignored without a frame.
#[test]
fn physical_units_act_only_with_a_coordinate_frame() {
    // No frame: the snapshot loads with its normalised values.
    let mut r = small_runner();
    let legacy = spatial(&r.net);
    r.net.physical_units = Some(units());
    let json = serde_json::to_string(&r.snapshot()).expect("snapshot");
    let loaded = runner_from_snapshot(&json, None);
    assert_eq!(spatial(&loaded.net), legacy);
    assert_eq!(loaded.net.physical_units, Some(units()));
    // A frame of 500 um per stored unit.
    let mut r = small_runner();
    r.net.physical_units = Some(units());
    r.topo.coordinate_frame = Some(frame(500.0));
    let json = serde_json::to_string(&r.snapshot()).expect("snapshot");
    let loaded = runner_from_snapshot(&json, None);
    let want = [
        10.0 / 500.0,
        2.0 / 500.0,
        5.0 / 500.0,
        3.0 / 500.0,
        1.0 / 500.0,
        1.0 * 1000.0 / 500.0,
        2.0 * 1000.0 / 500.0,
        0.5 * 1000.0 / 500.0,
    ];
    for (k, (got, want)) in spatial(&loaded.net).iter().zip(want).enumerate() {
        assert!(
            (f64::from(*got) - want).abs() < 1e-7,
            "field {k}: {got} vs {want}"
        );
    }
    // A configuration applied to the running network is resolved too, and
    // a value left out keeps its normalised field.
    let mut r = loaded;
    let mut cfg = r.net.clone();
    cfg.physical_units = Some(crate::config::PhysicalUnits {
        volume_transmission_radius_um: Some(20.0),
        ..Default::default()
    });
    cfg.spawn_radius = 0.123;
    r.apply_config(cfg);
    assert!((f64::from(r.net.volume_transmission_radius) - 20.0 / 500.0).abs() < 1e-7);
    assert_eq!(r.net.spawn_radius, 0.123);
    // Without a frame, applying physical units changes nothing.
    let mut r = small_runner();
    let mut cfg = r.net.clone();
    cfg.physical_units = Some(units());
    r.apply_config(cfg);
    assert_eq!(spatial(&r.net), legacy);
}

/// With a coordinate frame, the volume-transmission sources are the cells
/// the neuromodulation classifies (`IN:dopamine`); without one, the legacy
/// names only.
#[test]
fn framed_networks_take_classified_modulatory_cells_as_sources() {
    let factors = |framed: bool, source_type: &str| {
        let mut r = small_runner();
        r.net.volume_transmission_enabled = true;
        r.net.volume_transmission_radius = 0.1;
        r.net.volume_transmission_strength = 1.0;
        r.spawn_neuron_l0(0);
        r.spawn_neuron_l0(0);
        for (j, (x, t)) in [(0.0, source_type), (0.02, "IN:ACh"), (0.7, "IN:ACh")]
            .into_iter()
            .enumerate()
        {
            let n = &mut r.topo.layers[0][j];
            n.type_name = Some(t.to_string());
            (n.x, n.y, n.z) = (x, 0.0, 0.0);
        }
        if framed {
            r.topo.coordinate_frame = Some(frame(500.0));
        }
        r.neuromod_dopamine = 3.0;
        r.neuromod_ach = 3.0;
        r.neuromod_serotonin = 3.0;
        r.compute_volume_transmission_factors(&[vec![0]])[0][1]
    };
    // An explorer-typed dopaminergic cell: a source only with a frame.
    assert_eq!(factors(false, "IN:dopamine"), 1.0);
    assert!(factors(true, "IN:dopamine") > 1.0);
    assert!(factors(true, "Neuromodulatory:serotonin") > 1.0);
    // A legacy designed name: a source without a frame, as before.
    assert!(factors(false, "Neuromodulatory") > 1.0);
}
