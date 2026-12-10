// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Storage accounting, pressure and pressure-only, worst-first pruning.
//!
//! AMES keeps every circuit permutation it finds, poor ones included: an old
//! poor circuit may still contribute in a later permutation. Storage is
//! finite, so a background pass:
//!
//! 1. accounts the bytes of circuit permutations (store records and their
//!    netlists; discovery run genomes, digests and summaries) and of logs
//!    (job logs, the record index, this module's audit log), per area, kind
//!    and kernel;
//! 2. measures pressure on the filesystems that hold the store and the
//!    discovery work directory (statvfs, through [`FsUsage`] so tests can
//!    simulate it) and against an optional quota;
//! 3. prunes **only when pressure is tight**, worst-first by usefulness
//!    (PROPOSED, `crate::usefulness`), until a hysteresis target is reached:
//!    regenerable artefacts (logs, summaries, netlist copies) of the worst
//!    circuits first, then records and genomes. Working, promoted,
//!    hardware-validated and active circuits, and a minimum per kernel and
//!    per circuit type, are never pruned. Every action is audited.
//!
//! Nothing here runs on a request path: the pass runs on a blocking worker
//! from the background loop, and handlers read its last snapshot.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use crate::discovery::{Promotion, ResultEntry};
use crate::store::CircuitEntry;
use crate::usefulness::{self, Weights};

/// The audit log in the state directory.
pub const AUDIT_FILE: &str = "storage-audit.jsonl";
/// The audit log is rotated (one `.1` kept) past this size.
const AUDIT_ROTATE_BYTES: u64 = 8 * 1024 * 1024;
/// Files visited per pass at most (bounds a pass over a huge directory).
const MAX_FILES: usize = 200_000;
/// Audit entries kept in memory for the API and UI.
const RECENT: usize = 500;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------- config

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PruneMode {
    /// Prune under tight pressure (the default).
    On,
    /// Audit what would be pruned, delete nothing.
    DryRun,
    /// Account and measure only.
    Off,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StorageConfig {
    /// How often the background pass runs.
    pub interval: Duration,
    pub prune: PruneMode,
    /// Pressure is tight when a filesystem holding the store or the
    /// discovery work directory has less free space than this (percent).
    pub tight_free_pct: f64,
    /// Pruning, once started, goes on until every such filesystem has at
    /// least this much free (percent), the hysteresis target.
    pub target_free_pct: f64,
    /// Optional quota on the bytes AMES owns (store, discovery work
    /// directory, state): tight when exceeded.
    pub quota_bytes: Option<u64>,
    /// With a quota, pruning goes on until the owned bytes are at most
    /// this share of it (percent).
    pub quota_target_pct: f64,
    /// The most useful circuits of every kernel kept whatever the pressure.
    pub keep_per_kernel: usize,
    /// The most useful circuits of every circuit type kept likewise.
    pub keep_per_type: usize,
    /// Deletions per pass at most.
    pub max_actions: usize,
    /// Files written more recently than this are never pruned (a run or
    /// ingest may still be under way).
    pub grace: Duration,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(300),
            prune: PruneMode::On,
            tight_free_pct: 10.0,
            target_free_pct: 15.0,
            quota_bytes: None,
            quota_target_pct: 90.0,
            keep_per_kernel: 5,
            keep_per_type: 2,
            max_actions: 1000,
            grace: Duration::from_secs(3600),
        }
    }
}

impl StorageConfig {
    pub fn from_env() -> Result<Self, String> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let num = |k: &str, d: f64, lo: f64, hi: f64| -> Result<f64, String> {
            match var(k) {
                None => Ok(d),
                Some(v) => v
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|x| x.is_finite() && *x >= lo && *x <= hi)
                    .ok_or_else(|| format!("{k}={v}: a number in [{lo}, {hi}]")),
            }
        };
        let mut c = Self {
            interval: Duration::from_secs_f64(num(
                "AMES_STORAGE_INTERVAL_S",
                300.0,
                10.0,
                86_400.0,
            )?),
            ..Self::default()
        };
        c.prune = match var("AMES_STORAGE_PRUNE")
            .as_deref()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("on") => PruneMode::On,
            Some("dry_run" | "dry-run" | "dryrun") => PruneMode::DryRun,
            Some("off") => PruneMode::Off,
            Some(m) => return Err(format!("AMES_STORAGE_PRUNE={m}: use on, dry_run or off")),
        };
        c.tight_free_pct = num("AMES_STORAGE_TIGHT_FREE_PCT", 10.0, 0.0, 99.0)?;
        c.target_free_pct = num("AMES_STORAGE_TARGET_FREE_PCT", 15.0, 0.0, 99.0)?;
        if c.target_free_pct < c.tight_free_pct {
            return Err(format!(
                "AMES_STORAGE_TARGET_FREE_PCT ({}) must be at least AMES_STORAGE_TIGHT_FREE_PCT ({})",
                c.target_free_pct, c.tight_free_pct
            ));
        }
        c.quota_bytes = match var("AMES_STORAGE_QUOTA_BYTES") {
            None => None,
            Some(v) => Some(parse_bytes(&v).ok_or_else(|| {
                format!("AMES_STORAGE_QUOTA_BYTES={v}: bytes, or a number with K, M, G or T")
            })?),
        };
        c.quota_target_pct = num("AMES_STORAGE_QUOTA_TARGET_PCT", 90.0, 1.0, 100.0)?;
        c.keep_per_kernel = num("AMES_STORAGE_KEEP_PER_KERNEL", 5.0, 0.0, 1e6)? as usize;
        c.keep_per_type = num("AMES_STORAGE_KEEP_PER_TYPE", 2.0, 0.0, 1e6)? as usize;
        c.max_actions = num("AMES_STORAGE_MAX_ACTIONS", 1000.0, 1.0, 1e6)? as usize;
        c.grace = Duration::from_secs_f64(num("AMES_STORAGE_GRACE_S", 3600.0, 0.0, 604_800.0)?);
        Ok(c)
    }
}

/// `1048576`, `512K`, `20G`, `1.5T` (binary units).
pub fn parse_bytes(raw: &str) -> Option<u64> {
    let s = raw.trim();
    let (num, mult) = match s.char_indices().last()? {
        (i, 'k' | 'K') => (&s[..i], 1u64 << 10),
        (i, 'm' | 'M') => (&s[..i], 1 << 20),
        (i, 'g' | 'G') => (&s[..i], 1 << 30),
        (i, 't' | 'T') => (&s[..i], 1 << 40),
        _ => (s, 1),
    };
    let v: f64 = num.trim().parse().ok()?;
    (v.is_finite() && v > 0.0).then_some((v * mult as f64) as u64)
}

// ---------------------------------------------------------------- filesystem usage

/// One filesystem's size and free space.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct FsStat {
    /// Identifies the filesystem (the device id): two paths with the same
    /// id share free space.
    pub id: u64,
    pub total_bytes: u64,
    pub avail_bytes: u64,
}

impl FsStat {
    pub fn free_pct(&self) -> f64 {
        if self.total_bytes == 0 {
            100.0
        } else {
            100.0 * self.avail_bytes as f64 / self.total_bytes as f64
        }
    }
}

/// Where free space comes from: statvfs in service, a fake in tests.
pub trait FsUsage: Send + Sync {
    fn stat(&self, path: &Path) -> Option<FsStat>;
}

/// statvfs(3) on the path, or its nearest existing ancestor.
pub struct Statvfs;

impl FsUsage for Statvfs {
    #[cfg(unix)]
    fn stat(&self, path: &Path) -> Option<FsStat> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;
        let existing = path.ancestors().find(|p| p.exists())?;
        let id = std::fs::metadata(existing).ok()?.dev();
        let c = std::ffi::CString::new(existing.as_os_str().as_bytes()).ok()?;
        // SAFETY: an all-zero statvfs is a valid value of this plain C struct.
        let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `c` is a NUL-terminated path and `s` a writable statvfs
        // that outlives the call.
        if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
            return None;
        }
        let frsize = if s.f_frsize > 0 {
            s.f_frsize as u64
        } else {
            s.f_bsize as u64
        };
        Some(FsStat {
            id,
            total_bytes: (s.f_blocks as u64).saturating_mul(frsize),
            avail_bytes: (s.f_bavail as u64).saturating_mul(frsize),
        })
    }

    #[cfg(not(unix))]
    fn stat(&self, _path: &Path) -> Option<FsStat> {
        None
    }
}

// ---------------------------------------------------------------- accounting

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Area {
    /// The circuit record store (`AMES_CIRCUIT_DIR`).
    Store,
    /// The discovery work directory (job runs).
    Discovery,
    /// Directories of hand-made runs: read, never pruned.
    Import,
    /// The hub's state directory (top-level files).
    State,
}

impl Area {
    pub fn name(self) -> &'static str {
        match self {
            Area::Store => "store",
            Area::Discovery => "discovery",
            Area::Import => "import",
            Area::State => "state",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A circuit provenance record (`<id>.json`).
    Record,
    /// Its SPICE netlist copy (`<id>.cir`, the same text as the record's).
    Netlist,
    /// The record index (`index.jsonl`).
    Index,
    /// A discovery run's full report (`out/report.json`): the genomes.
    Genome,
    /// A discovery run's digest (`out/digest.json`).
    Digest,
    /// A run's rendered summary (`*.md`).
    Summary,
    /// Job and service logs.
    Log,
    /// Hub state (`discovery.json`, `fleet.json`).
    State,
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Record => "record",
            Kind::Netlist => "netlist",
            Kind::Index => "index",
            Kind::Genome => "genome",
            Kind::Digest => "digest",
            Kind::Summary => "summary",
            Kind::Log => "log",
            Kind::State => "state",
            Kind::Other => "other",
        }
    }

    /// `circuits` (permutations and their artefacts), `logs`, `state`.
    pub fn category(self) -> &'static str {
        match self {
            Kind::Record | Kind::Netlist | Kind::Genome | Kind::Digest | Kind::Summary => {
                "circuits"
            }
            Kind::Log | Kind::Index => "logs",
            Kind::State => "state",
            Kind::Other => "other",
        }
    }

    /// Regenerable heavy artefacts, pruned before any record or genome.
    pub fn artefact(self) -> bool {
        matches!(self, Kind::Netlist | Kind::Summary | Kind::Log)
    }
}

fn run_kind(name: &str) -> Kind {
    match name {
        "digest.json" => Kind::Digest,
        "report.json" => Kind::Genome,
        n if n.ends_with(".md") => Kind::Summary,
        n if n.ends_with(".log") || n.ends_with(".out") || n.ends_with(".err") => Kind::Log,
        _ => Kind::Other,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Usage {
    pub bytes: u64,
    pub files: u64,
}

impl Usage {
    fn add(&mut self, bytes: u64) {
        self.bytes += bytes;
        self.files += 1;
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AccountEntry {
    pub area: &'static str,
    pub kind: &'static str,
    pub category: &'static str,
    pub kernel: String,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Accounting {
    pub unix_s: f64,
    pub entries: Vec<AccountEntry>,
    pub by_area: BTreeMap<String, Usage>,
    pub by_kind: BTreeMap<String, Usage>,
    pub by_category: BTreeMap<String, Usage>,
    pub by_kernel: BTreeMap<String, Usage>,
    /// Bytes AMES owns (store, discovery work directory, state): what a
    /// quota counts.
    pub owned_bytes: u64,
    pub total_bytes: u64,
    /// The walk stopped at the file cap.
    pub truncated: bool,
}

/// One file AMES owns or reads.
#[derive(Debug, Clone, PartialEq)]
struct FileInfo {
    path: PathBuf,
    kind: Kind,
    bytes: u64,
    mtime: Option<std::time::SystemTime>,
}

/// What a pass sees.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub store_dir: PathBuf,
    pub records: Vec<Arc<CircuitEntry>>,
    pub work_dir: Option<PathBuf>,
    pub import_dirs: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
    pub results: Vec<ResultEntry>,
    /// Tasks queued, submitted or running (their directories are live).
    pub open_tasks: BTreeSet<String>,
    /// Task id -> kernel, for run directories.
    pub task_kernels: BTreeMap<String, String>,
    pub promotions: Vec<Promotion>,
}

/// Regular files under `root` up to `depth` levels, never following a
/// symbolic link.
type Found = (PathBuf, u64, Option<std::time::SystemTime>);

fn walk(root: &Path, depth: usize, budget: &mut usize, out: &mut Vec<Found>) {
    let Ok(rd) = std::fs::read_dir(root) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if *budget == 0 {
            return;
        }
        let Ok(meta) = std::fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_file() {
            *budget -= 1;
            out.push((p, meta.len(), meta.modified().ok()));
        } else if meta.is_dir() && depth > 1 {
            walk(&p, depth - 1, budget, out);
        }
    }
}

/// The layout a pass found on disk.
#[derive(Debug, Default)]
struct Layout {
    /// Store files by stem: (.json, .cir).
    store: BTreeMap<String, Vec<FileInfo>>,
    /// Run directory name -> its files.
    runs: BTreeMap<String, Vec<FileInfo>>,
}

fn add(
    acct: &mut BTreeMap<(Area, Kind, String), Usage>,
    area: Area,
    kind: Kind,
    kernel: &str,
    bytes: u64,
) {
    acct.entry((area, kind, kernel.to_string()))
        .or_default()
        .add(bytes);
}

fn account(snap: &Snapshot) -> (Accounting, Layout) {
    let mut budget = MAX_FILES;
    let mut cells: BTreeMap<(Area, Kind, String), Usage> = BTreeMap::new();
    let mut layout = Layout::default();
    let kernel_of_record: BTreeMap<&str, &str> = snap
        .records
        .iter()
        .map(|e| (e.id.as_str(), e.record.aarnn.kernel.as_str()))
        .collect();
    // Store: the record files, their netlists, the index.
    let mut files = Vec::new();
    walk(&snap.store_dir, 3, &mut budget, &mut files);
    for (p, bytes, mtime) in files {
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        let top = p.parent() == Some(snap.store_dir.as_path());
        let (kind, stem) = if !top || name.starts_with('.') {
            (Kind::Other, None)
        } else if name == "index.jsonl" {
            (Kind::Index, None)
        } else if let Some(s) = name.strip_suffix(".json") {
            (Kind::Record, Some(s.to_string()))
        } else if let Some(s) = name.strip_suffix(".cir") {
            (Kind::Netlist, Some(s.to_string()))
        } else {
            (Kind::Other, None)
        };
        let kernel = stem
            .as_deref()
            .and_then(|s| kernel_of_record.get(s).copied())
            .unwrap_or("unknown");
        add(&mut cells, Area::Store, kind, kernel, bytes);
        if let Some(s) = stem {
            layout.store.entry(s).or_default().push(FileInfo {
                path: p,
                kind,
                bytes,
                mtime,
            });
        }
    }
    // Discovery runs: <work>/<task>/{job.log, out/{report,digest}.json, out/summary.md}.
    let run_kernel = |dir: &str| -> String {
        snap.task_kernels
            .get(dir)
            .cloned()
            .unwrap_or_else(|| "unknown".into())
    };
    if let Some(work) = &snap.work_dir {
        let mut files = Vec::new();
        walk(work, 4, &mut budget, &mut files);
        for (p, bytes, mtime) in files {
            let Ok(rel) = p.strip_prefix(work) else {
                continue;
            };
            let mut comps = rel.components();
            let Some(Component::Normal(first)) = comps.next() else {
                continue;
            };
            let dir = first.to_string_lossy().to_string();
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let is_top_file = rel.components().count() == 1;
            let kind = if is_top_file {
                Kind::Other
            } else {
                run_kind(name)
            };
            add(&mut cells, Area::Discovery, kind, &run_kernel(&dir), bytes);
            if !is_top_file {
                layout.runs.entry(dir).or_default().push(FileInfo {
                    path: p.clone(),
                    kind,
                    bytes,
                    mtime,
                });
            }
        }
    }
    // Imports: read only.
    let import_kernel = |p: &Path| -> String {
        snap.results
            .iter()
            .find(|r| {
                r.path
                    .as_deref()
                    .is_some_and(|rp| Path::new(rp).parent().and_then(Path::parent) == p.parent())
            })
            .map(|r| r.kernel.clone())
            .unwrap_or_else(|| "unknown".into())
    };
    for dir in &snap.import_dirs {
        let mut files = Vec::new();
        walk(dir, 4, &mut budget, &mut files);
        for (p, bytes, _) in files {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let kind = run_kind(name);
            let k = if kind == Kind::Digest || kind == Kind::Genome {
                let digest = p.with_file_name("digest.json");
                import_kernel(&digest)
            } else {
                "unknown".into()
            };
            add(&mut cells, Area::Import, kind, &k, bytes);
        }
    }
    // State: the top-level files only (other roots may live below it).
    if let Some(state) = &snap.state_dir {
        let mut files = Vec::new();
        walk(state, 1, &mut budget, &mut files);
        for (p, bytes, _) in files {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            let kind = if name.starts_with(AUDIT_FILE) {
                Kind::Log
            } else if name.ends_with(".json") || name.ends_with(".json.tmp") {
                Kind::State
            } else {
                Kind::Other
            };
            add(&mut cells, Area::State, kind, "-", bytes);
        }
    }
    let mut a = Accounting {
        unix_s: crate::store::now_unix(),
        truncated: budget == 0,
        ..Accounting::default()
    };
    for ((area, kind, kernel), u) in cells {
        a.entries.push(AccountEntry {
            area: area.name(),
            kind: kind.name(),
            category: kind.category(),
            kernel: kernel.clone(),
            bytes: u.bytes,
            files: u.files,
        });
        for (map, key) in [
            (&mut a.by_area, area.name().to_string()),
            (&mut a.by_kind, kind.name().to_string()),
            (&mut a.by_category, kind.category().to_string()),
            (&mut a.by_kernel, kernel),
        ] {
            let e = map.entry(key).or_default();
            e.bytes += u.bytes;
            e.files += u.files;
        }
        a.total_bytes += u.bytes;
        if area != Area::Import {
            a.owned_bytes += u.bytes;
        }
    }
    (a, layout)
}

// ---------------------------------------------------------------- pressure

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FsView {
    pub area: &'static str,
    pub path: String,
    pub stat: Option<FsStat>,
    pub free_pct: Option<f64>,
    pub tight: bool,
    pub at_target: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Pressure {
    pub tight: bool,
    pub at_target: bool,
    pub reasons: Vec<String>,
    pub filesystems: Vec<FsView>,
    pub owned_bytes: u64,
    pub quota_bytes: Option<u64>,
    pub quota_exceeded: bool,
}

/// The prunable areas' roots and the state directory.
fn roots(snap: &Snapshot) -> Vec<(Area, PathBuf)> {
    let mut r = vec![(Area::Store, snap.store_dir.clone())];
    if let Some(w) = &snap.work_dir {
        r.push((Area::Discovery, w.clone()));
    }
    if let Some(s) = &snap.state_dir {
        r.push((Area::State, s.clone()));
    }
    r
}

fn measure(snap: &Snapshot, fs: &dyn FsUsage) -> Vec<(Area, PathBuf, Option<FsStat>)> {
    roots(snap)
        .into_iter()
        .map(|(a, p)| {
            let s = fs.stat(&p);
            (a, p, s)
        })
        .collect()
}

/// Pressure from measured filesystems, adjusted by the bytes this pass
/// already freed on each (`freed`, by filesystem id; statvfs over NFS can
/// lag a deletion), and the owned bytes against the quota.
fn pressure(
    cfg: &StorageConfig,
    stats: &[(Area, PathBuf, Option<FsStat>)],
    freed: &BTreeMap<u64, u64>,
    owned: u64,
) -> Pressure {
    let mut reasons = Vec::new();
    let mut views = Vec::new();
    let mut tight = false;
    let mut at_target = true;
    for (area, path, stat) in stats {
        let adjusted = stat.map(|s| FsStat {
            avail_bytes: (s.avail_bytes + freed.get(&s.id).copied().unwrap_or(0))
                .min(s.total_bytes),
            ..s
        });
        let free = adjusted.map(|s| s.free_pct());
        // Only the store's and the work directory's filesystems count:
        // pruning can relieve no other.
        let counts = matches!(area, Area::Store | Area::Discovery);
        let t = counts && free.is_some_and(|f| f < cfg.tight_free_pct);
        let at = !counts || free.is_none_or(|f| f >= cfg.target_free_pct);
        if t {
            tight = true;
            reasons.push(format!(
                "{} filesystem ({}) has {:.1} % free, below {} %",
                area.name(),
                path.display(),
                free.unwrap_or(0.0),
                cfg.tight_free_pct
            ));
        }
        at_target &= at;
        views.push(FsView {
            area: area.name(),
            path: path.display().to_string(),
            stat: adjusted,
            free_pct: free.map(|f| (f * 100.0).round() / 100.0),
            tight: t,
            at_target: at,
        });
    }
    let mut quota_exceeded = false;
    if let Some(q) = cfg.quota_bytes {
        if owned > q {
            quota_exceeded = true;
            tight = true;
            reasons.push(format!("AMES owns {owned} bytes, over the quota of {q}"));
        }
        let target = (q as f64 * cfg.quota_target_pct / 100.0) as u64;
        at_target &= owned <= target;
    }
    Pressure {
        tight,
        at_target,
        reasons,
        filesystems: views,
        owned_bytes: owned,
        quota_bytes: cfg.quota_bytes,
        quota_exceeded,
    }
}

/// Whether deleting in `area` relieves the pressure that is left.
fn relieves(p: &Pressure, cfg: &StorageConfig, area: Area) -> bool {
    if let Some(q) = cfg.quota_bytes
        && p.owned_bytes > (q as f64 * cfg.quota_target_pct / 100.0) as u64
    {
        return true;
    }
    let Some(view) = p.filesystems.iter().find(|v| v.area == area.name()) else {
        return false;
    };
    let id = view.stat.map(|s| s.id);
    // Any counted filesystem short of the target that this area lives on.
    p.filesystems.iter().any(|v| {
        matches!(v.area, "store" | "discovery")
            && !v.at_target
            && v.stat.map(|s| s.id) == id
            && id.is_some()
    })
}

// ---------------------------------------------------------------- units

/// A circuit (or a run's leftovers) pruning acts on.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Unit {
    pub area: &'static str,
    /// The record id, the result id, or the run directory of an unlinked run.
    pub id: String,
    pub kernel: String,
    pub types: Vec<String>,
    /// Usefulness (PROPOSED): the record's, or the best candidate's of the
    /// run; 0 for leftovers that hold no known circuit.
    pub score: f64,
    /// Why it is never pruned, if it is not.
    pub protected: Option<String>,
    /// The protection's class: `hardware`, `working`, `promoted`, `active`, `recent`,
    /// `kernel_minimum` or `type_minimum`.
    pub guard: Option<&'static str>,
    /// A circuit the hub knows (a record or a result), as opposed to a
    /// run's leftovers.
    pub circuit: bool,
    #[serde(skip)]
    files: Vec<FileInfo>,
    #[serde(skip)]
    run_dir: Option<PathBuf>,
    #[serde(skip)]
    type_scores: BTreeMap<String, f64>,
}

impl Unit {
    fn area(&self) -> Area {
        match self.area {
            "store" => Area::Store,
            _ => Area::Discovery,
        }
    }

    fn files(&self, artefacts: bool) -> Vec<&FileInfo> {
        self.files
            .iter()
            .filter(|f| {
                if artefacts {
                    f.kind.artefact()
                } else if self.circuit {
                    !f.kind.artefact()
                } else {
                    // Leftovers of an unlinked run: never its unknown
                    // genomes or digests.
                    false
                }
            })
            .collect()
    }
}

fn units(snap: &Snapshot, layout: &Layout, cfg: &StorageConfig, w: &Weights) -> Vec<Unit> {
    let mut out = Vec::new();
    let known: BTreeMap<&str, &Arc<CircuitEntry>> =
        snap.records.iter().map(|e| (e.id.as_str(), e)).collect();
    for (stem, files) in &layout.store {
        let Some(e) = known.get(stem.as_str()) else {
            // A file the hub could not read: not a circuit it knows, never
            // pruned.
            continue;
        };
        let row = usefulness::record_row(e, w);
        let (guard, protected) =
            if e.record.substrate == aarnn_fpaa_orchestrator::circuit::Substrate::FpaaHardware {
                (
                    Some("hardware"),
                    Some("hardware-validated (fpaa_hardware provenance)".to_string()),
                )
            } else if row.working() {
                (
                    Some("working"),
                    Some(format!("working ({})", row.working_for.join(", "))),
                )
            } else {
                (None, None)
            };
        out.push(Unit {
            area: "store",
            id: e.id.clone(),
            kernel: row.kernel.clone(),
            types: vec![row.circuit_type.clone()],
            score: row.usefulness.score,
            protected,
            guard,
            circuit: true,
            files: files.clone(),
            run_dir: None,
            type_scores: BTreeMap::from([(row.circuit_type.clone(), row.usefulness.score)]),
        });
    }
    let promoted: BTreeSet<&str> = snap
        .promotions
        .iter()
        .map(|p| p.result_id.as_str())
        .collect();
    let mut linked = BTreeSet::new();
    if let Some(work) = &snap.work_dir {
        for r in &snap.results {
            if r.source != "job" {
                continue;
            }
            let Some(dir) = r
                .path
                .as_deref()
                .map(Path::new)
                .and_then(|p| p.parent()?.parent())
            else {
                continue;
            };
            if dir.parent() != Some(work.as_path()) {
                continue;
            }
            let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            linked.insert(name.to_string());
            let files = layout.runs.get(name).cloned().unwrap_or_default();
            let mut best = 0.0f64;
            let mut types: BTreeMap<String, f64> = BTreeMap::new();
            let mut working = Vec::new();
            for c in &r.digest.candidates {
                let row = usefulness::design_row(r, c, false, w);
                best = best.max(row.usefulness.score);
                let t = types.entry(row.circuit_type.clone()).or_insert(0.0);
                *t = t.max(row.usefulness.score);
                if row.working() {
                    working.push(c.name.clone());
                }
            }
            let task_open = r
                .task_id
                .as_ref()
                .is_some_and(|t| snap.open_tasks.contains(t))
                || snap.open_tasks.contains(name);
            let (guard, protected) = if !working.is_empty() {
                (
                    Some("working"),
                    Some(format!("working design(s): {}", working.join(", "))),
                )
            } else if promoted.contains(r.id.as_str()) {
                (Some("promoted"), Some("promoted to best-known".to_string()))
            } else if task_open {
                (Some("active"), Some("its task is still open".to_string()))
            } else {
                (None, None)
            };
            out.push(Unit {
                area: "discovery",
                id: r.id.clone(),
                kernel: r.kernel.clone(),
                types: types.keys().cloned().collect(),
                score: best,
                protected,
                guard,
                circuit: true,
                files,
                run_dir: Some(dir.to_path_buf()),
                type_scores: types,
            });
        }
        // Run directories no result links to: failed, cancelled or lost
        // runs. Their logs are prunable; their genomes and digests are not.
        for (name, files) in &layout.runs {
            if linked.contains(name) {
                continue;
            }
            let open = snap.open_tasks.contains(name);
            out.push(Unit {
                area: "discovery",
                id: name.clone(),
                kernel: snap
                    .task_kernels
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| "unknown".into()),
                types: Vec::new(),
                score: 0.0,
                protected: open.then(|| "its task is still open".to_string()),
                guard: open.then_some("active"),
                circuit: false,
                files: files.clone(),
                run_dir: Some(work.join(name)),
                type_scores: BTreeMap::new(),
            });
        }
    }
    // Anything written within the grace period may still be in use.
    let now = std::time::SystemTime::now();
    for u in out.iter_mut().filter(|u| u.protected.is_none()) {
        let recent = u.files.iter().any(|f| {
            f.mtime
                .is_some_and(|m| now.duration_since(m).map_or(true, |d| d < cfg.grace))
        });
        if recent {
            u.protected = Some(format!("written within the last {} s", cfg.grace.as_secs()));
            u.guard = Some("recent");
        }
    }
    // Diversity: the most useful circuits of every kernel and of every
    // circuit type are kept, so pruning never wipes out a search history.
    let mut by_kernel: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut by_type: BTreeMap<(String, String), Vec<(f64, usize)>> = BTreeMap::new();
    for (i, u) in out.iter().enumerate().filter(|(_, u)| u.circuit) {
        by_kernel.entry(u.kernel.clone()).or_default().push(i);
        for (t, s) in &u.type_scores {
            by_type
                .entry((u.kernel.clone(), t.clone()))
                .or_default()
                .push((*s, i));
        }
    }
    let mut keep: BTreeMap<usize, (&'static str, String)> = BTreeMap::new();
    for (k, mut idx) in by_kernel {
        idx.sort_by(|a, b| {
            out[*b]
                .score
                .total_cmp(&out[*a].score)
                .then(out[*a].id.cmp(&out[*b].id))
        });
        for i in idx.into_iter().take(cfg.keep_per_kernel) {
            keep.entry(i).or_insert_with(|| {
                (
                    "kernel_minimum",
                    format!(
                        "among the {} most useful of kernel {k}",
                        cfg.keep_per_kernel
                    ),
                )
            });
        }
    }
    for ((k, t), mut v) in by_type {
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then(out[a.1].id.cmp(&out[b.1].id)));
        for (_, i) in v.into_iter().take(cfg.keep_per_type) {
            keep.entry(i).or_insert_with(|| {
                (
                    "type_minimum",
                    format!(
                        "among the {} most useful of circuit type {k}/{t}",
                        cfg.keep_per_type
                    ),
                )
            });
        }
    }
    for (i, (guard, why)) in keep {
        if out[i].protected.is_none() {
            out[i].protected = Some(why);
            out[i].guard = Some(guard);
        }
    }
    out.sort_by(|a, b| {
        a.score
            .total_cmp(&b.score)
            .then(a.area.cmp(b.area))
            .then(a.id.cmp(&b.id))
    });
    out
}

// ---------------------------------------------------------------- pruning

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditEntry {
    pub unix_s: f64,
    /// `delete_artefact` or `delete_record` (`would_...` in a dry run).
    pub action: String,
    pub area: &'static str,
    pub unit: String,
    pub kernel: String,
    pub path: String,
    pub kind: &'static str,
    pub bytes: u64,
    /// Usefulness (PROPOSED) of the circuit the file belongs to.
    pub usefulness: f64,
    pub why: String,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PassReport {
    pub unix_s: f64,
    pub accounting: Accounting,
    pub pressure_before: Option<Pressure>,
    pub pressure_after: Option<Pressure>,
    /// Pruning was under way (tight pressure, or short of the target since).
    pub episode: bool,
    pub actions: Vec<AuditEntry>,
    pub freed_bytes: u64,
    /// Store records whose files were deleted.
    pub pruned_records: Vec<String>,
    /// Discovery results whose run files were deleted: (id, bytes, files).
    pub pruned_results: Vec<(String, u64, u64)>,
    pub protected: BTreeMap<String, usize>,
    pub prunable: usize,
    pub note: String,
}

/// Deletes one file AMES owns: a regular file (never a link) inside `root`
/// with no `..` on the way.
fn remove_owned(root: &Path, path: &Path) -> std::io::Result<()> {
    let rel = path
        .strip_prefix(root)
        .map_err(|_| std::io::Error::other("outside the owned root"))?;
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(std::io::Error::other("not a plain relative path"));
    }
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    std::fs::remove_file(path)
}

/// Removes the empty directories of a pruned run (`out/`, then the run).
fn remove_empty_run(work: &Path, dir: &Path) {
    if dir.parent() != Some(work) {
        return;
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.filter_map(Result::ok) {
            let p = e.path();
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                let _ = std::fs::remove_dir(&p);
            }
        }
    }
    let _ = std::fs::remove_dir(dir);
}

/// One pass: account, measure, and prune worst-first only under tight
/// pressure until the hysteresis target. `episode` carries the hysteresis
/// between passes.
pub fn pass(
    snap: &Snapshot,
    cfg: &StorageConfig,
    w: &Weights,
    fs: &dyn FsUsage,
    episode: &mut bool,
) -> PassReport {
    let now = crate::store::now_unix();
    let (acct, layout) = account(snap);
    let stats = measure(snap, fs);
    let mut freed: BTreeMap<u64, u64> = BTreeMap::new();
    let mut owned = acct.owned_bytes;
    let before = pressure(cfg, &stats, &freed, owned);
    let mut report = PassReport {
        unix_s: now,
        accounting: acct,
        pressure_before: Some(before.clone()),
        ..PassReport::default()
    };
    let all = units(snap, &layout, cfg, w);
    for u in &all {
        if let Some(g) = u.guard {
            *report.protected.entry(g.to_string()).or_default() += 1;
        }
    }
    report.prunable = all.iter().filter(|u| u.protected.is_none()).count();
    if before.tight {
        *episode = true;
    } else if before.at_target {
        *episode = false;
    }
    report.episode = *episode;
    if !*episode {
        report.note = "no storage pressure: nothing is pruned".into();
        report.pressure_after = Some(before);
        return report;
    }
    if cfg.prune == PruneMode::Off {
        report.note = "storage pressure, but pruning is off (AMES_STORAGE_PRUNE=off)".into();
        report.pressure_after = Some(before);
        return report;
    }
    let dry = cfg.prune == PruneMode::DryRun;
    let why = if before.reasons.is_empty() {
        format!(
            "pruning until every store and discovery filesystem has {} % free{}",
            cfg.target_free_pct,
            cfg.quota_bytes
                .map(|q| format!(
                    " and AMES owns at most {} % of {q} bytes",
                    cfg.quota_target_pct
                ))
                .unwrap_or_default()
        )
    } else {
        format!(
            "{}; pruning worst-first until {} % free",
            before.reasons.join("; "),
            cfg.target_free_pct
        )
    };
    let fs_id = |area: Area| {
        stats
            .iter()
            .find(|(a, _, _)| *a == area)
            .and_then(|(_, _, s)| s.map(|s| s.id))
    };
    let mut p = before;
    let mut actions = 0usize;
    'phases: for artefacts in [true, false] {
        for u in all.iter().filter(|u| u.protected.is_none()) {
            if p.at_target {
                break 'phases;
            }
            if !relieves(&p, cfg, u.area()) {
                continue;
            }
            let files = u.files(artefacts);
            if files.is_empty() {
                continue;
            }
            let root = match u.area() {
                Area::Store => snap.store_dir.clone(),
                _ => match &snap.work_dir {
                    Some(w) => w.clone(),
                    None => continue,
                },
            };
            let mut unit_bytes = 0;
            let mut unit_files = 0;
            for f in files {
                if actions >= cfg.max_actions {
                    report.note = format!("stopped at {} deletions this pass", cfg.max_actions);
                    break 'phases;
                }
                let ok = dry || remove_owned(&root, &f.path).is_ok();
                if !ok {
                    continue;
                }
                actions += 1;
                unit_bytes += f.bytes;
                unit_files += 1;
                owned = owned.saturating_sub(f.bytes);
                if let Some(id) = fs_id(u.area()) {
                    *freed.entry(id).or_default() += f.bytes;
                }
                report.freed_bytes += f.bytes;
                let base = if artefacts {
                    "delete_artefact"
                } else {
                    "delete_record"
                };
                report.actions.push(AuditEntry {
                    unix_s: now,
                    action: if dry {
                        format!("would_{base}")
                    } else {
                        base.to_string()
                    },
                    area: u.area,
                    unit: u.id.clone(),
                    kernel: u.kernel.clone(),
                    path: f.path.display().to_string(),
                    kind: f.kind.name(),
                    bytes: f.bytes,
                    usefulness: u.score,
                    why: why.clone(),
                    dry_run: dry,
                });
            }
            if !dry && unit_files > 0 {
                if !artefacts && u.circuit {
                    match u.area() {
                        Area::Store => report.pruned_records.push(u.id.clone()),
                        _ => {
                            report
                                .pruned_results
                                .push((u.id.clone(), unit_bytes, unit_files));
                            if let (Some(work), Some(dir)) = (&snap.work_dir, &u.run_dir) {
                                remove_empty_run(work, dir);
                            }
                        }
                    }
                } else if artefacts && !u.circuit && u.files(false).is_empty() {
                    // Leftovers with nothing else in them: tidy the run
                    // directory away.
                    if let (Some(work), Some(dir)) = (&snap.work_dir, &u.run_dir)
                        && layout
                            .runs
                            .get(&u.id)
                            .is_some_and(|fs| fs.iter().all(|f| f.kind.artefact()))
                    {
                        remove_empty_run(work, dir);
                    }
                }
            }
            p = pressure(cfg, &stats, &freed, owned);
        }
    }
    if p.at_target {
        *episode = false;
        if report.note.is_empty() {
            report.note = format!(
                "pruned {} file(s), {} bytes: target reached",
                report.actions.len(),
                report.freed_bytes
            );
        }
    } else if report.note.is_empty() {
        report.note = format!(
            "pressure persists after {} deletion(s): nothing else may be pruned ({} protected)",
            report.actions.len(),
            all.len() - report.prunable
        );
    }
    report.episode = *episode;
    report.pressure_after = Some(p);
    report
}

/// Appends audit entries to `<state>/storage-audit.jsonl`, rotating it.
pub fn append_audit(state_dir: &Path, entries: &[AuditEntry]) -> std::io::Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(state_dir)?;
    let path = state_dir.join(AUDIT_FILE);
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > AUDIT_ROTATE_BYTES) {
        let _ = std::fs::rename(&path, state_dir.join(format!("{AUDIT_FILE}.1")));
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)?;
    let mut buf = Vec::new();
    for e in entries {
        serde_json::to_writer(&mut buf, e).map_err(std::io::Error::other)?;
        buf.push(b'\n');
    }
    f.write_all(&buf)
}

// ---------------------------------------------------------------- service state

/// The hub's storage state: configuration, the filesystem provider, the
/// last pass and the counters.
pub struct Storage {
    pub cfg: StorageConfig,
    fs: Mutex<Arc<dyn FsUsage>>,
    episode: Mutex<bool>,
    pub in_flight: AtomicBool,
    pub last: Mutex<Option<Arc<PassReport>>>,
    pub recent: Mutex<VecDeque<AuditEntry>>,
    /// Pruned bytes by kind, and actions by action name, since start.
    pub pruned_bytes: Mutex<BTreeMap<String, u64>>,
    pub prune_actions: Mutex<BTreeMap<String, u64>>,
    pub passes: std::sync::atomic::AtomicU64,
}

impl Storage {
    pub fn new(cfg: StorageConfig) -> Self {
        Self {
            cfg,
            fs: Mutex::new(Arc::new(Statvfs)),
            episode: Mutex::new(false),
            in_flight: AtomicBool::new(false),
            last: Mutex::new(None),
            recent: Mutex::new(VecDeque::new()),
            pruned_bytes: Mutex::new(BTreeMap::new()),
            prune_actions: Mutex::new(BTreeMap::new()),
            passes: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Replaces the filesystem provider (tests simulate pressure).
    pub fn set_fs(&self, fs: Arc<dyn FsUsage>) {
        *lock(&self.fs) = fs;
    }

    pub fn fs(&self) -> Arc<dyn FsUsage> {
        lock(&self.fs).clone()
    }

    pub fn episode(&self) -> bool {
        *lock(&self.episode)
    }

    pub fn last(&self) -> Option<Arc<PassReport>> {
        lock(&self.last).clone()
    }

    /// Runs one pass (blocking) and records it.
    pub fn run(&self, snap: &Snapshot, w: &Weights) -> Arc<PassReport> {
        let fs = self.fs();
        let report = {
            let mut ep = lock(&self.episode);
            pass(snap, &self.cfg, w, fs.as_ref(), &mut ep)
        };
        if let Some(state) = &snap.state_dir
            && let Err(e) = append_audit(state, &report.actions)
        {
            eprintln!("ames-web: storage audit: {e}");
        }
        {
            let mut recent = lock(&self.recent);
            for a in &report.actions {
                if recent.len() >= RECENT {
                    recent.pop_front();
                }
                recent.push_back(a.clone());
            }
        }
        if !report.actions.iter().all(|a| a.dry_run) {
            let mut bytes = lock(&self.pruned_bytes);
            let mut acts = lock(&self.prune_actions);
            for a in report.actions.iter().filter(|a| !a.dry_run) {
                *bytes.entry(a.kind.to_string()).or_default() += a.bytes;
                *acts.entry(a.action.clone()).or_default() += 1;
            }
        }
        for a in &report.actions {
            eprintln!(
                "ames-web: storage {} {} ({} bytes, {}, usefulness {:.3}): {}",
                a.action, a.path, a.bytes, a.kind, a.usefulness, a.why
            );
        }
        self.passes.fetch_add(1, Ordering::Relaxed);
        let report = Arc::new(report);
        *lock(&self.last) = Some(report.clone());
        report
    }

    pub fn pruned_bytes_snapshot(&self) -> BTreeMap<String, u64> {
        lock(&self.pruned_bytes).clone()
    }

    pub fn prune_actions_snapshot(&self) -> BTreeMap<String, u64> {
        lock(&self.prune_actions).clone()
    }

    /// The view `GET /api/ames/v1/storage` returns.
    pub fn view(&self) -> Value {
        let last = self.last();
        let recent: Vec<AuditEntry> = lock(&self.recent).iter().rev().take(200).cloned().collect();
        json!({
            "ready": last.is_some(),
            "config": {
                "interval_s": self.cfg.interval.as_secs_f64(),
                "prune": self.cfg.prune,
                "tight_free_pct": self.cfg.tight_free_pct,
                "target_free_pct": self.cfg.target_free_pct,
                "quota_bytes": self.cfg.quota_bytes,
                "quota_target_pct": self.cfg.quota_target_pct,
                "keep_per_kernel": self.cfg.keep_per_kernel,
                "keep_per_type": self.cfg.keep_per_type,
                "max_actions": self.cfg.max_actions,
                "grace_s": self.cfg.grace.as_secs_f64(),
            },
            "episode": self.episode(),
            "passes": self.passes.load(Ordering::Relaxed),
            "last": last.as_deref(),
            "recent_actions": recent,
            "pruned_bytes_total": *lock(&self.pruned_bytes),
            "prune_actions_total": *lock(&self.prune_actions),
            "policy": "Nothing is pruned unless pressure is tight. Then the least useful (PROPOSED usefulness) circuits go first: regenerable artefacts (logs, summaries, netlist copies) before any record or genome, until the target is reached. Working, promoted, hardware-validated and active circuits, files written within the grace period, and the most useful of every kernel and circuit type, are never pruned.",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::registry::{CandidateDigest, DIGEST_SCHEMA, Digest};

    struct FakeFs {
        total: u64,
        avail: Mutex<u64>,
    }

    impl FsUsage for FakeFs {
        fn stat(&self, _path: &Path) -> Option<FsStat> {
            Some(FsStat {
                id: 1,
                total_bytes: self.total,
                avail_bytes: *lock(&self.avail),
            })
        }
    }

    fn fake(free_pct: f64) -> FakeFs {
        FakeFs {
            total: 100_000,
            avail: Mutex::new((1000.0 * free_pct) as u64),
        }
    }

    fn tempdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ames-storage-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn cand(name: &str, f: usize, b: usize, ratio: f64) -> CandidateDigest {
        CandidateDigest {
            name: name.into(),
            description: "d".into(),
            devices: 8,
            functional_pass: f,
            biological_pass: b,
            worst_ratio_max: ratio,
            worst_ratio_median: ratio,
            violations: 0,
            opamps: 2,
            per_chip: 2,
            limited_by: "opamps".into(),
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            notes: vec![],
        }
    }

    struct World {
        root: PathBuf,
        snap: Snapshot,
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// A work directory with one run per (task, kernel, candidates), each
    /// with a 1000-byte log, a 500-byte summary, a 2000-byte report and a
    /// 300-byte digest.
    fn world(tag: &str, runs: &[(&str, &str, Vec<CandidateDigest>)]) -> World {
        let root = tempdir(tag);
        let store = root.join("circuits");
        let work = root.join("jobs");
        let state = root.join("state");
        for d in [&store, &work, &state] {
            std::fs::create_dir_all(d).unwrap();
        }
        let mut snap = Snapshot {
            store_dir: store,
            work_dir: Some(work.clone()),
            state_dir: Some(state),
            ..Snapshot::default()
        };
        for (i, (task, kernel, cands)) in runs.iter().enumerate() {
            let dir = work.join(task);
            std::fs::create_dir_all(dir.join("out")).unwrap();
            std::fs::write(dir.join("job.log"), vec![b'l'; 1000]).unwrap();
            std::fs::write(dir.join("out/summary.md"), vec![b's'; 500]).unwrap();
            std::fs::write(dir.join("out/report.json"), vec![b'r'; 2000]).unwrap();
            std::fs::write(dir.join("out/digest.json"), vec![b'd'; 300]).unwrap();
            snap.task_kernels
                .insert(task.to_string(), kernel.to_string());
            snap.results.push(ResultEntry {
                id: format!("r-{i}"),
                task_id: Some(task.to_string()),
                kernel: kernel.to_string(),
                context: "c".into(),
                device_profile: "pika-measured".into(),
                seed: 1,
                ingested_unix_s: i as f64,
                source: "job".into(),
                path: Some(dir.join("out/digest.json").display().to_string()),
                digest: Digest {
                    schema: DIGEST_SCHEMA.into(),
                    kernel: kernel.to_string(),
                    harness: kernel.to_string(),
                    status: "SIMULATED".into(),
                    device: "AN231E04".into(),
                    device_profile: "pika-measured".into(),
                    seed: 1,
                    params: Default::default(),
                    train_suite_hash: "t".into(),
                    heldout_suite_hash: "h".into(),
                    verdict_reference: "engine".into(),
                    candidates: cands.clone(),
                },
                pruned: None,
            });
        }
        World { root, snap }
    }

    fn cfg() -> StorageConfig {
        StorageConfig {
            keep_per_kernel: 0,
            keep_per_type: 0,
            grace: Duration::ZERO,
            ..StorageConfig::default()
        }
    }

    fn failing(name: &str, f: usize, ratio: f64) -> Vec<CandidateDigest> {
        vec![cand(name, f, 0, ratio)]
    }

    #[test]
    fn accounting_by_area_kind_and_kernel() {
        let w = world("acct", &[("t-1", "stp", failing("x/a", 2, 3.0))]);
        std::fs::write(w.snap.store_dir.join("index.jsonl"), b"{}\n").unwrap();
        let (a, _) = account(&w.snap);
        assert_eq!(a.by_kind["log"].bytes, 1000);
        assert_eq!(a.by_kind["genome"].bytes, 2000);
        assert_eq!(a.by_kind["digest"].bytes, 300);
        assert_eq!(a.by_kind["summary"].bytes, 500);
        assert_eq!(a.by_kind["index"].bytes, 3);
        assert_eq!(a.by_kernel["stp"].bytes, 3800);
        assert_eq!(a.by_category["circuits"].bytes, 2800);
        assert_eq!(a.by_category["logs"].bytes, 1003);
        assert_eq!(a.owned_bytes, 3803);
    }

    #[test]
    fn nothing_is_pruned_without_pressure() {
        let w = world("calm", &[("t-1", "stp", failing("x/a", 0, 9.0))]);
        let mut ep = false;
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(50.0), &mut ep);
        assert!(r.actions.is_empty(), "{:?}", r.actions);
        assert!(!ep);
        assert_eq!(r.prunable, 1);
        assert!(
            w.snap
                .work_dir
                .as_ref()
                .unwrap()
                .join("t-1/job.log")
                .exists()
        );
        // Between the thresholds with no episode under way: still nothing.
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(12.0), &mut ep);
        assert!(r.actions.is_empty());
    }

    #[test]
    fn worst_first_artefacts_before_records_until_the_target() {
        // Three failing runs of rising usefulness. 9 % free; each run frees
        // 1500 bytes of artefacts (1.5 %) and 2300 of records (2.3 %).
        let w = world(
            "worst",
            &[
                ("t-mid", "stp", failing("x/mid", 4, 2.0)),
                ("t-worst", "stp", failing("x/worst", 0, 9.0)),
                ("t-best", "stp", failing("x/best", 7, 1.1)),
            ],
        );
        let work = w.snap.work_dir.clone().unwrap();
        let mut ep = false;
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(9.0), &mut ep);
        // Artefacts of all three (4.5 %) reach 13.5 %: then records of the
        // worst (2.3 %) reach 15.8 % >= 15 %: stop.
        let order: Vec<(&str, &str)> = r
            .actions
            .iter()
            .map(|a| (a.unit.as_str(), a.action.as_str()))
            .collect();
        assert_eq!(
            order,
            vec![
                ("r-1", "delete_artefact"),
                ("r-1", "delete_artefact"),
                ("r-0", "delete_artefact"),
                ("r-0", "delete_artefact"),
                ("r-2", "delete_artefact"),
                ("r-2", "delete_artefact"),
                ("r-1", "delete_record"),
                ("r-1", "delete_record"),
            ],
            "{:#?}",
            r.actions
        );
        assert!(!ep, "target reached: the episode ends");
        assert_eq!(r.pruned_results, vec![("r-1".to_string(), 2300, 2)]);
        assert!(!work.join("t-worst").exists(), "the emptied run is gone");
        assert!(work.join("t-mid/out/report.json").exists());
        assert!(!work.join("t-mid/job.log").exists());
        assert!(work.join("t-best/out/digest.json").exists());
        // The audit says why, with the bytes and the score.
        assert!(
            r.actions
                .iter()
                .all(|a| a.why.contains("below 10 %") && a.bytes > 0 && a.usefulness >= 0.0)
        );
    }

    #[test]
    fn working_promoted_and_active_circuits_are_never_pruned() {
        let mut w = world(
            "protect",
            &[
                (
                    "t-work",
                    "stp",
                    vec![cand("x/ok", 8, 0, 0.5), cand("x/bad", 0, 0, 9.0)],
                ),
                ("t-bio", "stp", vec![cand("x/bio", 0, 8, 2.0)]),
                ("t-prom", "stp", failing("x/p", 1, 5.0)),
                ("t-open", "stp", failing("x/o", 0, 9.0)),
                ("t-poor", "stp", failing("x/z", 0, 9.0)),
            ],
        );
        w.snap.promotions.push(Promotion {
            id: "p-1".into(),
            unix_s: 0.0,
            kernel: "stp".into(),
            context: "c".into(),
            device: "pika-measured".into(),
            candidate: "x/p".into(),
            verdict: crate::discovery::registry::Verdict::Fails,
            verdict_label: "x".into(),
            worst_ratio: 5.0,
            per_chip: 2,
            previous: None,
            result_id: "r-2".into(),
            state: "recorded".into(),
            detail: String::new(),
            approval: None,
            working_for: vec![],
        });
        w.snap.open_tasks.insert("t-open".into());
        let work = w.snap.work_dir.clone().unwrap();
        let mut ep = false;
        // 1 % free: far from the target, so everything prunable goes.
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(1.0), &mut ep);
        let units: BTreeSet<&str> = r.actions.iter().map(|a| a.unit.as_str()).collect();
        assert_eq!(units, BTreeSet::from(["r-4"]), "{:#?}", r.actions);
        for t in ["t-work", "t-bio", "t-prom", "t-open"] {
            assert!(work.join(t).join("job.log").exists(), "{t}");
            assert!(work.join(t).join("out/report.json").exists(), "{t}");
        }
        assert!(ep, "pressure persists: the episode goes on");
        assert!(r.note.contains("nothing else may be pruned"));
        assert_eq!(r.protected.get("working").copied(), Some(2));
        assert_eq!(r.protected.get("promoted").copied(), Some(1));
        assert_eq!(r.protected.get("active").copied(), Some(1));
    }

    #[test]
    fn the_per_kernel_and_per_type_minimum_holds() {
        let w = world(
            "keep",
            &[
                ("t-a1", "stp", failing("a/1", 0, 9.0)),
                ("t-a2", "stp", failing("a/2", 3, 3.0)),
                ("t-b1", "stp", failing("b/1", 0, 9.5)),
                ("t-n1", "nmda_gate", failing("g/1", 0, 9.0)),
            ],
        );
        let c = StorageConfig {
            keep_per_kernel: 1,
            keep_per_type: 1,
            grace: Duration::ZERO,
            ..StorageConfig::default()
        };
        let mut ep = false;
        let r = pass(&w.snap, &c, &Weights::default(), &fake(1.0), &mut ep);
        let units: BTreeSet<&str> = r.actions.iter().map(|a| a.unit.as_str()).collect();
        // stp keeps its best (a/2, also type a's best) and type b's only
        // run; nmda_gate keeps its only run. a/1 alone is pruned.
        assert_eq!(units, BTreeSet::from(["r-0"]), "{:#?}", r.actions);
        assert_eq!(r.protected.get("kernel_minimum").copied(), Some(2));
        assert_eq!(r.protected.get("type_minimum").copied(), Some(1));
    }

    #[test]
    fn hysteresis_and_dry_run() {
        let w = world(
            "hyst",
            &[
                ("t-1", "stp", failing("x/1", 0, 9.0)),
                ("t-2", "stp", failing("x/2", 1, 8.0)),
            ],
        );
        let work = w.snap.work_dir.clone().unwrap();
        // 12 %: between tight (10) and target (15) with an episode under
        // way: pruning continues to the target, then stops.
        let mut ep = true;
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(12.0), &mut ep);
        // 1.5 % (t-1 artefacts) -> 13.5, 1.5 % (t-2 artefacts) -> 15: stop.
        assert_eq!(r.actions.len(), 4, "{:#?}", r.actions);
        assert!(r.actions.iter().all(|a| a.action == "delete_artefact"));
        assert!(!ep);
        assert!(work.join("t-1/out/report.json").exists());
        // Dry run: the same choices, audited, nothing deleted.
        let w2 = world("dry", &[("t-1", "stp", failing("x/1", 0, 9.0))]);
        let c = StorageConfig {
            prune: PruneMode::DryRun,
            ..cfg()
        };
        let mut ep = false;
        let r = pass(&w2.snap, &c, &Weights::default(), &fake(5.0), &mut ep);
        assert!(!r.actions.is_empty());
        assert!(
            r.actions
                .iter()
                .all(|a| a.dry_run && a.action.starts_with("would_"))
        );
        assert!(
            w2.snap
                .work_dir
                .as_ref()
                .unwrap()
                .join("t-1/job.log")
                .exists()
        );
        // Off: measured, never pruned.
        let c = StorageConfig {
            prune: PruneMode::Off,
            ..cfg()
        };
        let r = pass(&w2.snap, &c, &Weights::default(), &fake(5.0), &mut ep);
        assert!(r.actions.is_empty());
        assert!(r.note.contains("pruning is off"));
    }

    #[test]
    fn a_quota_is_pressure_too() {
        let w = world("quota", &[("t-1", "stp", failing("x/1", 0, 9.0))]);
        let c = StorageConfig {
            quota_bytes: Some(3000),
            ..cfg()
        };
        let mut ep = false;
        let r = pass(&w.snap, &c, &Weights::default(), &fake(80.0), &mut ep);
        // 3800 owned > 3000: artefacts (1500) bring it to 2300 <= 2700.
        assert_eq!(r.freed_bytes, 1500, "{:#?}", r.actions);
        assert!(!ep);
    }

    #[test]
    fn unlinked_runs_lose_only_their_logs_and_nothing_leaves_the_root() {
        let w = world("orphan", &[]);
        let work = w.snap.work_dir.clone().unwrap();
        std::fs::create_dir_all(work.join("t-lost/out")).unwrap();
        std::fs::write(work.join("t-lost/job.log"), vec![b'l'; 4000]).unwrap();
        std::fs::write(work.join("t-lost/out/report.json"), vec![b'r'; 100]).unwrap();
        let outside = w.root.join("keep.log");
        std::fs::write(&outside, b"x").unwrap();
        assert!(remove_owned(&work, &outside).is_err());
        assert!(remove_owned(&work, &work.join("t-lost/../../keep.log")).is_err());
        let mut ep = false;
        let r = pass(&w.snap, &cfg(), &Weights::default(), &fake(1.0), &mut ep);
        assert_eq!(r.actions.len(), 1);
        assert_eq!(r.actions[0].kind, "log");
        assert!(work.join("t-lost/out/report.json").exists());
        assert!(outside.exists());
    }

    #[test]
    fn bytes_parse() {
        assert_eq!(parse_bytes("1024"), Some(1024));
        assert_eq!(parse_bytes("2K"), Some(2048));
        assert_eq!(parse_bytes("1.5G"), Some(1_610_612_736));
        assert_eq!(parse_bytes("0"), None);
        assert_eq!(parse_bytes("lots"), None);
    }
}
