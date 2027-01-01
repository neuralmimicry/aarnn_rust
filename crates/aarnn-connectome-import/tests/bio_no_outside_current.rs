// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A freshly imported fly gets no current from outside its connectome.
//!
//! A small synthetic release in BANC's shape goes through the whole-body
//! import (`bio::run`) with the committed configuration and channel
//! contract. The written network must name every outside current source of
//! the runner and switch it off: a field it leaves out is filled on load,
//! and then the source is on.

use std::path::Path;
use std::sync::Arc;

use aarnn_connectome_import::bio::{self, BioConfig};
use aarnn_connectome_import::dataset::Kind;
use arrow_array::{ArrayRef, Float64Array, Int32Array, RecordBatch, StringArray};
use arrow_ipc::writer::FileWriter;
use arrow_schema::{DataType, Field, Schema};
use serde_json::{Value, json};

const MN: &str = "720575941000000001";
const DN: &str = "720575942000000001";
const VNC: &str = "720575943000000001";
const CLAW: &str = "720575944000000001";

const COLS: [&str; 10] = [
    "banc_888_id",
    "proofread",
    "super_class",
    "cell_sub_class",
    "cell_type",
    "side",
    "body_part_effector",
    "peripheral_target_type",
    "neurotransmitter_predicted",
    "position",
];

/// A leg motor neuron, a descending cell, a cord interneuron and a joint
/// angle sensor.
const CELLS: [[&str; 10]; 4] = [
    [
        MN,
        "TRUE",
        "motor",
        "",
        "tibia_flexor",
        "left",
        "front_leg",
        "tibia_flexor_muscle",
        "glutamate",
        "100, 200, 10",
    ],
    [
        DN,
        "TRUE",
        "descending",
        "",
        "DNg100",
        "left",
        "",
        "",
        "acetylcholine",
        "110, 210, 20",
    ],
    [
        VNC,
        "TRUE",
        "ventral_nerve_cord_intrinsic",
        "",
        "IN01",
        "left",
        "",
        "",
        "acetylcholine",
        "120, 220, 30",
    ],
    [
        CLAW,
        "TRUE",
        "sensory",
        "front_leg_claw_chordotonal_organ_neuron",
        "",
        "left",
        "",
        "",
        "acetylcholine",
        "130, 230, 40",
    ],
];

const EDGES: [(&str, &str, i32); 5] = [
    (DN, VNC, 20),
    (VNC, DN, 20),
    (VNC, MN, 20),
    (DN, MN, 20),
    (CLAW, VNC, 20),
];

fn write(path: &Path, schema: Schema, cols: Vec<ArrayRef>) {
    let batch = RecordBatch::try_new(Arc::new(schema), cols).unwrap();
    let mut w = FileWriter::try_new(std::fs::File::create(path).unwrap(), &batch.schema()).unwrap();
    w.write(&batch).unwrap();
    w.finish().unwrap();
}

/// Import the synthetic release and return the written snapshot.
fn import() -> String {
    let dir = tempfile::tempdir().unwrap();
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");

    let mut fields: Vec<Field> = COLS
        .iter()
        .map(|c| Field::new(*c, DataType::Utf8, true))
        .collect();
    let mut cols: Vec<ArrayRef> = (0..COLS.len())
        .map(|c| {
            let text = CELLS.iter().map(|r| Some(r[c]).filter(|v| !v.is_empty()));
            Arc::new(text.collect::<StringArray>()) as ArrayRef
        })
        .collect();
    fields.push(Field::new(
        "neurotransmitter_score",
        DataType::Float64,
        true,
    ));
    cols.push(Arc::new(Float64Array::from(vec![0.9; CELLS.len()])));
    let meta = dir.path().join("banc_888_meta.feather");
    write(&meta, Schema::new(fields), cols);

    let edges = dir.path().join("banc_888_edgelist_simple_v3.feather");
    write(
        &edges,
        Schema::new(vec![
            Field::new("pre", DataType::Utf8, false),
            Field::new("post", DataType::Utf8, false),
            Field::new("count", DataType::Int32, false),
        ]),
        vec![
            Arc::new(StringArray::from_iter_values(EDGES.iter().map(|e| e.0))),
            Arc::new(StringArray::from_iter_values(EDGES.iter().map(|e| e.1))),
            Arc::new(Int32Array::from_iter_values(EDGES.iter().map(|e| e.2))),
        ],
    );

    let config = root.join("configs/connectome/drosophila_banc_bio.toml");
    let cfg = BioConfig::parse(&std::fs::read_to_string(config).unwrap()).unwrap();
    let channels = root.join("docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv");
    let out = dir.path().join("fly.json");
    bio::run(
        &cfg,
        &bio::Sources {
            kind: Kind::Banc,
            channels: &channels,
            meta: &meta,
            nts: None,
            edges: &edges,
            xref_banc: None,
        },
        &out,
    )
    .unwrap();
    std::fs::read_to_string(out).unwrap()
}

#[test]
fn an_imported_fly_names_every_outside_current_source_and_switches_it_off() {
    let doc: Value = serde_json::from_str(&import()).unwrap();
    assert_eq!(doc["net"]["num_hidden_per_layer_initial"], 2);
    assert_eq!(doc["net"]["num_output_neurons"], 1);
    for (key, off) in [
        ("theta_rhythm_enabled", json!(false)),
        ("aarnn_synaptic_energy_randomness", json!(0.0)),
        ("perceptual_loop_enabled", json!(false)),
        ("aarnn_ambient_energy_level", json!(0.0)),
        ("aarnn_resonance_gain", json!(0.0)),
    ] {
        assert_eq!(doc["net"].get(key), Some(&off), "{key}");
    }
}

/// The same network in the runner, loaded with its own fill-in of missing
/// fields: with every synapse at zero and silent senses, no cell fires.
#[cfg(feature = "explorer-check")]
#[test]
fn an_imported_fly_without_synapses_stays_silent_in_the_runner() {
    use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
    use aarnn_rust::runner::{Runner, decode_snapshot_with_profile_backfill};
    use aarnn_rust::sim::{Learning, NeuronModel};

    let mut doc: Value = serde_json::from_str(&import()).unwrap();
    // `w_in` and `w_out` are one matrix each, `w_hh_rec` is a list of them.
    for path in ["/w_in/data", "/w_hh_rec/0/data", "/w_out/data"] {
        let weights = doc.pointer_mut(path).unwrap().as_array_mut().unwrap();
        assert!(weights.iter().any(|w| w.as_f64() != Some(0.0)), "{path}");
        weights.fill(json!(0.0));
    }
    // Growth would add cells and synapses of its own during the run.
    doc["net"]["growth_enabled"] = json!(false);

    let snapshot = decode_snapshot_with_profile_backfill(&doc.to_string()).unwrap();
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner.import_snapshot(snapshot).unwrap();
    let silent = vec![0i8; runner.net.num_sensory_neurons];
    for step in 0..2000 {
        let out = runner.step(Some(&silent));
        for (layer, spikes) in out.spk_h.iter().enumerate() {
            assert!(
                spikes.iter().all(|s| *s == 0),
                "hidden layer {layer} fired at step {step} without any synapse"
            );
        }
    }
}
