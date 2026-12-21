// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Memory of a streamed full-snapshot export, and its round trip.
//!
//! 1. Load the snapshot as a node preloads a sparse one: an import shell
//!    (`Runner::import_shell`) and the file import
//!    (`Runner::import_network_file`, a buffered reader, no string). The
//!    import builds the morphology from the sparse rows.
//! 2. Optionally `steps` steps.
//! 3. `Runner::export_network_to_path` to `out` (pretty, or compact with
//!    `--compact`): serialised from the runner's own state straight into
//!    the file, with no copy of the state and no text in memory.
//! 4. The written file's SHA-256 and metadata probe
//!    (`decode_snapshot_metadata_from_path`).
//! 5. The runner dropped, the written file re-imported into a new shell,
//!    and its export (streamed into a hash, nothing kept) compared with the
//!    file: the round trip gives the same bytes.
//!
//! Each phase reports the heap peak (a counting allocator) and the peak
//! RSS (`VmHWM`, reset before the export and before the re-import through
//! `/proc/self/clear_refs`).
//!
//! Usage (one at a time, under a memory cap):
//!   systemd-run --user --scope -p MemoryMax=8G -p MemorySwapMax=0 \
//!     target/release/examples/snapshot_stream_audit <snapshot.json> <out.json> \
//!     [--compact] [--steps N] [--keep] [--json summary.json]
//!
//! `out` is deleted at the end unless `--keep`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Instant;

use aarnn_rust::config::{LIFParams, STDPParams};
use aarnn_rust::runner::{Runner, SnapshotJsonStyle};
use aarnn_rust::sim::{Learning, NeuronModel};
use sha2::{Digest, Sha256};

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

/// Start a new peak RSS at the current RSS (Linux 4.0+), and a new heap
/// peak at the current live set.
fn reset_peaks() {
    let _ = std::fs::write("/proc/self/clear_refs", b"5");
    reset_peak();
}

fn report(stage: &str) {
    let (rss, hwm) = rss();
    println!(
        "[stage] {stage:<40} live={:>9.1} MiB peak={:>9.1} MiB rss={:>9.1} MiB hwm={:>9.1} MiB",
        mib(live()),
        mib(peak()),
        mib(rss),
        mib(hwm),
    );
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: malloc_trim only returns free arena pages to the kernel.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim() {}

/// SHA-256 and length of what is written into it; nothing is kept.
struct HashSink(Sha256, u64);

impl Write for HashSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        self.1 += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn file_sha256(path: &std::path::Path) -> anyhow::Result<(String, u64)> {
    let mut file = std::fs::File::open(path)?;
    let mut sink = HashSink(Sha256::new(), 0);
    let mut buf = vec![0u8; 8 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sink.write_all(&buf[..n])?;
    }
    Ok((hex(&sink.0.finalize()), sink.1))
}

fn shell() -> Runner {
    Runner::import_shell(
        LIFParams::default(),
        STDPParams::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
}

#[cfg(all(feature = "morpho", feature = "growth3d"))]
fn morphology_synapses(r: &Runner) -> usize {
    r.morph.synapses.len()
}

#[cfg(not(all(feature = "morpho", feature = "growth3d")))]
fn morphology_synapses(_: &Runner) -> usize {
    0
}

fn main() -> anyhow::Result<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |name: &str| -> Option<String> {
        let i = args.iter().position(|a| a == name)?;
        args.remove(i);
        (i < args.len()).then(|| args.remove(i))
    };
    let json_out = take("--json");
    let steps: usize = take("--steps").and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut flag = |name: &str| match args.iter().position(|a| a == name) {
        Some(i) => {
            args.remove(i);
            true
        }
        None => false,
    };
    let compact = flag("--compact");
    let keep = flag("--keep");
    let (Some(input), Some(output)) = (args.first().cloned(), args.get(1).cloned()) else {
        anyhow::bail!(
            "usage: snapshot_stream_audit <snapshot.json> <out.json> [--compact] [--steps N] \
             [--keep] [--json summary.json]"
        );
    };
    let input = std::path::PathBuf::from(input);
    let output = std::path::PathBuf::from(output);
    let style = SnapshotJsonStyle::compact_if(compact);
    report("start");

    // 1. Load.
    let base = live();
    reset_peaks();
    let t0 = Instant::now();
    let mut runner = shell();
    runner.import_network_file(&input)?;
    let import_s = t0.elapsed().as_secs_f64();
    trim();
    report("after import (file reader)");
    let import_peak = peak() - base;
    let import_hwm = rss().1;
    let synapses = morphology_synapses(&runner);
    println!(
        "neurons={} morphology synapses={synapses} sparse={}",
        runner.total_neurons(),
        runner.any_sparse_weights()
    );

    // 2. Steps.
    let n = runner.net.num_sensory_neurons;
    let t1 = Instant::now();
    for t in 0..steps {
        let x: Vec<i8> = (0..n)
            .map(|i| i8::from((t * 7 + i * 3) % 50 == 0))
            .collect();
        runner.step(Some(&x));
    }
    if steps > 0 {
        report("after steps");
        println!("steps={steps} in {:.1} s", t1.elapsed().as_secs_f64());
    }
    let loaded = live() - base;

    // 3. Streamed export.
    trim();
    reset_peaks();
    let before_export = live();
    let (rss_before_export, _) = rss();
    let t2 = Instant::now();
    let bytes = runner.export_network_to_path(&output, style)?;
    let export_s = t2.elapsed().as_secs_f64();
    report("after export_network_to_path");
    let export_transient = peak() - before_export;
    let export_hwm = rss().1;

    // 4. The file: digest and metadata probe.
    let t3 = Instant::now();
    let (sha256, len) = file_sha256(&output)?;
    anyhow::ensure!(len == bytes, "file length {len} != reported {bytes}");
    let meta = aarnn_rust::runner::decode_snapshot_metadata_from_path(&output)?;
    println!(
        "file {} bytes ({:.2} GiB) sha256 {sha256} ({:.1} s to hash); metadata t={} \
         hidden={:?} input={}x{} output={}x{} presence_bytes={:?}",
        bytes,
        bytes as f64 / (1u64 << 30) as f64,
        t3.elapsed().as_secs_f64(),
        meta.t,
        meta.hidden_weight_shapes,
        meta.input_rows,
        meta.input_cols,
        meta.output_rows,
        meta.output_cols,
        meta.presence_bytes
    );

    // 5. Round trip.
    drop(runner);
    trim();
    report("runner dropped");
    reset_peaks();
    let before_reimport = live();
    let t4 = Instant::now();
    let mut back = shell();
    back.import_network_file(&output)?;
    let reimport_s = t4.elapsed().as_secs_f64();
    report("after re-import of the written file");
    let reimport_peak = peak() - before_reimport;
    let reimport_hwm = rss().1;
    let t5 = Instant::now();
    let mut sink = HashSink(Sha256::new(), 0);
    back.write_network_json(&mut sink, style)?;
    let reexport_s = t5.elapsed().as_secs_f64();
    let back_sha256 = hex(&sink.0.clone().finalize());
    let same = back_sha256 == sha256 && sink.1 == bytes;
    println!(
        "re-export {} bytes sha256 {back_sha256} ({reexport_s:.1} s): {}",
        sink.1,
        if same {
            "same bytes as the written file"
        } else {
            "DIFFERS from the written file"
        }
    );
    drop(back);
    if !keep {
        std::fs::remove_file(&output)?;
    }

    println!("--- summary ---");
    println!(
        "import   {import_s:>7.1} s  heap peak {:>9.1} MiB  peak RSS {:>9.1} MiB",
        mib(import_peak),
        mib(import_hwm)
    );
    println!("live after load {:>9.1} MiB", mib(loaded));
    println!(
        "export   {export_s:>7.1} s  heap transient {:>7.1} MiB  peak RSS {:>9.1} MiB \
         (RSS before {:.1} MiB)  file {:.2} GiB {}",
        mib(export_transient),
        mib(export_hwm),
        mib(rss_before_export),
        bytes as f64 / (1u64 << 30) as f64,
        if compact { "compact" } else { "pretty" }
    );
    println!(
        "re-import {reimport_s:>6.1} s  heap peak {:>9.1} MiB  peak RSS {:>9.1} MiB",
        mib(reimport_peak),
        mib(reimport_hwm)
    );
    if let Some(out) = json_out {
        let summary = serde_json::json!({
            "input": input,
            "style": if compact { "compact" } else { "pretty" },
            "steps": steps,
            "morphology_synapses": synapses,
            "import_s": import_s,
            "import_heap_peak_bytes": import_peak,
            "import_peak_rss_bytes": import_hwm,
            "live_after_load_bytes": loaded,
            "export_s": export_s,
            "export_heap_transient_bytes": export_transient,
            "export_peak_rss_bytes": export_hwm,
            "rss_before_export_bytes": rss_before_export,
            "file_bytes": bytes,
            "file_sha256": sha256,
            "reimport_s": reimport_s,
            "reimport_heap_peak_bytes": reimport_peak,
            "reimport_peak_rss_bytes": reimport_hwm,
            "reexport_s": reexport_s,
            "reexport_sha256": back_sha256,
            "round_trip_identical": same,
        });
        std::fs::write(out, serde_json::to_string_pretty(&summary)?)?;
    }
    anyhow::ensure!(same, "the re-imported network exports different bytes");
    Ok(())
}
