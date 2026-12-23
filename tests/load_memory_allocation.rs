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
//!
//! The model's base term (`BREAKDOWN_RUNNER_BASE`, 64 MiB) is more than a
//! small network allocates in all, so it is checked apart: a minimal
//! network (one cell a layer) must be covered by the model with it, and
//! what the network allocates beyond the minimal one by the model without
//! it.
//!
//! With `morpho` and `growth3d` (as CI's Verify job builds the integration
//! tests: `--all-features`), `Runner::new` routes a morphology on the
//! network's weights and its snapshot stores it: the test requires that,
//! and loads the snapshot also as a network that routes through it
//! (`use_morphology`). Without those features no snapshot carries a
//! morphology, and only the dense case runs. With them, the test also
//! measures what a dense load holds per synapse of the morphology routed on
//! its weights, which `ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE` must cover.
//!
//! Everything runs in one test: a counting allocator sees every thread of
//! the binary, so no other test may run beside it.

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{
    BREAKDOWN_POINT_RECONSTRUCTION, BREAKDOWN_RUNNER_BASE, ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE,
    LOAD_MEMORY_MODEL_CURRENT, LOAD_MEMORY_MODEL_LEGACY, LegacyBuild, Runner,
    RunnerMemoryBreakdown, RunnerMemoryEstimate, decode_snapshot_metadata_from_slice,
    decode_snapshot_with_profile_backfill, estimate_configured_runner_bytes,
    estimate_runner_memory_breakdown_for, estimate_runner_memory_breakdown_for_build,
    run_as_full_aarnn, worker_load_peak_for_build,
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

/// An AARNN network as distributed loads run it (growth on), of `cells` a
/// hidden layer, with routed morphology or without. Without, under
/// `morpho` and `growth3d`, `Runner::new` still routes a morphology on its
/// dense weights; with, it zeroes them (AARNN grows its synapses), and
/// stores almost no morphology.
fn network(cells: usize, morphology: bool) -> NetworkConfig {
    let mut net = NetworkConfig::default();
    net.num_sensory_neurons = 16;
    net.num_output_neurons = 8;
    net.num_hidden_layers = 2;
    net.max_layers = 2;
    net.num_hidden_per_layer_initial = cells;
    net.p_hidden = 0.1;
    net.growth_enabled = true;
    net.use_morphology = morphology;
    net.morpho_growth_enabled = morphology;
    net
}

/// Cells a hidden layer of the measured network.
const CELLS: usize = 400;

fn configured(net: &NetworkConfig) -> Runner {
    Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
}

/// A load path: this build's (an import shell), or a worker's that
/// predates it, which builds `Runner::new` of the snapshot's configuration
/// first, as the load runs it.
#[derive(Clone, Copy, Debug)]
enum Path {
    Current,
    Legacy(LegacyBuild),
}

impl Path {
    /// The load-model bits of the path.
    fn model(self) -> u32 {
        match self {
            Self::Current => LOAD_MEMORY_MODEL_CURRENT,
            Self::Legacy(_) => LOAD_MEMORY_MODEL_LEGACY,
        }
    }

    /// What its legacy path builds (the estimate's default on this one).
    fn build(self) -> LegacyBuild {
        match self {
            Self::Current => LegacyBuild::FullAarnn,
            Self::Legacy(build) => build,
        }
    }

    fn label(self) -> String {
        match self {
            Self::Current => format!("model {LOAD_MEMORY_MODEL_CURRENT}"),
            Self::Legacy(LegacyBuild::FullAarnn) => {
                format!("model {LOAD_MEMORY_MODEL_LEGACY}, full AARNN")
            }
            Self::Legacy(LegacyBuild::AsConfigured(model)) => {
                format!("model {LOAD_MEMORY_MODEL_LEGACY}, {}", model.to_str())
            }
        }
    }
}

/// The worker's load of `text`: the payload received, decoded, freed, and
/// imported into an import shell (this build's path) or, as a worker that
/// predates it, into `Runner::new` of the snapshot's configuration, as the
/// worker gives it: run as full AARNN (`run_as_full_aarnn`, which zeroes
/// the weights it draws), or as it is for another model.
fn load(text: &str, path: Path) -> Runner {
    let payload = text.to_owned();
    let snapshot = decode_snapshot_with_profile_backfill(&payload).expect("decode");
    drop(payload);
    let new = |net: NetworkConfig, model: NeuronModel, learning: Learning| {
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            model,
            learning,
        )
    };
    let mut runner = match path {
        Path::Current => Runner::try_for_snapshot_import(
            LIFParams::default(),
            STDPParams::default(),
            snapshot.net.clone(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
            snapshot.loads_sparse(),
        )
        .expect("import shell"),
        Path::Legacy(LegacyBuild::FullAarnn) => {
            let mut net = snapshot.net.clone();
            run_as_full_aarnn(&mut net);
            new(net, NeuronModel::Aarnn, Learning::Aarnn)
        }
        Path::Legacy(LegacyBuild::AsConfigured(model)) => {
            new(snapshot.net.clone(), model, Learning::Stdp)
        }
    };
    runner.import_snapshot(snapshot).expect("import");
    runner
}

/// The load paths: this build's (an import shell), and the legacy one of
/// a load run as full AARNN and of one that names another model (whose
/// configured runner routes its morphology on the weights it draws).
const PATHS: [Path; 3] = [
    Path::Current,
    Path::Legacy(LegacyBuild::FullAarnn),
    Path::Legacy(LegacyBuild::AsConfigured(NeuronModel::Lif)),
];

/// A figure measured, and modelled with and without the base term.
#[derive(Clone, Copy, Debug, Default)]
struct Figure {
    measured: u64,
    modelled: u64,
    modelled_without_base: u64,
}

/// One snapshot's figures, by name.
#[derive(Debug, Default)]
struct Figures {
    figures: Vec<(String, Figure)>,
    /// The declared peaks (with the payload floor), by load path.
    declared: Vec<(String, u64, u64)>,
    stores_morphology: bool,
    decoded_morph_bytes: u64,
}

/// `breakdown`'s estimate without its base term.
fn without_base(breakdown: &RunnerMemoryBreakdown) -> RunnerMemoryEstimate {
    let mut breakdown = breakdown.clone();
    for items in [
        &mut breakdown.steady,
        &mut breakdown.import_built,
        &mut breakdown.import_decoded,
        &mut breakdown.export,
    ] {
        items.retain(|&(name, _)| name != BREAKDOWN_RUNNER_BASE);
    }
    breakdown.estimate()
}

/// The base term itself. Loading the minimal network on both paths first
/// also leaves the binary's one-time allocations (thread pools, caches)
/// out of every measurement.
fn base_term() -> u64 {
    let net = network(1, false);
    let text = serde_json::to_string(&configured(&net).snapshot()).expect("snapshot json");
    for path in PATHS {
        drop(load(&text, path));
    }
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    estimate_runner_memory_breakdown_for(&meta, text.len() as u64, LOAD_MEMORY_MODEL_CURRENT)
        .steady
        .iter()
        .find(|&&(name, _)| name == BREAKDOWN_RUNNER_BASE)
        .map(|&(_, bytes)| bytes)
        .expect("a base term")
}

/// The configured build of `net` (a Reset, a bare configuration), measured
/// and modelled.
fn configured_build(net: &NetworkConfig, base: u64) -> (Runner, Figure) {
    let (runner, built, _) = measured(|| configured(net));
    let estimate = estimate_configured_runner_bytes(net, NeuronModel::Aarnn);
    (
        runner,
        Figure {
            measured: built,
            modelled: estimate,
            modelled_without_base: estimate.saturating_sub(base),
        },
    )
}

/// The figures of loading `text`.
fn load_figures(text: &str, figures: &mut Figures) {
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    let payload = text.len() as u64;
    figures.stores_morphology = meta.stores_morphology;
    figures.decoded_morph_bytes = meta.decoded_morph_bytes;
    // The decoded snapshot alone: the census of what the model does not
    // see item by item (`decoded_rest_bytes`, `decoded_morph_bytes`) must
    // cover it with the modelled matrices. No base term in it.
    let (snapshot, decoded, _) =
        measured(|| decode_snapshot_with_profile_backfill(text).expect("decode"));
    drop(snapshot);
    let current = estimate_runner_memory_breakdown_for(&meta, payload, LOAD_MEMORY_MODEL_CURRENT);
    figures.figures.push((
        "decoded snapshot".to_owned(),
        Figure {
            measured: decoded,
            modelled: current.estimate().decoded,
            modelled_without_base: without_base(&current).decoded,
        },
    ));
    for path in PATHS {
        let (loaded, steady, peak) = measured(|| load(text, path));
        drop(loaded);
        let breakdown =
            estimate_runner_memory_breakdown_for_build(&meta, payload, path.model(), path.build());
        let modelled = breakdown.estimate();
        let bare = without_base(&breakdown);
        let label = path.label();
        figures.figures.push((
            format!("load peak, {label}"),
            Figure {
                measured: peak,
                // The model alone, without the payload floor.
                modelled: modelled.load_peak_with_text(payload),
                modelled_without_base: bare.load_peak_with_text(payload),
            },
        ));
        figures.figures.push((
            format!("loaded runner, {label}"),
            Figure {
                measured: steady,
                modelled: modelled.steady,
                modelled_without_base: bare.steady,
            },
        ));
        figures.declared.push((
            format!("declared peak, {label}"),
            peak,
            worker_load_peak_for_build(&meta, payload, path.model(), path.build()),
        ));
    }
}

/// The snapshot text of `runner`, as a network that routes through its
/// stored morphology when `routed`.
fn snapshot_text(runner: &Runner, routed: bool) -> String {
    let text = serde_json::to_string(&runner.snapshot()).expect("snapshot json");
    if !routed {
        return text;
    }
    let mut snapshot = decode_snapshot_with_profile_backfill(&text).expect("decode");
    snapshot.net.use_morphology = true;
    snapshot.net.morpho_growth_enabled = true;
    serde_json::to_string(&snapshot).expect("snapshot json")
}

/// The figures of the network of `cells` a layer: its configured builds,
/// and its snapshot's loads (as a routed-morphology network too when
/// `routed`).
fn figures_of(cells: usize, routed: bool, base: u64) -> Figures {
    let mut figures = Figures::default();
    let (runner, dense) = configured_build(&network(cells, false), base);
    figures.figures.push(("configured build".to_owned(), dense));
    if routed {
        let (_, grown) = configured_build(&network(cells, true), base);
        figures
            .figures
            .push(("configured build, morphology on".to_owned(), grown));
    }
    let text = snapshot_text(&runner, routed);
    drop(runner);
    load_figures(&text, &mut figures);
    figures
}

/// Whether this build routes and stores morphology.
const MORPHOLOGY: bool = cfg!(all(feature = "morpho", feature = "growth3d"));

/// The synapses a snapshot's writer recorded (`present_synapses`).
fn recorded_synapses(text: &str) -> u64 {
    let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
    let present = meta.present_synapses.expect("recorded synapses");
    present.w_in
        + present.w_out
        + present
            .w_hh_fwd
            .iter()
            .chain(&present.w_hh_bwd)
            .chain(&present.w_hh_rec)
            .sum::<u64>()
}

/// What a runner holds per synapse of its dense weights beyond what the
/// rest of the model charges for it, measured: two networks of `CELLS` a
/// layer, routed on their dense weights, at hidden densities 0.02 and 0.08
/// (about 14,000 and 52,000 synapses: neither near a power of two, where a
/// vector grown by doubling would double its capacity and swing the slope).
/// `build`: the growth of `Runner::new`'s heap between them, per present
/// synapse added (the build routes one on each). `load`: the growth of the
/// loaded runner's heap (from snapshots that store the morphology, which
/// the import restores as it is), less the growth of the model's other
/// steady items (the presence counters), per stored synapse record added.
/// Neither load routes a point-only reconstruction (`no_reconstruction`):
/// the default budget would build one at the lower density only, and its
/// drop would land in the slope.
#[derive(Debug)]
struct PerSynapse {
    build: f64,
    load: f64,
    synapses: (u64, u64),
    records: (u64, u64),
}

fn dense_morphology_per_synapse() -> PerSynapse {
    let mut points = Vec::new();
    for p_hidden in [0.02, 0.08] {
        let mut net = network(CELLS, false);
        net.p_hidden = p_hidden;
        let (runner, built, _) = measured(|| configured(&net));
        let text =
            no_reconstruction(&serde_json::to_string(&runner.snapshot()).expect("snapshot json"));
        drop(runner);
        let synapses = recorded_synapses(&text);
        let meta = decode_snapshot_metadata_from_slice(text.as_bytes()).expect("metadata");
        let records = meta.stored_morphology_synapses;
        let others: u64 = estimate_runner_memory_breakdown_for(
            &meta,
            text.len() as u64,
            LOAD_MEMORY_MODEL_CURRENT,
        )
        .steady
        .iter()
        .filter(|(name, _)| {
            !name.starts_with("morphology") && *name != BREAKDOWN_POINT_RECONSTRUCTION
        })
        .map(|&(_, bytes)| bytes)
        .sum();
        let (loaded, steady, _) = measured(|| load(&text, Path::Current));
        drop(loaded);
        points.push((
            synapses,
            records,
            built as f64,
            steady as f64,
            others as f64,
        ));
    }
    let [
        (low, records_low, built_low, steady_low, others_low),
        (high, records_high, built_high, steady_high, others_high),
    ] = points[..]
    else {
        unreachable!("two densities")
    };
    let added = high.saturating_sub(low).max(1) as f64;
    let records_added = records_high.saturating_sub(records_low).max(1) as f64;
    PerSynapse {
        build: (built_high - built_low) / added,
        load: ((steady_high - steady_low) - (others_high - others_low)) / records_added,
        synapses: (low, high),
        records: (records_low, records_high),
    }
}

/// `text` with a point-only reconstruction budget of one connection
/// recorded and none stored: the import counts the connections and builds
/// no reconstruction.
fn no_reconstruction(text: &str) -> String {
    let mut value: serde_json::Value = serde_json::from_str(text).expect("snapshot json");
    value["procedural_reconstruction"] = serde_json::Value::Null;
    value["procedural_reconstruction_budget"] =
        serde_json::json!({ "tier": "resources", "max_connections": 1 });
    value.to_string()
}

/// The measured basis of `ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE`, the
/// dense loads' morphology charge (follow-up 6): it must cover what is
/// measured, at the morphology format it was measured at.
fn dense_morphology_rate_covers(short: &mut Vec<String>) {
    if !MORPHOLOGY {
        return;
    }
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    assert_eq!(
        aarnn_rust::runner::MORPH_SNAPSHOT_FORMAT,
        aarnn_rust::runner::ESTIMATE_DENSE_MORPH_FORMAT,
        "the morphology format changed: measure ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE again"
    );
    let per = dense_morphology_per_synapse();
    eprintln!(
        "dense morphology: {:.1} B a synapse built ({} -> {} present), {:.1} B a record loaded ({} -> {} stored); charged {} B",
        per.build,
        per.synapses.0,
        per.synapses.1,
        per.load,
        per.records.0,
        per.records.1,
        ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE
    );
    // Not vacuous: the morphology is routed on the weights, and stored.
    assert!(
        per.synapses.1 > per.synapses.0 + 10_000 && per.records.1 > per.records.0 + 10_000,
        "{per:?}: too few synapses added"
    );
    assert!(
        per.build > 64.0 && per.load > 64.0,
        "{per:?}: no morphology routed"
    );
    let measured = per.build.max(per.load);
    if (ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE as f64) < measured {
        short.push(format!(
            "dense morphology: {measured:.1} B a synapse measured, {ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE} B charged"
        ));
    }
}

#[test]
fn load_memory_estimates_cover_what_is_allocated() {
    let base = base_term();
    let mut short = Vec::new();
    dense_morphology_rate_covers(&mut short);
    let routed_cases: &[bool] = if MORPHOLOGY { &[false, true] } else { &[false] };
    for &routed in routed_cases {
        let case = if routed {
            "routed morphology"
        } else {
            "dense weights"
        };
        let minimal = figures_of(1, routed, base);
        let network = figures_of(CELLS, routed, base);
        if MORPHOLOGY {
            // Not vacuous: the snapshot stores the morphology routed on its
            // weights, and the load restores it.
            assert!(network.stores_morphology, "{case}: no stored morphology");
            assert!(
                network.decoded_morph_bytes >= 8 << 20,
                "{case}: {} B of stored morphology",
                network.decoded_morph_bytes
            );
        }
        for ((name, small), (_, figure)) in minimal.figures.iter().zip(&network.figures) {
            let grown = figure.measured.saturating_sub(small.measured);
            eprintln!(
                "{case}, {name}: measured {} B (minimal network {} B, so {grown} B for its size), modelled {} B ({} B without the base term)",
                figure.measured, small.measured, figure.modelled, figure.modelled_without_base
            );
            for (what, measured, modelled) in [
                ("the minimal network", small.measured, small.modelled),
                ("the network", figure.measured, figure.modelled),
                (
                    "the network beyond the minimal one, without the base term",
                    grown,
                    figure.modelled_without_base,
                ),
            ] {
                if modelled < measured {
                    short.push(format!(
                        "{case}, {name}, {what}: allocates {measured} B, modelled {modelled} B"
                    ));
                }
            }
            // Soft: how far above the measurement the model is (the
            // placement plan's acceptance band is 15 %). Reported, not
            // asserted.
            let over = (figure.modelled as f64 / figure.measured.max(1) as f64 - 1.0) * 100.0;
            if over > 15.0 {
                eprintln!("[soft] {case}, {name}: modelled {over:.0} % above the measurement");
            }
        }
        for (name, peak, declared) in &network.declared {
            if declared < peak {
                short.push(format!(
                    "{case}, {name}: the load peaks at {peak} B, declared {declared} B"
                ));
            }
        }
        // The fixture is large enough to say something: its load allocates
        // well beyond a minimal network's.
        let peak = |figures: &Figures| {
            figures
                .figures
                .iter()
                .find(|(name, _)| name.starts_with("load peak"))
                .map_or(0, |(_, figure)| figure.measured)
        };
        let grown = peak(&network).saturating_sub(peak(&minimal));
        assert!(
            grown >= 4 << 20,
            "{case}: the load allocates only {grown} B beyond a minimal network's"
        );
    }
    assert!(
        short.is_empty(),
        "estimates below the allocation: {short:#?}"
    );
}
