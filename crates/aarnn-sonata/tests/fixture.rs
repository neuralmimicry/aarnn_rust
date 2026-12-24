// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The SONATA reader, store, exporter, topology inference and mapping on the
//! synthetic fixture circuit (`aarnn_sonata::fixture`).

use std::collections::BTreeMap;

use aarnn_sonata::check::{roundtrip, store_from_snapshot};
use aarnn_sonata::fidelity::FidelityRequest;
use aarnn_sonata::map::{MapOptions, write_snapshot};
use aarnn_sonata::store::CircuitStore;
use aarnn_sonata::stream::EdgeChunks;
use aarnn_sonata::table::Kind;
use aarnn_sonata::topology::NeuronTopology;
use aarnn_sonata::{ImportOptions, fixture, import, inspect};
use serde_json::Value;

fn circuit() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = fixture::write(dir.path()).unwrap();
    (dir, cfg)
}

fn snapshot(store: &CircuitStore, opts: &MapOptions) -> (Value, Value) {
    let mut buf = Vec::new();
    let report = write_snapshot(store, opts, &mut buf).unwrap();
    (serde_json::from_slice(&buf).unwrap(), report)
}

fn pop<'a>(store: &'a CircuitStore, kind: Kind, name: &str) -> aarnn_sonata::store::PopRef<'a> {
    store
        .populations(kind)
        .into_iter()
        .find(|p| p.name == name)
        .unwrap_or_else(|| panic!("population {name}"))
}

#[test]
fn inspect_lists_populations_groups_and_node_sets() {
    let (_d, cfg) = circuit();
    let s = inspect(&cfg).unwrap();
    let names: Vec<&str> = s.populations.iter().map(|p| p.name.as_str()).collect();
    for n in [
        "cortex",
        "fly",
        "input",
        "cortex__cortex",
        "fly__fly",
        "input__cortex",
        "cortex__cortex__electrical",
    ] {
        assert!(names.contains(&n), "{n} missing from {names:?}");
    }
    let cc = s
        .populations
        .iter()
        .find(|p| p.name == "cortex__cortex")
        .unwrap();
    assert_eq!(cc.rows, 9);
    assert_eq!(cc.groups.len(), 2);
    assert_eq!(cc.indices.len(), 2);
    assert_eq!(s.node_sets.len(), 7);
}

#[test]
fn whole_circuit_import_merges_csv_and_keeps_every_column() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let dyn_files = store.dyn_files();
    let cortex = pop(&store, Kind::Nodes, "cortex");
    let v = store.view(&cortex, Kind::Nodes, &dyn_files);
    assert_eq!(v.n, 5);
    // @library enumeration, HDF5 strings, CSV columns, dynamics_params.
    assert_eq!(v.text(0, "mtype").as_deref(), Some("L5_TPC"));
    assert_eq!(v.text(2, "mtype").as_deref(), Some("L4_SBC"));
    assert_eq!(v.text(0, "etype").as_deref(), Some("cADpyr"));
    assert_eq!(v.text(3, "model_type").as_deref(), Some("point_process"));
    assert_eq!(v.text(4, "ei").as_deref(), Some("i"));
    assert_eq!(
        v.text(3, "model_template").as_deref(),
        Some("nest:iaf_psc_alpha")
    );
    let dp = |i: usize, n: &str| v.dyn_param(i, n).and_then(|x| x.num());
    assert!((dp(2, "input_resistance").unwrap() - 310.0).abs() < 1e-4);
    // Point neuron parameters from the CSV-referenced JSON file.
    assert_eq!(dp(4, "C_m"), Some(200.0));
    assert_eq!(v.num(4, "tau_m"), Some(10.0));
    // NaN survives.
    assert!(v.num(1, "rotation_angle_yaxis").unwrap().is_nan());
    // Morphologies: SWC x2, ASC, H5v1 with organelles.
    let mut formats: Vec<&str> = store
        .morphologies
        .iter()
        .map(|m| m.format.as_str())
        .collect();
    formats.sort_unstable();
    assert_eq!(formats, ["asc", "h5", "swc", "swc"]);
    let fly = &store.morphology("fly_uni")[0].morphology;
    assert_eq!(fly.mitochondria.len(), 2);
    assert_eq!(fly.endoplasmic_reticulum.len(), 2);
    assert_eq!(
        fly.metadata.get("cell_family"),
        Some(&serde_json::json!("NEURON"))
    );
    // Components: hoc, mod and JSON files kept verbatim.
    assert!(
        store
            .text_files
            .iter()
            .any(|t| t.rel_path.ends_with("cADpyr.hoc"))
    );
    assert!(
        store
            .text_files
            .iter()
            .any(|t| t.rel_path.ends_with("NaT_fly.mod"))
    );
    assert!(
        store
            .json_files
            .iter()
            .any(|j| j.rel_path.ends_with("AMPA_ExcToExc.json"))
    );
    assert!(!store.provenance.is_empty());
}

#[test]
fn edge_groups_indices_and_streaming() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let dyn_files = store.dyn_files();
    let cc = pop(&store, Kind::Edges, "cortex__cortex");
    let v = store.view(&cc, Kind::Edges, &dyn_files);
    assert_eq!(v.n, 9);
    // Group 0 rows carry conductance and STP; group 1 rows syn_weight.
    assert!((v.num(0, "u_syn").unwrap() - 0.5).abs() < 1e-6);
    assert_eq!(v.num(7, "syn_weight"), Some(2.5));
    assert!(v.num(2, "delay").unwrap().is_nan());
    // CSV edge type columns.
    assert_eq!(
        v.text(1, "dynamics_params").as_deref(),
        Some("GABA_InhToExc.json")
    );
    // Indices agree with the rows.
    let edges: Vec<(usize, u64, u64)> = CircuitStore::edges(&cc).collect();
    let idx = cc.group.path("indices/target_to_source").unwrap();
    let ranges = idx.dataset("node_id_to_ranges").unwrap();
    let r2e = idx.dataset("range_to_edge_id").unwrap();
    for node in 0..5u64 {
        let a = ranges.values.i64_at(2 * node as usize).unwrap() as usize;
        let b = ranges.values.i64_at(2 * node as usize + 1).unwrap() as usize;
        let mut rows = Vec::new();
        for r in a..b {
            let s = r2e.values.i64_at(2 * r).unwrap() as usize;
            let e = r2e.values.i64_at(2 * r + 1).unwrap() as usize;
            rows.extend(s..e);
        }
        let want: Vec<usize> = edges.iter().filter(|e| e.2 == node).map(|e| e.0).collect();
        assert_eq!(rows, want, "target {node}");
    }
    // Streaming in chunks of 4 sees every row and both groups' columns.
    let chunks = EdgeChunks::open(
        &cfg,
        Some("cortex__cortex"),
        &["conductance", "syn_weight"],
        4,
    )
    .unwrap();
    let mut rows = 0;
    let mut weights = 0;
    let mut conductances = 0;
    for ch in chunks {
        let ch = ch.unwrap();
        rows += ch.source.len();
        weights += ch.columns["syn_weight"]
            .iter()
            .filter(|x| x.is_finite())
            .count();
        conductances += ch.columns["conductance"]
            .iter()
            .filter(|x| x.is_finite())
            .count();
    }
    assert_eq!((rows, weights, conductances), (9, 2, 7));
}

#[test]
fn node_sets_select_subsets_and_reindex() {
    let (_d, cfg) = circuit();
    let opts = ImportOptions {
        node_set: Some("Layer5".into()),
        virtual_inputs: false,
        ..ImportOptions::default()
    };
    let store = import(&cfg, &opts).unwrap();
    let cortex = pop(&store, Kind::Nodes, "cortex");
    assert_eq!(cortex.group.dataset("node_type_id").unwrap().rows(), 2);
    // Only edges among the selection are kept; ids are renumbered.
    let cc = pop(&store, Kind::Edges, "cortex__cortex");
    let edges: Vec<(usize, u64, u64)> = CircuitStore::edges(&cc).collect();
    assert_eq!(
        edges.iter().map(|e| (e.1, e.2)).collect::<Vec<_>>(),
        [(1, 0), (0, 1)]
    );
    let sel = store
        .selection
        .populations
        .iter()
        .find(|p| p.name == "cortex__cortex")
        .unwrap();
    assert_eq!(sel.source_ids.as_deref(), Some(&[0u64, 3][..]));
    // Compound node set across populations.
    let core = import(
        &cfg,
        &ImportOptions {
            node_set: Some("core".into()),
            ..ImportOptions::default()
        },
    )
    .unwrap();
    let n = |s: &CircuitStore, p: &str| {
        s.populations(Kind::Nodes)
            .into_iter()
            .find(|x| x.name == p)
            .map(|x| x.group.dataset("node_type_id").unwrap().rows())
            .unwrap_or(0)
    };
    assert_eq!((n(&core, "cortex"), n(&core, "fly")), (2, 2));
}

#[test]
fn topology_is_inferred_from_morphology() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let by: BTreeMap<&str, &aarnn_sonata::topology::TopologyInference> = store
        .topologies
        .iter()
        .map(|t| (t.morphology.as_str(), &t.inference))
        .collect();
    assert_eq!(by["pyr_a"].class, NeuronTopology::Multipolar);
    assert_eq!(by["stellate_c"].class, NeuronTopology::Multipolar);
    assert_eq!(by["fly_uni"].class, NeuronTopology::Unipolar);
    assert_eq!(by["fly_lpn"].class, NeuronTopology::Unipolar);
    assert_eq!(by["fly_uni"].soma_on_path, Some(false));
    let siz = by["fly_uni"].initiation_site.as_ref().unwrap();
    // The fork 40 um along the primary neurite (soma surface at 3 um).
    assert!((siz.junction_distance_um - 40.0).abs() < 1.0, "{siz:?}");
    assert!(!by["fly_uni"].evidence.is_empty());
}

#[test]
fn mapping_carries_signs_stp_topology_and_labels() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let opts = MapOptions {
        fidelity: FidelityRequest::Fixed { depth: 3, morph: 1 },
        ..MapOptions::default()
    };
    let (snap, report) = snapshot(&store, &opts);
    let net = &snap["net"];
    assert_eq!(net["growth_enabled"], true);
    assert_eq!(net["aarnn_layer_depth"], 3);
    assert_eq!(net["use_morphology"], true);
    // 3 virtual inputs -> sensory; 7 cells -> hidden.
    assert_eq!(net["num_sensory_neurons"], 3);
    assert_eq!(net["num_hidden_per_layer_initial"], 7);
    // STP from the presynaptic cells' edges.
    let types = net["neuron_types"].as_array().unwrap();
    assert!(
        types.iter().any(|t| t["bio_params"]["stp_enabled"] == true),
        "no type carries STP"
    );
    // Fly cells are unipolar, cortical cells multipolar.
    let topo = net["aarnn_neuron_topologies"].as_object().unwrap();
    assert!(topo.values().any(|s| s["class"] == "unipolar"));
    assert!(topo.values().any(|s| s["class"] == "multipolar"));
    // Inhibitory synapses (syn_type_id < 100, GABA) carry a negative sign.
    let w = &snap["w_hh_rec"][0]["data"];
    let negatives = w
        .as_array()
        .unwrap()
        .iter()
        .filter(|x| x.as_f64().unwrap() < 0.0)
        .count();
    assert!(negatives > 0);
    let labels = &snap["connectome_labels"];
    assert_eq!(labels["schema"], "aarnn-sonata-labels-v1");
    // Marked as an imported circuit, so the runtime never rewires it.
    assert_eq!(labels["provenance"]["kind"], "connectome");
    assert_eq!(labels["provenance"]["dataset"], labels["dataset"]);
    assert_eq!(snap["net"]["aarnn_import_topology_rewire_enabled"], false);
    let attrs = &labels["node_attributes"];
    assert_eq!(attrs["topology"].as_array().unwrap().len(), 10);
    assert!(report["gaps"].as_array().is_some());
}

#[test]
fn round_trip_is_lossless() {
    let (d, cfg) = circuit();
    let rt = roundtrip(
        &cfg,
        &ImportOptions::default(),
        &MapOptions::default(),
        &d.path().join("work"),
    )
    .unwrap();
    assert!(rt.snapshot_diff.is_empty(), "{:?}", rt.snapshot_diff);
    assert!(rt.export_diff.is_empty(), "{:?}", rt.export_diff);
    // A subset round-trips too.
    let rt = roundtrip(
        &cfg,
        &ImportOptions {
            node_set: Some("core".into()),
            ..ImportOptions::default()
        },
        &MapOptions::default(),
        &d.path().join("work-subset"),
    )
    .unwrap();
    assert!(rt.snapshot_diff.is_empty(), "{:?}", rt.snapshot_diff);
    assert!(rt.export_diff.is_empty(), "{:?}", rt.export_diff);
    // The store comes back out of the snapshot JSON.
    let v: Value = serde_json::from_slice(&std::fs::read(&rt.snapshot).unwrap()).unwrap();
    assert!(store_from_snapshot(&v).is_ok());
}

#[test]
fn errors_are_typed() {
    use aarnn_sonata::ErrorKind;
    let (d, cfg) = circuit();
    let e = import(
        &cfg,
        &ImportOptions {
            node_set: Some("no_such_set".into()),
            ..ImportOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::NodeSetNotFound, "{e}");
    let e = inspect(&d.path().join("missing.json")).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotFound, "{e}");
    std::fs::write(d.path().join("other.json"), "{\"a\": 1}").unwrap();
    let e = import(&d.path().join("other.json"), &ImportOptions::default()).unwrap_err();
    assert_eq!(e.kind, ErrorKind::NotSonata, "{e}");
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let mut buf = Vec::new();
    let e = write_snapshot(
        &store,
        &MapOptions {
            max_hidden: 3,
            ..MapOptions::default()
        },
        &mut buf,
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::TooLarge, "{e}");
    assert!(e.hint.is_some());
    // Cancellation through the hooks.
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let e = import(
        &cfg,
        &ImportOptions {
            hooks: aarnn_sonata::Hooks {
                progress: None,
                cancel: Some(cancel),
            },
            ..ImportOptions::default()
        },
    )
    .unwrap_err();
    assert_eq!(e.kind, ErrorKind::Cancelled, "{e}");
}

/// The repository's hexapod embodiment (the Freenove hexapod's body).
fn hexapod_graph() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../sim/content/embodiments/graphs/hexapod.json")
}

#[test]
fn body_binding_takes_the_robots_channels_and_round_trips() {
    use aarnn_sonata::BodyBinding;
    let (d, cfg) = circuit();
    let graph: Value = serde_json::from_slice(&std::fs::read(hexapod_graph()).unwrap()).unwrap();
    let neural_in: Vec<Value> = graph["io"]["neural_sensory_names"]
        .as_array()
        .unwrap()
        .clone();
    let neural_out: Vec<Value> = graph["io"]["neural_output_names"]
        .as_array()
        .unwrap()
        .clone();
    let binding_file = d.path().join("hexapod-binding.json");
    std::fs::write(
        &binding_file,
        serde_json::to_vec(&serde_json::json!({
            "graph": hexapod_graph(),
            "map": {
                // The circuit's virtual inputs become the left front foot.
                "hex_s_18_lf_foot": {"node_set": "inputs"},
                // Stimulus channels onto cells.
                "hex_s_24_body_accel.x": {"node_set": "pyr"},
                "hex_s_00_lf_coxa": {"nodes": ["fly:0"]},
                // Motor outputs read cells.
                "hex_o_000_lf_coxa": {"node_set": "Layer5"},
                "hex_o_001_lf_femur": {"attribute": "cell_type", "values": ["LPN_fixture"]},
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let body = BodyBinding::load(&binding_file).unwrap();
    assert_eq!(body.profile.as_deref(), Some("hexapod"));
    let opts = MapOptions {
        body: Some(body),
        ..MapOptions::default()
    };
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let (snap, report) = snapshot(&store, &opts);
    let net = &snap["net"];
    // Exactly the body's channels, labelled with its neural names (what
    // scripts/mujoco_bindings.py compares before it attaches a network).
    assert_eq!(net["num_sensory_neurons"], neural_in.len());
    assert_eq!(net["num_output_neurons"], neural_out.len());
    let labels = &snap["connectome_labels"];
    assert_eq!(labels["sensory_nodes"].as_array().unwrap(), &neural_in);
    assert_eq!(labels["output_nodes"].as_array().unwrap(), &neural_out);
    assert_eq!(net["num_hidden_per_layer_initial"], 7);
    // The virtual inputs' edges now arrive through the foot channel.
    let s = neural_in.len();
    let col = |k: usize| -> usize {
        let data = snap["w_in"]["data"].as_array().unwrap();
        (0..7)
            .filter(|h| data[h * s + k].as_f64().unwrap() != 0.0)
            .count()
    };
    let foot = neural_in
        .iter()
        .position(|v| v == "hex_s_18_lf_foot")
        .unwrap();
    let accel = neural_in
        .iter()
        .position(|v| v == "hex_s_24_body_accel.x")
        .unwrap();
    assert!(col(foot) > 0, "foot channel reaches no cell");
    assert_eq!(col(accel), 2, "accel channel onto the two pyr cells");
    assert_eq!(col(0), 1, "coxa channel onto fly:0");
    let out = snap["w_out"]["data"].as_array().unwrap();
    let reads = |k: usize| {
        (0..7)
            .filter(|h| out[k * 7 + h].as_f64().unwrap() != 0.0)
            .count()
    };
    assert!(reads(0) >= 1);
    assert_eq!(reads(1), 1);
    let b = &report["body_binding"];
    assert_eq!(b["profile"], "hexapod");
    assert_eq!(b["inputs"]["matched"], 3);
    assert_eq!(b["outputs"]["matched"], 2);
    assert_eq!(
        b["inputs"]["unmatched"].as_array().unwrap().len(),
        neural_in.len() - 3
    );
    assert_eq!(b["virtual_cells_unbound"], 0);
    // Lossless round trip of the bound network.
    let rt = roundtrip(
        &cfg,
        &ImportOptions::default(),
        &opts,
        &d.path().join("work-body"),
    )
    .unwrap();
    assert!(rt.snapshot_diff.is_empty(), "{:?}", rt.snapshot_diff);
    assert!(rt.export_diff.is_empty(), "{:?}", rt.export_diff);
}

#[test]
fn body_labels_match_cell_annotations() {
    use aarnn_sonata::BodyBinding;
    let (_d, cfg) = circuit();
    let body = BodyBinding::from_value(
        &serde_json::json!({"profile": "probe", "inputs": ["LN_fixture", "nothing"],
                            "outputs": ["L4_SBC", "input_virtual_only"]}),
        &|g| Ok(std::path::PathBuf::from(g)),
    )
    .unwrap();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let (snap, report) = snapshot(
        &store,
        &MapOptions {
            body: Some(body),
            ..MapOptions::default()
        },
    );
    assert_eq!(snap["net"]["num_sensory_neurons"], 2);
    assert_eq!(snap["net"]["num_output_neurons"], 2);
    let b = &report["body_binding"];
    let matched = b["matched_channels"].as_array().unwrap();
    assert!(
        matched
            .iter()
            .any(|c| c["label"] == "LN_fixture" && c["basis"] == "cell_type = label")
    );
    assert!(
        matched
            .iter()
            .any(|c| c["label"] == "L4_SBC" && c["basis"] == "mtype = label")
    );
    assert_eq!(b["inputs"]["unmatched"], serde_json::json!(["nothing"]));
    // Virtual cells bound to nothing leave the network.
    assert_eq!(b["virtual_cells_unbound"], 3);
    // A body binding replaces the input/output node sets.
    let mut buf = Vec::new();
    let e = write_snapshot(
        &store,
        &MapOptions {
            body: Some(BodyBinding {
                inputs: vec!["x".into()],
                ..BodyBinding::default()
            }),
            output_node_set: Some("pyr".into()),
            ..MapOptions::default()
        },
        &mut buf,
    )
    .unwrap_err();
    assert_eq!(e.kind, aarnn_sonata::ErrorKind::Unsupported);
}

#[test]
fn stimulus_channels_drive_a_node_set() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let (snap, report) = snapshot(
        &store,
        &MapOptions {
            input_node_set: Some("pyr".into()),
            stimulus_weight: 0.7,
            ..MapOptions::default()
        },
    );
    // 3 virtual inputs, then one stimulus channel per pyr cell.
    assert_eq!(snap["net"]["num_sensory_neurons"], 5);
    assert_eq!(report["counts"]["stimulus_channels"], 2);
    let labels = snap["connectome_labels"]["sensory_nodes"]
        .as_array()
        .unwrap();
    assert!(labels[3].as_str().unwrap().starts_with("stimulus:cortex:"));
    let data = snap["w_in"]["data"].as_array().unwrap();
    let hits: Vec<f64> = (0..7)
        .map(|h| data[h * 5 + 3].as_f64().unwrap())
        .filter(|w| *w != 0.0)
        .collect();
    assert_eq!(hits, vec![0.7]);
}

#[test]
fn channel_models_are_indexed_per_cell() {
    let (_d, cfg) = circuit();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let ix = store.channels.as_ref().expect("channel index");
    assert!(!ix.mechanisms.is_empty(), "fixture .mod files indexed");
    for m in &ix.mechanisms {
        assert_eq!(m.sha256.len(), 64);
        assert!(!m.name.is_empty(), "{}", m.rel_path);
    }
    // Component files carry provenance hashes.
    for t in &store.text_files {
        assert!(
            store
                .provenance
                .iter()
                .any(|p| p.rel_path == t.rel_path && p.sha256.is_some()),
            "{} has no hash",
            t.rel_path
        );
    }
    // The fly template: inserts per section list, densities, reversal, and
    // the mechanism the circuit ships no .mod for.
    let fly = ix
        .models
        .iter()
        .find(|m| m.model_template.as_deref() == Some("hoc:fly_ais_stub"))
        .unwrap();
    assert_eq!(fly.cells["fly"], 2);
    assert_eq!(fly.inserted["axonal"], vec!["NaT_fly", "Kdr_fly"]);
    let g = fly
        .parameters
        .iter()
        .find(|p| p.name == "gbar_NaT_fly")
        .unwrap();
    assert_eq!((g.section_list.as_str(), g.value), ("axonal", Some(0.1)));
    assert_eq!(g.mechanism.as_deref(), Some("NaT_fly"));
    assert!(
        fly.reversal
            .iter()
            .any(|p| p.name == "ena" && p.value == Some(45.0))
    );
    assert!(fly.reversal.iter().any(|p| p.name == "e_pas"));
    assert_eq!(
        fly.mechanisms_missing,
        vec!["Kdr_fly (no .mod in the circuit)"]
    );
    assert_eq!(fly.sources.len(), 1);
    assert!(ix.gaps.iter().any(|g| g.contains("celsius")));
    let (snap, report) = snapshot(&store, &MapOptions::default());
    let labels = &snap["connectome_labels"];
    assert_eq!(
        labels["sonata_channels"]["schema"],
        "aarnn-sonata-channels-v1"
    );
    assert_eq!(
        snap["connectome_labels"]["fidelity"]["deepest_available"][0],
        4
    );
    let per_cell = labels["node_attributes"]["channel_model"]
        .as_array()
        .unwrap();
    assert_eq!(per_cell.len(), 10);
    assert!(
        report["channels"]["tier"]
            .as_str()
            .unwrap()
            .contains("depth 4")
    );
}

#[test]
fn body_where_conditions_virtual_populations_and_group_coverage() {
    use aarnn_sonata::BodyBinding;
    let (_d, cfg) = circuit();
    let body = BodyBinding::from_value(
        &serde_json::json!({
            "profile": "probe",
            "inputs": ["eye_0", "eye_1", "touch", "relay"],
            "outputs": ["pyr_exc", "none_left"],
            "map": {
                "touch": {"where": {"cell_type": ["LN_fixture"]}},
                "pyr_exc": {"where": {"etype": ["cADpyr"], "synapse_class": ["EXC"]}},
                "none_left": {"where": {"etype": ["cADpyr"], "mtype": ["L4_SBC"]}},
            },
            "virtual_populations": [
                {"name": "virtual_eye", "reason": "no photoreceptors in the circuit",
                 "channels": ["eye_0", "eye_1"]},
                {"name": "virtual_relay", "reason": "upstream relay cut away",
                 "channels": ["relay"], "targets": {"where": {"cell_type": ["LPN_fixture"]}}},
            ],
            "groups": {"camera": ["eye_0", "eye_1"], "contact": ["touch"],
                       "relay": ["relay"], "motor": ["pyr_exc", "none_left"]},
        }),
        &|g| Ok(std::path::PathBuf::from(g)),
    )
    .unwrap();
    let store = import(&cfg, &ImportOptions::default()).unwrap();
    let (snap, report) = snapshot(
        &store,
        &MapOptions {
            body: Some(body),
            ..MapOptions::default()
        },
    );
    assert_eq!(snap["net"]["num_sensory_neurons"], 4);
    assert_eq!(snap["net"]["num_output_neurons"], 2);
    let b = &report["body_binding"];
    assert_eq!(b["inputs"]["matched"], 1, "{b}");
    assert_eq!(b["inputs"]["virtual"], 3);
    assert_eq!(b["inputs"]["unmatched"], serde_json::json!([]));
    assert_eq!(b["outputs"]["matched"], 1);
    assert_eq!(b["outputs"]["unmatched"], serde_json::json!(["none_left"]));
    let g = &b["groups"];
    assert_eq!(g["camera"]["virtual"], 2);
    assert_eq!(g["camera"]["cells"], 0);
    assert_eq!(g["contact"]["matched"], 1);
    assert_eq!(g["contact"]["cells"], 1);
    assert_eq!(g["relay"]["virtual"], 1);
    assert_eq!(g["relay"]["cells"], 1);
    assert_eq!(g["motor"]["matched"], 1);
    assert_eq!(g["motor"]["cells"], 2, "both cADpyr EXC cells");
    assert_eq!(
        g["motor"]["unmatched_labels"],
        serde_json::json!(["none_left"])
    );
    let vps = b["virtual_populations"].as_array().unwrap();
    assert_eq!(vps[0]["name"], "virtual_eye");
    assert_eq!(vps[0]["target_cells"], 0);
    assert_eq!(vps[1]["target_cells"], 1);
    // The eye channels reach nothing; the relay reaches the LPN cell only.
    let s = 4usize;
    let h = snap["net"]["num_hidden_per_layer_initial"]
        .as_u64()
        .unwrap() as usize;
    let data = snap["w_in"]["data"].as_array().unwrap();
    let col = |k: usize| {
        (0..h)
            .filter(|r| data[r * s + k].as_f64().unwrap() != 0.0)
            .count()
    };
    assert_eq!((col(0), col(1)), (0, 0));
    assert_eq!(col(2), 1);
    assert_eq!(col(3), 1);
}

#[test]
fn body_nodes_name_the_circuits_node_ids_in_a_selection() {
    use aarnn_sonata::BodyBinding;
    let (_d, cfg) = circuit();
    // The `inh` node set is cortex nodes 2 and 4; the store renumbers them.
    let store = import(
        &cfg,
        &ImportOptions {
            node_set: Some("inh".into()),
            ..ImportOptions::default()
        },
    )
    .unwrap();
    let body = BodyBinding::from_value(
        &serde_json::json!({
            "inputs": ["a"], "outputs": ["four", "one"],
            "map": {"four": {"nodes": ["cortex:4"]}, "one": {"nodes": ["cortex:1"]}},
        }),
        &|g| Ok(std::path::PathBuf::from(g)),
    )
    .unwrap();
    let (_snap, report) = snapshot(
        &store,
        &MapOptions {
            body: Some(body),
            ..MapOptions::default()
        },
    );
    let b = &report["body_binding"];
    // Circuit node 4 is in the selection (bound); node 1 is not.
    assert_eq!(b["outputs"]["matched"], 1, "{b}");
    assert_eq!(b["outputs"]["unmatched"], serde_json::json!(["one"]));
}
