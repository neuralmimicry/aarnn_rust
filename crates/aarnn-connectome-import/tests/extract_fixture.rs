// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! End-to-end conversion of a small synthetic BANC-shaped release written as
//! real Arrow IPC (feather v2) files, including LZ4 buffer compression.
//! The import is complete: every fixture cell and edge is in the document,
//! and every view rule and sign rule has a fixture cell. An edge naming an
//! unknown cell is the negative control (the import must fail).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use aarnn_connectome_import::config::{ExtractConfig, SignRule};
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
// Histamine (inhibitory), glia / trachea / not_a_neuron (passive), a cell
// without a class, and an octopaminergic (modulatory) cell.
const H1: &str = "720575944000000001";
const G1: &str = "720575945000000001";
const T1: &str = "720575945000000003";
const NN1: &str = "720575945000000005";
const U1: &str = "720575946000000001";
const O1: &str = "720575947000000001";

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
        // Motor neurons are predicted GABA (score 0.9) unless stated: MN2
        // has a verified transmitter, MN3 a confident monoamine prediction
        // (an aminergic efferent), MN4 one below modulatory_min_score.
        mn(MN1, "left", "front_leg"),
        Row {
            verified: "glutamate",
            ..mn(MN2, "right", "front_leg")
        },
        Row {
            nt: "octopamine",
            ..mn(MN3, "left", "middle_leg")
        },
        Row {
            proofread: false,
            nt: "serotonin",
            score: 0.5,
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
        row(H1, vi, "histamine"),
        row(G1, "glia", ""),
        row(T1, "trachea", ""),
        row(NN1, "not_a_neuron", "acetylcholine"),
        row(U1, "", "unknown"),
        row(O1, "ascending", "octopamine"),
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
        (H1, P4, 3),
        (G1, P6, 2),
        (P6, G1, 4),
        (P4, T1, 1),
        (NN1, P4, 2),
        (U1, P1, 3),
        (O1, P2, 4),
    ]
}

const SYNAPSES: u64 = 201;
const CONNECTIONS: usize = 27;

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

fn write_fixture(
    dir: &Path,
    rows: &[Row],
    extra: &[(&'static str, &'static str, i32)],
) -> (std::path::PathBuf, std::path::PathBuf) {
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
    let mut e = edges();
    e.extend_from_slice(extra);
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

fn try_run(
    cfg: &ExtractConfig,
    dir: &Path,
    extra: &[(&'static str, &'static str, i32)],
) -> anyhow::Result<extract::Extract> {
    try_run_rows(cfg, dir, &fixture_rows(), extra)
}

fn try_run_rows(
    cfg: &ExtractConfig,
    dir: &Path,
    rows: &[Row],
    extra: &[(&'static str, &'static str, i32)],
) -> anyhow::Result<extract::Extract> {
    let (meta, edges) = write_fixture(dir, rows, extra);
    extract::run(
        cfg,
        &extract::Sources {
            meta: &meta,
            edges: &edges,
        },
    )
}

fn run(cfg: &ExtractConfig, dir: &Path) -> extract::Extract {
    try_run(cfg, dir, &[]).unwrap()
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
                if e["class"] == "modulatory" {
                    Value::from("modulatory")
                } else if e["sign"].is_null() {
                    e["weight"].clone()
                } else {
                    e["sign"].clone()
                },
            )
        })
        .collect()
}

const CELLS: [&str; 25] = [
    MN1, MN2, MN3, MN4, P1, P2, P3, P4, P5, P6, P7, P8, D1, D2, D3, S1, S2, S3, S4, H1, G1, T1,
    NN1, U1, O1,
];

#[test]
fn complete_import_keeps_every_cell_and_edge_and_marks_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let doc = x.doc();
    assert_eq!(doc["schema"], "aarnn-explorer-sparse-v1");
    let n = by_id(&doc);
    // Every cell of the release is a hidden cell (exact IDs as strings).
    for id in CELLS {
        assert_eq!(n[id]["role"], "hidden", "{id}");
    }
    let view = |id: &str| n[id]["view"].as_str().unwrap().to_string();
    for id in [MN1, MN2] {
        assert_eq!(view(id), "record", "{id}");
    }
    // P5 (dopamine) is shown: other transmitters are no longer excluded.
    for id in [P1, P2, P3, P5, P8] {
        assert_eq!(view(id), "show", "{id}");
    }
    // D3 (no transmitter prediction) is stimulated like every other input.
    for id in [D1, D3, S1, S4] {
        assert_eq!(view(id), "stimulate", "{id}");
        let el = &n[&format!("stim_{id}")];
        assert_eq!(el["role"], "sensory");
        assert_eq!(el["stim_of"], id);
        assert_eq!(el["group"], n[id]["group"]);
    }
    for id in [MN3, MN4, P4, P6, P7, D2, S2, S3, H1, G1, T1, NN1, U1, O1] {
        assert_eq!(view(id), "context", "{id}");
    }
    assert_eq!(n[&format!("readout_{MN1}")]["role"], "output");
    assert_eq!(n[&format!("readout_{MN1}")]["readout_of"], MN1);
    assert_eq!(n.len(), 25 + 4 + 2);
    // Sign sources.
    assert_eq!(n[P3]["nt"], "glutamate");
    assert_eq!(n[P3]["sign"], -1);
    assert_eq!(n[P8]["nt"], "gaba");
    assert_eq!(n[P8]["nt_source"], "verified");
    assert_eq!(n[P1]["nt_source"], "predicted");
    // Dopamine and octopamine are modulatory: a transmitter tag, no sign.
    for id in [P5, O1] {
        assert_eq!(n[id]["sign"], Value::Null, "{id}");
        assert_eq!(n[id]["sign_class"], "modulatory", "{id}");
        assert_eq!(n[id]["transmission"], "modulatory", "{id}");
    }
    assert_eq!(n[P5]["transmitter"], "dopamine");
    assert_eq!(n[O1]["transmitter"], "octopamine");
    assert_eq!(n[P1]["transmission"], "fast");
    // Histamine is inhibitory (ort / HisCl1 chloride channels).
    assert_eq!(n[H1]["sign"], -1);
    assert_eq!(n[H1]["sign_class"], "inhibitory");
    // Unknown transmitters keep signs.other, provisionally.
    assert_eq!(n[D3]["nt_source"], "missing");
    for id in [D3, G1, T1, U1] {
        assert_eq!(n[id]["sign"], 1, "{id}");
        assert_eq!(n[id]["sign_provisional"], true, "{id}");
        assert_eq!(n[id]["sign_class"], "excitatory-provisional", "{id}");
    }
    assert_eq!(n[P1]["sign_provisional"], false);
    // Motor neurons: the verified transmitter, a confident monoamine
    // prediction (an aminergic efferent) or the assumed glutamate,
    // provisional; their other predictions are not used.
    assert_eq!(n[MN2]["nt"], "glutamate");
    assert_eq!(n[MN2]["nt_source"], "verified");
    assert_eq!(n[MN2]["sign_class"], "inhibitory");
    for id in [MN1, MN4] {
        assert_eq!(n[id]["nt"], "glutamate", "{id}");
        assert_eq!(n[id]["nt_source"], "assumed-motor-neuron", "{id}");
        assert_eq!(n[id]["sign"], -1, "{id}");
        assert_eq!(n[id]["sign_class"], "inhibitory-provisional", "{id}");
        assert_eq!(n[id]["sign_provisional"], true, "{id}");
    }
    assert_eq!(n[MN1]["nt_predicted"], "gaba");
    assert_eq!(n[MN4]["nt_predicted"], "serotonin", "below the score");
    assert_eq!(n[MN3]["nt"], "octopamine");
    assert_eq!(n[MN3]["nt_source"], "predicted-aminergic");
    assert_eq!(n[MN3]["sign_class"], "modulatory");
    assert_eq!(n[MN3]["sign"], Value::Null);
    // The neuromuscular junction sign is recorded separately; an aminergic
    // efferent has no fast junction.
    for id in [MN1, MN2, MN4] {
        assert_eq!(n[id]["nmj_sign"], 1, "{id}");
    }
    assert_eq!(n[MN3]["nmj_sign"], Value::Null);
    assert!(
        n[MN3]["nmj"]
            .as_str()
            .unwrap()
            .starts_with("aminergic efferent: peripheral release of octopamine")
    );
    assert!(n[P1].get("nmj_sign").is_none());
    // Non-neurons are passive graded cells with all their synapses; a cell
    // without a class stays a neuron.
    assert_eq!(n[G1]["type"], "Glia:passive");
    assert_eq!(n[G1]["passive"], "Glia:passive");
    assert_eq!(n[T1]["type"], "Trachea:passive");
    assert_eq!(n[NN1]["type"], "NotANeuron:passive");
    assert_eq!(
        n[NN1]["sign"], 1,
        "a passive cell keeps its transmitter's sign"
    );
    assert!(n[U1].get("passive").is_none());
    assert_eq!(n[U1]["type"], "unknown:unknown");
    assert_eq!(n[P1]["type"], "IN:ACh");
    assert_eq!(n[D1]["type"], "DN:ACh");
    assert_eq!(n[S1]["type"], "SN:proprioception:ACh");
    assert_eq!(n[MN1]["type"], "MN:leg");
    assert_eq!(n[P7]["type"], "AN:ACh");
    assert_eq!(n[P1]["position_kind"], "measured");
    assert_eq!(n[P1]["position"], serde_json::json!([400.0, 800.0, 450.0]));
    // Every edge, whatever its count or ends, with its presynaptic sign.
    let e = edge_signs(&doc);
    let k = |a: &str, b: &str| (a.to_string(), b.to_string());
    for (a, b, _) in edges() {
        assert!(e.contains_key(&k(a, b)), "{a} -> {b}");
    }
    assert_eq!(e[&k(P1, MN1)], 1);
    assert_eq!(e[&k(P2, MN1)], -1);
    assert_eq!(e[&k(P3, MN2)], -1);
    assert_eq!(e[&k(P8, MN2)], -1);
    assert_eq!(e[&k(D1, MN1)], 1, "direct descending -> motor");
    assert_eq!(e[&k(MN1, P1)], -1, "motor-neuron central output");
    assert_eq!(e[&k(P1, D1)], 1, "onto a stimulated cell");
    assert_eq!(e[&k(P2, P1)], -1, "two synapses");
    assert_eq!(e[&k(D2, P2)], 1, "three synapses");
    assert_eq!(e[&k(P5, MN2)], "modulatory");
    assert_eq!(e[&k(O1, P2)], "modulatory");
    assert_eq!(e[&k(H1, P4)], -1);
    assert_eq!(e[&k(G1, P6)], 1);
    assert_eq!(e[&k(P6, G1)], 1);
    let me = doc["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["pre"] == P5 && x["post"] == MN2)
        .unwrap();
    assert_eq!(me["count"], 9);
    assert_eq!(me["transmitter"], "dopamine");
    assert!(me.get("sign").is_none());
    assert_eq!(e[&k(&format!("stim_{D1}"), D1)], 20.0);
    assert_eq!(e[&k(MN1, &format!("readout_{MN1}"))], 20.0);
    assert_eq!(e.len(), CONNECTIONS + 4 + 2);
    let pe = doc["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["pre"] == P1 && x["post"] == MN1)
        .unwrap();
    assert_eq!(pe["count"], 10);
    // Report: 100 % retention in every category, counts, view input share.
    let r = &x.report;
    for (cat, row) in r["retention"].as_object().unwrap() {
        assert_eq!(row["retention"], "100.000 %", "{cat}");
    }
    assert_eq!(r["retention"]["neurons: motor"]["output"], 4);
    assert_eq!(
        r["retention"]["connections (distinct pre -> post)"]["output"],
        CONNECTIONS
    );
    assert_eq!(r["edges"]["synapses"], SYNAPSES);
    assert_eq!(r["edges"]["connections"], CONNECTIONS);
    assert_eq!(r["edges"]["modulatory"], 2);
    assert_eq!(r["counts"]["neurons"], 25);
    assert_eq!(r["counts"]["view"]["context"], 14);
    // Sign classes, provisional and modulatory cells in the ledger.
    let ret = &r["retention"];
    assert_eq!(
        ret["neurons with a provisional sign (transmitter unknown or assumed)"]["output"],
        6
    );
    assert_eq!(
        ret["neurons recorded modulatory (signs.modulatory)"]["output"],
        3
    );
    assert_eq!(
        ret["synapses from modulatory cells (modulatory edges)"]["output"],
        13
    );
    assert_eq!(
        ret["non-neurons imported as passive graded cells"]["output"],
        3
    );
    assert!(
        ret["neurons: glia"]["note"]
            .as_str()
            .unwrap()
            .contains("Glia:passive")
    );
    let c = &r["sign_classes"]["classes"];
    assert_eq!(c["excitatory"]["neurons"], 11);
    assert_eq!(c["inhibitory"]["neurons"], 5);
    assert_eq!(c["modulatory"]["neurons"], 3);
    assert_eq!(c["modulatory"]["synapses"], 13);
    assert_eq!(c["excitatory-provisional"]["neurons"], 4);
    assert_eq!(c["inhibitory-provisional"]["neurons"], 2);
    let m = &r["motor"];
    assert_eq!(m["cells"], 4);
    assert_eq!(m["by_basis"]["verified"]["glutamate"], 1);
    assert_eq!(m["by_basis"]["predicted-aminergic"]["octopamine"], 1);
    assert_eq!(m["by_basis"]["assumed-motor-neuron"]["glutamate"], 2);
    assert_eq!(m["predictions_not_used"]["gaba"], 1);
    assert_eq!(m["predictions_not_used"]["serotonin"], 1);
    let md = &r["sign_classes"]["modulatory"];
    assert_eq!(md["min_score"], 0.8);
    assert_eq!(md["cells_by_basis"]["predicted"]["dopamine"], 1);
    assert_eq!(md["cells_by_basis"]["predicted"]["octopamine"], 1);
    assert_eq!(md["cells_by_basis"]["predicted-aminergic"]["octopamine"], 1);
    assert_eq!(md["predictions_below_min_score"], serde_json::json!({}));
    assert_eq!(m["sign_classes"]["inhibitory-provisional"], 2);
    assert_eq!(m["nmj"]["sign"], 1);
    let total: u64 = c
        .as_object()
        .unwrap()
        .values()
        .map(|v| v["synapses"].as_u64().unwrap())
        .sum();
    assert_eq!(total, SYNAPSES);
    assert_eq!(r["passive"]["Glia:passive"]["cells"], 1);
    assert_eq!(r["cells_without_class"]["count"], 1);
    assert_eq!(r["cells_without_class"]["ids"][0], U1);
    assert_eq!(r["counts"]["nodes"]["electrodes"], 4);
    let share = &r["view_input_share"]["motor"];
    // MN1: 10 + 5 + 8 from viewed cells of 57 (P4 and P7 are context);
    // MN2: all 27 from viewed cells.
    assert!((share["min"].as_f64().unwrap() - 23.0 / 57.0).abs() < 1e-12);
    assert!((share["max"].as_f64().unwrap() - 1.0).abs() < 1e-12);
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
    // Dynamics declaration: one type per dynamics class present.
    let dy = &doc["dynamics"];
    assert_eq!(dy["weight_conversion"], "count-sign-scale");
    assert_eq!(dy["scale"], config().dynamics.scale);
    let av = dy["assumption_version"].as_str().unwrap();
    assert!(av.contains("glu-inh") && av.contains("/complete/"), "{av}");
    assert!(
        av.contains("his-inh") && av.contains("mod-dopamine+octopamine"),
        "{av}"
    );
    assert!(
        av.contains("+tyramine-score0.8,mn-glutamate(provisional)-nmj-exc"),
        "{av}"
    );
    let types: Vec<&String> = dy["cell_types"].as_object().unwrap().keys().collect();
    assert_eq!(
        types,
        vec![
            "AN:ACh",
            "AN:octopamine",
            "DN:ACh",
            "DN:unknown",
            "Glia:passive",
            "IN:ACh",
            "IN:GABA",
            "IN:Glu",
            "IN:dopamine",
            "IN:histamine",
            "MN-readout",
            "MN:Glu",
            "MN:leg",
            "MN:octopamine",
            "NotANeuron:passive",
            "SN:proprioception:ACh",
            "Trachea:passive",
            "sensory:ACh",
            "unknown:unknown"
        ]
    );
    assert_eq!(dy["cell_types"]["IN:GABA"]["izh_preset"], "RS");
    let g = &dy["cell_types"]["Glia:passive"];
    assert_eq!(g["graded_enabled"], true);
    assert_eq!(g["tonic_current"], 0.0);
    assert_eq!(dy["cell_types"]["IN:ACh"]["graded_enabled"], false);
}

#[test]
fn an_edge_naming_an_unknown_cell_fails_the_import() {
    // Negative control: the retention check must refuse an output that
    // holds fewer synapses than the source.
    let dir = tempfile::tempdir().unwrap();
    let err = try_run(&config(), dir.path(), &[(UNKNOWN, MN1, 50)])
        .err()
        .expect("an incomplete import must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("incomplete import"), "{msg}");
    assert!(
        msg.contains("synapses from (id not in the metadata): 50 of 50 missing"),
        "{msg}"
    );
}

#[test]
fn exclusion_and_selection_configs_are_refused() {
    for k in ["other", "glutamate", "histamine", "motor.nmj"] {
        let mut cfg = config();
        match k {
            "other" => cfg.signs.other = SignRule::Exclude,
            "glutamate" => cfg.signs.glutamate = SignRule::Exclude,
            "histamine" => cfg.signs.histamine = SignRule::Exclude,
            _ => cfg.signs.motor.nmj = SignRule::Exclude,
        }
        let e = cfg.validate().unwrap_err().to_string();
        assert!(
            e.contains(&format!("signs.{k}")) && e.contains("keeps all"),
            "{e}"
        );
    }
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/connectome/banc_v888_leg_t1.toml"
    ))
    .unwrap()
    .replace("schema_version = 2", "schema_version = 1");
    let e = ExtractConfig::parse(&text).unwrap_err().to_string();
    assert!(e.contains("dropped every"), "{e}");
    // A fast transmitter cannot be listed as modulatory.
    let mut cfg = config();
    cfg.signs.modulatory.push("histamine".into());
    assert!(cfg.validate().is_err());
}

/// Review A5: a real schema-1 configuration (origin/main's T1 extract)
/// reaches the migration message, not a strict-parse unknown-field error.
#[test]
fn a_real_schema1_config_gets_the_migration_message() {
    let text = include_str!("fixtures/banc_v888_leg_t1.schema1.toml");
    let e = ExtractConfig::parse(text).unwrap_err().to_string();
    assert!(e.contains("schema_version 1"), "{e}");
    assert!(
        e.contains("rename [selection]") && e.contains("drop motor_mode"),
        "{e}"
    );
    assert!(!e.contains("unknown field"), "{e}");
    // Bumped to 2 with its schema-1 tables still in place: also recognised.
    let bumped = text.replace("schema_version = 1", "schema_version = 2");
    let e = ExtractConfig::parse(&bumped).unwrap_err().to_string();
    assert!(
        e.contains("schema-1 tables") && e.contains("selection"),
        "{e}"
    );
    assert!(e.contains("rename [selection]"), "{e}");
}

/// Review A7: the view's thresholds apply to a connection's summed count,
/// not to single edge-list rows of the pair.
#[test]
fn view_thresholds_apply_to_summed_connections() {
    let mut cfg = config();
    cfg.view.hidden.premotor_min_synapses = 6;
    // P2 -> MN1 has 5 synapses: below 6, P2 is context.
    let x = run(&cfg, tempfile::tempdir().unwrap().path());
    assert_eq!(by_id(&x.doc())[P2]["view"], "context");
    // A second row of the same pair (1 synapse): neither row reaches 6, the
    // connection (6) does, so P2 is shown.
    let dir = tempfile::tempdir().unwrap();
    let x = try_run(&cfg, dir.path(), &[(P2, MN1, 1)]).unwrap();
    let doc = x.doc();
    assert_eq!(by_id(&doc)[P2]["view"], "show");
    let pe = doc["edges"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["pre"] == P2 && e["post"] == MN1)
        .unwrap();
    assert_eq!(pe["count"], 6, "rows of one pair are one connection");
    assert_eq!(x.report["edges"]["connections"], CONNECTIONS);
    assert_eq!(x.report["edges"]["rows_with_synapses"], CONNECTIONS + 1);
}

#[test]
fn conversion_is_deterministic() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let x = run(&config(), a.path());
    let y = run(&config(), b.path());
    assert_eq!(
        serde_json::to_string(&x.doc()).unwrap(),
        serde_json::to_string(&y.doc()).unwrap()
    );
    // The streamed document is the same document.
    let mut buf = Vec::new();
    x.write_doc(&mut buf).unwrap();
    let streamed: Value = serde_json::from_slice(&buf).unwrap();
    assert_eq!(streamed, x.doc());
}

#[test]
fn glutamate_rule_is_switchable() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.signs.glutamate = SignRule::Excitatory;
    let x = run(&cfg, dir.path());
    let doc = x.doc();
    let e = edge_signs(&doc);
    assert_eq!(e[&(P3.to_string(), MN2.to_string())], 1);
    let av_exc = doc["dynamics"]["assumption_version"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(av_exc.contains("glu-exc"));
    assert_ne!(
        run(&config(), tempfile::tempdir().unwrap().path()).doc()["dynamics"]["assumption_version"],
        av_exc.as_str()
    );
    // Excluding a transmitter would drop its cells: refused.
    cfg.signs.glutamate = SignRule::Exclude;
    let dir2 = tempfile::tempdir().unwrap();
    assert!(try_run(&cfg, dir2.path(), &[]).is_err());
}

#[test]
fn view_thresholds_change_the_view_not_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    for v in [
        &mut cfg.view.hidden.premotor_min_synapses,
        &mut cfg.view.inputs.descending_min_synapses,
        &mut cfg.view.inputs.sensory_min_synapses,
    ] {
        *v = 6;
    }
    let x = run(&cfg, dir.path());
    let doc = x.doc();
    let n = by_id(&doc);
    // P2 -> MN1 (5) and S4 -> MN2 (5) fall below 6: out of the view, still
    // in the network with all their synapses.
    assert_eq!(n[P2]["view"], "context");
    assert_eq!(n[S4]["view"], "context");
    assert!(!n.contains_key(&format!("stim_{S4}")));
    assert_eq!(n[P1]["view"], "show");
    assert_eq!(x.report["counts"]["neurons"], 25);
    assert_eq!(x.report["edges"]["synapses"], SYNAPSES);
    assert!(edge_signs(&doc).contains_key(&(S4.to_string(), MN2.to_string())));
}

#[test]
fn suite_resolves_drivers_by_cell_type() {
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let spec = suite::ContractSpec::parse(&format!(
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
drive = [{{ cell_type = "DNg100" }}, {{ cell_type = "MDN", optional = true }}]
[[task]]
id = "feco"
drive = [{{ group = "sensory", peripheral_target_type = "chordotonal_organ", side = "left", value = 0.3 }}]
[[task]]
id = "rest"
family = "quiescence"
[[task]]
id = "byid"
drive = [{{ id = "{S4}" }}]
"#
        ),
    )
    .unwrap();
    let doc = x.doc();
    let (text, res) = suite::generate(&spec, &doc, "abc").unwrap();
    // Drivers are the electrode inputs of the stimulated cells.
    assert_eq!(res[0].drivers.len(), 1);
    assert_eq!(res[0].drivers[0].0, format!("stim_{D1}"));
    assert_eq!(res[0].missing, vec!["cell_type=MDN".to_string()]);
    assert_eq!(res[1].drivers[0].0, format!("stim_{S1}"));
    assert_eq!(
        res[3].drivers[0].0,
        format!("stim_{S4}"),
        "drive by cell id"
    );
    assert!(text.contains(&format!("channel = \"stim_{D1}\"")));
    assert!(text.contains(&format!("output = \"readout_{MN1}\"")));
    assert!(text.contains("op = \"within-reference\", amount = 0.1, value = 0.02"));
    let parsed: toml::Value = toml::from_str(&text).unwrap();
    assert_eq!(parsed["task"].as_array().unwrap().len(), 4);
    // A required driver that matches nothing is an error.
    let mut bad = spec.clone();
    bad.tasks[0].drive[1].optional = false;
    assert!(suite::generate(&bad, &doc, "abc").is_err());
}

#[cfg(feature = "explorer-check")]
#[test]
fn explorer_importer_accepts_and_compiles_the_extract() {
    use aarnn_explorer::model::{Capability, Role, from_sparse};
    let dir = tempfile::tempdir().unwrap();
    let x = run(&config(), dir.path());
    let raw = serde_json::to_string(&x.doc()).unwrap();
    let (topo, snap) = from_sparse(&raw, 200_000, 100_000_000).unwrap();
    assert_eq!(topo.capability, Capability::DeclaredColdStart);
    assert!(snap.is_some());
    assert_eq!(topo.count(Role::Sensory), 4);
    assert_eq!(topo.count(Role::Hidden), 25);
    assert_eq!(topo.count(Role::Output), 2);
    // Every connection is in the topology, modulatory edges included.
    assert_eq!(topo.synapses.len(), CONNECTIONS + 4 + 2);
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

/// Motor neurons are all kept; only a verified transmitter or a confident
/// monoamine prediction moves one off the assumed glutamate, and the
/// neuromuscular junction sign is separate from the central one. The
/// monoamine score threshold applies to every cell.
#[test]
fn motor_neurons_take_verified_or_confident_aminergic_transmitters() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    // Above the 0.9 of MN3, P5 and O1: no monoamine prediction is taken.
    cfg.signs.modulatory_min_score = 0.95;
    let x = run(&cfg, dir.path());
    let n = by_id(&x.doc());
    assert_eq!(n[MN3]["nt_source"], "assumed-motor-neuron");
    assert_eq!(n[MN3]["sign_class"], "inhibitory-provisional");
    assert_eq!(n[MN3]["type"], "MN:Glu");
    assert_eq!(x.report["motor"]["cells"], 4);
    assert_eq!(x.report["retention"]["neurons: motor"]["output"], 4);
    // Every other cell too: a monoamine prediction below the score names no
    // transmitter. The cell is kept, provisional under signs.other, and
    // records the prediction; its type is not named after the monoamine.
    for (id, p) in [(P5, "dopamine"), (O1, "octopamine")] {
        assert_eq!(n[id]["nt"], "unknown", "{id}");
        assert_eq!(n[id]["nt_source"], "predicted-monoamine-below-score");
        assert_eq!(n[id]["nt_predicted"], p);
        assert_eq!(n[id]["nt_score"], 0.9);
        assert_eq!(n[id]["sign_class"], "excitatory-provisional");
        assert_eq!(n[id]["transmission"], "fast");
        assert!(
            n[id]["type"].as_str().unwrap().ends_with(":unknown"),
            "{id}"
        );
        assert!(
            n[id]["sign_source"]
                .as_str()
                .unwrap()
                .contains(&format!("prediction {p} below signs.modulatory_min_score")),
            "{id}"
        );
    }
    let md = &x.report["sign_classes"]["modulatory"];
    assert_eq!(md["predictions_below_min_score"]["dopamine"], 1);
    assert_eq!(md["predictions_below_min_score"]["octopamine"], 1);
    let c = &x.report["sign_classes"]["classes"];
    assert_eq!(c["modulatory"]["neurons"], 0);
    assert_eq!(c["modulatory"]["synapses"], 0);
    // A verified monoamine is taken whatever its score.
    let mut cfg = config();
    cfg.signs.modulatory_min_score = 1.0;
    let dir = tempfile::tempdir().unwrap();
    let mut rows = fixture_rows();
    for r in &mut rows {
        if r.id == P5 {
            r.verified = "dopamine";
            r.score = 0.1;
        }
    }
    let n = by_id(&try_run_rows(&cfg, dir.path(), &rows, &[]).unwrap().doc());
    assert_eq!(n[P5]["nt_source"], "verified");
    assert_eq!(n[P5]["sign_class"], "modulatory");
    // An inhibitory NMJ flips the readout relay, not the central sign. With
    // the middle leg recorded too, MN3 (an aminergic efferent) gets a
    // readout that records its spikes whatever the NMJ rule.
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.signs.motor.nmj = SignRule::Inhibitory;
    cfg.view.legs.push("middle_leg".into());
    let doc = run(&cfg, dir.path()).doc();
    let n = by_id(&doc);
    assert_eq!(n[MN1]["nmj_sign"], -1);
    assert_eq!(n[MN1]["sign"], -1);
    assert_eq!(n[MN2]["sign_class"], "inhibitory");
    assert_eq!(n[MN3]["nmj_sign"], Value::Null);
    let e = edge_signs(&doc);
    assert_eq!(e[&(MN1.to_string(), format!("readout_{MN1}"))], -20.0);
    assert_eq!(e[&(MN3.to_string(), format!("readout_{MN3}"))], 20.0);
    // The assumed transmitter needs a fast sign rule of its own.
    let mut cfg = config();
    cfg.signs.motor.assumed_transmitter = "octopamine".into();
    let err = cfg.validate().unwrap_err().to_string();
    assert!(err.contains("signs.motor.assumed_transmitter"), "{err}");
}
