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
//!    an import shell) (import peak);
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
//!
//! `--counts-only <snapshot.json | ->` loads nothing: one streaming pass
//! over a file or stdin counts every section and matrix as stored (non-zero
//! values included) and prints `estimate_runner_memory` item by item, as
//! admission computes it from the same bytes, with the charge a worker's
//! load budget applies. It holds only the configuration, so a checkpoint on
//! another host can be audited without copying it:
//!   ssh <host> cat <checkpoint> | systemd-run --user --scope -p MemoryMax=2G \
//!     -p MemorySwapMax=0 target/release/examples/mem_audit --counts-only -
//! Build it with the features the workers run (`--all-features`, or at least
//! `growth3d,morpho`): without them the morphology is not charged.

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

// ------------------------------------------------------------------
// --counts-only: one streaming pass, nothing held.

/// Counts of the values under one part of a snapshot.
#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    /// Bytes of its JSON text (within a byte or two: the separator and the
    /// decoder's one-byte lookahead).
    bytes: u64,
    numbers: u64,
    /// Numbers other than zero.
    nonzero: u64,
    strings: u64,
    /// Booleans and nulls.
    others: u64,
    arrays: u64,
    objects: u64,
}

/// One section of a snapshot: a top-level key, or a key of
/// `runtime_state`.
struct Section {
    key: String,
    tally: Tally,
    children: Vec<Section>,
}

/// A weight or presence matrix as stored: dense `data`, or CSR.
#[derive(Clone, Debug, Default)]
struct MatrixCensus {
    name: String,
    rows: u64,
    cols: u64,
    dense: Tally,
    /// Rows of its CSR form (`indptr` minus one) and its entries (the last
    /// offset).
    csr_rows: u64,
    csr_entries: u64,
    csr_values: Tally,
    csr: bool,
}

impl MatrixCensus {
    /// Synapses it holds: non-zero values, whether dense or CSR. The
    /// morphology build routes one synapse per non-zero weight (a dense row
    /// skips its zeros).
    fn present(&self) -> u64 {
        self.dense.nonzero + self.csr_values.nonzero
    }
}

/// Bytes read so far by the census decoder.
struct Position<R> {
    inner: R,
    read: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: std::io::Read> std::io::Read for Position<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.read.set(self.read.get() + n as u64);
        Ok(n)
    }
}

/// Counts everything under a value into its tally.
struct Walk<'a>(&'a mut Tally);

impl<'de> serde::de::DeserializeSeed<'de> for Walk<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Walk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("any JSON value")
    }
    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        self.0.others += 1;
        Ok(())
    }
    fn visit_i64<E>(self, v: i64) -> Result<(), E> {
        self.0.numbers += 1;
        self.0.nonzero += u64::from(v != 0);
        Ok(())
    }
    fn visit_u64<E>(self, v: u64) -> Result<(), E> {
        self.0.numbers += 1;
        self.0.nonzero += u64::from(v != 0);
        Ok(())
    }
    fn visit_f64<E>(self, v: f64) -> Result<(), E> {
        self.0.numbers += 1;
        self.0.nonzero += u64::from(v != 0.0);
        Ok(())
    }
    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        self.0.strings += 1;
        Ok(())
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        self.0.others += 1;
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        self.0.others += 1;
        Ok(())
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.0.arrays += 1;
        while seq.next_element_seed(Walk(&mut *self.0))?.is_some() {}
        Ok(())
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.0.objects += 1;
        while map.next_key::<serde::de::IgnoredAny>()?.is_some() {
            map.next_value_seed(Walk(&mut *self.0))?;
        }
        Ok(())
    }
}

/// The offsets of a CSR form: how many, and the last.
struct Offsets<'a>(&'a mut MatrixCensus);

impl<'de> serde::de::DeserializeSeed<'de> for Offsets<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Offsets<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CSR offsets")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut count = 0u64;
        while let Some(offset) = seq.next_element::<u64>()? {
            count += 1;
            self.0.csr_entries = offset;
        }
        self.0.csr_rows = count.saturating_sub(1);
        Ok(())
    }
}

/// A CSR object: offsets, indices (counted) and values (tallied).
struct CsrWalk<'a>(&'a mut MatrixCensus);

impl<'de> serde::de::DeserializeSeed<'de> for CsrWalk<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for CsrWalk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a CSR object or null")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.0.csr = true;
        let mut ignored = Tally::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "indptr" => map.next_value_seed(Offsets(&mut *self.0))?,
                "values" => map.next_value_seed(Walk(&mut self.0.csr_values))?,
                _ => map.next_value_seed(Walk(&mut ignored))?,
            }
        }
        Ok(())
    }
}

/// One matrix object (`null`: none).
struct MatrixWalk(String);

impl<'de> serde::de::DeserializeSeed<'de> for MatrixWalk {
    type Value = Option<MatrixCensus>;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for MatrixWalk {
    type Value = Option<MatrixCensus>;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a matrix object or null")
    }
    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut m = MatrixCensus {
            name: self.0,
            ..MatrixCensus::default()
        };
        let mut ignored = Tally::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "rows" => m.rows = map.next_value()?,
                "cols" => m.cols = map.next_value()?,
                "data" => map.next_value_seed(Walk(&mut m.dense))?,
                "csr" => map.next_value_seed(CsrWalk(&mut m))?,
                _ => map.next_value_seed(Walk(&mut ignored))?,
            }
        }
        Ok(Some(m))
    }
}

/// A list of matrices (`w_hh_rec`, ...): each is `<key>[i]`.
struct MatrixListWalk<'a> {
    key: &'a str,
    out: &'a mut Vec<MatrixCensus>,
}

impl<'de> serde::de::DeserializeSeed<'de> for MatrixListWalk<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for MatrixListWalk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a list of matrices or null")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut index = 0;
        while let Some(matrix) =
            seq.next_element_seed(MatrixWalk(format!("{}[{index}]", self.key)))?
        {
            self.out.extend(matrix);
            index += 1;
        }
        Ok(())
    }
}

/// Top-level keys holding one matrix, and lists of matrices.
const MATRIX_KEYS: [&str; 4] = ["w_in", "w_out", "p_in", "p_out"];
const MATRIX_LIST_KEYS: [&str; 8] = [
    "w_hh_fwd",
    "w_hh_bwd",
    "w_hh_rec",
    "w_gap",
    "w_gap_out",
    "p_fwd",
    "p_bwd",
    "p_rec",
];

/// The whole snapshot: its sections (and `runtime_state`'s) and matrices.
struct Census {
    read: std::rc::Rc<std::cell::Cell<u64>>,
    sections: Vec<Section>,
    matrices: Vec<MatrixCensus>,
    /// Synapses of the stored morphology (`runtime_state.morph.synapses`).
    morph_synapses: Option<u64>,
}

/// The keys of an object, each tallied with its bytes; the synapses of a
/// `morph` key (a stored morphology) are counted too.
struct Keys<'a> {
    read: &'a std::cell::Cell<u64>,
    out: &'a mut Vec<Section>,
    morph_synapses: &'a mut Option<u64>,
}

/// A morphology: everything tallied, and the length of its `synapses`.
struct MorphWalk<'a> {
    tally: &'a mut Tally,
    synapses: &'a mut Option<u64>,
}

impl<'de> serde::de::DeserializeSeed<'de> for MorphWalk<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for MorphWalk<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a morphology object or null")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        self.tally.objects += 1;
        while let Some(key) = map.next_key::<String>()? {
            if key == "synapses" {
                map.next_value_seed(Elements {
                    tally: &mut *self.tally,
                    count: &mut *self.synapses,
                })?;
            } else {
                map.next_value_seed(Walk(&mut *self.tally))?;
            }
        }
        Ok(())
    }
}

/// An array: its elements counted and tallied.
struct Elements<'a> {
    tally: &'a mut Tally,
    count: &'a mut Option<u64>,
}

impl<'de> serde::de::DeserializeSeed<'de> for Elements<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Elements<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an array")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        self.tally.arrays += 1;
        let mut count = 0u64;
        while seq.next_element_seed(Walk(&mut *self.tally))?.is_some() {
            count += 1;
        }
        *self.count = Some(count);
        Ok(())
    }
}

impl<'de> serde::de::DeserializeSeed<'de> for Keys<'_> {
    type Value = ();
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for Keys<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an object or null")
    }
    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_none<E>(self) -> Result<(), E> {
        Ok(())
    }
    fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_any(self)
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<String>()? {
            let start = self.read.get();
            let mut tally = Tally::default();
            if key == "morph" {
                map.next_value_seed(MorphWalk {
                    tally: &mut tally,
                    synapses: &mut *self.morph_synapses,
                })?;
            } else {
                map.next_value_seed(Walk(&mut tally))?;
            }
            tally.bytes = self.read.get() - start;
            self.out.push(Section {
                key,
                tally,
                children: Vec::new(),
            });
        }
        Ok(())
    }
}

impl<'de> serde::de::Visitor<'de> for &mut Census {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a snapshot object")
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let read = std::rc::Rc::clone(&self.read);
        while let Some(key) = map.next_key::<String>()? {
            let start = read.get();
            let mut section = Section {
                key: key.clone(),
                tally: Tally::default(),
                children: Vec::new(),
            };
            let before = self.matrices.len();
            if MATRIX_KEYS.contains(&key.as_str()) {
                let matrix = map.next_value_seed(MatrixWalk(key.clone()))?;
                self.matrices.extend(matrix);
            } else if MATRIX_LIST_KEYS.contains(&key.as_str()) {
                map.next_value_seed(MatrixListWalk {
                    key: &key,
                    out: &mut self.matrices,
                })?;
            } else if key == "runtime_state" {
                map.next_value_seed(Keys {
                    read: &read,
                    out: &mut section.children,
                    morph_synapses: &mut self.morph_synapses,
                })?;
                section.tally = sum_tallies(section.children.iter().map(|s| s.tally));
                section.tally.objects += 1;
            } else {
                map.next_value_seed(Walk(&mut section.tally))?;
            }
            if self.matrices.len() > before {
                section.tally = sum_tallies(
                    self.matrices[before..]
                        .iter()
                        .flat_map(|m| [m.dense, m.csr_values]),
                );
            }
            section.tally.bytes = read.get() - start;
            self.sections.push(section);
        }
        Ok(())
    }
}

fn sum_tallies(tallies: impl Iterator<Item = Tally>) -> Tally {
    tallies.fold(Tally::default(), |a, b| Tally {
        bytes: a.bytes + b.bytes,
        numbers: a.numbers + b.numbers,
        nonzero: a.nonzero + b.nonzero,
        strings: a.strings + b.strings,
        others: a.others + b.others,
        arrays: a.arrays + b.arrays,
        objects: a.objects + b.objects,
    })
}

/// A reader over the chunks the tee sends one consumer.
struct ChunkReader {
    chunks: std::sync::mpsc::Receiver<std::sync::Arc<[u8]>>,
    chunk: std::sync::Arc<[u8]>,
    at: usize,
}

impl std::io::Read for ChunkReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.at == self.chunk.len() {
            match self.chunks.recv() {
                Ok(chunk) => {
                    self.chunk = chunk;
                    self.at = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let n = buf.len().min(self.chunk.len() - self.at);
        buf[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

fn chunk_reader() -> (
    std::sync::mpsc::SyncSender<std::sync::Arc<[u8]>>,
    ChunkReader,
) {
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    let reader = ChunkReader {
        chunks: rx,
        chunk: std::sync::Arc::from(Vec::new()),
        at: 0,
    };
    (tx, reader)
}

fn gib(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// Bytes as MiB, for the tables.
fn mib_u(bytes: u64) -> f64 {
    bytes as f64 / 1048576.0
}

fn print_tally(indent: &str, key: &str, t: &Tally) {
    println!(
        "{indent}{key:<32} {:>11.1} MiB  numbers {:>13} (non-zero {:>13})  strings {:>10}  arrays {:>10}  objects {:>10}",
        mib_u(t.bytes),
        t.numbers,
        t.nonzero,
        t.strings,
        t.arrays,
        t.objects
    );
}

/// `--counts-only <path | ->`: one streaming pass over a snapshot from a
/// file or stdin (`ssh host cat <checkpoint> | mem_audit --counts-only -`),
/// holding nothing but its configuration. The bytes go to two decoders at
/// once: the admission decoder a node runs on the payload
/// (`decode_snapshot_metadata_from_reader`, so the estimate is exactly the
/// one admission computes) and a census that counts every section and
/// matrix as stored (non-zero values included).
fn counts_only(path: &str, json_out: Option<&str>) -> anyhow::Result<()> {
    use std::io::Read;
    let t0 = Instant::now();
    let mut source: Box<dyn Read + Send> = match path {
        "-" => Box::new(std::io::stdin()),
        path => Box::new(std::fs::File::open(path)?),
    };
    let (meta_tx, meta_rx) = chunk_reader();
    let (census_tx, census_rx) = chunk_reader();
    let tee = std::thread::spawn(move || -> std::io::Result<u64> {
        let mut total = 0u64;
        let (mut meta_tx, mut census_tx) = (Some(meta_tx), Some(census_tx));
        loop {
            let mut buf = vec![0u8; 1 << 20];
            let mut filled = 0;
            while filled < buf.len() {
                match source.read(&mut buf[filled..])? {
                    0 => break,
                    n => filled += n,
                }
            }
            if filled == 0 {
                return Ok(total);
            }
            total += filled as u64;
            buf.truncate(filled);
            let chunk: std::sync::Arc<[u8]> = std::sync::Arc::from(buf);
            // A consumer that stopped (an error) is dropped; the other goes on.
            for tx in [&mut meta_tx, &mut census_tx] {
                if tx
                    .as_ref()
                    .is_some_and(|sender| sender.send(chunk.clone()).is_err())
                {
                    *tx = None;
                }
            }
            if meta_tx.is_none() && census_tx.is_none() {
                return Ok(total);
            }
        }
    });
    let metadata = std::thread::spawn(move || {
        aarnn_rust::runner::decode_snapshot_metadata_from_reader(BufReader::with_capacity(
            1 << 20,
            meta_rx,
        ))
    });
    type Counted = (Vec<Section>, Vec<MatrixCensus>, Option<u64>);
    let census = std::thread::spawn(move || -> anyhow::Result<Counted> {
        let read = std::rc::Rc::new(std::cell::Cell::new(0u64));
        let reader = Position {
            inner: BufReader::with_capacity(1 << 20, census_rx),
            read: std::rc::Rc::clone(&read),
        };
        let mut census = Census {
            read,
            sections: Vec::new(),
            matrices: Vec::new(),
            morph_synapses: None,
        };
        let mut de = serde_json::Deserializer::from_reader(reader);
        serde::Deserializer::deserialize_map(&mut de, &mut census)?;
        de.end()?;
        Ok((census.sections, census.matrices, census.morph_synapses))
    });
    let (sections, matrices, stored_morph_synapses) = census.join().expect("census thread")?;
    let meta = metadata.join().expect("metadata thread")?;
    let payload_bytes = tee.join().expect("tee thread")?;
    let seconds = t0.elapsed().as_secs_f64();

    println!(
        "snapshot: {payload_bytes} bytes ({:.3} GiB), read once in {seconds:.1} s",
        gib(payload_bytes)
    );
    println!("\nsections as stored (bytes of JSON text, values under each):");
    for section in &sections {
        print_tally("  ", &section.key, &section.tally);
        for child in &section.children {
            print_tally("    ", &child.key, &child.tally);
        }
    }
    println!("\nmatrices as stored:");
    for m in &matrices {
        println!(
            "  {:<14} {:>8} x {:<8} dense values {:>13} (non-zero {:>12})  csr rows {:>8} entries {:>12} (non-zero values {:>12})",
            m.name,
            m.rows,
            m.cols,
            m.dense.numbers,
            m.dense.nonzero,
            m.csr_rows,
            m.csr_entries,
            m.csr_values.nonzero
        );
    }

    match stored_morph_synapses {
        Some(synapses) => println!(
            "\nstored morphology (runtime_state.morph): {synapses} synapses; present weights as stored: {}",
            matrices
                .iter()
                .filter(|m| m.name.starts_with("w_"))
                .map(MatrixCensus::present)
                .sum::<u64>()
        ),
        None => println!("\nno stored morphology (runtime_state.morph)"),
    }
    println!("\nwhat admission decodes (decode_snapshot_metadata_from_reader):");
    println!(
        "  step {} ({:.1} ms), loads sparse {}, stores morphology {}, weight storage {:?} (dense max {} B)",
        meta.t,
        meta.t_ms,
        meta.loads_sparse(),
        meta.stores_morphology,
        meta.net.weight_storage,
        meta.net.weight_storage_dense_max_bytes
    );
    println!(
        "  routed morphology (use_morphology) {}, runtime state {}, density rule (sparse below {} % from {} B dense): {}",
        meta.net.use_morphology,
        meta.has_runtime_state,
        100.0 * meta.net.weight_storage_sparse_density_max,
        meta.net.weight_storage_density_min_bytes,
        meta.density_rule_blocker()
            .map_or_else(|| "applies".to_owned(), |why| format!("not applied: {why}"))
    );
    println!(
        "  w_in {} x {}, hidden weight shapes {:?}, w_out {} x {}, electrical {:?}",
        meta.input_rows,
        meta.input_cols,
        meta.hidden_weight_shapes,
        meta.output_rows,
        meta.output_cols,
        meta.gap_weight_shapes
    );
    println!(
        "  hidden layers {} (initial {} a layer), sensory {}, outputs {}, presence counters {:?} B, presence CSR decoded {} B",
        meta.net.num_hidden_layers,
        meta.net.num_hidden_per_layer_initial,
        meta.net.num_sensory_neurons,
        meta.net.num_output_neurons,
        meta.presence_bytes,
        meta.presence_csr_decoded_bytes
    );

    let breakdown = aarnn_rust::runner::estimate_runner_memory_breakdown(&meta, payload_bytes);
    let estimate = breakdown.estimate();
    // The morphology at the rate for the way the matrix loads
    // (`ESTIMATE_MORPH_BYTES_PER_SYNAPSE` a synapse sparse), the dense rate
    // otherwise.
    let morph_bytes = |m: &aarnn_rust::runner::MatrixMemoryCharge| {
        m.morph_synapses.saturating_mul(match m.loads_sparse {
            true => aarnn_rust::runner::ESTIMATE_MORPH_BYTES_PER_SYNAPSE,
            false => aarnn_rust::runner::ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE,
        })
    };
    println!(
        "\nestimate per matrix (synapses charged vs present: non-zero values as stored; morphology at {} B a synapse sparse, {} B dense; sparse*: charged dense, loads sparse by its density):",
        aarnn_rust::runner::ESTIMATE_MORPH_BYTES_PER_SYNAPSE,
        aarnn_rust::runner::ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE
    );
    for m in &breakdown.matrices {
        let present = matrices
            .iter()
            .find(|stored| stored.name == m.name)
            .map(MatrixCensus::present);
        // The import counts the non-zero values of dense `data` and loads a
        // matrix sparse when they are few enough, and so does the decoder:
        // `sparse*` (charged dense, loads sparse) would be a disagreement.
        let by_density = present.is_some_and(|p| {
            !m.loads_sparse && meta.loads_sparse_by_density(m.rows as usize, m.cols as usize, p)
        });
        println!(
            "  {:<14} {:>8} x {:<8} {} {}  synapses charged {:>13} present {:>13}  weights {:>10.1} MiB  ledger {:>9.1} MiB  morphology synapses {:>13} ({:>10.1} MiB)",
            m.name,
            m.rows,
            m.cols,
            match (m.loads_sparse, by_density) {
                (true, _) => "sparse",
                (false, true) => "sparse*",
                (false, false) => "dense ",
            },
            if m.csr { "csr " } else { "data" },
            m.synapses,
            present.map_or_else(|| "-".to_owned(), |p| p.to_string()),
            mib_u(m.weights),
            mib_u(m.ledger),
            m.morph_synapses,
            mib_u(morph_bytes(m))
        );
    }
    // A stored morphology is restored as it is: charged its records (the
    // metadata pass's count, checked against this census's), not the
    // matrices' present synapses.
    if let aarnn_rust::runner::ImportMorphology::Restored { synapses } = breakdown.morphology {
        let present: u64 = matrices
            .iter()
            .filter(|m| m.name.starts_with("w_"))
            .map(MatrixCensus::present)
            .sum();
        let charged = breakdown
            .steady
            .iter()
            .find(|(name, _)| name.starts_with("morphology"))
            .map_or(0, |&(_, bytes)| bytes);
        println!(
            "  morphology: restored as stored, charged its {:.1} MiB decoded and the routing caches of its {synapses} synapse records ({} B each): {:.1} MiB; {present} present weights not routed by it{}",
            mib_u(meta.decoded_morph_bytes),
            aarnn_rust::runner::ESTIMATE_DENSE_MORPH_BYTES_PER_SYNAPSE,
            mib_u(charged),
            match stored_morph_synapses {
                Some(census) if census != synapses => {
                    format!(" (MISMATCH: this census counts {census} records)")
                }
                _ => String::new(),
            }
        );
    }
    // The morphology charged against what the import's build routes (one
    // synapse per non-zero weight), at the model's own per-synapse rates.
    let charged_morph: u64 = breakdown.matrices.iter().map(|m| m.morph_synapses).sum();
    if charged_morph > 0 {
        let present_morph: u64 = breakdown
            .matrices
            .iter()
            .filter(|m| m.morph_synapses > 0)
            .map(|m| {
                matrices
                    .iter()
                    .find(|stored| stored.name == m.name)
                    .map_or(m.morph_synapses, |stored| {
                        stored.present().min(m.morph_synapses)
                    })
            })
            .sum();
        let item = |items: &[(&'static str, u64)], prefix: &str| {
            items
                .iter()
                .find(|(name, _)| name.starts_with(prefix))
                .map_or(0, |&(_, bytes)| bytes)
        };
        let steady_rate = item(&breakdown.steady, "morphology") / charged_morph;
        let import_rate = (item(&breakdown.import_built, "decoded stored morphology")
            + item(&breakdown.import_built, "morphology build"))
            / charged_morph;
        let over = charged_morph - present_morph;
        println!(
            "  morphology: charged for {charged_morph} synapses, {present_morph} present as stored; over-count {over} synapses = {:.3} GiB steady ({steady_rate} B each), {:.3} GiB more at import ({import_rate} B each)",
            gib(over * steady_rate),
            gib(over * import_rate)
        );
    }
    let print_items = |title: &str, items: &[(&'static str, u64)]| {
        let total: u64 = items.iter().map(|&(_, b)| b).fold(0, u64::saturating_add);
        println!("\n{title}: {:.3} GiB", gib(total));
        for (name, bytes) in items {
            println!("  {name:<48} {:>11.1} MiB", mib_u(*bytes));
        }
    };
    print_items("steady", &breakdown.steady);
    print_items("import peak, once built", &breakdown.import_built);
    print_items("import peak, while decoded", &breakdown.import_decoded);
    print_items("export peak", &breakdown.export);

    let with_text = estimate.load_peak_with_text(payload_bytes);
    let floor = aarnn_rust::runner::worker_load_peak_floor(payload_bytes);
    let charged = estimate.worker_load_peak(payload_bytes);
    println!(
        "\nadmission: steady {:.3} GiB, import peak {:.3} GiB, with the payload text {:.3} GiB; floor {:.3} GiB ({:.1} x payload); charged {:.3} GiB, set by the {}",
        gib(estimate.steady),
        gib(estimate.import_peak),
        gib(with_text),
        gib(floor),
        floor as f64 / payload_bytes.max(1) as f64,
        gib(charged),
        if with_text >= floor {
            "model"
        } else {
            "payload floor"
        }
    );
    println!(
        "held by this audit: peak {:.1} MiB live on the heap",
        mib(peak())
    );

    if let Some(out) = json_out {
        let tally = |t: &Tally| {
            serde_json::json!({
                "bytes": t.bytes, "numbers": t.numbers, "nonzero": t.nonzero,
                "strings": t.strings, "others": t.others, "arrays": t.arrays, "objects": t.objects,
            })
        };
        let items = |items: &[(&'static str, u64)]| {
            items
                .iter()
                .map(|(name, bytes)| serde_json::json!({ "item": name, "bytes": bytes }))
                .collect::<Vec<_>>()
        };
        let value = serde_json::json!({
            "payload_bytes": payload_bytes,
            "seconds": seconds,
            "sections": sections.iter().map(|s| serde_json::json!({
                "key": s.key,
                "tally": tally(&s.tally),
                "children": s.children.iter().map(|c| serde_json::json!({
                    "key": c.key, "tally": tally(&c.tally),
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "stored_matrices": matrices.iter().map(|m| serde_json::json!({
                "name": m.name, "rows": m.rows, "cols": m.cols, "csr": m.csr,
                "dense": tally(&m.dense), "csr_rows": m.csr_rows,
                "csr_entries": m.csr_entries, "csr_values": tally(&m.csr_values),
                "present": m.present(),
            })).collect::<Vec<_>>(),
            "stored_morph_synapses": stored_morph_synapses,
            "loads_sparse": meta.loads_sparse(),
            "stores_morphology": meta.stores_morphology,
            "metadata_stored_morphology_synapses": meta.stored_morphology_synapses,
            "morphology_path": format!("{:?}", breakdown.morphology),
            "charged_matrices": breakdown.matrices.iter().map(|m| serde_json::json!({
                "name": m.name, "rows": m.rows, "cols": m.cols,
                "loads_sparse": m.loads_sparse, "csr": m.csr, "synapses": m.synapses,
                "weights": m.weights, "ledger": m.ledger, "morph_synapses": m.morph_synapses,
            })).collect::<Vec<_>>(),
            "steady": items(&breakdown.steady),
            "import_built": items(&breakdown.import_built),
            "import_decoded": items(&breakdown.import_decoded),
            "export": items(&breakdown.export),
            "estimate": {
                "steady": estimate.steady, "import_peak": estimate.import_peak,
                "export_peak": estimate.export_peak, "load_peak_with_text": with_text,
                "payload_floor": floor, "charged": charged,
            },
            "audit_heap_peak_bytes": peak(),
        });
        std::fs::write(out, serde_json::to_vec_pretty(&value)?)?;
        println!("wrote {out}");
    }
    Ok(())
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
    let counts = flag("--counts-only");
    let Some(path) = args.first().cloned() else {
        anyhow::bail!(
            "usage: mem_audit <snapshot.json> [steps] [--json out.json] [--no-export] [--morph-json]\n       mem_audit --counts-only <snapshot.json | -> [--json out.json]"
        );
    };
    if counts {
        return counts_only(&path, json_out.as_deref());
    }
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
    // A snapshot goes into an import shell (`Runner::for_snapshot_import`),
    // as in LoadNetwork.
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
