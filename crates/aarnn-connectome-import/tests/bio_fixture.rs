// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! End-to-end fly bio import of a small BANC-shaped release (real Arrow IPC
//! files) through the full path: every cell is a neuron, every edge-list
//! synapse is in the written matrix, glia are graded (non-spiking) cells,
//! and an edge naming a body outside the neuron table fails the import
//! (negative control) unless fragment accounting is declared, in which case
//! its synapses are accounted in the ledger and the sidecar.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aarnn_connectome_import::bio::{self, BioConfig, FragmentPolicy, Sources};
use aarnn_connectome_import::csr::MatrixFormat;
use aarnn_connectome_import::dataset::Kind;
use arrow_array::{ArrayRef, Float64Array, Int32Array, RecordBatch, StringArray};
use arrow_ipc::writer::FileWriter;
use arrow_schema::{DataType, Field, Schema};
use serde_json::Value;

const MN_L: &str = "720575941000000001";
const MN_R: &str = "720575941000000003";
const IN_ACH: &str = "720575941000000005";
const IN_GABA: &str = "720575941000000007";
const GLIA: &str = "720575941000000009";
const FECO: &str = "720575941000000011";
const ORN: &str = "720575941000000013";
const DN: &str = "720575941000000015";
const UNANNOTATED: &str = "720575941000000017";
const ROUGH: &str = "720575941000000019";
const PN: &str = "720575941000000021";
const FRAGMENT: &str = "720575949999999999";

/// (id, proofread, super_class, cell_class, cell_sub_class, cell_type,
/// side, body_part_sensory, body_part_effector, nt)
type Row = (
    &'static str,
    bool,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
);

fn cells() -> Vec<Row> {
    let vi = "ventral_nerve_cord_intrinsic";
    vec![
        (
            MN_L,
            true,
            "motor",
            "",
            "",
            "tibia_flexor",
            "left",
            "",
            "front_leg",
            "glutamate",
        ),
        (
            MN_R,
            true,
            "motor",
            "",
            "",
            "tibia_flexor",
            "right",
            "",
            "front_leg",
            "glutamate",
        ),
        (
            IN_ACH,
            true,
            vi,
            "",
            "",
            "IN01",
            "left",
            "",
            "",
            "acetylcholine",
        ),
        (IN_GABA, true, vi, "", "", "IN02", "left", "", "", "gaba"),
        (GLIA, true, "glia", "", "", "", "left", "", "", ""),
        (
            FECO,
            true,
            "sensory",
            "chordotonal_organ_neuron",
            "front_leg_claw_chord",
            "",
            "left",
            "front_leg",
            "",
            "acetylcholine",
        ),
        (
            ORN,
            true,
            "sensory",
            "olfactory_receptor_neuron",
            "",
            "ORN_DA1",
            "left",
            "antenna",
            "",
            "acetylcholine",
        ),
        (
            DN,
            true,
            "descending",
            "",
            "",
            "DNg100",
            "left",
            "",
            "",
            "acetylcholine",
        ),
        (UNANNOTATED, false, "", "", "", "", "", "", "", ""),
        (
            ROUGH,
            false,
            vi,
            "",
            "",
            "",
            "right",
            "",
            "",
            "acetylcholine",
        ),
        (
            PN,
            true,
            "central_brain_intrinsic",
            "antennal_lobe_projection_neuron",
            "uniglomerular_projection_neuron",
            "DA1_lPN",
            "left",
            "",
            "",
            "acetylcholine",
        ),
    ]
}

/// Every edge has a fixture purpose: onto sensory cells, MN central outputs,
/// sensory -> MN, glia in and out, a self-connection, single synapses.
fn edges() -> Vec<(&'static str, &'static str, i32)> {
    vec![
        (IN_ACH, MN_L, 10),
        (IN_GABA, MN_L, 4),
        (IN_GABA, MN_R, 1),
        (FECO, IN_ACH, 6),
        (FECO, MN_L, 3),
        (ORN, IN_ACH, 2),
        (DN, IN_ACH, 7),
        (DN, MN_R, 5),
        (MN_L, IN_GABA, 2),
        (IN_ACH, FECO, 1),
        (IN_GABA, ORN, 3),
        (GLIA, IN_ACH, 2),
        (IN_ACH, GLIA, 4),
        (UNANNOTATED, ROUGH, 1),
        (ROUGH, UNANNOTATED, 9),
        (IN_ACH, IN_ACH, 2),
        (ORN, PN, 23),
        (IN_ACH, PN, 7),
    ]
}

fn write(path: &Path, batch: RecordBatch) {
    let f = std::fs::File::create(path).unwrap();
    let mut w = FileWriter::try_new(f, &batch.schema()).unwrap();
    w.write(&batch).unwrap();
    w.finish().unwrap();
}

fn fixture(dir: &Path, extra: &[(&'static str, &'static str, i32)]) -> (PathBuf, PathBuf) {
    let rows = cells();
    let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let cols_s: Vec<(&str, Vec<Option<String>>)> = vec![
        ("banc_888_id", rows.iter().map(|r| opt(r.0)).collect()),
        (
            "proofread",
            rows.iter()
                .map(|r| Some(if r.1 { "TRUE" } else { "FALSE" }.to_string()))
                .collect(),
        ),
        ("super_class", rows.iter().map(|r| opt(r.2)).collect()),
        ("cell_class", rows.iter().map(|r| opt(r.3)).collect()),
        ("cell_sub_class", rows.iter().map(|r| opt(r.4)).collect()),
        ("cell_type", rows.iter().map(|r| opt(r.5)).collect()),
        ("side", rows.iter().map(|r| opt(r.6)).collect()),
        ("body_part_sensory", rows.iter().map(|r| opt(r.7)).collect()),
        (
            "body_part_effector",
            rows.iter().map(|r| opt(r.8)).collect(),
        ),
        (
            "neurotransmitter_predicted",
            rows.iter().map(|r| opt(r.9)).collect(),
        ),
        (
            "position",
            (0..rows.len())
                .map(|k| Some(format!("{}, {}, {}", 1000 + 10 * k, 2000, 30)))
                .collect(),
        ),
    ];
    let mut fields: Vec<Field> = cols_s
        .iter()
        .map(|(n, _)| Field::new(*n, DataType::Utf8, true))
        .collect();
    fields.push(Field::new(
        "neurotransmitter_score",
        DataType::Float64,
        true,
    ));
    let mut cols: Vec<ArrayRef> = cols_s
        .into_iter()
        .map(|(_, v)| Arc::new(StringArray::from(v)) as ArrayRef)
        .collect();
    cols.push(Arc::new(Float64Array::from(vec![Some(0.9); rows.len()])));
    let meta = dir.join("banc_888_meta.feather");
    write(
        &meta,
        RecordBatch::try_new(Arc::new(Schema::new(fields)), cols).unwrap(),
    );
    let mut e = edges();
    e.extend_from_slice(extra);
    let schema = Schema::new(vec![
        Field::new("pre", DataType::Utf8, false),
        Field::new("post", DataType::Utf8, false),
        Field::new("count", DataType::Int32, false),
    ]);
    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(e.iter().map(|x| x.0).collect::<Vec<_>>())),
        Arc::new(StringArray::from(e.iter().map(|x| x.1).collect::<Vec<_>>())),
        Arc::new(Int32Array::from(e.iter().map(|x| x.2).collect::<Vec<_>>())),
    ];
    let ep = dir.join("banc_888_edgelist_simple_v3.feather");
    write(&ep, RecordBatch::try_new(Arc::new(schema), cols).unwrap());
    (meta, ep)
}

/// The shipped BANC config without the eye section (the fixture has no
/// optic lobe).
fn config() -> BioConfig {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/connectome/drosophila_banc_bio.toml"
    ))
    .unwrap();
    let mut v: toml::Value = toml::from_str(&text).unwrap();
    v.as_table_mut().unwrap().remove("vision");
    let mut c = BioConfig::parse(&toml::to_string(&v).unwrap()).unwrap();
    // The weight per synapse as configured; the calibrated one has its own
    // test.
    c.dynamics.unitary_orn_pn_weight = None;
    // Likewise the per-class PN input (the shipped KC class calibrates on
    // uniglomerular PN -> KC edges, which the fixture does not have); it has
    // its own test.
    for s in &mut c.spiking {
        s.unitary_pn_input = None;
    }
    c
}

fn run(
    cfg: &BioConfig,
    dir: &Path,
    extra: &[(&'static str, &'static str, i32)],
) -> anyhow::Result<(bio::BioOutput, Value)> {
    let (meta, edges) = fixture(dir, extra);
    let channels = PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv"
    ));
    let out = dir.join("fly.snapshot.json");
    let o = bio::run(
        cfg,
        &Sources {
            kind: Kind::Banc,
            channels: &channels,
            meta: &meta,
            nts: None,
            edges: &edges,
            xref_banc: None,
            afferent_bindings: None,
            field_assignments: None,
        },
        &out,
        MatrixFormat::Csr,
    )?;
    let snap: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    Ok((o, snap))
}

/// (post, pre) -> value of a CSR matrix.
fn csr_map(m: &Value) -> BTreeMap<(u64, u64), f64> {
    let c = &m["csr"];
    let ip = c["indptr"].as_array().unwrap();
    let ix = c["indices"].as_array().unwrap();
    let v = c["values"].as_array().unwrap();
    let mut out = BTreeMap::new();
    for r in 0..ip.len() - 1 {
        for k in ip[r].as_u64().unwrap()..ip[r + 1].as_u64().unwrap() {
            let k = k as usize;
            out.insert((r as u64, ix[k].as_u64().unwrap()), v[k].as_f64().unwrap());
        }
    }
    out
}

#[test]
fn every_cell_and_synapse_is_imported_and_glia_are_graded() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config();
    let (o, snap) = run(&cfg, dir.path(), &[]).unwrap();
    let r = &o.report;
    // Retention: 100 % in every category, counted from the written matrix.
    for (cat, row) in r["retention"].as_object().unwrap() {
        assert_eq!(row["retention"], "100.000 %", "{cat}");
    }
    assert_eq!(r["retention"]["neurons: glia"]["output"], 1);
    assert_eq!(r["retention"]["neurons: unannotated"]["output"], 1);
    let total: u64 = edges().iter().map(|e| e.2 as u64).sum();
    assert_eq!(r["edges"]["synapses"], total);
    assert_eq!(r["edges"]["connections"], edges().len());
    // Every cell is a hidden neuron, in release order (hidden == row).
    let hidden = snap["connectome_labels"]["hidden_nodes"]
        .as_array()
        .unwrap();
    assert_eq!(hidden.len(), cells().len());
    for (k, c) in cells().iter().enumerate() {
        assert!(
            hidden[k].as_str().unwrap().ends_with(&format!(":{}", c.0)),
            "{k}: {}",
            hidden[k]
        );
    }
    assert_eq!(snap["net"]["num_hidden_per_layer_initial"], cells().len());
    // Every edge is one entry of w_hh_rec (rows = post, cols = pre) with
    // weight count x scale x sign(pre) x the post cell's input-resistance
    // gain: n_ref / max(input synapses, floor) on spiking central cells, 1 on
    // sensory afferents and graded classes (here the glia), the sized cells'
    // median on bodies of unknown completeness (here the unannotated one).
    let idx = |id: &str| cells().iter().position(|c| c.0 == id).unwrap() as u64;
    let w = csr_map(&snap["w_hh_rec"][0]);
    assert_eq!(w.len(), edges().len());
    let scale = cfg.dynamics.scale;
    let ir = &r["input_resistance"];
    assert_eq!(ir["enabled"], true);
    let n_ref = ir["n_ref"].as_f64().unwrap();
    let floor = ir["floor_input_synapses"].as_f64().unwrap();
    let mut in_syn: BTreeMap<&str, f64> = BTreeMap::new();
    for (_, post, c) in edges() {
        *in_syn.entry(post).or_default() += f64::from(c);
    }
    // The unannotated body (unknown completeness) gets the smaller of its own
    // gain and the median gain of the sized spiking cells.
    let sized = |post: &str| n_ref / in_syn.get(post).copied().unwrap_or(0.0).max(floor);
    let mut sized_gains: Vec<f64> = cells()
        .iter()
        .filter(|c| !c.2.starts_with("sensory") && c.0 != GLIA && c.0 != UNANNOTATED)
        .map(|c| sized(c.0))
        .collect();
    sized_gains.sort_by(f64::total_cmp);
    let typical = sized_gains[sized_gains.len() / 2];
    assert_eq!(ir["unknown_size"]["cells"], 1);
    assert!((ir["unknown_size"]["gain"].as_f64().unwrap() - typical).abs() < 1e-12);
    let gain = |post: &str| {
        let row = cells().into_iter().find(|c| c.0 == post).unwrap();
        if row.2.starts_with("sensory") || post == GLIA {
            1.0
        } else if post == UNANNOTATED {
            sized(post).min(typical)
        } else {
            sized(post)
        }
    };
    for (pre, post, c) in edges() {
        let v = w[&(idx(post), idx(pre))];
        let want = f64::from(c) * scale * gain(post);
        assert!(
            (v.abs() - want).abs() < 1e-12 * want.max(1.0),
            "{pre} -> {post}: {v} vs {want}"
        );
    }
    // Without the scaling every weight is count x scale x sign(pre).
    let mut flat = cfg.clone();
    flat.dynamics.input_resistance_scaling = false;
    let dir_flat = tempfile::tempdir().unwrap();
    let (_, snap_flat) = run(&flat, dir_flat.path(), &[]).unwrap();
    let wf = csr_map(&snap_flat["w_hh_rec"][0]);
    for (pre, post, c) in edges() {
        let v = wf[&(idx(post), idx(pre))];
        assert!(
            (v.abs() - f64::from(c) * scale).abs() < 1e-12,
            "{pre} -> {post}: {v}"
        );
    }
    // A graded class can opt in to the input-resistance gain (the visual
    // classes do): here the glia, onto which IN_ACH makes 4 synapses.
    let mut opt = cfg.clone();
    opt.graded
        .iter_mut()
        .find(|g| g.name == "Glia:passive")
        .unwrap()
        .input_resistance = true;
    let dir_opt = tempfile::tempdir().unwrap();
    let (_, snap_opt) = run(&opt, dir_opt.path(), &[]).unwrap();
    let wo = csr_map(&snap_opt["w_hh_rec"][0]);
    let want = 4.0 * scale * sized(GLIA);
    let v = wo[&(idx(GLIA), idx(IN_ACH))];
    assert!((v - want).abs() < 1e-12 * want.max(1.0), "{v} vs {want}");
    assert!((w[&(idx(GLIA), idx(IN_ACH))] - 4.0 * scale).abs() < 1e-12);
    // Channel nodes: transduction without short-term depression.
    let types = snap["net"]["neuron_types"].as_array().unwrap();
    let tr = types
        .iter()
        .find(|t| t["name"] == "Sensory:transduction")
        .expect("transduction type");
    assert_eq!(tr["bio_params"]["stp_u"], 1.0);
    let sensory_nodes = snap["topo"]["sensory_nodes"].as_array().unwrap();
    assert!(!sensory_nodes.is_empty());
    assert!(
        sensory_nodes
            .iter()
            .all(|n| n["type_name"] == "Sensory:transduction")
    );
    assert!(w[&(idx(MN_L), idx(IN_GABA))] < 0.0, "GABA is inhibitory");
    assert!(w[&(idx(MN_L), idx(IN_ACH))] > 0.0, "ACh is excitatory");
    // Sensory cells drive from their channel and keep their own inputs.
    assert!(w.contains_key(&(idx(FECO), idx(IN_ACH))));
    assert!(w.contains_key(&(idx(ORN), idx(IN_GABA))));
    // Glia: a graded (non-spiking) type, all synapses kept.
    let layers = snap["topo"]["layers"][0].as_array().unwrap();
    assert_eq!(layers[idx(GLIA) as usize]["type_name"], "Glia:passive");
    let types = snap["net"]["neuron_types"].as_array().unwrap();
    let g = types.iter().find(|t| t["name"] == "Glia:passive").unwrap();
    assert_eq!(g["bio_params"]["graded_enabled"], true);
    assert_eq!(
        r["intrinsic_drive"]["tonic_by_graded_class"]["Glia:passive"]["cells"],
        1
    );
    assert!(w.contains_key(&(idx(IN_ACH), idx(GLIA))));
    assert!(w.contains_key(&(idx(GLIA), idx(IN_ACH))));
    // The ORN type is a labelled input channel.
    let orn = &r["sensory"]["olfactory_receptor_types"];
    let k = orn
        .as_object()
        .unwrap()
        .keys()
        .find(|k| k.ends_with("ORN_DA1"))
        .unwrap()
        .clone();
    assert_eq!(orn[&k]["cells_with_a_channel"], 1);
    assert_eq!(r["fragments"]["policy"], "error");
}

#[test]
fn a_unitary_connection_calibrates_the_weight_per_synapse() {
    let idx = |id: &str| cells().iter().position(|c| c.0 == id).unwrap() as u64;
    let mut cfg = config();
    cfg.dynamics.unitary_orn_pn_weight = Some(4.6);
    cfg.dynamics.synaptic_integration = Some("separate".into());
    let dir = tempfile::tempdir().unwrap();
    let (o, snap) = run(&cfg, dir.path(), &[]).unwrap();
    // The fixture's one ORN -> PN connection (23 synapses) is the mean.
    let w = csr_map(&snap["w_hh_rec"][0]);
    let v = w[&(idx(PN), idx(ORN))];
    assert!((v - 4.6).abs() < 1e-9, "{v}");
    // Every other synapse has the same weight per synapse x gain.
    let r = &o.report["synapse_weight"];
    assert_eq!(r["pairs"], 1);
    let per = r["weight_per_synapse"].as_f64().unwrap();
    let onto_orn = w[&(idx(ORN), idx(IN_GABA))];
    assert!(
        (onto_orn + 3.0 * per).abs() < 1e-9,
        "{onto_orn}: afferents keep gain 1"
    );
    assert_eq!(snap["net"]["aarnn_synaptic_integration"], "separate");
    for (cat, row) in o.report["retention"].as_object().unwrap() {
        assert_eq!(row["retention"], "100.000 %", "{cat}");
    }
    // Unset, the network keeps the runner's default integration.
    let dir = tempfile::tempdir().unwrap();
    let mut plain = config();
    plain.dynamics.synaptic_integration = None;
    let (_, snap) = run(&plain, dir.path(), &[]).unwrap();
    assert!(snap["net"].get("aarnn_synaptic_integration").is_none());
}

#[test]
fn a_spiking_class_changes_parameters_and_no_synapse() {
    let idx = |id: &str| cells().iter().position(|c| c.0 == id).unwrap();
    let class = |extra: &str| {
        format!("name = \"Sensory:ORN\"\ntype_prefixes = [\"ORN_\"]\nwhy = \"test\"\n{extra}")
    };
    let mut cfg = config();
    cfg.spiking.clear();
    let dir = tempfile::tempdir().unwrap();
    let (_, before) = run(&cfg, dir.path(), &[]).unwrap();
    cfg.spiking = vec![
        toml::from_str(&class(
            "stp_u = 0.09\nstp_tau_rec_ms = 629.0\nstp_tau_facil_ms = 0.001\nthreshold_offset = 3.0",
        ))
        .unwrap(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (_, after) = run(&cfg, dir.path(), &[]).unwrap();
    let ty = |s: &Value, id: &str| s["topo"]["layers"][0][idx(id)]["type_name"].clone();
    assert_eq!(ty(&after, ORN), "Sensory:ORN");
    assert_eq!(ty(&after, FECO), ty(&before, FECO));
    let types = after["net"]["neuron_types"].as_array().unwrap();
    let b = &types.iter().find(|t| t["name"] == "Sensory:ORN").unwrap()["bio_params"];
    assert_eq!(b["stp_u"], 0.09);
    assert_eq!(b["stp_tau_rec_ms"], 629.0);
    assert_eq!(b["adaptive_threshold_min"], 3.0);
    assert_eq!(b["adaptive_threshold_max"], 10.0);
    assert!(b.get("graded_enabled").is_none());
    assert_eq!(
        csr_map(&before["w_hh_rec"][0]),
        csr_map(&after["w_hh_rec"][0])
    );
    assert_eq!(csr_map(&before["w_in"]), csr_map(&after["w_in"]));
}

/// A unitary PN input gives the class's mean uniglomerular PN connection that
/// weight by scaling every input of its cells by one factor; nothing else moves.
#[test]
fn a_unitary_pn_input_sets_the_mean_pn_connection_of_its_class() {
    let idx = |id: &str| cells().iter().position(|c| c.0 == id).unwrap() as u64;
    let extra = [(PN, IN_GABA, 5)];
    let mut cfg = config();
    cfg.spiking.clear();
    cfg.receptors.clear();
    let dir = tempfile::tempdir().unwrap();
    let (_, before) = run(&cfg, dir.path(), &extra).unwrap();
    cfg.spiking = vec![
        toml::from_str("name = \"X\"\ntypes = [\"IN02\"]\nwhy = \"test\"\nunitary_pn_input = 2.0")
            .unwrap(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (out, after) = run(&cfg, dir.path(), &extra).unwrap();
    let (a, b) = (
        csr_map(&before["w_hh_rec"][0]),
        csr_map(&after["w_hh_rec"][0]),
    );
    assert_eq!(a.len(), b.len());
    let pn = (idx(IN_GABA), idx(PN));
    assert!((b[&pn] - 2.0).abs() < 1e-9, "{}", b[&pn]);
    let factor = b[&pn] / a[&pn];
    let other = (idx(IN_GABA), idx(MN_L));
    assert!((b[&other] / a[&other] - factor).abs() < 1e-9);
    for (k, v) in &a {
        if k.0 != idx(IN_GABA) {
            assert_eq!(b[k], *v, "{k:?}");
        }
    }
    let r = &out.report["input_resistance"]["unitary_pn_input"]["X"];
    assert_eq!(r["pn_connections"], 1);
    assert_eq!(r["cells"], 1);
    // A class no PN reaches is refused.
    cfg.spiking = vec![
        toml::from_str("name = \"Y\"\ntypes = [\"IN01\"]\nwhy = \"test\"\nunitary_pn_input = 2.0")
            .unwrap(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let Err(err) = run(&cfg, dir.path(), &[]) else {
        panic!("a class without PN input was accepted");
    };
    let err = format!("{err:#}");
    assert!(err.contains("unitary_pn_input"), "{err}");
}

/// A receptor rule changes the effect of its synapses and nothing else: no
/// synapse is lost, and a cell of another transmitter keeps its sign.
#[test]
fn a_receptor_rule_changes_only_its_synapses() {
    let idx = |id: &str| cells().iter().position(|c| c.0 == id).unwrap();
    let mut cfg = config();
    cfg.receptors.clear();
    let dir = tempfile::tempdir().unwrap();
    let (_, before) = run(&cfg, dir.path(), &[]).unwrap();
    cfg.receptors = vec![
        toml::from_str(
            "name = \"M2-like\"\ntransmitter = \"acetylcholine\"\npre_prefixes = [\"IN\"]\n\
             post_prefixes = [\"IN\"]\neffect = -0.25\nwhy = \"test\"",
        )
        .unwrap(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (out, after) = run(&cfg, dir.path(), &[]).unwrap();
    let (a, b) = (
        csr_map(&before["w_hh_rec"][0]),
        csr_map(&after["w_hh_rec"][0]),
    );
    assert_eq!(a.len(), b.len());
    let own = (idx(IN_ACH) as u64, idx(IN_ACH) as u64);
    for (k, v) in &a {
        let want = if *k == own { -0.25 * v } else { *v };
        assert!((b[k] - want).abs() < 1e-12, "{k:?}: {} for {want}", b[k]);
    }
    let r = &out.report["receptors"][0];
    assert_eq!((&r["connections"], &r["synapses"]), (&1.into(), &2.into()));
}

#[test]
fn unusable_class_and_integration_settings_are_refused() {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../configs/connectome/drosophila_banc_bio.toml"
    ))
    .unwrap();
    let with = |f: &dyn Fn(&mut toml::Table)| {
        let mut v: toml::Table = toml::from_str(&text).unwrap();
        f(&mut v);
        BioConfig::parse(&toml::to_string(&v).unwrap())
            .err()
            .map(|e| format!("{e:#}"))
    };
    let class = |body: &'static str| {
        move |v: &mut toml::Table| {
            let c: toml::Value = toml::from_str(body).unwrap();
            v.insert("spiking".into(), toml::Value::Array(vec![c]));
        }
    };
    let e = with(&|v| {
        let r: toml::Value = toml::from_str(
            "name = \"A\"\ntransmitter = \"acetylcholine\"\npre_prefixes = [\"KC\"]\n\
             post_prefixes = [\"KC\"]\neffect = 0.0\nwhy = \"x\"",
        )
        .unwrap();
        v.insert("receptors".into(), toml::Value::Array(vec![r]));
    });
    assert!(e.unwrap().contains("non-zero"));
    assert_eq!(with(&|_| ()), None);
    let e = with(&|v| {
        v["dynamics"]
            .as_table_mut()
            .unwrap()
            .insert("synaptic_integration".into(), "both".into());
    });
    assert!(e.unwrap().contains("synaptic_integration"));
    for (body, want) in [
        ("name = \"A\"\ntypes = [\"KC\"]\nwhy = \"\"", "why"),
        ("name = \"A\"\nwhy = \"x\"", "names no type"),
        (
            "name = \"A\"\ntypes = [\"KC\"]\nwhy = \"x\"\nstp_u = 0.0",
            "stp_u",
        ),
        (
            "name = \"A\"\ntypes = [\"KC\"]\nwhy = \"x\"\nthreshold_offset = -1.0",
            "threshold_offset",
        ),
        (
            "name = \"MB:APL\"\ntypes = [\"KC\"]\nwhy = \"x\"",
            "defined twice",
        ),
    ] {
        let e = with(&class(body)).unwrap_or_default();
        assert!(e.contains(want), "{body}: {e}");
    }
}

#[test]
fn an_edge_naming_a_body_outside_the_table_fails_the_import() {
    // Negative control: the retention check refuses the missing synapses.
    let dir = tempfile::tempdir().unwrap();
    let err = run(&config(), dir.path(), &[(FRAGMENT, IN_ACH, 50)])
        .err()
        .expect("an incomplete import must fail");
    let msg = format!("{err:#}");
    assert!(msg.contains("incomplete import"), "{msg}");
    assert!(msg.contains("50 of 50 missing"), "{msg}");
}

#[test]
fn declared_fragments_are_accounted_and_kept_not_simulated() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.io.fragments = FragmentPolicy::Account;
    let (o, snap) = run(
        &cfg,
        dir.path(),
        &[(FRAGMENT, IN_ACH, 50), (MN_R, FRAGMENT, 7)],
    )
    .unwrap();
    let r = &o.report;
    let rin = &r["retention"]["unattributed_fragment_synapses: fragment -> neuron"];
    assert_eq!(rin["source"], 50);
    assert_eq!(rin["output"], 50);
    assert!(
        rin["note"]
            .as_str()
            .unwrap()
            .contains("accounted, not simulated")
    );
    assert_eq!(
        r["retention"]["unattributed_fragment_synapses: neuron -> fragment"]["output"],
        7
    );
    let f = &r["fragments"];
    assert_eq!(f["bodies_outside_the_neuron_table"], 1);
    assert_eq!(f["synapses"], 57);
    let i = cells().iter().position(|c| c.0 == IN_ACH).unwrap();
    assert_eq!(f["per_neuron"]["in"][i], 50);
    // The fragment synapses are not in the simulated network.
    assert_eq!(
        csr_map(&snap["w_hh_rec"][0]).len(),
        edges().len(),
        "fragments are not connections of the network"
    );
    for s in f["sidecar"].as_array().unwrap() {
        assert!(Path::new(s["path"].as_str().unwrap()).exists());
    }
}
