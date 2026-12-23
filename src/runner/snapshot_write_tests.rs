// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The streamed snapshot writer gives, byte for byte, what the in-memory
//! export gave: the owned `Runner::snapshot()` serialised to one string.

use super::*;
use crate::config::WeightStorage;
use std::io::Write;

/// The bytes the export gave before it streamed: the owned snapshot
/// serialised in memory.
fn in_memory(r: &Runner, style: SnapshotJsonStyle) -> Vec<u8> {
    let snapshot = r.snapshot();
    match style {
        SnapshotJsonStyle::Pretty => serde_json::to_vec_pretty(&snapshot),
        SnapshotJsonStyle::Compact => serde_json::to_vec(&snapshot),
    }
    .expect("serialise the owned snapshot")
}

fn streamed(r: &Runner, style: SnapshotJsonStyle) -> Vec<u8> {
    let mut out = Vec::new();
    r.write_network_json(&mut out, style)
        .expect("stream the snapshot");
    out
}

/// Equal bytes, or a panic naming where they first differ (never the
/// whole text).
fn assert_same_bytes(what: &str, expected: &[u8], actual: &[u8]) {
    if expected == actual {
        return;
    }
    let at = expected
        .iter()
        .zip(actual)
        .position(|(a, b)| a != b)
        .unwrap_or(expected.len().min(actual.len()));
    let around = |b: &[u8]| {
        let lo = at.saturating_sub(80);
        String::from_utf8_lossy(&b[lo..(at + 80).min(b.len())]).into_owned()
    };
    panic!(
        "{what}: {} bytes expected, {} streamed, first difference at byte {at}:\n\
         expected ...{}...\nstreamed ...{}...",
        expected.len(),
        actual.len(),
        around(expected),
        around(actual)
    );
}

/// A directory of its own under the temporary directory. Named from a
/// process-wide counter: runners seed the thread's `fastrand` generator,
/// so random names collide between tests.
fn scratch_dir(tag: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "aarnn-snapshot-write-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// Every way the runner writes its snapshot gives the in-memory bytes:
/// the stream (pretty and compact), `export_network_json` and the file
/// written by `export_network_to_path`, which leaves no temporary file
/// and reads back through the file import into the same state.
fn assert_streams_like_memory(r: &Runner, what: &str) {
    let pretty = in_memory(r, SnapshotJsonStyle::Pretty);
    for style in [SnapshotJsonStyle::Pretty, SnapshotJsonStyle::Compact] {
        assert_same_bytes(
            &format!("{what} ({style:?})"),
            &in_memory(r, style),
            &streamed(r, style),
        );
    }
    assert_same_bytes(
        &format!("{what} (export_network_json)"),
        &pretty,
        r.export_network_json().expect("export").as_bytes(),
    );

    let dir = scratch_dir("file");
    let path = dir.join("network.snapshot.json");
    for style in [SnapshotJsonStyle::Pretty, SnapshotJsonStyle::Compact] {
        let bytes = r
            .export_network_to_path(&path, style)
            .expect("export to a file");
        let on_disk = std::fs::read(&path).expect("read the file back");
        assert_eq!(bytes, on_disk.len() as u64, "{what}: bytes reported");
        assert_same_bytes(
            &format!("{what} (file, {style:?})"),
            &in_memory(r, style),
            &on_disk,
        );
        let names: Vec<_> = std::fs::read_dir(&dir)
            .expect("list the directory")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names.len(), 1, "{what}: no temporary file left: {names:?}");

        // The file reads back without a string: metadata, then the import.
        let metadata = decode_snapshot_metadata_from_path(&path).expect("metadata from the file");
        assert_eq!(metadata.t, r.t, "{what}: metadata step");
        assert_eq!(metadata.net.num_hidden_layers, r.net.num_hidden_layers);
        let mut back = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        back.import_network_file(&path)
            .expect("import the file through a reader");
        let mut from_text = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        from_text
            .import_network_json(std::str::from_utf8(&on_disk).expect("UTF-8"))
            .expect("import the same text");
        assert_same_bytes(
            &format!("{what} (file import = text import, {style:?})"),
            &in_memory(&from_text, SnapshotJsonStyle::Compact),
            &in_memory(&back, SnapshotJsonStyle::Compact),
        );
    }
    std::fs::remove_dir_all(&dir).expect("remove the scratch dir");
}

fn step(r: &mut Runner, steps: usize) {
    let n = r.net.num_sensory_neurons;
    for t in 0..steps {
        let x: Vec<i8> = (0..n).map(|i| i8::from((t * 7 + i * 3) % 5 < 2)).collect();
        r.step(Some(&x));
    }
}

/// A small dense AARNN network, with or without routed morphology.
fn dense_network(morphology: bool) -> Runner {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = 2;
    net.max_layers = 2;
    net.num_hidden_per_layer_initial = 16;
    net.p_hidden = 0.3;
    net.use_morphology = morphology;
    net.morpho_growth_enabled = morphology;
    net.growth_enabled = true;
    net.aarnn_plasticity_enabled = true;
    net.aarnn_neuromod_transmission_enabled = true;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.rng = fastrand::Rng::with_seed(0x5eed);
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    r.set_morpho_async(false);
    r
}

/// `json` restored with its recurrent and I/O matrices stored `storage`.
fn restored(json: &str, storage: WeightStorage) -> Runner {
    let mut v: serde_json::Value = serde_json::from_str(json).expect("snapshot json");
    v["net"]["weight_storage"] = serde_json::to_value(storage).expect("storage");
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.import_network_json(&v.to_string()).expect("import");
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    r.set_morpho_async(false);
    r
}

#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn morphology_synapses(r: &Runner) -> usize {
    r.morph.synapses.len()
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn morphology_synapses(_: &Runner) -> usize {
    0
}

#[test]
fn dense_snapshots_stream_like_the_in_memory_export() {
    for morphology in [false, true] {
        let mut r = dense_network(morphology);
        assert_streams_like_memory(&r, &format!("dense, morphology {morphology}, fresh"));
        step(&mut r, 40);
        assert!(!r.any_sparse_weights());
        if morphology && cfg!(all(feature = "morpho", feature = "growth3d")) {
            assert!(morphology_synapses(&r) > 0, "a morphology to write");
        }
        assert_streams_like_memory(&r, &format!("dense, morphology {morphology}, stepped"));
    }
}

#[test]
fn sparse_snapshots_stream_like_the_in_memory_export() {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = 1;
    net.max_layers = 1;
    net.num_hidden_per_layer_initial = 24;
    net.p_hidden = 0.3;
    net.use_morphology = false;
    net.morpho_growth_enabled = false;
    net.growth_enabled = true;
    net.aarnn_plasticity_enabled = true;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.rng = fastrand::Rng::with_seed(0x5eed);
    let json = serde_json::to_string(&r.snapshot()).expect("snapshot");

    let mut s = restored(&json, WeightStorage::Sparse);
    assert!(s.rec_is_sparse(0) && s.sparse_in.is_some() && s.sparse_out.is_some());
    // An explicit zero is stored but never written (`to_csr` drops it).
    if let Some(row) = s
        .rec_sparse_mut(0)
        .and_then(|m| m.rows.iter_mut().find(|row| !row.is_empty()))
    {
        row.with_weights_mut(|_, w| w[0] = 0.0);
    }
    assert_streams_like_memory(&s, "sparse, fresh");
    step(&mut s, 40);
    let text = String::from_utf8(streamed(&s, SnapshotJsonStyle::Compact)).expect("UTF-8");
    assert!(text.contains("\"csr\"") && text.contains("\"format_version\":1"));
    assert_streams_like_memory(&s, "sparse, stepped");

    // The import builds a morphology from the sparse rows (whatever
    // `use_morphology` says); without one the state writes no synapse.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    {
        assert!(
            morphology_synapses(&s) > 0,
            "the sparse import built a morphology"
        );
        let mut bare = restored(&json, WeightStorage::Sparse);
        bare.morph = crate::morphology::Morphology::default();
        bare.syn_ax_len.clear();
        bare.syn_den_len.clear();
        bare.syn_ax_steps = RouteSteps::default();
        assert_streams_like_memory(&bare, "sparse, no morphology");
    }
}

/// The optional and rarely set fields: execution range, labels,
/// electrical synapses (dense and as junction lists), reconstruction
/// error and budget, legacy myelin, evolve state, world model.
#[test]
fn optional_snapshot_fields_stream_like_the_in_memory_export() {
    let mut r = dense_network(true);
    step(&mut r, 10);
    r.layer_range = Some(0..2);
    r.connectome_labels = Some(serde_json::json!({
        "schema": "test",
        "cells": ["a", "b"],
        "nested": {"x": 1.5, "y": [1, 2, 3]}
    }));
    r.world_model_proj = Some(Array2::from_shape_fn((2, 3), |(i, j)| {
        (i * 3 + j) as f64 * 0.25
    }));
    r.world_model_state = vec![0.5, -0.25];
    let n = r.layer_size(0);
    let mut g = Array2::<f64>::zeros((n, n));
    g[(0, 1)] = 0.3;
    g[(1, 0)] = 0.3;
    r.w_gap = vec![g, Array2::zeros((r.layer_size(1), r.layer_size(1)))];
    r.rebuild_gap_routes().expect("gap routes");
    #[cfg(feature = "growth3d")]
    {
        r.procedural_reconstruction_error = Some("not reconstructed: \"test\"".to_owned());
        r.procedural_reconstruction_budget = Some(PointReconstructionBudget {
            tier: PointReconstructionTier::Environment,
            max_connections: 7,
        });
    }
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    {
        r.syn_myelin = vec![0.25; r.syn_ax_len.len().max(1)];
        r.myelin_onset_done = true;
    }
    assert_streams_like_memory(&r, "optional fields");
    let text = String::from_utf8(streamed(&r, SnapshotJsonStyle::Compact)).expect("UTF-8");
    for key in [
        "\"layer_range\":[0,2]",
        "\"connectome_labels\"",
        "\"w_gap\"",
    ] {
        assert!(text.contains(key), "{key} written");
    }
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    for key in ["\"syn_myelin\"", "\"myelin_onset_done\":true"] {
        assert!(text.contains(key), "{key} written");
    }

    // Wide layers write their junctions as lists (`w_gap_sparse`).
    let (dense, sparse) = r.gap_layers_for_snapshot(1);
    assert!(dense.iter().all(|m| m.rows == 0) && !sparse.is_empty());
}

/// The growth-heavy regression network (growth, morphology, pruning,
/// plasticity, homeostat, neuromodulation) after enough steps to evolve
/// its morphology: the evolve state (#191) is written, and streamed alike.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
#[test]
fn growth_heavy_snapshot_streams_like_the_in_memory_export() {
    use crate::runner::ownership_tests::{drive, growth_heavy_snapshot, runner_from_snapshot};
    let mut r = runner_from_snapshot(&growth_heavy_snapshot(), None);
    for t in 0..120 {
        let x = drive(t, r.net.num_sensory_neurons);
        r.step(Some(&x));
    }
    assert!(morphology_synapses(&r) > 0);
    let text = String::from_utf8(streamed(&r, SnapshotJsonStyle::Compact)).expect("UTF-8");
    assert_eq!(
        text.contains("\"morpho_evolve\""),
        !r.morpho_evolve.for_snapshot().is_initial(),
        "the evolve state is written exactly when it is not the initial one"
    );
    assert_streams_like_memory(&r, "growth-heavy");
}

/// A captured (owned) snapshot streams to the bytes it serialises to.
#[test]
fn captured_snapshots_stream_like_their_text() {
    let mut r = dense_network(true);
    step(&mut r, 10);
    let snapshot = r.snapshot();
    let dir = scratch_dir("captured");
    let path = dir.join("captured.snapshot.json");
    for style in [SnapshotJsonStyle::Pretty, SnapshotJsonStyle::Compact] {
        let mut out = Vec::new();
        write_snapshot_json(&mut out, &snapshot, style).expect("stream");
        assert_same_bytes("captured stream", &in_memory(&r, style), &out);
        let bytes = write_snapshot_file(&path, &snapshot, style).expect("file");
        let on_disk = std::fs::read(&path).expect("read back");
        assert_eq!(bytes, on_disk.len() as u64);
        assert_same_bytes("captured file", &out, &on_disk);
    }
    std::fs::remove_dir_all(&dir).expect("remove the scratch dir");
}

/// A failed write leaves the previous file whole and no temporary file.
#[test]
fn a_failed_streamed_write_keeps_the_previous_file() {
    let dir = scratch_dir("failed");
    let path = dir.join("keep.snapshot.json");
    std::fs::write(&path, b"previous").expect("seed");
    let error = crate::shared_fs::atomic_write_streamed(&path, |out| {
        out.write_all(b"partial")?;
        anyhow::bail!("serialiser failed")
    })
    .expect_err("the write fails");
    assert!(format!("{error:#}").contains("serialiser failed"));
    assert_eq!(std::fs::read(&path).expect("read"), b"previous");
    assert_eq!(std::fs::read_dir(&dir).expect("list").count(), 1);
    std::fs::remove_dir_all(&dir).expect("remove the scratch dir");
}

/// A streamed sparse snapshot file reads back without a string as its text
/// does: the checkpoint detection, the metadata probe (shapes, presence
/// bytes, step) and the snapshot fingerprint are those of the text.
#[test]
fn a_streamed_file_probes_and_fingerprints_like_its_text() {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = 1;
    net.max_layers = 1;
    net.num_hidden_per_layer_initial = 24;
    net.p_hidden = 0.3;
    net.use_morphology = false;
    net.morpho_growth_enabled = false;
    let r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    let json = serde_json::to_string(&r.snapshot()).expect("snapshot");
    let mut s = restored(&json, WeightStorage::Sparse);
    step(&mut s, 20);
    let dir = scratch_dir("probe");
    let path = dir.join("sparse.snapshot.json");
    s.export_network_to_path(&path, SnapshotJsonStyle::Compact)
        .expect("export");
    let text = std::fs::read(&path).expect("read");
    assert!(crate::distributed::json_slice_names_member(&text, "net"));

    let from_file = decode_snapshot_metadata_from_path(&path).expect("file metadata");
    let from_text = decode_snapshot_metadata_from_slice(&text).expect("text metadata");
    assert_eq!(
        (
            from_file.t,
            from_file.input_rows,
            from_file.input_cols,
            from_file.output_rows,
            from_file.output_cols,
            &from_file.hidden_weight_shapes,
            from_file.presence_bytes,
        ),
        (
            from_text.t,
            from_text.input_rows,
            from_text.input_cols,
            from_text.output_rows,
            from_text.output_cols,
            &from_text.hidden_weight_shapes,
            from_text.presence_bytes,
        )
    );
    assert!(from_file.presence_bytes.is_some_and(|b| b > 0));

    let mut reader = std::io::BufReader::new(std::fs::File::open(&path).expect("open"));
    let mut decoded_file =
        decode_snapshot_from_reader_with_profile_backfill(&mut reader).expect("file decode");
    let mut decoded_text =
        decode_snapshot_with_profile_backfill(std::str::from_utf8(&text).expect("UTF-8"))
            .expect("text decode");
    assert!(decoded_file.w_hh_rec[0].csr.is_some(), "CSR read back");
    assert_eq!(
        crate::distributed::snapshot_fingerprint(&mut decoded_file),
        crate::distributed::snapshot_fingerprint(&mut decoded_text)
    );
    std::fs::remove_dir_all(&dir).expect("remove the scratch dir");
}

/// A written snapshot re-imports to the network it was written from. From
/// a source without runtime state (a complete connectome as imported), the
/// first re-import keeps every field outside `runtime_state` byte for byte;
/// inside it, the first import's defaults are normalised (`last_i_f` sized
/// to the layers, the growth targets set), so the second export is the
/// fixed point: it re-imports to the same bytes.
#[test]
fn a_written_snapshot_re_imports_to_the_same_network() {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 6;
    net.num_output_neurons = 4;
    net.num_hidden_layers = 1;
    net.max_layers = 1;
    net.num_hidden_per_layer_initial = 24;
    net.p_hidden = 0.3;
    net.use_morphology = false;
    net.morpho_growth_enabled = false;
    net.growth_enabled = true;
    let mut r = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    r.set_dt(1.0);
    r.rng = fastrand::Rng::with_seed(0x5eed);
    // As a connectome import writes it: no runtime state, no presence.
    let mut source = serde_json::to_value(r.snapshot()).expect("snapshot");
    source
        .as_object_mut()
        .expect("snapshot object")
        .remove("runtime_state");
    for k in ["p_in", "p_fwd", "p_bwd", "p_rec", "p_out"] {
        source[k] = serde_json::Value::Null;
    }
    let source = source.to_string();
    let dir = scratch_dir("round-trip");
    let path = dir.join("network.snapshot.json");
    for storage in [WeightStorage::Dense, WeightStorage::Sparse] {
        let first = restored(&source, storage);
        first
            .export_network_to_path(&path, SnapshotJsonStyle::Pretty)
            .expect("write the first export");
        let written = std::fs::read(&path).expect("read the first export");
        let mut again = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        again
            .import_network_file(&path)
            .expect("re-import the first export");
        let second = streamed(&again, SnapshotJsonStyle::Pretty);
        let a: serde_json::Value = serde_json::from_slice(&written).expect("first export");
        let b: serde_json::Value = serde_json::from_slice(&second).expect("second export");
        for (key, value) in a.as_object().expect("first export object") {
            if key != "runtime_state" {
                assert_eq!(
                    b.get(key),
                    Some(value),
                    "{storage:?}: `{key}` re-imports unchanged"
                );
            }
        }
        assert_eq!(
            a.as_object().map(|o| o.len()),
            b.as_object().map(|o| o.len()),
            "{storage:?}: the same top-level fields"
        );

        again
            .export_network_to_path(&path, SnapshotJsonStyle::Pretty)
            .expect("write the second export");
        let mut third = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        third
            .import_network_file(&path)
            .expect("re-import the second export");
        assert_same_bytes(
            &format!("{storage:?}: second export re-imported"),
            &second,
            &streamed(&third, SnapshotJsonStyle::Pretty),
        );
    }
    std::fs::remove_dir_all(&dir).expect("remove the scratch dir");
}

/// Follow-up 9: the Reset a state descends from travels with it. Every
/// export of this build writes it, `0` for a network never Reset; a
/// snapshot without it (an older build's) imports as not recorded, never as
/// "never Reset". The import and the metadata pass, which owner backups
/// record it from, read it back.
#[test]
fn the_reset_a_state_descends_from_is_written_and_read_back() {
    let mut r = dense_network(false);
    step(&mut r, 3);
    // A runner built from a configuration descends from no Reset.
    assert_eq!(r.reset_lineage_ms, Some(0));
    let never = String::from_utf8(streamed(&r, SnapshotJsonStyle::Compact)).expect("UTF-8");
    assert!(never.contains("\"reset_lineage_ms\":0"), "written as 0");
    let metadata =
        decode_snapshot_metadata_from_reader(never.as_bytes()).expect("metadata of the export");
    assert_eq!(metadata.reset_lineage_ms, Some(0));

    // Not recorded (an older build's snapshot): not written, read as None.
    r.reset_lineage_ms = None;
    assert_streams_like_memory(&r, "no reset lineage");
    let unset = String::from_utf8(streamed(&r, SnapshotJsonStyle::Compact)).expect("UTF-8");
    assert!(!unset.contains("reset_lineage_ms"), "not written");
    let metadata =
        decode_snapshot_metadata_from_reader(unset.as_bytes()).expect("metadata of the export");
    assert_eq!(metadata.reset_lineage_ms, None);
    let back = restored(&unset, WeightStorage::Dense);
    assert_eq!(back.reset_lineage_ms, None, "imported as not recorded");

    const RESET: u64 = 1_766_000_000_123;
    r.reset_lineage_ms = Some(RESET);
    assert_streams_like_memory(&r, "a reset lineage");
    let text = String::from_utf8(streamed(&r, SnapshotJsonStyle::Compact)).expect("UTF-8");
    assert!(
        text.contains("\"reset_lineage_ms\":1766000000123"),
        "written"
    );
    let metadata =
        decode_snapshot_metadata_from_reader(text.as_bytes()).expect("metadata of the export");
    assert_eq!(metadata.reset_lineage_ms, Some(RESET));
    let back = restored(&text, WeightStorage::Dense);
    assert_eq!(back.reset_lineage_ms, Some(RESET), "restored by the import");
    assert_eq!(back.t, r.t);
    let fresh = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        r.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    assert_eq!(fresh.reset_lineage_ms, Some(0));
}
