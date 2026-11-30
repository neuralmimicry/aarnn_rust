// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! End-to-end conversion of a small synthetic BANC-shaped release written as
//! real Arrow IPC (feather v2) files, including LZ4 buffer compression.
//! Every selection rule, sign rule and drop reason has a fixture cell.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use aarnn_connectome_import::config::{ExtractConfig, MotorMode, SignRule};
use aarnn_connectome_import::{extract, feather, suite};
use arrow_array::{ArrayRef, Float64Array, Int32Array, RecordBatch, StringArray};
use arrow_ipc::CompressionType;
use arrow_ipc::writer::{FileWriter, IpcWriteOptions};
use arrow_schema::{DataType, Field, Schema};
use serde_json::Value;

// IDs near 7.2e17 that are not exactly representable as f64.
const MN1: &str = "720575941626500747";
const MN2: &str = "720575941626500749";
const MN3: &str = "720575941626500751";
const MN4: &str = "720575941626500753";
const P1: &str = "720575940000000001";
const P2: &str = "720575940000000003";
const P3: &str = "720575940000000005";
const P4: &str = "720575940000000007";
const P5: &str = "720575940000000009";
const P6: &str = "720575940000000011";
const P7: &str = "720575940000000013";
const P8: &str = "720575940000000015";
const D1: &str = "720575942000000001";
const D2: &str = "720575942000000003";
const D3: &str = "720575942000000005";
const S1: &str = "720575943000000001";
const S2: &str = "720575943000000003";
const S3: &str = "720575943000000005";
const S4: &str = "720575943000000007";
const UNKNOWN: &str = "720575949999999999";

const COLS: &[&str] = &[
    "banc_888_id",
    "proofread",
    "super_class",
    "cell_class",
    "cell_sub_class",
    "cell_type",
    "manc_cell_type",
    "fafb_cell_type",
    "side",
    "region",
    "hemilineage",
    "nerve",
    "neuromere",
    "cns_network",
    "body_part_sensory",
    "body_part_effector",
    "peripheral_target_type",
    "cell_function",
    "neurotransmitter_predicted",
    "neurotransmitter_verified",
    "position",
];

struct Row {
    id: &'static str,
    proofread: bool,
    super_class: &'static str,
    cell_type: &'static str,
    side: &'static str,
    neuromere: &'static str,
    sensory: &'static str,
    effector: &'static str,
    target: &'static str,
    function: &'static str,
    nt: &'static str,
    verified: &'static str,
    score: f64,
}

fn row(id: &'static str, super_class: &'static str, nt: &'static str) -> Row {
    Row {
        id,
        proofread: true,
        super_class,
        cell_type: "",
        side: "left",
        neuromere: "T1",
        sensory: "",
        effector: "",
        target: "",
        function: "",
        nt,
        verified: "",
        score: 0.9,
    }
}

fn fixture_rows() -> Vec<Row> {
    let vi = "ventral_nerve_cord_intrinsic";
    let mn = |id, side, leg| Row {
        side,
        effector: leg,
        cell_type: "tibia_flexor",
        target: "tibia_flexor_muscle",
        ..row(id, "motor", "gaba")
    };
    let sn = |id, side, part, function, target| Row {
        side,
        sensory: part,
        function,
        target,
        neuromere: "",
        ..row(id, "sensory", "acetylcholine")
    };
    vec![
        mn(MN1, "left", "front_leg"),
        mn(MN2, "right", "front_leg"),
        mn(MN3, "left", "middle_leg"),
        Row {
            proofread: false,
            ..mn(MN4, "left", "front_leg")
        },
        row(P1, vi, "acetylcholine"),
        row(P2, vi, "gaba"),
        Row {
            side: "right",
            ..row(P3, vi, "glutamate")
        },
        row(P4, vi, "acetylcholine"),
        row(P5, vi, "dopamine"),
        row(P6, vi, "acetylcholine"),
        row(P7, "ascending", "acetylcholine"),
        Row {
            verified: "gaba,nitric_oxide",
            ..row(P8, vi, "acetylcholine")
        },
        Row {
            cell_type: "DNg100",
            neuromere: "",
            ..row(D1, "descending", "acetylcholine")
        },
        Row {
            neuromere: "",
            ..row(D2, "descending", "acetylcholine")
        },
        Row {
            neuromere: "",
            ..row(D3, "descending", "")
        },
        sn(
            S1,
            "left",
            "front_leg",
            "proprioception",
            "chordotonal_organ",
        ),
        sn(S2, "left", "front_leg", "tactile", "bristle"),
        sn(
            S3,
            "left",
            "middle_leg",
            "proprioception",
            "chordotonal_organ",
        ),
        sn(
            S4,
            "right",
            "coxa,front_leg",
            "proprioception",
            "hair_plate",
        ),
    ]
}

fn edges() -> Vec<(&'static str, &'static str, i32)> {
    vec![
        (P1, MN1, 10),
        (P2, MN1, 5),
        (P3, MN2, 7),
        (P4, MN1, 4),
        (P5, MN2, 9),
        (P6, MN3, 20),
        (P7, MN1, 30),
        (P8, MN2, 6),
        (D1, P1, 12),
        (D1, MN1, 8),
        (D2, P2, 3),
        (D3, P1, 15),
        (S1, P1, 6),
        (S2, P1, 10),
        (S3, P1, 10),
        (S4, MN2, 5),
        (P1, D1, 9),
        (MN1, P1, 6),
        (P1, P2, 5),
        (P2, P1, 2),
        (UNKNOWN, MN1, 50),
    ]
}

fn write(path: &Path, batch: RecordBatch, lz4: bool) {
    let f = std::fs::File::create(path).unwrap();
    let opts = if lz4 {
        IpcWriteOptions::default()
            .try_with_compression(Some(CompressionType::LZ4_FRAME))
            .unwrap()
    } else {
        IpcWriteOptions::default()
    };
    let mut w = FileWriter::try_new_with_options(f, &batch.schema(), opts).unwrap();
    // Two batches, so batch-wise reading is exercised.
    let n = batch.num_rows();
    w.write(&batch.slice(0, n / 2)).unwrap();
    w.write(&batch.slice(n / 2, n - n / 2)).unwrap();
    w.finish().unwrap();
}

fn write_fixture(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let rows = fixture_rows();
    let mut fields: Vec<Field> = COLS
        .iter()
        .map(|c| Field::new(*c, DataType::Utf8, true))
        .collect();
    fields.push(Field::new(
        "neurotransmitter_score",
        DataType::Float64,
        true,
    ));
    let opt = |s: &str| {
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    };
    let mut cols: Vec<ArrayRef> = Vec::new();
    for c in COLS {
        let v: Vec<Option<String>> = rows
            .iter()
            .map(|r| match *c {
                "banc_888_id" => opt(r.id),
                "proofread" => opt(if r.proofread { "TRUE" } else { "FALSE" }),
                "super_class" => opt(r.super_class),
                "cell_type" => opt(r.cell_type),
                "side" => opt(r.side),
                "neuromere" => opt(r.neuromere),
                "region" => opt("ventral_nerve_cord"),
                "body_part_sensory" => opt(r.sensory),
                "body_part_effector" => opt(r.effector),
                "peripheral_target_type" => opt(r.target),
                "cell_function" => opt(r.function),
                "neurotransmitter_predicted" => opt(r.nt),
                "neurotransmitter_verified" => opt(r.verified),
                "position" => opt("100, 200, 10"),
                _ => None,
            })
            .collect();
        cols.push(Arc::new(StringArray::from(v)));
    }
    cols.push(Arc::new(Float64Array::from(
        rows.iter().map(|r| Some(r.score)).collect::<Vec<_>>(),
    )));
    let meta = dir.join("banc_888_meta.feather");
    write(
        &meta,
        RecordBatch::try_new(Arc::new(Schema::new(fields)), cols).unwrap(),
        false,
    );
    let e = edges();
    let schema = Schema::new(vec![
        Field::new("pre", DataType::Utf8, false),
        Field::new("post", DataType::Utf8, false),
        Field::new("count", DataType::Int32, false),
        Field::new("norm", DataType::Float64, false),
    ]);
    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(e.iter().map(|x| x.0).collect::<Vec<_>>())),
        Arc::new(StringArray::from(e.iter().map(|x| x.1).collect::<Vec<_>>())),
        Arc::new(Int32Array::from(e.iter().map(|x| x.2).collect::<Vec<_>>())),
        Arc::new(Float64Array::from(vec![0.1; e.len()])),
    ];
    let edges_p = dir.join("banc_888_edgelist_simple_v3.feather");
    write(
        &edges_p,
        RecordBatch::try_new(Arc::new(schema), cols).unwrap(),
        true,
    );
    (meta, edges_p)
}

fn config() -> ExtractConfig {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/connectome/banc_v888_leg_t1.toml"
    ))
    .unwrap();
    ExtractConfig::parse(&text).unwrap()
}

fn run(cfg: &ExtractConfig, dir: &Path) -> extract::Extract {
    let (meta, edges) = write_fixture(dir);
    extract::run(
        cfg,
        &extract::Sources {
            meta: &meta,
            edges: &edges,
        },
    )
    .unwrap()
}

fn by_id(doc: &Value) -> BTreeMap<String, Value> {
    doc["neurons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n["id"].as_str().unwrap().to_string(), n.clone()))
        .collect()
}

fn edge_signs(doc: &Value) -> BTreeMap<(String, String), Value> {
    doc["edges"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                (
                    e["pre"].as_str().unwrap().to_string(),
                    e["post"].as_str().unwrap().to_string(),
                ),
                if e["sign"].is_null() {
                    e["weight"].clone()
                } else {
                    e["sign"].clone()
                },
            )
        })
        .collect()
}

#[test]
fn t1_selection_roles_signs_and_drops() {
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let doc = &x.doc;
    assert_eq!(doc["schema"], "aarnn-explorer-sparse-v1");
    let n = by_id(doc);
    // Roles: exact IDs as strings; motor neurons hidden with readouts.
    let role = |id: &str| n[id]["role"].as_str().unwrap().to_string();
    for id in [MN1, MN2, P1, P2, P3, P8] {
        assert_eq!(role(id), "hidden", "{id}");
    }
    for id in [D1, S1, S4] {
        assert_eq!(role(id), "sensory", "{id}");
    }
    for id in [MN3, MN4, P4, P5, P6, P7, D2, D3, S2, S3, UNKNOWN] {
        assert!(!n.contains_key(id), "{id} must not be selected");
    }
    assert_eq!(n[&format!("readout_{MN1}")]["role"], "output");
    assert_eq!(n[&format!("readout_{MN1}")]["readout_of"], MN1);
    assert_eq!(n.len(), 11);
    // Sign sources.
    assert_eq!(n[P3]["nt"], "glutamate");
    assert_eq!(n[P3]["sign"], -1);
    assert_eq!(n[P8]["nt"], "gaba");
    assert_eq!(n[P8]["nt_source"], "verified");
    assert_eq!(n[P1]["nt_source"], "predicted");
    assert_eq!(n[P1]["type"], "IN:ACh");
    assert_eq!(n[D1]["type"], "DN:ACh");
    assert_eq!(n[S1]["type"], "SN:proprioception:ACh");
    assert_eq!(n[MN1]["type"], "MN:leg");
    assert_eq!(n[P1]["position_kind"], "measured");
    assert_eq!(n[P1]["position"], serde_json::json!([400.0, 800.0, 450.0]));
    // Edges and signs.
    let e = edge_signs(doc);
    let k = |a: &str, b: &str| (a.to_string(), b.to_string());
    assert_eq!(e[&k(P1, MN1)], 1);
    assert_eq!(e[&k(P2, MN1)], -1);
    assert_eq!(e[&k(P3, MN2)], -1);
    assert_eq!(e[&k(P8, MN2)], -1);
    assert_eq!(e[&k(D1, P1)], 1);
    assert_eq!(e[&k(D1, MN1)], 1, "direct descending -> motor is kept");
    assert_eq!(e[&k(S1, P1)], 1);
    assert_eq!(e[&k(S4, MN2)], 1);
    assert_eq!(e[&k(P1, P2)], 1);
    assert_eq!(e[&k(MN1, &format!("readout_{MN1}"))], 20.0);
    assert_eq!(e.len(), 9 + 2);
    // Counts on edges.
    let pe = doc["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["pre"] == P1 && x["post"] == MN1)
        .unwrap();
    assert_eq!(pe["count"], 10);
    // Report: drops, exclusions, below-threshold, unknown IDs, coverage.
    let r = &x.report;
    let d = &r["edges"]["dropped"];
    assert_eq!(
        d["onto an input neuron (inputs are imposed)"]["synapses"],
        9
    );
    assert_eq!(
        d["motor-neuron central output (not modelled)"]["synapses"],
        6
    );
    assert_eq!(r["edges"]["below_min_count_inside_selection"]["edges"], 1);
    assert_eq!(r["edges"]["edges_referencing_unknown_ids"], 1);
    assert_eq!(
        r["excluded_neurons"]["premotor: transmitter dopamine (predicted)"],
        1
    );
    assert_eq!(
        r["excluded_neurons"]["descending: transmitter unknown (missing)"],
        1
    );
    let cov = &r["input_coverage_of_modelled_cells"]["motor"];
    // MN1: 10 + 5 + 8 modelled of 107; MN2: 7 + 6 + 5 of 27.
    assert!((cov["min"].as_f64().unwrap() - 23.0 / 107.0).abs() < 1e-12);
    assert!((cov["max"].as_f64().unwrap() - 18.0 / 27.0).abs() < 1e-12);
    // Dataset block: checksums of the actual source files.
    let files = doc["dataset"]["source_files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    let meta_hash = feather::sha256_file(&dir.path().join("banc_888_meta.feather")).unwrap();
    assert_eq!(files[0]["sha256"], meta_hash.as_str());
    assert!(
        files[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("banc_888_meta.feather")
    );
    assert!(
        doc["dataset"]["licence"]
            .as_str()
            .unwrap()
            .contains("CC BY 4.0")
    );
    // Dynamics declaration.
    let dy = &doc["dynamics"];
    assert_eq!(dy["weight_conversion"], "count-sign-scale");
    assert_eq!(dy["scale"], config().dynamics.scale);
    assert!(
        dy["assumption_version"]
            .as_str()
            .unwrap()
            .contains("glu-inh")
    );
    let types: Vec<&String> = dy["cell_types"].as_object().unwrap().keys().collect();
    assert_eq!(
        types,
        vec!["IN:ACh", "IN:GABA", "IN:Glu", "MN-readout", "MN:leg"]
    );
    assert_eq!(dy["cell_types"]["IN:GABA"]["izh_preset"], "RS");
}

#[test]
fn conversion_is_deterministic() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let x = run(&config(), a.path());
    let y = run(&config(), b.path());
    assert_eq!(
        serde_json::to_string(&x.doc).unwrap(),
        serde_json::to_string(&y.doc).unwrap()
    );
}

#[test]
fn glutamate_rule_is_switchable() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.signs.glutamate = SignRule::Excitatory;
    let x = run(&cfg, dir.path());
    let e = edge_signs(&x.doc);
    assert_eq!(e[&(P3.to_string(), MN2.to_string())], 1);
    let av_exc = x.doc["dynamics"]["assumption_version"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(av_exc.contains("glu-exc"));
    cfg.signs.glutamate = SignRule::Exclude;
    let dir2 = tempfile::tempdir().unwrap();
    let y = run(&cfg, dir2.path());
    assert!(!by_id(&y.doc).contains_key(P3));
    assert_eq!(
        y.report["excluded_neurons"]["premotor: transmitter glutamate (predicted)"],
        1
    );
    assert_ne!(y.doc["dynamics"]["assumption_version"], av_exc.as_str());
}

#[test]
fn output_motor_mode_drops_direct_input_to_motor() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.selection.motor_mode = MotorMode::Output;
    let x = run(&cfg, dir.path());
    let n = by_id(&x.doc);
    assert_eq!(n[MN1]["role"], "output");
    assert!(!n.contains_key(&format!("readout_{MN1}")));
    let e = edge_signs(&x.doc);
    assert!(!e.contains_key(&(D1.to_string(), MN1.to_string())));
    let d = &x.report["edges"]["dropped"]["input -> output (no native slot in motor-mode output)"];
    // D1 -> MN1 (8) and S4 -> MN2 (5).
    assert_eq!(d["edges"], 2);
    assert_eq!(d["synapses"], 13);
}

#[test]
fn threshold_is_configurable() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.edges.min_count = 6;
    for v in [
        &mut cfg.selection.hidden.premotor_min_synapses,
        &mut cfg.selection.inputs.descending_min_synapses,
        &mut cfg.selection.inputs.sensory_min_synapses,
    ] {
        *v = 6;
    }
    let x = run(&cfg, dir.path());
    let n = by_id(&x.doc);
    // P2 -> MN1 (5) and S4 -> MN2 (5) fall below 6.
    assert!(!n.contains_key(P2));
    assert!(!n.contains_key(S4));
    assert!(n.contains_key(P1));
    // A selection threshold below the edge threshold is refused.
    cfg.selection.hidden.premotor_min_synapses = 5;
    assert!(cfg.validate().is_err());
}

#[test]
fn suite_resolves_drivers_by_cell_type() {
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let spec = suite::ContractSpec::parse(
        r#"
schema_version = 1
name = "fixture-contract"
description = "fixture"
development = [1, 2]
locked_validation = [101]
[defaults]
duration_ms = 400
stim_start_ms = 50
measure_start_ms = 100
value = 0.5
jitter_ms = 4
amount = 0.1
floor = 0.02
[[task]]
id = "bdn2"
drive = [{ cell_type = "DNg100" }, { cell_type = "MDN", optional = true }]
[[task]]
id = "feco"
drive = [{ group = "sensory", peripheral_target_type = "chordotonal_organ", side = "left", value = 0.3 }]
[[task]]
id = "rest"
family = "quiescence"
"#,
    )
    .unwrap();
    let (text, res) = suite::generate(&spec, &x.doc, "abc").unwrap();
    assert_eq!(res[0].drivers.len(), 1);
    assert_eq!(res[0].drivers[0].0, D1);
    assert_eq!(res[0].missing, vec!["cell_type=MDN".to_string()]);
    assert_eq!(res[1].drivers[0].0, S1);
    assert!(text.contains(&format!("channel = \"{D1}\"")));
    assert!(text.contains(&format!("output = \"readout_{MN1}\"")));
    assert!(text.contains("op = \"within-reference\", amount = 0.1, value = 0.02"));
    let parsed: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(parsed["task"].as_array().unwrap().len(), 3);
    // A required driver that matches nothing is an error.
    let mut bad = spec.clone();
    bad.tasks[0].drive[1].optional = false;
    assert!(suite::generate(&bad, &x.doc, "abc").is_err());
}

#[cfg(feature = "explorer-check")]
#[test]
fn explorer_importer_accepts_and_compiles_the_extract() {
    use aarnn_explorer::model::{Capability, Role, from_sparse};
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let raw = serde_json::to_string(&x.doc).unwrap();
    let (topo, snap) = from_sparse(&raw, 200_000, 100_000_000).unwrap();
    assert_eq!(topo.capability, Capability::DeclaredColdStart);
    assert!(snap.is_some());
    assert_eq!(topo.count(Role::Sensory), 3);
    assert_eq!(topo.count(Role::Hidden), 6);
    assert_eq!(topo.count(Role::Output), 2);
    // Exact large IDs survive the importer.
    assert!(topo.neurons.iter().any(|n| n.id == MN1));
    // count x sign x scale: P2 -> MN1 = 5 x -1 x scale.
    let w = topo
        .synapses
        .iter()
        .find(|s| s.id == format!("{P2}->{MN1}"))
        .unwrap()
        .weight;
    assert!((w + 5.0 * config().dynamics.scale).abs() < 1e-12);
}
