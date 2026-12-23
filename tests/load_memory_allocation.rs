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
//! allocation reaches, or the worker starts a load it has no room for.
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
        for (legacy, model) in [
            (false, LOAD_MEMORY_MODEL_CURRENT),
            (true, LOAD_MEMORY_MODEL_LEGACY),
        ] {
            let (loaded, steady, peak) = measured(|| load(&text, legacy));
            drop(loaded);
            let declared = worker_load_peak_for(&meta, payload, model);
            let breakdown = estimate_runner_memory_breakdown_for(&meta, payload, model);
            let modelled = breakdown.estimate();
            eprintln!(
                "morphology {morphology}, model {model}: modelled steady items {:?}",
                breakdown.steady
            );
            eprintln!(
                "morphology {morphology}, model {model}: payload {payload} B; the load holds {steady} B (modelled {}), peaks at {peak} B (modelled {}, declared {declared})",
                modelled.steady,
                modelled.load_peak_with_text(payload)
            );
            if declared < peak {
                short.push(format!(
                    "morphology {morphology}, model {model}: the load peaks at {peak} B, declared {declared} B"
                ));
            }
            // The modelled peak (without the payload floor) is held to the
            // placement plan's acceptance band, the import-peak model
            // within 15 %. The model takes the text phase as the payload in
            // place of the steady heap (`load_peak_with_text`); measured, the
            // text and its decoded copy peak together, a few per cent above
            // it here. The declared peak above must cover the load.
            let modelled_peak = modelled.load_peak_with_text(payload);
            if !morphology && modelled_peak.abs_diff(peak) > peak * 15 / 100 {
                short.push(format!(
                    "model {model}: the load peaks at {peak} B, modelled {modelled_peak} B (more than 15 % off)"
                ));
            }
            if !morphology && modelled.steady < steady {
                short.push(format!(
                    "model {model}: the load holds {steady} B, modelled {} B",
                    modelled.steady
                ));
            }
        }
    }
    assert!(
        short.is_empty(),
        "estimates against the allocation: {short:#?}"
    );
}
