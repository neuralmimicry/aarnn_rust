// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Memory audit of one `Runner` copy built from a snapshot.
//!
//! A counting global allocator measures the bytes the process holds on the
//! heap (`live`) and its high-water mark (`peak`) through the phases a node
//! goes through:
//!
//! 1. streaming decode of the snapshot and `import_snapshot` into the
//!    runner a node's `LoadNetwork` builds (`Runner::for_snapshot_import`:
//!    an import shell for a snapshot that loads sparse) (import peak);
//! 2. the loaded runner (live bytes per copy), with
//!    `Runner::heap_bytes_breakdown`;
//! 3. `steps` simulation steps with deterministic sensory input (step time
//!    and growth of the live set);
//! 4. `export_network_json` (export peak: the `snapshot()` copy plus the
//!    pretty JSON text);
//!
//! compares the three with what `estimate_runner_memory` predicts from the
//! snapshot's metadata alone (the node's admission control), and reports
//! RSS before and after `malloc_trim(0)` on glibc Linux, which shows how
//! much freed memory the allocator kept in its arenas.
//!
//! Usage:
//!   cargo run --release --features growth3d,morpho --example mem_audit -- \
//!     <snapshot.json> [steps] [--json out.json] [--no-export] [--morph-json]
//!
//! `--no-export` skips phase 4 (a complete connectome with morphology
//! exports past a laptop's memory). `--morph-json` counts the bytes the
//! morphology takes in the export's pretty JSON (streamed into a counter,
//! nothing held), and the bytes a copy of it holds (from the live set).
//!
//! Run it under a memory cap, one at a time, for multi-GB snapshots:
//!   systemd-run --user --scope -p MemoryMax=14G -p MemorySwapMax=0 \
//!     target/release/examples/mem_audit shared.snapshot.json 50

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::BufReader;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use aarnn_rust::config::{LIFParams, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Counting;
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

fn add(bytes: i64) {
    let now = LIVE.fetch_add(bytes, Ordering::Relaxed) + bytes;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every method forwards to the system allocator unchanged and only
// counts the sizes it was asked for.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(l) };
        if !p.is_null() {
            add(l.size() as i64);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        let p = unsafe { System.alloc_zeroed(l) };
        if !p.is_null() {
            add(l.size() as i64);
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) };
        LIVE.fetch_sub(l.size() as i64, Ordering::Relaxed);
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let q = unsafe { System.realloc(p, l, new) };
        if !q.is_null() {
            add(new as i64 - l.size() as i64);
        }
        q
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn live() -> i64 {
    LIVE.load(Ordering::Relaxed)
}

fn peak() -> i64 {
    PEAK.load(Ordering::Relaxed)
}

/// Start a new high-water mark at the current live set.
fn reset_peak() {
    PEAK.store(live(), Ordering::Relaxed);
}

fn mib(b: i64) -> f64 {
    b as f64 / 1048576.0
}

/// (VmRSS, VmHWM) in bytes.
fn rss() -> (i64, i64) {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let get = |k: &str| {
        s.lines()
            .find(|l| l.starts_with(k))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
            * 1024
    };
    (get("VmRSS:"), get("VmHWM:"))
}

fn report(stage: &str) {
    let (rss, hwm) = rss();
    println!(
        "[stage] {stage:<34} live={:>9.1} MiB peak={:>9.1} MiB rss={:>9.1} MiB hwm={:>9.1} MiB",
        mib(live()),
        mib(peak()),
        mib(rss),
        mib(hwm),
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim() -> bool {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: malloc_trim only returns free arena pages to the kernel.
    unsafe { malloc_trim(0) != 0 }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim() -> bool {
    false
}

/// Bytes written to it; nothing is kept.
struct CountingWriter(u64);

impl std::io::Write for CountingWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The morphology's share of an export: its pretty JSON at the depth the
/// snapshot writes it (`runtime_state.morph`), streamed into a counter.
#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn print_morphology_json(runner: &Runner) -> anyhow::Result<()> {
    #[derive(serde::Serialize)]
    struct Snapshot<'a> {
        runtime_state: State<'a>,
    }
    #[derive(serde::Serialize)]
    struct State<'a> {
        morph: &'a aarnn_rust::morphology::Morphology,
    }
    let value = Snapshot {
        runtime_state: State {
            morph: &runner.morph,
        },
    };
    let synapses = runner.morph.synapses.len().max(1) as f64;
    // Pretty, as `export_network_json` writes it; compact, as central owner
    // backups ask for it.
    for pretty in [true, false] {
        let mut counter = CountingWriter(0);
        let t = Instant::now();
        match pretty {
            true => serde_json::to_writer_pretty(&mut counter, &value)?,
            false => serde_json::to_writer(&mut counter, &value)?,
        }
        println!(
            "morphology json{} {:.1} MiB ({:.1} B a morphology synapse, {} synapses, {:.1} s)",
            if pretty { "" } else { " compact" },
            mib(counter.0 as i64),
            counter.0 as f64 / synapses,
            runner.morph.synapses.len(),
            t.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn print_morphology_json(_runner: &Runner) -> anyhow::Result<()> {
    anyhow::bail!("--morph-json needs the morpho and growth3d features")
}

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let json_out = match args.iter().position(|a| a == "--json") {
        Some(i) if i + 1 < args.len() => {
            let path = args.remove(i + 1);
            args.remove(i);
            Some(path)
        }
        _ => None,
    };
    let mut flag = |name: &str| match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    let no_export = flag("--no-export");
    let morph_json = flag("--morph-json");
    let Some(path) = args.first().cloned() else {
        anyhow::bail!(
            "usage: mem_audit <snapshot.json> [steps] [--json out.json] [--no-export] [--morph-json]"
        );
    };
    let steps: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let path = std::path::PathBuf::from(path);
    report("start");

    // The admission estimate the node computes before loading.
    let payload_bytes = std::fs::metadata(&path)?.len();
    let meta = aarnn_rust::runner::decode_snapshot_metadata_from_path(&path)?;
    let estimate = aarnn_rust::runner::estimate_runner_memory(&meta, payload_bytes);
    let base = live();
    reset_peak();

    // 1. Load as LoadNetwork does.
    let t0 = Instant::now();
    let file = std::fs::File::open(&path)?;
    let mut reader = BufReader::with_capacity(1 << 20, file);
    let snap = aarnn_rust::runner::decode_snapshot_from_reader_with_profile_backfill(&mut reader)?;
    drop(reader);
    let decode_s = t0.elapsed().as_secs_f64();
    report("decoded snapshot");
    let decoded = live() - base;
    // A snapshot that loads sparse goes into an import shell
    // (`Runner::for_snapshot_import`), as in LoadNetwork.
    let loads_sparse = snap.loads_sparse();
    let mut cfg = snap.net.clone();
    cfg.growth_enabled = true;
    cfg.use_morphology = true;
    cfg.use_aarnn_delays = true;
    cfg.morpho_growth_enabled = true;
    if cfg.aarnn_velocity <= 0.0 {
        cfg.aarnn_velocity = 10.0;
    }
    let mut runner = Runner::for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        cfg,
        NeuronModel::Aarnn,
        Learning::Aarnn,
        loads_sparse,
    );
    report("pre-import runner + decoded snapshot");
    println!(
        "loads_sparse={loads_sparse} pre-import resident_weight_bytes={}",
        runner.resident_weight_bytes()
    );
    let t1 = Instant::now();
    runner.import_snapshot(snap)?;
    let import_s = t1.elapsed().as_secs_f64();
    report("after import_snapshot");
    let import_peak = peak() - base;
    let loaded = live() - base;
    let rss_loaded = rss().0;
    let trimmed = trim();
    let rss_loaded_trimmed = rss().0;
    report("after import + malloc_trim(0)");
    let layers: Vec<usize> = (0..runner.net.num_hidden_layers)
        .map(|l| runner.layer_size(l))
        .collect();
    // Possible connections: the cells of the dense weight matrices.
    let cells: i64 = (runner.w_in.len()
        + runner.w_hh_fwd.iter().map(|m| m.len()).sum::<usize>()
        + runner.w_hh_bwd.iter().map(|m| m.len()).sum::<usize>()
        + runner.w_hh_rec.iter().map(|m| m.len()).sum::<usize>()
        + runner.w_out.len()) as i64;
    let sparse_synapses: usize = runner
        .sparse_rec
        .iter()
        .flatten()
        .chain(runner.sparse_in.iter())
        .chain(runner.sparse_out.iter())
        .map(|m| m.nnz())
        .sum();
    println!(
        "layers={layers:?} sensory={} outputs={} matrix cells={cells} sparse synapses={sparse_synapses}",
        runner.net.num_sensory_neurons, runner.net.num_output_neurons
    );

    // 2. Per-field breakdown of the loaded runner (heap bytes it holds).
    let print_breakdown = |runner: &Runner, live: i64| {
        let breakdown = runner.heap_bytes_breakdown();
        let accounted: usize = breakdown.iter().map(|(_, b)| *b).sum();
        println!("--- Runner::heap_bytes_breakdown (largest first) ---");
        let mut rows = breakdown.clone();
        rows.sort_by(|a, b| b.1.cmp(&a.1));
        for (name, b) in rows.iter().filter(|r| r.1 >= 1 << 20) {
            println!(
                "{:>10.1} MiB {:>6.2}%  {name}",
                mib(*b as i64),
                100.0 * *b as f64 / live.max(1) as f64
            );
        }
        println!(
            "accounted {:.1} MiB of {:.1} MiB measured live",
            mib(accounted as i64),
            mib(live)
        );
    };
    print_breakdown(&runner, loaded);

    // 3. Steps.
    let mut rng = 0x5eedu64;
    let mut step_ms = Vec::with_capacity(steps);
    for _ in 0..steps {
        let s: Vec<i8> = (0..runner.net.num_sensory_neurons)
            .map(|_| {
                rng = rng
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                i8::from((rng >> 33).is_multiple_of(50))
            })
            .collect();
        let t = Instant::now();
        runner.step(Some(&s));
        step_ms.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let mut sorted = step_ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mean_ms = step_ms.iter().sum::<f64>() / step_ms.len().max(1) as f64;
    let p50_ms = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    if steps > 0 {
        report("after steps");
        println!("steps={steps} mean_ms={mean_ms:.1} p50_ms={p50_ms:.1}");
    }
    let stepped = live() - base;
    if steps > 0 {
        print_breakdown(&runner, stepped);
    }

    if morph_json {
        print_morphology_json(&runner)?;
    }

    // 4. Export as a node's GetNetworkSnapshot / autosave does.
    reset_peak();
    let before_export = live();
    let t2 = Instant::now();
    let (export_peak, export_transient, json_len) = if no_export {
        println!("export skipped (--no-export)");
        (0, 0, 0)
    } else {
        let json = runner.export_network_json()?;
        let json_len = json.len();
        report("export_network_json (text held)");
        drop(json);
        (peak() - base, peak() - before_export, json_len)
    };
    let export_s = t2.elapsed().as_secs_f64();
    report("after export, text dropped");
    let rss_exported = rss().0;
    trim();
    let rss_exported_trimmed = rss().0;
    report("after export + malloc_trim(0)");

    // Per possible connection: a dense matrix cell or a stored synapse.
    let per_cell = |b: i64| b as f64 / (cells + sparse_synapses as i64).max(1) as f64;
    println!("--- summary ---");
    println!(
        "decoded snapshot  {:>9.1} MiB  ({decode_s:.1} s decode)",
        mib(decoded)
    );
    println!(
        "import peak       {:>9.1} MiB  {:>5.1} B/cell  ({import_s:.1} s import)",
        mib(import_peak),
        per_cell(import_peak)
    );
    println!(
        "live after import {:>9.1} MiB  {:>5.1} B/cell",
        mib(loaded),
        per_cell(loaded)
    );
    println!(
        "live after steps  {:>9.1} MiB  {:>5.1} B/cell",
        mib(stepped),
        per_cell(stepped)
    );
    println!(
        "export peak       {:>9.1} MiB  {:>5.1} B/cell  (transient {:.1} MiB, {:.1} MiB JSON, {export_s:.1} s)",
        mib(export_peak),
        per_cell(export_peak),
        mib(export_transient),
        mib(json_len as i64)
    );
    let versus = |name: &str, estimated: u64, measured: i64| {
        println!(
            "estimate {name:<12} {:>9.1} MiB = {:+.1} % of measured {:.1} MiB",
            mib(estimated as i64),
            100.0 * (estimated as i64 - measured) as f64 / measured.max(1) as f64,
            mib(measured)
        );
    };
    versus("steady", estimate.steady, loaded);
    if steps > 0 {
        // A running network holds more than a just-loaded one.
        versus("steady/steps", estimate.steady, stepped);
    }
    versus("import peak", estimate.import_peak, import_peak);
    if !no_export {
        versus("export peak", estimate.export_peak, export_peak);
    } else {
        println!(
            "estimate export peak  {:>9.1} MiB (export not run)",
            mib(estimate.export_peak as i64)
        );
    }
    println!(
        "rss loaded {:.1} -> {:.1} MiB after malloc_trim ({trimmed}); after export {:.1} -> {:.1} MiB",
        mib(rss_loaded),
        mib(rss_loaded_trimmed),
        mib(rss_exported),
        mib(rss_exported_trimmed)
    );
    if let Some(out) = json_out {
        let summary = serde_json::json!({
            "snapshot_bytes": payload_bytes,
            "layers": layers,
            "matrix_cells": cells,
            "sparse_synapses": sparse_synapses,
            "loads_sparse": loads_sparse,
            "decoded_bytes": decoded,
            "import_peak_bytes": import_peak,
            "live_after_import_bytes": loaded,
            "live_after_steps_bytes": stepped,
            "export_peak_bytes": export_peak,
            "export_transient_bytes": export_transient,
            "export_json_bytes": json_len,
            "estimate_steady_bytes": estimate.steady,
            "estimate_import_peak_bytes": estimate.import_peak,
            "estimate_export_peak_bytes": estimate.export_peak,
            "steps": steps,
            "step_mean_ms": mean_ms,
            "step_p50_ms": p50_ms,
            "rss_loaded": rss_loaded,
            "rss_loaded_trimmed": rss_loaded_trimmed,
            "rss_exported": rss_exported,
            "rss_exported_trimmed": rss_exported_trimmed,
        });
        std::fs::write(out, serde_json::to_string_pretty(&summary)?)?;
    }
    Ok(())
}
