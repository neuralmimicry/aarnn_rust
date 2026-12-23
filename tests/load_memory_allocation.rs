// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The load-memory estimates against the heap a build and a load really
//! allocate, counted by this binary's global allocator.
//!
//! A worker admits a load into its budget by the peak it is declared
//! (`worker_load_peak_for`), and a Reset or a bare configuration by
//! `estimate_configured_runner_bytes`. Each must be at least what the
//! allocation reaches, or the worker starts a load it has no room for. The
//! modelled peak must cover it on its own, without the payload floor, so
//! that the floor can be lowered.
//! Everything runs in one test: a counting allocator sees every thread of
//! the binary, so no other test may run beside it.

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{
    LOAD_MEMORY_MODEL_CURRENT, LOAD_MEMORY_MODEL_LEGACY, Runner,
    decode_snapshot_metadata_from_slice, decode_snapshot_with_profile_backfill,
    estimate_configured_runner_bytes, estimate_runner_memory_breakdown_for, worker_load_peak_for,
};
use aarnn_rust::sim::{Learning, NeuronModel};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(bytes: usize) {
    let live = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(live, Ordering::Relaxed);
}

fn shrank(bytes: usize) {
    LIVE.fetch_sub(bytes, Ordering::Relaxed);
}

// SAFETY: every call is forwarded to `System` with the caller's arguments;
// only the byte counters are added.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grew(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        shrank(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                shrank(layout.size() - new_size);
            }
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// What `work` allocates beyond what was live before it: (its result,
/// bytes it leaves allocated, its high-water mark).
fn measured<R>(work: impl FnOnce() -> R) -> (R, u64, u64) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let result = work();
    let after = LIVE.load(Ordering::Relaxed);
    let peak = PEAK.load(Ordering::Relaxed);
    (
        result,
        after.saturating_sub(before) as u64,
        peak.saturating_sub(before) as u64,
    )
}

/// An AARNN network as distributed loads run it (growth on), with routed
/// morphology or without.
fn network(morphology: bool) -> NetworkConfig {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 16;
    net.num_output_neurons = 8;
    net.num_hidden_layers = 2;
    net.max_layers = 2;
    net.num_hidden_per_layer_initial = 400;
    net.p_hidden = 0.1;
    net.growth_enabled = true;
    net.use_morphology = morphology;
    net.morpho_growth_enabled = morphology;
    net
}

fn configured(net: &NetworkConfig) -> Runner {
    Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
}

/// The worker's load of `text`: the payload received, decoded, freed, and
/// imported into an import shell (this build's path) or, as a worker that
/// predates it, into `Runner::new` of the snapshot's configuration.
fn load(text: &str, legacy: bool) -> Runner {
    let payload = text.to_owned();
    let snapshot = decode_snapshot_with_profile_backfill(&payload).expect("decode");
    drop(payload);
    let mut runner = match legacy {
        true => configured(&snapshot.net),
        false => Runner::try_for_snapshot_import(
            LIFParams::default(),
            STDPParams::default(),
            snapshot.net.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
            snapshot.loads_sparse(),
        )
        .expect("import shell"),
    };
    runner.import_snapshot(snapshot).expect("import");
    runner
}

#[test]
fn load_memory_estimates_cover_what_is_allocated() {
    let mut short = Vec::new();
    for morphology in [false, true] {
        let net = network(morphology);
        let (runner, built, build_peak) = measured(|| configured(&net));
        let estimate = estimate_configured_runner_bytes(&net);
        eprintln!(
            "morphology {morphology}: Runner::new holds {built} B (peak {build_peak} B), estimated {estimate} B"
        );
        if estimate < built {
            short.push(format!(
                "morphology {morphology}: the configured build holds {built} B, estimated {estimate} B"
            ));
        }

        let text = serde_json::to_string(&runner.snapshot()).expect("snapshot json");
        drop(runner);
        let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
        let payload = text.len() as u64;
        // The decoded snapshot alone: the census of what the model does not
        // see item by item (`decoded_rest_bytes`, `decoded_morph_bytes`)
        // must cover it with the modelled matrices.
        let (snapshot, decoded, _) =
            measured(|| decode_snapshot_with_profile_backfill(&text).expect("decode"));
        drop(snapshot);
        let modelled_decoded =
            estimate_runner_memory_breakdown_for(&meta, payload, LOAD_MEMORY_MODEL_CURRENT)
                .estimate()
                .decoded;
        eprintln!(
            "morphology {morphology}: payload {payload} B decodes to {decoded} B (modelled {modelled_decoded}: {} B morphology, {} B other sections)",
            meta.decoded_morph_bytes, meta.decoded_rest_bytes
        );
        if modelled_decoded < decoded {
            short.push(format!(
                "morphology {morphology}: the decoded snapshot holds {decoded} B, modelled {modelled_decoded} B"
            ));
        }
        for (legacy, model) in [
            (false, LOAD_MEMORY_MODEL_CURRENT),
            (true, LOAD_MEMORY_MODEL_LEGACY),
        ] {
            let (loaded, steady, peak) = measured(|| load(&text, legacy));
            drop(loaded);
            let declared = worker_load_peak_for(&meta, payload, model);
            let modelled = estimate_runner_memory_breakdown_for(&meta, payload, model).estimate();
            // The model alone, without the payload floor.
            let modelled_peak = modelled.load_peak_with_text(payload);
            eprintln!(
                "morphology {morphology}, model {model}: the load holds {steady} B (modelled {}), peaks at {peak} B (modelled {modelled_peak}, declared {declared})",
                modelled.steady
            );
            if modelled_peak < peak {
                short.push(format!(
                    "morphology {morphology}, model {model}: the load peaks at {peak} B, modelled {modelled_peak} B"
                ));
            }
            if declared < peak {
                short.push(format!(
                    "morphology {morphology}, model {model}: the load peaks at {peak} B, declared {declared} B"
                ));
            }
            if modelled.steady < steady {
                short.push(format!(
                    "morphology {morphology}, model {model}: the load holds {steady} B, modelled {} B",
                    modelled.steady
                ));
            }
            // Soft: how far above the measurement the model is (the
            // placement plan's acceptance band is 15 %). Reported, not
            // asserted: the model is an upper bound first.
            let over = (modelled_peak as f64 / peak.max(1) as f64 - 1.0) * 100.0;
            if over > 15.0 {
                eprintln!(
                    "[soft] morphology {morphology}, model {model}: the modelled peak is {over:.0} % above the measured one"
                );
            }
        }
    }
    assert!(
        short.is_empty(),
        "estimates below the allocation: {short:#?}"
    );
}
