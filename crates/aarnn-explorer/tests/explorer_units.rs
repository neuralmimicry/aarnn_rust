// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! EXPLORER-IMPORT, EXPLORER-TRACE, EXPLORER-FORK and EXPLORER-JOBS cases.
use std::path::Path;
use std::time::Duration;

use aarnn_explorer::author::{DemoWeights, demo_circuit};
use aarnn_explorer::capture;
use aarnn_explorer::exec::{RunSpec, run};
use aarnn_explorer::model;
use aarnn_explorer::store::{Project, sha256_file};
use aarnn_explorer::tasks::{TaskSuite, run_trial};
use aarnn_explorer::worker::{self, Job, JobKind, Limits};
use aarnn_rust::topology::Topology3D;

fn suite() -> TaskSuite {
    TaskSuite::parse(include_str!(
        "../../../examples/explorer/tasks/synthetic_sensorimotor.toml"
    ))
    .unwrap()
}

#[test]
fn import_preserves_large_ids_and_rejects_bad_inputs() {
    let mut doc = demo_circuit(DemoWeights::default()).sparse();
    // A FlyWire-sized integer ID (> 2^53) given as a JSON integer stays exact.
    doc["neurons"][0]["id"] = serde_json::json!(720575940612345678u64);
    for e in doc["edges"].as_array_mut().unwrap() {
        if e["pre"] == "A" {
            e["pre"] = serde_json::json!(720575940612345678u64);
        }
    }
    let (t, snap) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    assert!(t.index_of("720575940612345678").is_some());
    let snap = snap.unwrap();
    assert_eq!(
        snap["connectome_labels"]["sensory_nodes"][0],
        "720575940612345678"
    );
    // Unsupported schema, float IDs, unknown fields, allocation budget.
    let mut bad = doc.clone();
    bad["schema"] = "other".into();
    assert!(matches!(
        model::from_sparse(&bad.to_string(), 1000, 10000),
        Err(aarnn_explorer::error::ExplorerError::Unsupported(_))
    ));
    let mut f = doc.clone();
    f["neurons"][1]["id"] = serde_json::json!(1.5);
    assert!(model::from_sparse(&f.to_string(), 1000, 10000).is_err());
    let mut u = doc.clone();
    u["surprise"] = serde_json::json!(1);
    assert!(model::from_sparse(&u.to_string(), 1000, 10000).is_err());
    assert!(matches!(
        model::from_sparse(&doc.to_string(), 5, 10000),
        Err(aarnn_explorer::error::ExplorerError::Budget(_))
    ));
    // Missing dynamics: structural-only, not executable.
    let mut s = doc.clone();
    s["dynamics"] = serde_json::Value::Null;
    let (ts, none) = model::from_sparse(&s.to_string(), 1000, 10000).unwrap();
    assert!(none.is_none() && ts.capability == model::Capability::StructuralOnly);
    // Truncated native matrix.
    let mut tr = snap.clone();
    tr["w_hh_rec"][0]["data"].as_array_mut().unwrap().pop();
    assert!(model::from_native(&tr.to_string()).is_err());
    // Native round trip: compiled snapshot -> topology equals itself.
    let (t2, _) = model::from_native(&snap.to_string()).unwrap();
    assert_eq!(t2.synapses.len(), t.synapses.len());
}

#[test]
fn a_network_too_big_for_the_dense_snapshot_imports_complete_and_structural() {
    // 33,000 extra hidden cells need ~17 GB of dense matrices: the import
    // keeps every neuron and declines the dense compile, with the reason.
    let mut doc = demo_circuit(DemoWeights::default()).sparse();
    let neurons = doc["neurons"].as_array_mut().unwrap();
    let hidden = neurons
        .iter()
        .find(|n| n["role"] == "hidden")
        .unwrap()
        .clone();
    let before = neurons.len();
    for k in 0..33_000 {
        let mut n = hidden.clone();
        n["id"] = format!("extra_{k}").into();
        neurons.push(n);
    }
    let (t, snap) = model::from_sparse(
        &doc.to_string(),
        model::IMPORT_MAX_NEURONS,
        model::IMPORT_MAX_EDGES,
    )
    .unwrap();
    assert!(snap.is_none());
    assert_eq!(t.capability, model::Capability::StructuralOnly);
    assert_eq!(t.neurons.len(), before + 33_000);
    assert!(model::dense_snapshot_bytes(&t) > model::DENSE_SNAPSHOT_MAX_BYTES);
    assert!(
        t.limitations
            .iter()
            .any(|l| l.contains("not compiled to a native snapshot"))
    );
}

/// Review A1: the budgets stop the reader while it reads (a neuron or an
/// edge past the budget), whatever the order of the document's fields.
#[test]
fn import_budgets_stop_the_reader_while_it_reads() {
    let doc = demo_circuit(DemoWeights::default()).sparse();
    let n = doc["neurons"].as_array().unwrap().len();
    let e = doc["edges"].as_array().unwrap().len();
    for raw in [doc.to_string(), neurons_first(&doc)] {
        assert!(model::from_sparse(&raw, n, e).is_ok());
        for (mn, me) in [(n - 1, e), (n, e - 1)] {
            let err = model::read_sparse(raw.as_bytes(), mn, me).err().unwrap();
            assert!(
                matches!(err, aarnn_explorer::error::ExplorerError::Budget(_)),
                "{err}"
            );
            assert!(err.to_string().contains("stopped while reading"), "{err}");
        }
    }
}

/// The document with its fields in writer order (neurons before edges,
/// as `aarnn-connectome-import` streams it).
fn neurons_first(doc: &serde_json::Value) -> String {
    let mut s = String::from("{");
    for (i, k) in ["schema", "dataset", "units", "dynamics", "neurons", "edges"]
        .iter()
        .enumerate()
    {
        if i > 0 {
            s.push(',');
        }
        s.push_str(&format!("\"{k}\":{}", doc[*k]));
    }
    s.push('}');
    s
}

/// Field order does not change the import: edges read before their
/// neurons resolve to the same synapses.
#[test]
fn field_order_does_not_change_the_import() {
    let doc = demo_circuit(DemoWeights::default()).sparse();
    let (a, sa) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    let (b, sb) = model::from_sparse(&neurons_first(&doc), 1000, 10000).unwrap();
    assert_eq!(a, b);
    assert_eq!(sa, sb);
}

/// Review A2: the compiled snapshot is streamed straight from sorted rows,
/// byte for byte what serialising its JSON value gives, with the weights a
/// dense accumulation gives, and its topology is what `from_native` reads
/// back from the written bytes.
#[test]
fn the_streamed_snapshot_is_the_dense_snapshot() {
    let mut doc = demo_circuit(DemoWeights::default()).sparse();
    // A duplicated edge (summed) and an electrical synapse.
    let first = doc["edges"][0].clone();
    doc["edges"].as_array_mut().unwrap().push(first);
    let hidden: Vec<String> = doc["neurons"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["role"] == "hidden")
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    doc["edges"].as_array_mut().unwrap().push(serde_json::json!(
        {"pre": hidden[0], "post": hidden[1], "weight": 0.5, "class": "electrical"}
    ));
    let imp = model::read_sparse(doc.to_string().as_bytes(), 1000, 10000).unwrap();
    let snap = imp.snapshot.as_ref().unwrap();
    let mut bytes = Vec::new();
    snap.write_json(&mut bytes).unwrap();
    let value = snap.to_value().unwrap();
    let expected = value.to_string();
    let text = String::from_utf8(bytes.clone()).unwrap();
    if let Some(i) = text.bytes().zip(expected.bytes()).position(|(a, b)| a != b) {
        let at = |s: &str| s[i.saturating_sub(60)..(i + 60).min(s.len())].to_string();
        panic!(
            "streamed bytes differ at {i}: {:?} vs {:?}",
            at(&text),
            at(&expected)
        );
    }
    assert_eq!(text.len(), expected.len());
    let (back, _) = model::from_native(std::str::from_utf8(&bytes).unwrap()).unwrap();
    assert_eq!(back.synapses, imp.topology.synapses);
    assert_eq!(snap.topology().unwrap(), back);
    // Dense accumulation of the declared synapses, in their order.
    let (declared, _) = {
        let mut s = doc.clone();
        s["dynamics"] = serde_json::Value::Null;
        model::from_sparse(&s.to_string(), 1000, 10000).unwrap()
    };
    let h = declared.count(model::Role::Hidden);
    let mut w_rec = vec![0.0f64; h * h];
    for syn in &declared.synapses {
        let (a, b) = (
            &declared.neurons[syn.pre as usize],
            &declared.neurons[syn.post as usize],
        );
        if syn.class == model::SynClass::Chemical
            && a.role == model::Role::Hidden
            && b.role == model::Role::Hidden
        {
            w_rec[b.dense as usize * h + a.dense as usize] += syn.weight;
        }
    }
    let data: Vec<f64> = value["w_hh_rec"][0]["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_f64().unwrap())
        .collect();
    assert_eq!(data.len(), h * h);
    for (x, y) in data.iter().zip(&w_rec) {
        assert_eq!(x.to_bits(), y.to_bits());
    }
    assert_eq!(value["w_gap"][0]["rows"], h);
}

/// Review A4: modulatory edges are kept in the topology with their
/// transmitter tag on the cell, and left out of the fast weight matrices.
#[test]
fn modulatory_edges_are_kept_and_not_compiled_as_fast_synapses() {
    let mut doc = demo_circuit(DemoWeights::default()).sparse();
    let hidden: Vec<String> = doc["neurons"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["role"] == "hidden")
        .map(|n| n["id"].as_str().unwrap().to_string())
        .collect();
    for n in doc["neurons"].as_array_mut().unwrap() {
        if n["id"] == hidden[0].as_str() {
            n["transmitter"] = "dopamine".into();
        }
    }
    let (plain, plain_snap) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    doc["edges"].as_array_mut().unwrap().push(serde_json::json!(
        {"pre": hidden[0], "post": hidden[1], "weight": 3.0, "class": "modulatory", "transmitter": "dopamine"}
    ));
    let (t, snap) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    assert_eq!(t.capability, model::Capability::DeclaredColdStart);
    let m: Vec<&model::Synapse> = t
        .synapses
        .iter()
        .filter(|s| s.class == model::SynClass::Modulatory)
        .collect();
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].id, format!("{}->{}:mod", hidden[0], hidden[1]));
    assert_eq!(t.synapses.len(), plain.synapses.len() + 1);
    // The fast matrices are unchanged by the modulatory edge.
    assert_eq!(snap.unwrap()["w_hh_rec"], plain_snap.unwrap()["w_hh_rec"]);
    let cell = &t.neurons[t.index_of(&hidden[0]).unwrap() as usize];
    assert_eq!(cell.transmitter.as_deref(), Some("dopamine"));
    assert!(
        t.limitations
            .iter()
            .any(|l| l.contains("1 modulatory synapses"))
    );
    assert_eq!(t.summary()["modulatory"], 1);
}

/// A file without a frame loads without one and is written back
/// without the key, so old networks keep their bytes and behaviour.
#[test]
fn a_runner_topology_without_a_frame_round_trips_unchanged() {
    let text = r#"{"layers":[[{"x":0.5,"y":-0.25,"z":0.0,"layer":0,"region_name":null,"type_name":null}]],"sensory_nodes":[],"output_nodes":[],"early_cells":[]}"#;
    let t: Topology3D = serde_json::from_str(text).unwrap();
    assert!(t.coordinate_frame.is_none());
    assert_eq!(serde_json::to_string(&t).unwrap(), text);
}

/// A recorded frame survives load and save and maps stored units to
/// micrometres.
#[test]
fn a_recorded_frame_round_trips_and_converts() {
    let text = r#"{"layers":[],"sensory_nodes":[],"output_nodes":[],"early_cells":[],
        "coordinate_frame":{"units":"normalised","um_per_unit":500.0,"origin_um":[400.0,300.0,150.0],
        "source_space":"test","measured_cells":3,"imputed_cells":1,"future_field":true}}"#;
    let t: Topology3D = serde_json::from_str(text).unwrap();
    let f = t.coordinate_frame.clone().unwrap();
    assert_eq!(f.um_per_unit, 500.0);
    assert_eq!(f.extent_um, [0.0; 3]);
    assert_eq!(f.to_um([0.125, -0.25, 0.0]), [462.5, 175.0, 150.0]);
    assert!((f.units_from_um(10.0) - 0.02).abs() < 1e-12);
    let back: Topology3D = serde_json::from_str(&serde_json::to_string(&t).unwrap()).unwrap();
    assert_eq!(back.coordinate_frame, Some(f));
}

/// A sparse document's position unit becomes the topology's coordinate
/// frame and is written into the compiled snapshot, whose importer reads it
/// back; a source without one has no frame, and nothing is added to it.
#[test]
fn position_units_become_a_coordinate_frame() {
    let mut doc = demo_circuit(DemoWeights::default()).sparse();
    let (plain, plain_snap) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    assert!(plain.coordinate_frame.is_none());
    assert!(plain.summary().get("coordinate_frame").is_none());
    let plain_snap = plain_snap.unwrap();
    assert!(plain_snap["topo"].get("coordinate_frame").is_none());
    let (plain_back, _) = model::from_native(&plain_snap.to_string()).unwrap();
    assert!(plain_back.coordinate_frame.is_none());

    doc["units"]["position"] = "nm".into();
    let (t, snap) = model::from_sparse(&doc.to_string(), 1000, 10000).unwrap();
    let f = t.coordinate_frame.clone().unwrap();
    assert_eq!(f.units, "nm");
    assert_eq!(f.um_per_unit, 0.001);
    assert_eq!(f.origin_um, [0.0; 3]);
    let placed = t.neurons.iter().filter(|n| n.position.is_some()).count();
    assert_eq!(f.measured_cells as usize, placed);
    assert_eq!(t.summary()["coordinate_frame"]["units"], "nm");
    let snap = snap.unwrap();
    assert_eq!(snap["topo"]["coordinate_frame"]["units"], "nm");
    let (back, _) = model::from_native(&snap.to_string()).unwrap();
    let b = back.coordinate_frame.unwrap();
    assert_eq!(b.units, "nm");
    assert!((b.um_per_unit - 0.001).abs() < 1e-15);
    assert_eq!(b.measured_cells, f.measured_cells);

    doc["units"]["position"] = "furlong".into();
    let err = model::from_sparse(&doc.to_string(), 1000, 10000)
        .unwrap_err()
        .to_string();
    assert!(err.contains("units.position"), "{err}");
}

/// Review A1: objects are written and read back streamed; a corrupt object
/// is refused, never parsed into a value.
#[test]
fn store_streams_objects_both_ways() {
    let dir = tempfile::tempdir().unwrap();
    let p = Project::init(&dir.path().join("p"), "streams").unwrap();
    let v = serde_json::json!({"a": [1, 2, 3], "b": "x"});
    let h = p.put_json(&v).unwrap();
    // Same bytes as before streaming (to_string_pretty).
    assert_eq!(
        p.get(&h).unwrap(),
        serde_json::to_string_pretty(&v).unwrap().into_bytes()
    );
    let back: serde_json::Value = p.get_json_streamed(&h).unwrap();
    assert_eq!(back, v);
    let src = dir.path().join("src.bin");
    std::fs::write(&src, b"{\"k\": 7}").unwrap();
    let fh = p.put_file(&src).unwrap();
    assert_eq!(fh, sha256_file(&src).unwrap());
    assert_eq!(p.put_file(&src).unwrap(), fh, "idempotent");
    // Corrupt the stored object in place: the streamed read refuses it.
    let path = p.object_file(&fh).unwrap();
    let mut perm = std::fs::metadata(&path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    perm.set_readonly(false);
    std::fs::set_permissions(&path, perm).unwrap();
    std::fs::write(&path, b"{\"k\": 8}").unwrap();
    let err = p.get_json_streamed::<serde_json::Value>(&fh).unwrap_err();
    assert!(err.to_string().contains("checksum mismatch"), "{err}");
    assert!(p.put_file(&src).is_err(), "a corrupt object is reported");
}

#[test]
fn observation_does_not_change_outputs_and_replay_is_exact() {
    let (_, snap) = demo_circuit(DemoWeights::default()).compile().unwrap();
    let task = suite()
        .tasks
        .into_iter()
        .find(|t| t.id == "memory-hit")
        .unwrap();
    let (_, off) = run_trial(&snap, &task, 7, "frozen", None, false, false).unwrap();
    let (_, on) = run_trial(&snap, &task, 7, "frozen", None, true, true).unwrap();
    assert_eq!(
        off.digest, on.digest,
        "recording must not change committed outputs"
    );
    assert!(off.events.is_empty() && !on.events.is_empty());
    let (_, again) = run_trial(&snap, &task, 7, "frozen", None, true, true).unwrap();
    assert_eq!(
        on.events_digest, again.events_digest,
        "replay of the same seed is exact"
    );
}

#[test]
fn traces_publish_verify_and_detect_corruption() {
    let d = tempfile::tempdir().unwrap();
    let p = Project::init(&d.path().join("p"), "t").unwrap();
    let (t, snap) = demo_circuit(DemoWeights::default()).compile().unwrap();
    let task = suite().tasks.into_iter().find(|t| t.id == "go").unwrap();
    let (tr, out) = run_trial(&snap, &task, 1, "frozen", None, true, false).unwrap();
    // Tiny segments to exercise multi-segment continuity.
    let h = capture::publish(
        &p,
        "src",
        &capture::topology_hash(&t),
        "go",
        &tr,
        &out,
        "frozen",
        false,
        1,
    )
    .unwrap();
    let (m, ev) = capture::load(&p, &h).unwrap();
    assert!(m.complete && ev.len() == out.events.len());
    // Corrupt one segment object on disk: load must fail.
    let seg = &m.segments[0].sha256;
    let path = p.object_file(seg).unwrap();
    let mut b = std::fs::read(&path).unwrap();
    b[9] ^= 0xff;
    std::fs::write(&path, b).unwrap();
    assert!(capture::load(&p, &h).is_err());
}

#[test]
fn project_refuses_overwrite_and_traversal() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().join("p");
    let p = Project::init(&root, "t").unwrap();
    assert!(
        Project::init(&root, "t").is_err(),
        "never overwrite a project"
    );
    assert!(
        p.bind(
            aarnn_explorer::store::RecordKind::Source,
            "../x",
            &"0".repeat(64)
        )
        .is_err()
    );
    let h = p.put(b"hello").unwrap();
    p.bind(aarnn_explorer::store::RecordKind::Source, "a", &h)
        .unwrap();
    let h2 = p.put(b"other").unwrap();
    assert!(
        p.bind(aarnn_explorer::store::RecordKind::Source, "a", &h2)
            .is_err(),
        "names are immutable"
    );
}

#[test]
fn isolated_fork_leaves_the_source_unchanged() {
    let (t, snap) = demo_circuit(DemoWeights::default()).compile().unwrap();
    let before = snap.to_string();
    let iv = aarnn_explorer::lesion::Intervention {
        id: "x".into(),
        selection: aarnn_explorer::lesion::Selection::Neurons {
            ids: vec!["I".into()],
        },
        action: aarnn_explorer::lesion::Action::NeuronAblation,
    };
    let (lesioned, applied) =
        aarnn_explorer::lesion::apply(&t, &snap, &[iv], &Default::default()).unwrap();
    assert_eq!(snap.to_string(), before);
    assert_ne!(lesioned.to_string(), before);
    assert_eq!(applied[0].classification, "structural-mask");
    assert!(
        applied[0].synapses.iter().any(|s| s == "B->I")
            && applied[0].synapses.iter().any(|s| s == "I->O_go")
    );
    // Transient silencing restores weights after the interval: a run with a
    // silence window that ends before the probe reproduces the intact output.
    let task = suite().tasks.into_iter().find(|t| t.id == "go").unwrap();
    let base = run_trial(&snap, &task, 1, "frozen", None, false, false)
        .unwrap()
        .1;
    let mut spec = RunSpec {
        seed: 1,
        frames: vec![vec![0.0; 6]; 60],
        background_p: 0.0,
        noise_seed: 0,
        record_events: false,
        graded_events: false,
        plasticity_policy: "frozen".into(),
        silence: vec![],
    };
    spec.frames[20][0] = 1.0;
    let intact = run(&snap, &spec).unwrap();
    let g2a = t.neurons.iter().find(|n| n.id == "G2a").unwrap().dense;
    let g2b = t.neurons.iter().find(|n| n.id == "G2b").unwrap().dense;
    spec.silence = vec![
        aarnn_explorer::exec::Silence {
            hidden: g2a,
            start_tick: 0,
            end_tick: 120,
        },
        aarnn_explorer::exec::Silence {
            hidden: g2b,
            start_tick: 0,
            end_tick: 120,
        },
    ];
    let silenced = run(&snap, &spec).unwrap();
    let o_go =
        |o: &aarnn_explorer::exec::RunOutput| o.output_series.iter().map(|r| r[0]).sum::<f32>();
    assert!(
        o_go(&intact) > 0.0 && o_go(&silenced) == 0.0,
        "silencing both go relays blocks the response"
    );
    assert!(base.frames > 0);
}

fn fault_job(dir: &Path, mode: &str) -> std::path::PathBuf {
    let (_, snap) = demo_circuit(DemoWeights::default()).compile().unwrap();
    let net = dir.join("net.json");
    std::fs::write(&net, snap.to_string()).unwrap();
    let job = Job {
        schema: worker::JOB_SCHEMA.into(),
        job_id: format!("fault-{mode}"),
        snapshot_path: net.clone(),
        snapshot_sha256: sha256_file(&net).unwrap(),
        suite: suite(),
        policy: "frozen".into(),
        interventions: vec![],
        lower_neurons: vec![],
        lower_synapses: vec![],
        protect_io: true,
        capabilities: vec![],
        job: JobKind::Fault { mode: mode.into() },
    };
    let p = dir.join(format!("{mode}.json"));
    std::fs::write(&p, serde_json::to_vec(&job).unwrap()).unwrap();
    p
}

#[test]
fn worker_timeout_crash_and_memory_limit_are_contained() {
    let exe = Path::new(env!("CARGO_BIN_EXE_aarnn-explorer"));
    let d = tempfile::tempdir().unwrap();
    let limits = Limits {
        threads_per_worker: 1,
        memory_limit_mib: 256,
        wall_timeout: Duration::from_secs(3),
        os_enforcement: true,
    };
    let enforced = worker::systemd_scope_available();
    // Timeout: the whole process group is killed at the deadline.
    let j = fault_job(d.path(), "sleep");
    let disp = worker::spawn(exe, &j, &d.path().join("r1.json"), &limits, enforced).unwrap();
    assert_eq!(disp.outcome, "timeout");
    assert!(disp.wall_ms < 12_000.0);
    // Panic: a crash, never a success; no result file is trusted.
    let j = fault_job(d.path(), "panic");
    let disp = worker::spawn(exe, &j, &d.path().join("r2.json"), &limits, enforced).unwrap();
    assert!(
        disp.outcome == "crashed" || disp.outcome == "killed",
        "{disp:?}"
    );
    assert!(disp.result.is_none());
    // Memory: with OS enforcement the scope kills the worker; otherwise the
    // deadline does. Either way the disposition is not success.
    let j = fault_job(d.path(), "alloc");
    let disp = worker::spawn(exe, &j, &d.path().join("r3.json"), &limits, enforced).unwrap();
    assert!(
        matches!(disp.outcome.as_str(), "killed" | "timeout" | "crashed"),
        "{disp:?}"
    );
    assert_eq!(
        disp.enforcement,
        if enforced { "enforced" } else { "advisory" }
    );
}

#[test]
fn cancellation_terminates_a_running_worker() {
    let exe = Path::new(env!("CARGO_BIN_EXE_aarnn-explorer"));
    let d = tempfile::tempdir().unwrap();
    let j = fault_job(d.path(), "sleep");
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let f2 = flag.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        f2.store(true, std::sync::atomic::Ordering::Relaxed);
    });
    let limits = Limits {
        threads_per_worker: 1,
        memory_limit_mib: 512,
        wall_timeout: Duration::from_secs(60),
        os_enforcement: false,
    };
    let disp = worker::spawn_cancellable(
        exe,
        &j,
        &d.path().join("r.json"),
        &limits,
        false,
        Some(&flag),
    )
    .unwrap();
    assert_eq!(disp.outcome, "cancelled");
    assert!(disp.wall_ms < 10_000.0);
}

/// A graded cell at a lower index than a spiking cell must not put its
/// spike-equivalent events after the spiking cell's spikes in the same tick:
/// GNAT analysis rejects traces not sorted by (tick, micro, neuron, id).
#[test]
fn mixed_spiking_and_graded_events_are_sorted() {
    use aarnn_explorer::author::{Circuit, exact_spiking};
    use aarnn_explorer::gnat::{self, Bounds, EventKind, GnatParams, Norm};
    let mut graded = exact_spiking();
    graded.insert("graded_enabled".into(), serde_json::json!(true));
    let mut c = Circuit::new("mixed");
    c.ty("E", exact_spiking())
        .ty("G", graded)
        .sensory("S")
        .hidden("A_graded", "G", "core")
        .hidden("B_spiking", "E", "core")
        .output("O", "E");
    c.syn("S", "A_graded", 16.0)
        .syn("S", "B_spiking", 16.0)
        .syn("A_graded", "O", 4.0)
        .syn("B_spiking", "O", 16.0);
    let (topo, snap) = c.compile().unwrap();
    let ga = topo.index_of("A_graded").unwrap();
    let sb = topo.index_of("B_spiking").unwrap();
    assert!(ga < sb, "fixture needs the graded cell first");
    let out = run(
        &snap,
        &RunSpec {
            seed: 1,
            frames: vec![vec![1.0f32]; 300],
            background_p: 0.0,
            noise_seed: 0,
            record_events: true,
            graded_events: true,
            plasticity_policy: "frozen".into(),
            silence: vec![],
        },
    )
    .unwrap();
    let same_tick = out.events.iter().any(|g| {
        g.neuron == ga
            && g.kind == EventKind::GradedEquivalent
            && out
                .events
                .iter()
                .any(|s| s.neuron == sb && s.kind == EventKind::Spike && s.tick == g.tick)
    });
    assert!(
        same_tick,
        "fixture must put a graded event and a spike in one tick"
    );
    let key = |e: &gnat::Event| (e.tick, e.micro, e.neuron, e.id);
    assert!(
        out.events.windows(2).all(|w| key(&w[0]) <= key(&w[1])),
        "trace events out of order"
    );
    let params = GnatParams {
        tau_ms: 5.0,
        dt_ms: 1.0,
        threshold: 0.05,
    };
    gnat::analyse(
        &topo.adjacency(Norm::L1Abs),
        &out.events,
        &params,
        Bounds::whole_run(out.ticks),
        gnat::METHOD_GRADED,
    )
    .expect("analysis accepts a mixed trace");
}

/// Review A1 on real data. Set `AARNN_EXPLORER_BIG_SOURCE=<project dir>:<source>`
/// for a project holding an import whose topology object is past the store's
/// whole-object read (a complete BANC import is 2.6 GB) and run with
/// `--ignored`: the topology is read back by the streamed path, its hash
/// verified, and its counts match the source record.
#[test]
#[ignore = "needs AARNN_EXPLORER_BIG_SOURCE (a large real import)"]
fn a_large_imported_topology_reads_back() {
    let spec = std::env::var("AARNN_EXPLORER_BIG_SOURCE").expect("AARNN_EXPLORER_BIG_SOURCE");
    let (dir, source) = spec.split_once(':').expect("<project dir>:<source>");
    let p = Project::open(Path::new(dir)).unwrap();
    let rec: serde_json::Value = p
        .get_json(
            &p.lookup(aarnn_explorer::store::RecordKind::Source, source)
                .unwrap(),
        )
        .unwrap();
    let h = rec["topology_object"].as_str().unwrap();
    let len = std::fs::metadata(p.object_file(h).unwrap()).unwrap().len();
    assert!(len > aarnn_explorer::store::MAX_OBJECT_BYTES, "{len} bytes");
    let t: model::Topology = p.get_json(h).unwrap();
    let s = &rec["summary"];
    assert_eq!(
        t.count(model::Role::Hidden) as u64,
        s["hidden"].as_u64().unwrap()
    );
    let modulatory = t
        .synapses
        .iter()
        .filter(|x| x.class == model::SynClass::Modulatory)
        .count();
    assert_eq!(modulatory as u64, s["modulatory"].as_u64().unwrap());
    eprintln!(
        "{len} bytes: {} neurons, {} synapses ({modulatory} modulatory)",
        t.neurons.len(),
        t.synapses.len()
    );
}
