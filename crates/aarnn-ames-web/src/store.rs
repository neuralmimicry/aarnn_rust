// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The circuit record directory: an incremental index (tail of
//! `index.jsonl`, plus a periodic full rescan that notices changed and
//! removed files), validation, and atomic ingest through the orchestrator's
//! own `CircuitLog` writer.

use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::SystemTime;

use aarnn_fpaa_orchestrator::circuit::{CircuitLog, CircuitRecord, SCHEMA, Substrate};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// Largest record file read from disk.
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;

pub fn substrate_name(s: Substrate) -> &'static str {
    match s {
        Substrate::FpaaHardware => "fpaa_hardware",
        Substrate::FpaaSimulated => "fpaa_simulated",
    }
}

/// Ids and names: `^[A-Za-z0-9._-]{1,128}$`, and not starting with a dot
/// (no hidden files, no `.` or `..`).
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

pub fn now_unix() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn content_hash(record: &CircuitRecord) -> String {
    let bytes = serde_json::to_vec(record).unwrap_or_default();
    hex::encode(Sha256::digest(&bytes))
}

#[derive(Debug, Clone)]
pub struct CircuitEntry {
    /// API id: the file stem (the record id, or the id with a `-N` suffix
    /// when the orchestrator logged the same configuration again).
    pub id: String,
    pub record: CircuitRecord,
    pub hash: String,
    /// The content without the identity (`circuit::body_hash`): one logged
    /// event has one body hash whatever id it arrived under.
    pub body: String,
    pub file: PathBuf,
    pub mtime: Option<SystemTime>,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CircuitSummary {
    pub id: String,
    pub title: String,
    pub substrate: &'static str,
    pub logged_unix_s: f64,
    pub chip: usize,
    pub cab: u8,
    pub measured_hz: f64,
    pub layer: u32,
    pub demand: String,
    pub reward: f64,
    pub record_id: String,
    pub kernel: String,
    pub context: String,
    pub requested_hz: f64,
    pub error_vs_requested_pct: f64,
    pub spice_ok: Option<bool>,
    pub content_hash: String,
    /// The node and host that logged it (absent for legacy records).
    pub node_id: Option<String>,
    pub origin_host: Option<String>,
}

impl CircuitEntry {
    pub fn summary(&self) -> CircuitSummary {
        let r = &self.record;
        CircuitSummary {
            id: self.id.clone(),
            title: r.title.clone(),
            substrate: substrate_name(r.substrate),
            logged_unix_s: r.logged_unix_s,
            chip: r.fpaa.chip,
            cab: r.fpaa.cab,
            measured_hz: r.behaviour.measured_hz,
            layer: r.aarnn.layer,
            demand: r.aarnn.demand.clone(),
            reward: r.evidence.reward,
            record_id: r.id.clone(),
            kernel: r.aarnn.kernel.clone(),
            context: r.aarnn.context.clone(),
            requested_hz: r.behaviour.requested_hz,
            error_vs_requested_pct: r.behaviour.error_vs_requested_pct,
            spice_ok: r.spice_check.as_ref().map(|c| c.ok),
            content_hash: self.hash.clone(),
            node_id: r.origin.as_ref().and_then(|o| o.node_id.clone()),
            origin_host: r.origin.as_ref().and_then(|o| o.host.clone()),
        }
    }
}

pub struct Store {
    dir: PathBuf,
    circuits: RwLock<BTreeMap<String, Arc<CircuitEntry>>>,
    index_offset: Mutex<u64>,
    pub ready: AtomicBool,
    pub last_scan_unix: AtomicU64,
    pub scan_errors: AtomicU64,
    pub ingest_lock: tokio::sync::Mutex<()>,
}

fn printable(s: &str, allow_newlines: bool) -> bool {
    s.chars()
        .all(|c| !c.is_control() || (allow_newlines && (c == '\n' || c == '\t' || c == '\r')))
}

fn finite(name: &str, v: f64) -> Result<(), String> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(format!("{name} must be a finite number"))
    }
}

/// Validate a record for ingest (and before running anything from it).
pub fn validate_record(r: &CircuitRecord) -> Result<(), String> {
    if r.schema != SCHEMA {
        return Err(format!(
            "schema {} is not supported (expected {SCHEMA})",
            r.schema
        ));
    }
    if !valid_id(&r.id) {
        return Err("id must match ^[A-Za-z0-9._-]{1,128}$ and not start with '.'".into());
    }
    for (name, v, max, nl) in [
        ("title", r.title.as_str(), 512, false),
        ("board", r.board.as_str(), 512, false),
        ("description", r.description.as_str(), 16_384, true),
        ("aarnn.kernel", r.aarnn.kernel.as_str(), 128, false),
        ("aarnn.portion", r.aarnn.portion.as_str(), 4096, true),
        (
            "aarnn.runner_interface",
            r.aarnn.runner_interface.as_str(),
            4096,
            true,
        ),
        ("aarnn.demand", r.aarnn.demand.as_str(), 128, false),
        ("aarnn.context", r.aarnn.context.as_str(), 512, false),
        ("evidence.event", r.evidence.event.as_str(), 128, false),
        ("fpaa.device", r.fpaa.device.as_str(), 512, false),
    ] {
        if v.len() > max || !printable(v, nl) {
            return Err(format!("{name}: at most {max} bytes of printable text"));
        }
    }
    finite("logged_unix_s", r.logged_unix_s)?;
    finite("behaviour.requested_hz", r.behaviour.requested_hz)?;
    finite("behaviour.uncertainty_hz", r.behaviour.uncertainty_hz)?;
    finite(
        "behaviour.error_vs_requested_pct",
        r.behaviour.error_vs_requested_pct,
    )?;
    finite("behaviour.tolerance_pct", r.behaviour.tolerance_pct)?;
    finite("evidence.reward", r.evidence.reward)?;
    finite("evidence.margin", r.evidence.margin)?;
    finite("aarnn.amplitude", r.aarnn.amplitude)?;
    if !(r.behaviour.measured_hz.is_finite() && r.behaviour.measured_hz > 0.0) {
        return Err("behaviour.measured_hz must be positive".into());
    }
    if r.fpaa.blocks.len() > 64
        || r.fpaa
            .blocks
            .iter()
            .any(|b| b.data.len() > 256 || b.meaning.len() > 1024)
    {
        return Err("fpaa.blocks: at most 64 blocks of 256 bytes".into());
    }
    if let Some(s) = &r.spice {
        crate::spice::sanitize(&s.netlist)?;
        if s.title.len() > 512 || !printable(&s.title, false) {
            return Err("spice.title: at most 512 bytes of printable text".into());
        }
        if s.components.is_empty() || s.components.len() > 128 {
            return Err("spice.components: 1 to 128 components".into());
        }
        for c in &s.components {
            let ok_ref = !c.reference.is_empty()
                && c.reference.len() <= 32
                && c.reference
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'+');
            if !ok_ref {
                return Err(format!("spice.components: bad reference '{}'", c.reference));
            }
            if c.pins.is_empty() || c.pins.len() > 16 {
                return Err(format!("{}: 1 to 16 pins", c.reference));
            }
            for (pin, net) in &c.pins {
                let ok = |s: &str| {
                    !s.is_empty()
                        && s.len() <= 64
                        && s.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || b == b'_' || b == b'+' || b == b'-'
                        })
                };
                if !ok(pin) || !ok(net) {
                    return Err(format!("{}: bad pin or net name", c.reference));
                }
            }
            for v in [&c.kind, &c.value, &c.part] {
                if v.len() > 256 || !printable(v, false) {
                    return Err(format!(
                        "{}: kind, value and part at most 256 bytes",
                        c.reference
                    ));
                }
            }
            if let Some(v) = c.value_si
                && !v.is_finite()
            {
                return Err(format!("{}: value_si must be finite", c.reference));
            }
        }
        if s.nets.len() > 256 || s.notes.len() > 64 || s.notes.iter().any(|n| n.len() > 4096) {
            return Err("spice: at most 256 nets and 64 notes".into());
        }
        finite("spice.ideal_hz", s.ideal_hz)?;
        finite("spice.predicted_hz", s.predicted_hz)?;
    }
    match &r.interwoven {
        Some(section) => crate::discovery::interweave::validate_section(section)?,
        None if r.aarnn.kernel == crate::discovery::interweave::KIND => {
            return Err("an interwoven record needs its interwoven section".into());
        }
        None => {}
    }
    Ok(())
}

fn load(path: &Path) -> Result<Arc<CircuitEntry>, String> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or("bad file name")?
        .to_string();
    if !valid_id(&stem) {
        return Err(format!("{}: file name is not a valid id", path.display()));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() > MAX_RECORD_BYTES {
        return Err(format!(
            "{}: larger than {MAX_RECORD_BYTES} bytes",
            path.display()
        ));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_RECORD_BYTES).read_to_end(&mut bytes))
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let record: CircuitRecord =
        serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    validate_record(&record).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(Arc::new(CircuitEntry {
        id: stem,
        hash: content_hash(&record),
        body: aarnn_fpaa_orchestrator::circuit::body_hash(&record),
        record,
        file: path.to_path_buf(),
        mtime: meta.modified().ok(),
        size: meta.len(),
    }))
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            circuits: RwLock::new(BTreeMap::new()),
            index_offset: Mutex::new(0),
            ready: AtomicBool::new(false),
            last_scan_unix: AtomicU64::new(0),
            scan_errors: AtomicU64::new(0),
            ingest_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn get(&self, id: &str) -> Option<Arc<CircuitEntry>> {
        self.circuits.read().expect("store lock").get(id).cloned()
    }

    pub fn all(&self) -> Vec<Arc<CircuitEntry>> {
        self.circuits
            .read()
            .expect("store lock")
            .values()
            .cloned()
            .collect()
    }

    /// Drops a record whose file storage pruning deleted.
    pub fn forget(&self, id: &str) -> Option<Arc<CircuitEntry>> {
        self.circuits.write().expect("store lock").remove(id)
    }

    pub fn len(&self) -> usize {
        self.circuits.read().expect("store lock").len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Insert or replace when the file changed; returns the entry when it
    /// is new or changed.
    fn upsert(&self, entry: Arc<CircuitEntry>) -> Option<Arc<CircuitEntry>> {
        let mut map = self.circuits.write().expect("store lock");
        if let Some(old) = map.get(&entry.id)
            && old.hash == entry.hash
        {
            // Same content; refresh the file stat silently.
            map.insert(entry.id.clone(), entry);
            return None;
        }
        map.insert(entry.id.clone(), entry.clone());
        Some(entry)
    }

    fn unchanged(&self, id: &str, meta: &std::fs::Metadata) -> bool {
        self.circuits
            .read()
            .expect("store lock")
            .get(id)
            .is_some_and(|e| e.size == meta.len() && e.mtime == meta.modified().ok())
    }

    /// Full directory scan (blocking): new and changed records are loaded,
    /// vanished files dropped. Returns the new or changed entries.
    pub fn scan_full(&self) -> Vec<Arc<CircuitEntry>> {
        let mut changed = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                let mut paths: Vec<PathBuf> = rd
                    .filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.extension().is_some_and(|e| e == "json")
                            && p.file_name()
                                .and_then(|n| n.to_str())
                                .is_some_and(|n| !n.starts_with('.'))
                    })
                    .collect();
                paths.sort();
                for path in paths {
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    seen.insert(stem.to_string());
                    let Ok(meta) = std::fs::metadata(&path) else {
                        continue;
                    };
                    if self.unchanged(stem, &meta) {
                        continue;
                    }
                    match load(&path) {
                        Ok(entry) => changed.extend(self.upsert(entry)),
                        Err(e) => {
                            self.scan_errors.fetch_add(1, Ordering::Relaxed);
                            eprintln!("ames-web: skipping {e}");
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                self.scan_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("ames-web: cannot read {}: {e}", self.dir.display());
            }
        }
        self.circuits
            .write()
            .expect("store lock")
            .retain(|id, _| seen.contains(id));
        // The index tail continues from here.
        let len = std::fs::metadata(self.dir.join("index.jsonl"))
            .map(|m| m.len())
            .unwrap_or(0);
        let mut off = self.index_offset.lock().expect("offset lock");
        if *off > len {
            *off = 0;
        }
        if !self.ready.load(Ordering::Relaxed) {
            *off = len;
        }
        drop(off);
        self.last_scan_unix
            .store(now_unix() as u64, Ordering::Relaxed);
        self.ready.store(true, Ordering::Relaxed);
        changed
    }

    /// Read lines appended to `index.jsonl` since the last call (blocking).
    pub fn tail_index(&self) -> Vec<Arc<CircuitEntry>> {
        let path = self.dir.join("index.jsonl");
        let Ok(mut f) = std::fs::File::open(&path) else {
            return Vec::new();
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        let mut off = self.index_offset.lock().expect("offset lock");
        if len < *off {
            // Rotated or truncated: start over and let the rescan catch up.
            *off = 0;
            drop(off);
            return self.scan_full();
        }
        if len == *off {
            return Vec::new();
        }
        let mut buf = Vec::new();
        if f.seek(SeekFrom::Start(*off)).is_err()
            || f.take((len - *off).min(16 * 1024 * 1024))
                .read_to_end(&mut buf)
                .is_err()
        {
            return Vec::new();
        }
        let complete = match buf.iter().rposition(|b| *b == b'\n') {
            Some(p) => p + 1,
            None => return Vec::new(),
        };
        *off += complete as u64;
        drop(off);
        let mut changed = Vec::new();
        for line in buf[..complete].split(|b| *b == b'\n') {
            let Ok(v) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            let Some(file) = v.get("file").and_then(|f| f.as_str()) else {
                continue;
            };
            let Some(stem) = file.strip_suffix(".json") else {
                continue;
            };
            if !valid_id(stem) {
                continue;
            }
            let p = self.dir.join(file);
            let Ok(meta) = std::fs::metadata(&p) else {
                continue;
            };
            if self.unchanged(stem, &meta) {
                continue;
            }
            match load(&p) {
                Ok(entry) => changed.extend(self.upsert(entry)),
                Err(e) => {
                    self.scan_errors.fetch_add(1, Ordering::Relaxed);
                    eprintln!("ames-web: skipping {e}");
                }
            }
        }
        changed
    }

    /// Store a validated record atomically (blocking; hold `ingest_lock`).
    /// Returns the entry and whether it was new. The same logged event
    /// already present is not written again, whatever id either copy has
    /// (a node pushing a legacy record under its global id after it was
    /// backfilled by hand under the old one stores it once).
    pub fn ingest(&self, record: CircuitRecord) -> Result<(Arc<CircuitEntry>, bool), String> {
        validate_record(&record)?;
        let body = aarnn_fpaa_orchestrator::circuit::body_hash(&record);
        if let Some(existing) = self
            .circuits
            .read()
            .expect("store lock")
            .values()
            .find(|e| e.body == body)
        {
            return Ok((existing.clone(), false));
        }
        let log = CircuitLog::new(&self.dir).map_err(|e| format!("circuit dir: {e}"))?;
        let path = log.write(&record).map_err(|e| format!("write: {e}"))?;
        let entry = load(&path)?;
        self.upsert(entry.clone());
        Ok((entry, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        for ok in ["osc-c1-cab1-22b66ebc45c82ec5", "a", "A.b_c-2"] {
            assert!(valid_id(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "..",
            ".hidden",
            "a/b",
            "a b",
            "ä",
            &"x".repeat(129),
        ] {
            assert!(!valid_id(bad), "{bad}");
        }
    }
}
