// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Central backup of the owners' state (D7 phase 1).
//!
//! The orchestrator streams every active owner's live snapshot of every
//! running network into a store directory (`NM_OWNER_BACKUP_DIR`, one
//! directory per network) and records it in that network's catalog. An entry
//! is authoritative for the execution layers its source actively ran when it
//! was taken. For each layer, the newest valid entry that names it is the
//! layer's restore point.
//!
//! Entries are addressed by network, sequence number and layers, never by
//! node: the source node is provenance only. A layer therefore restores onto
//! whatever node the placement chooses at the time (D9), and a saved group of
//! layers can be split across several nodes, each loading the same entry with
//! its own runner range.
//!
//! The catalog is small (one record per file) and is replaced atomically.
//! Snapshot files are written by the transfer to a temporary name and renamed
//! into place only after their size and SHA-256 match the transfer metadata.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Catalog file name inside a network's backup directory.
pub const CATALOG_FILE: &str = "catalog.json";
/// Issued load sources inside a network's backup directory.
pub const LOAD_SOURCES_FILE: &str = "load-sources.json";
/// Current catalog format.
pub const CATALOG_VERSION: u32 = 1;
/// The network's last operator Reset ([`ResetMarker`]), beside its catalog.
pub const RESET_FILE: &str = "reset.json";
/// Current [`ResetMarker`] format: 2 adds its state (recorded, issued,
/// lifted), the catalog position and replacement it was recorded at, and
/// the marker it replaced.
pub const RESET_MARKER_VERSION: u32 = 2;
/// Reads of a catalog or Reset marker: a transient error (an NFS `EIO` or
/// `ESTALE`) is retried this many times in all, a short pause apart,
/// before the file counts as unreadable; even then nothing is assumed
/// from it (its network's loads hold, see [`ResetStatus::Unknown`] and
/// [`OwnerBackupStore::reset_held_dirs`]) and it is read again later.
const STORE_READ_ATTEMPTS: u32 = 3;
const STORE_READ_RETRY: std::time::Duration = std::time::Duration::from_millis(40);
/// Round 2: how often a hold that lasts (a load, a network's Reset or
/// catalog, a placement) is alerted again, naming what releases it.
pub const RESET_HOLD_ALERT_EVERY: std::time::Duration = std::time::Duration::from_secs(900);
/// `NM_OWNER_BACKUP_RESET_SETTLE_SECS` (default 600, at least 60): how long
/// a Reset found recorded and not settled ([`ResetStatus::Recorded`]) holds
/// its network's loads before it is withdrawn when no node or backup shows
/// its state (round 2, N1). Withdrawing rebuilds nothing.
pub const DEFAULT_RESET_SETTLE_SECS: u64 = 600;

/// [`DEFAULT_RESET_SETTLE_SECS`], or `NM_OWNER_BACKUP_RESET_SETTLE_SECS`.
pub fn reset_settle_grace() -> std::time::Duration {
    static GRACE: std::sync::OnceLock<std::time::Duration> = std::sync::OnceLock::new();
    *GRACE.get_or_init(|| {
        std::time::Duration::from_secs(
            std::env::var("NM_OWNER_BACKUP_RESET_SETTLE_SECS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(DEFAULT_RESET_SETTLE_SECS)
                .max(60),
        )
    })
}

/// Whether the hold alert of `key` is due at `now`: the first time, then
/// once every [`RESET_HOLD_ALERT_EVERY`] while it lasts (the caller forgets
/// the key when the hold ends).
pub fn hold_alert_due<K: std::hash::Hash + Eq>(
    alerted: &mut HashMap<K, std::time::Instant>,
    key: K,
    now: std::time::Instant,
) -> bool {
    match alerted.get(&key) {
        Some(at) if now.saturating_duration_since(*at) < RESET_HOLD_ALERT_EVERY => false,
        _ => {
            alerted.insert(key, now);
            true
        }
    }
}
/// Generations kept per distinct layer group (besides every restore point).
pub const DEFAULT_GENERATIONS: usize = 2;

/// One backup file: the live snapshot of one owner's runner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BackupEntry {
    /// Monotonic per network; a larger sequence is newer.
    pub seq: u64,
    /// File name inside the network's backup directory.
    pub file: String,
    /// Execution layers the source actively owned: authoritative here. The
    /// file also holds the source's replicas of other layers, which are not.
    pub layers: Vec<u32>,
    /// Simulation step and time of the captured runner.
    pub step: u64,
    pub sim_time_ms: f64,
    /// Wall clock when the file was complete (ms since the Unix epoch).
    pub written_at_ms: u64,
    /// Last time the owner was found still at `step` (a paused network):
    /// the file is still its current state, so it does not age.
    #[serde(default)]
    pub confirmed_at_ms: u64,
    pub bytes: u64,
    /// SHA-256 of the file, lower-case hex.
    pub sha256: String,
    /// Load-command fingerprint seed of the file's bytes (the payload part
    /// of `network_load_command_fingerprint`), so a placement pass never
    /// rereads the file to fingerprint a load command carrying it.
    pub load_seed: u64,
    /// Node the snapshot came from (provenance only).
    pub source_node: String,
    /// Set when the file was found missing or corrupt; never selected again.
    #[serde(default)]
    pub invalid: bool,
    /// AARNN depth the snapshot's depth controller ran at, recorded when the
    /// backup was written or registered (absent in older entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aarnn_depth: Option<u32>,
    /// Estimated peak memory of a worker loading this file on the legacy
    /// load path ([`crate::runner::LOAD_MEMORY_MODEL_LEGACY`], the costliest,
    /// from the file's metadata), sent with the load so the worker's load
    /// budget admits it by that rather than by a multiple of its size
    /// (absent in older entries). It always means the legacy path: every
    /// release reads this field, and one that predates a cheaper load path
    /// declares it to any worker (a rolled-back orchestrator to rolled-back
    /// workers, which build the configured network before the import).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_memory_bytes: Option<u64>,
    /// The peak on the load path [`Self::load_memory_model`] names, cheaper
    /// than [`Self::load_memory_bytes`] (absent in entries written before
    /// it). Declared only by a build whose own model is that one
    /// ([`Self::load_memory_bytes_for_this_build`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_load_memory_bytes: Option<u64>,
    /// The `LOAD_MEMORY_MODEL_*` bits [`Self::current_load_memory_bytes`]
    /// was estimated for: [`crate::runner::LOAD_MEMORY_MODEL_CURRENT`] of
    /// the build that wrote the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_memory_model: Option<u32>,
    /// The point-only reconstruction the file's import routes, and what
    /// its load peaks charge for it
    /// ([`crate::runner::PointReconstructionCharge`]): sent with its load,
    /// so that a worker whose own budget routes more charges itself the
    /// difference. Absent when it routes none, and in older entries (the
    /// peaks' own charge then stands).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub point_reconstruction: Option<crate::runner::PointReconstructionCharge>,
    /// The operator Reset the file's state descends from, read from the file
    /// itself (`crate::runner::Snapshot::reset_lineage_ms`, set by the node
    /// that applied the Reset): while a Reset is in force, only a backup of
    /// state that Reset built is a restore point
    /// ([`BackupCatalog::reset_in_force`]). An export the owner took before
    /// it applied the Reset is not, however late it is written. `Some(0)`:
    /// never Reset. `None`: not recorded (a file an older release wrote, or
    /// an entry an older release rewrote): such an entry is told by its
    /// sequence ([`ResetLineage`]), and when that cannot tell either, no
    /// load of its layers restores or rebuilds anything until its file is
    /// read again ([`BackupCatalog::uncertain_entries`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_lineage_ms: Option<u64>,
    /// An incremental backup: the file is a delta against a full backup of
    /// the same line ([`crate::backup_delta`]), and `bytes`, `sha256` and
    /// `load_seed` describe the snapshot it composes, as for a full file.
    /// Kept in the catalog's own list of deltas ([`BackupCatalog`]
    /// serialisation), so a release that predates them never reads one as
    /// a full file. `None`: a full backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<DeltaOf>,
    /// The backup round the file was written in, for a network with
    /// several owners: its owners are backed up back to back, each entry of
    /// one round recording the same id (the wall time it started, in ms).
    /// The restore points of a network's layers are then minutes apart, not
    /// as much as an interval. `None`: a network with one owner, or an
    /// older entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u64>,
    /// Fields a newer release wrote, kept as they are when this one
    /// rewrites the catalog.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// The full backup an incremental one is a delta against.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaOf {
    /// The base's sequence and file (in the same directory): it is kept as
    /// long as the delta is ([`BackupCatalog::prune`]), and the delta is no
    /// restore point without it ([`BackupCatalog::valid`]).
    pub base_seq: u64,
    pub base_file: String,
    pub base_bytes: u64,
    pub base_sha256: String,
    /// Size of the delta file itself.
    #[serde(default)]
    pub file_bytes: u64,
}

impl BackupEntry {
    /// The entry's load peak on this build's load path
    /// ([`crate::runner::LOAD_MEMORY_MODEL_CURRENT`]): the current figure
    /// when the entry's was estimated for exactly this model, else the
    /// legacy one. A figure for another model is not this build's: one
    /// with fewer bits is costlier, but one with more (a newer build's) may
    /// be cheaper than this build's path.
    pub fn load_memory_bytes_for_this_build(&self) -> Option<u64> {
        match (self.load_memory_model, self.current_load_memory_bytes) {
            (Some(model), Some(bytes)) if model == crate::runner::LOAD_MEMORY_MODEL_CURRENT => {
                Some(bytes)
            }
            _ => self.load_memory_bytes,
        }
    }

    /// Records `peaks` as the entry's load peaks.
    pub fn set_load_memory(&mut self, peaks: Option<SnapshotLoadPeaks>) {
        self.load_memory_bytes = peaks.map(|peaks| peaks.legacy);
        self.current_load_memory_bytes = peaks.map(|peaks| peaks.current);
        self.load_memory_model = peaks.map(|_| crate::runner::LOAD_MEMORY_MODEL_CURRENT);
        self.point_reconstruction = peaks
            .map(|peaks| peaks.reconstruction)
            .filter(|reconstruction| reconstruction.connections > 0);
    }
}

/// A snapshot file's estimated load peaks: on the legacy load path and on
/// this build's ([`snapshot_load_memory_bytes_for`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotLoadPeaks {
    pub legacy: u64,
    pub current: u64,
    /// The point-only reconstruction both peaks charge.
    pub reconstruction: crate::runner::PointReconstructionCharge,
}

impl SnapshotLoadPeaks {
    /// The peaks of loading the file as a load whose legacy path builds
    /// `build` before a dense import (its network's model,
    /// [`crate::runner::LegacyBuild`]).
    pub fn of(
        metadata: &crate::runner::SnapshotMetadata,
        bytes: u64,
        build: crate::runner::LegacyBuild,
    ) -> Self {
        Self {
            legacy: crate::runner::worker_load_peak_for_build(
                metadata,
                bytes,
                crate::runner::LOAD_MEMORY_MODEL_LEGACY,
                build,
            ),
            current: snapshot_load_memory_bytes(metadata, bytes),
            reconstruction: crate::runner::PointReconstructionCharge::of_snapshot(metadata),
        }
    }
}

/// Peak memory of a worker loading a snapshot file of `bytes` with
/// `metadata` ([`crate::runner::RunnerMemoryEstimate::worker_load_peak`]).
pub fn snapshot_load_memory_bytes(metadata: &crate::runner::SnapshotMetadata, bytes: u64) -> u64 {
    snapshot_load_memory_bytes_for(metadata, bytes, crate::runner::LOAD_MEMORY_MODEL_CURRENT)
}

/// [`snapshot_load_memory_bytes`] on a worker whose load path has the bits
/// `model` ([`crate::runner::worker_load_peak_for`]).
pub fn snapshot_load_memory_bytes_for(
    metadata: &crate::runner::SnapshotMetadata,
    bytes: u64,
    model: u32,
) -> u64 {
    crate::runner::worker_load_peak_for(metadata, bytes, model)
}

/// Serde: a zero is not written (it reads back as the default).
fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// All backups of one network.
///
/// Serialised through [`BackupCatalogRepr`]: incremental backups go in a
/// list of their own (`delta_entries`), which a release that predates them
/// keeps unread among the fields it does not know, so it only ever sees
/// full files (their bases).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "BackupCatalogRepr", into = "BackupCatalogRepr")]
pub struct BackupCatalog {
    pub version: u32,
    pub network_id: String,
    pub next_seq: u64,
    pub entries: Vec<BackupEntry>,
    /// When an operator last replaced the network's payload (a snapshot
    /// import, `New`, or a configuration update): backups written before it
    /// are no restore points, and loads issued before it are reissued.
    #[serde(default)]
    pub replaced_at_ms: u64,
    /// The catalog position at the last replacement ([`Self::next_seq`]
    /// then, round 6): every backup below it was reserved before the
    /// replacement, so it is of the state the replacement discarded. The
    /// withdrawal re-check leaves those out by position, never by a clock
    /// (`DistributedNode::settle_reset_state`). Zero (a catalog written
    /// before it, or never replaced): none is left out.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub replaced_at_seq: u64,
    /// The network's last operator Reset, kept in [`RESET_FILE`] beside
    /// this file, never in it ([`ResetMarker`]): recorded before any node is
    /// sent the Reset, and read with the catalog, so it holds on any
    /// orchestrator that takes over. While it is in force
    /// ([`Self::reset_in_force`]) only backups of state it built are
    /// restore points, and every load holds what it loads to it. While it
    /// is not known ([`Self::reset_hold`]), no load of the network restores
    /// or rebuilds anything.
    #[serde(skip)]
    pub reset: ResetStatus,
    /// The first sequence reserved while [`Self::reset_hold`] holds (this
    /// orchestrator's view, never written): entries from before it are
    /// kept whole while it lasts, those since are rotated
    /// ([`Self::prune`]).
    #[serde(skip)]
    pub hold_from_seq: Option<u64>,
    /// Operator forced restores already applied (`NM_OWNER_BACKUP_FORCE_RESTORE`):
    /// each (node, seq), or (node, SHA-256) for an import, is applied once,
    /// never again on a later start.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub forced_restores: Vec<AppliedForcedRestore>,
    /// Files registered from `NM_OWNER_BACKUP_FORCE_RESTORE` imports, so a
    /// later start recognises an import without reading it again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imports: Vec<ImportedFile>,
    /// Fields a newer release wrote, kept as they are when this one
    /// rewrites the catalog.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// [`BackupCatalog`] as it is written: full backups in `entries`,
/// incremental ones in `delta_entries`.
#[derive(Serialize, Deserialize)]
struct BackupCatalogRepr {
    version: u32,
    network_id: String,
    next_seq: u64,
    entries: Vec<BackupEntry>,
    #[serde(default)]
    replaced_at_ms: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    replaced_at_seq: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    forced_restores: Vec<AppliedForcedRestore>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    imports: Vec<ImportedFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    delta_entries: Vec<BackupEntry>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

impl From<BackupCatalogRepr> for BackupCatalog {
    fn from(repr: BackupCatalogRepr) -> Self {
        let mut entries = repr.entries;
        // A delta listed without its base is no restore point: one that
        // names none cannot be composed at all.
        entries.extend(repr.delta_entries.into_iter().map(|mut entry| {
            if entry.delta.is_none() {
                entry.invalid = true;
            }
            entry
        }));
        entries.sort_by_key(|entry| entry.seq);
        entries.dedup_by_key(|entry| entry.seq);
        Self {
            version: repr.version,
            network_id: repr.network_id,
            next_seq: repr.next_seq,
            entries,
            replaced_at_ms: repr.replaced_at_ms,
            replaced_at_seq: repr.replaced_at_seq,
            reset: ResetStatus::default(),
            hold_from_seq: None,
            forced_restores: repr.forced_restores,
            imports: repr.imports,
            extra: repr.extra,
        }
    }
}

impl From<BackupCatalog> for BackupCatalogRepr {
    fn from(catalog: BackupCatalog) -> Self {
        let (delta_entries, entries) = catalog
            .entries
            .into_iter()
            .partition(|entry| entry.delta.is_some());
        Self {
            version: catalog.version,
            network_id: catalog.network_id,
            next_seq: catalog.next_seq,
            entries,
            replaced_at_ms: catalog.replaced_at_ms,
            replaced_at_seq: catalog.replaced_at_seq,
            forced_restores: catalog.forced_restores,
            imports: catalog.imports,
            delta_entries,
            extra: catalog.extra,
        }
    }
}

/// A network's Reset as the orchestrator knows it ([`RESET_FILE`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ResetStatus {
    /// Never Reset (since the store recorded Resets), or a Reset recorded
    /// and withdrawn before any node was sent it.
    #[default]
    None,
    /// Issued with `control_issued_at_ms` `stamp`: in force. A backup
    /// reserved before `catalog_seq` was reserved before the Reset was
    /// issued, so its state predates it whatever its lineage says.
    Issued { stamp: u64, catalog_seq: u64 },
    /// Recorded before any node was sent it by an orchestrator that
    /// stopped before it said whether it was issued: not known. No load of
    /// the network restores or rebuilds anything until the nodes' reports
    /// and the backups tell (`DistributedNode::refresh_reset_state`).
    Recorded(ResetMarker),
    /// Lifted by a later replacement of the network (`stamp` is kept: a
    /// later Reset is stamped above it).
    Lifted { stamp: u64 },
    /// Its marker cannot be read (the error): not known. No load of the
    /// network restores or rebuilds anything, and no backup of it is
    /// pruned, until it is read again.
    Unknown(String),
}

impl ResetStatus {
    /// The status a marker read from disk records, beside a catalog last
    /// replaced at `replaced_at_ms`: a replacement since it was recorded,
    /// written by any release, lifts it.
    pub fn of_marker(marker: Option<ResetMarker>, replaced_at_ms: u64) -> Self {
        let Some(marker) = marker else {
            return Self::None;
        };
        let stamp = marker.reset_issued_at_ms;
        match marker.state {
            ResetMarkerState::Lifted => Self::Lifted { stamp },
            _ if replaced_at_ms > marker.replaced_at_ms => Self::Lifted { stamp },
            ResetMarkerState::Issued => Self::Issued {
                stamp,
                catalog_seq: marker.catalog_seq,
            },
            ResetMarkerState::Recorded => Self::Recorded(marker),
        }
    }

    /// The Reset's stamp, when it is known.
    pub fn stamp(&self) -> Option<u64> {
        match self {
            Self::Issued { stamp, .. } | Self::Lifted { stamp } => Some(*stamp),
            Self::Recorded(marker) => Some(marker.reset_issued_at_ms),
            Self::None | Self::Unknown(_) => None,
        }
    }
}

/// How a backup's state stands to the Reset in force
/// ([`BackupCatalog::lineage_of`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetLineage {
    /// It descends from the Reset (its lineage is the Reset's or later).
    Built,
    /// It predates the Reset: its lineage is an earlier one, or it was
    /// reserved before the Reset was recorded.
    Predates,
    /// Reserved since, without a recorded lineage (an older release wrote
    /// or rewrote it): not known.
    Uncertain,
}

/// How a node holds what a load leaves it running to the Reset in force
/// (`NetworkCommand::reset_hold`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResetHoldMode {
    /// By the state's own lineage: kept when it descends from the Reset,
    /// rebuilt as the Reset did when it positively predates it, stopped
    /// (never rebuilt) when it records none.
    ByLineage,
    /// An operator's forced restore: kept and taken to descend from it.
    Adopt,
    /// The payload predates the Reset (the orchestrator knows it): rebuilt
    /// as the Reset did unless the state loaded descends from it. With no
    /// Reset in force: state that records no lineage is taken as never
    /// Reset.
    Predates,
}

/// What a load of a network carries for its Reset
/// ([`OwnerBackupStore::reset_load`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetLoad {
    /// Send it, carrying the Reset in force (0: none) and how to hold to it.
    Send { reset: u64, mode: ResetHoldMode },
    /// Send nothing (why): the Reset is not known, the node cannot hold to
    /// it, or the backups of the layers are of a lineage not known. Retried
    /// every placement pass.
    Hold(String),
}

/// The node a load goes to, for [`OwnerBackupStore::reset_load`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResetTarget {
    /// It holds loads to a Reset (`HeartbeatRequest.reset_lineage`).
    pub capable: bool,
    /// The lineage it reports for the network's state it runs (`None`: it
    /// reports none, or runs none).
    pub lineage: Option<u64>,
}

/// An import file as the operator placed it: its path under the store,
/// size and modification time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportSource {
    pub path: String,
    pub bytes: u64,
    pub modified_ms: u64,
}

impl ImportSource {
    /// The file at `path` under `root` as it is now (`None` if absent).
    pub fn stat(root: &Path, path: &str) -> Option<Self> {
        let metadata = std::fs::metadata(root.join(path)).ok()?;
        if !metadata.is_file() {
            return None;
        }
        let modified_ms = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_millis() as u64);
        Some(Self {
            path: path.to_owned(),
            bytes: metadata.len(),
            modified_ms,
        })
    }

    /// Whether this records the file `now` describes at `path`: the same
    /// size and time, or the file is gone (it was moved into the store).
    fn matches(&self, path: &str, now: Option<&ImportSource>) -> bool {
        self.path == path
            && now.is_none_or(|now| self.bytes == now.bytes && self.modified_ms == now.modified_ms)
    }
}

/// A registered import: the file it came from and the entry it became.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ImportedFile {
    pub source: ImportSource,
    pub seq: u64,
    pub sha256: String,
}

/// A forced restore the node applied (it reported the forced load).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppliedForcedRestore {
    pub node: String,
    pub seq: u64,
    pub applied_at_ms: u64,
    /// An import's SHA-256: the directive's key, so a re-deploy with the
    /// variable still set neither imports nor applies it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The import file it came from (an import given without a SHA-256 is
    /// recognised by it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub import: Option<ImportSource>,
}

impl BackupCatalog {
    pub fn new(network_id: &str) -> Self {
        Self {
            version: CATALOG_VERSION,
            network_id: network_id.to_owned(),
            next_seq: 1,
            entries: Vec::new(),
            replaced_at_ms: 0,
            replaced_at_seq: 0,
            reset: ResetStatus::None,
            hold_from_seq: None,
            forced_restores: Vec::new(),
            imports: Vec::new(),
            extra: BTreeMap::new(),
        }
    }

    /// The SHA-256 the import at `path` was registered with, if this file
    /// (`now`, `None` when it is gone) was registered before and its entry
    /// is intact.
    pub fn imported_sha256(&self, path: &str, now: Option<&ImportSource>) -> Option<&str> {
        self.imports
            .iter()
            .filter(|imported| imported.source.matches(path, now))
            .filter(|imported| {
                self.entry(imported.seq)
                    .is_some_and(|entry| !entry.invalid && entry.sha256 == imported.sha256)
            })
            .max_by_key(|imported| imported.seq)
            .map(|imported| imported.sha256.as_str())
    }

    /// Whether the forced restore of `node` from this import file (`path`
    /// as it is `now`) was already applied, when no SHA-256 identifies it.
    pub fn forced_import_file_applied(
        &self,
        node: &str,
        path: &str,
        now: Option<&ImportSource>,
    ) -> Option<&AppliedForcedRestore> {
        self.forced_restores.iter().find(|applied| {
            applied.node == node
                && applied
                    .import
                    .as_ref()
                    .is_some_and(|source| source.matches(path, now))
        })
    }

    /// Whether the forced restore of `node` from `seq` was already applied.
    pub fn forced_restore_applied(&self, node: &str, seq: u64) -> Option<&AppliedForcedRestore> {
        self.forced_restores
            .iter()
            .find(|applied| applied.node == node && applied.seq == seq)
    }

    /// Whether the forced restore of `node` from the import with this
    /// SHA-256 was already applied.
    pub fn forced_import_applied(&self, node: &str, sha256: &str) -> Option<&AppliedForcedRestore> {
        self.forced_restores
            .iter()
            .find(|applied| applied.node == node && applied.sha256.as_deref() == Some(sha256))
    }

    /// The newest intact entry with this SHA-256.
    pub fn newest_with_sha256(&self, sha256: &str) -> Option<&BackupEntry> {
        self.entries
            .iter()
            .filter(|entry| !entry.invalid && entry.sha256 == sha256)
            .max_by_key(|entry| entry.seq)
    }

    /// Execution layers the catalog's entries name (at least one).
    pub fn layer_count(&self) -> u32 {
        self.entries
            .iter()
            .flat_map(|entry| entry.layers.iter().copied())
            .max()
            .map_or(1, |layer| layer + 1)
    }

    /// Entries that can be restored: intact, newer than the last operator
    /// replacement of the network and, while a Reset is in force (or
    /// recorded and not known to be issued), of state that Reset built.
    ///
    /// An incremental backup also needs its base: listed, intact and full.
    fn valid(&self) -> impl Iterator<Item = &BackupEntry> {
        let basis = self.reset_basis();
        self.entries.iter().filter(move |entry| {
            !entry.invalid
                && entry.written_at_ms > self.replaced_at_ms
                && basis
                    .is_none_or(|basis| Self::lineage_under(entry, basis) == ResetLineage::Built)
                && self.composes(entry)
        })
    }

    /// Whether `entry` is a full backup, or a delta whose base is listed,
    /// intact and full (so the two compose its snapshot).
    pub fn composes(&self, entry: &BackupEntry) -> bool {
        entry.delta.as_ref().is_none_or(|delta| {
            self.entries.iter().any(|base| {
                base.seq == delta.base_seq
                    && base.file == delta.base_file
                    && base.delta.is_none()
                    && !base.invalid
            })
        })
    }

    /// The full backup a new backup of `layers` from `source_node` is
    /// written as a delta against at `now_ms` under `policy`, or `None` to
    /// write a full one (a new base): the newest valid full backup of the
    /// same line (layer group and node), unless it is older than
    /// [`DeltaPolicy::rebase_after`] or the line's latest delta outgrew
    /// [`DeltaPolicy::max_ratio`] of its snapshot. An operator replacement
    /// or a Reset in force leaves no valid base, so the next backup is
    /// full: a delta never spans one.
    pub fn delta_base_for(
        &self,
        layers: &[u32],
        source_node: &str,
        now_ms: u64,
        policy: &DeltaPolicy,
    ) -> Option<DeltaOf> {
        let mut group = layers.to_vec();
        group.sort_unstable();
        let same_line = |entry: &&BackupEntry| {
            let mut layers = entry.layers.clone();
            layers.sort_unstable();
            layers == group && entry.source_node == source_node
        };
        let latest = self
            .valid()
            .filter(same_line)
            .max_by_key(|entry| entry.seq)?;
        let base = self
            .valid()
            .filter(same_line)
            .filter(|entry| entry.delta.is_none() && !self.is_import(entry.seq))
            .max_by_key(|entry| entry.seq)?;
        if let Some(delta) = &latest.delta {
            let outgrown = delta.file_bytes as f64 > policy.max_ratio * latest.bytes as f64;
            if delta.base_seq != base.seq || outgrown {
                return None;
            }
        }
        let age_ms = now_ms.saturating_sub(base.written_at_ms);
        if age_ms >= policy.rebase_after.as_millis() as u64
            || base.bytes == 0
            || base.sha256.is_empty()
        {
            return None;
        }
        Some(DeltaOf {
            base_seq: base.seq,
            base_file: base.file.clone(),
            base_bytes: base.bytes,
            base_sha256: base.sha256.clone(),
            file_bytes: 0,
        })
    }

    /// The Reset backups are told by: the one in force, or one recorded
    /// and not known to be issued (its stamp and catalog position).
    fn reset_basis(&self) -> Option<(u64, u64)> {
        match &self.reset {
            ResetStatus::Issued { stamp, catalog_seq } => Some((*stamp, *catalog_seq)),
            ResetStatus::Recorded(marker) => Some((marker.reset_issued_at_ms, marker.catalog_seq)),
            _ => None,
        }
    }

    fn lineage_under(entry: &BackupEntry, (stamp, catalog_seq): (u64, u64)) -> ResetLineage {
        match entry.reset_lineage_ms {
            Some(lineage) if lineage >= stamp => ResetLineage::Built,
            Some(_) => ResetLineage::Predates,
            None if entry.seq < catalog_seq => ResetLineage::Predates,
            None => ResetLineage::Uncertain,
        }
    }

    /// Backups whose lineage tells which Resets the network's state went
    /// through, with their lineage: every one but an import (which may
    /// carry another network's lineage). Rounds 4 to 6: the evidence that
    /// settles a recorded Reset and that re-checks a withdrawal.
    ///
    /// Round 6: a backup whose file is damaged (invalid) still counts. Its
    /// lineage was recorded from the node's runner when it was exported, so
    /// it still proves the node ran that Reset's state. Neither does a
    /// written-at time before the last replacement exclude one: a lineage
    /// at or above a Reset recorded since the replacement can come only from
    /// state after it, and comparing the clocks of two orchestrators could
    /// drop real evidence.
    pub fn lineage_evidence(&self) -> impl Iterator<Item = (u64, &BackupEntry)> {
        self.entries
            .iter()
            .filter(|entry| !self.is_import(entry.seq))
            .filter_map(|entry| entry.reset_lineage_ms.map(|lineage| (lineage, entry)))
    }

    /// [`Self::lineage_evidence`] of the network's state since its last
    /// replacement (round 6): backups at or after [`Self::replaced_at_seq`].
    /// The withdrawal re-check uses it, so a backup of the state the
    /// replacement discarded, which may record a Reset the store never knew
    /// (a marker removed by hand, Resets while owner backups were off, one
    /// an older orchestrator issued after a rollback), never has that Reset
    /// issued over the replacement, whatever the clocks say.
    pub fn lineage_evidence_since_replacement(&self) -> impl Iterator<Item = (u64, &BackupEntry)> {
        self.lineage_evidence()
            .filter(|(_, entry)| entry.seq >= self.replaced_at_seq)
    }

    /// Whether backup `seq` is an import (an operator's file, not a backup
    /// of the network's own state).
    pub fn is_import(&self, seq: u64) -> bool {
        self.imports.iter().any(|imported| imported.seq == seq)
    }

    /// Whether `entry` is a backup of the network's own state that records
    /// a Reset (round 6, N1): not an import, and a lineage above zero.
    pub fn records_own_lineage(&self, entry: &BackupEntry) -> bool {
        !self.is_import(entry.seq) && entry.reset_lineage_ms.is_some_and(|lineage| lineage > 0)
    }

    /// How `entry` stands to the Reset in force (`None`: none in force).
    pub fn lineage_of(&self, entry: &BackupEntry) -> Option<ResetLineage> {
        let stamp = self.reset_in_force()?;
        self.reset_basis()
            .filter(|(basis, _)| *basis == stamp)
            .map(|basis| Self::lineage_under(entry, basis))
    }

    /// Intact entries since the last replacement whose state is not known
    /// to descend from the Reset in force or recorded, nor to predate it
    /// ([`ResetLineage::Uncertain`]): never pruned, and no load of their
    /// layers restores or rebuilds anything while they are.
    pub fn uncertain_entries(&self) -> impl Iterator<Item = &BackupEntry> {
        let basis = self.reset_basis();
        self.entries.iter().filter(move |entry| {
            !entry.invalid
                && entry.written_at_ms > self.replaced_at_ms
                && basis.is_some_and(|basis| {
                    Self::lineage_under(entry, basis) == ResetLineage::Uncertain
                })
        })
    }

    /// The network's last Reset, while it is in force: issued, and not
    /// lifted by a later replacement (a New, a configuration update or an
    /// import). While it is in force, a backup is a restore point only when
    /// its state descends from it (`BackupEntry::reset_lineage_ms`): an
    /// export the owner took before it applied the Reset is written after
    /// the Reset was issued, so its time cannot tell. Every load issued
    /// meanwhile carries it (`NetworkCommand::reset_issued_at_ms`).
    pub fn reset_in_force(&self) -> Option<u64> {
        match &self.reset {
            ResetStatus::Issued { stamp, .. } => Some(*stamp),
            _ => None,
        }
    }

    /// Why no load of the network may restore or rebuild anything now: its
    /// Reset is not known (its marker cannot be read, or it was recorded
    /// and is not known to be issued). Fail closed: such a load is held and
    /// retried, never sent stamped with a guess.
    pub fn reset_hold(&self) -> Option<String> {
        match &self.reset {
            ResetStatus::Unknown(error) => Some(format!(
                "its Reset marker cannot be read ({error}). It is read again every minute. To release the hold without a restart: repair {RESET_FILE} in its owner-backup directory, or remove it if the network was not Reset since its last replacement. A forced restore of a chosen backup ({FORCE_RESTORE_ENV}) still loads"
            )),
            ResetStatus::Recorded(marker) => Some(format!(
                "its Reset at {} ms was recorded by an orchestrator that stopped before it said whether it issued it. It is issued once a node or backup shows its state, and withdrawn (nothing rebuilt) once every node it is placed on has reported since this orchestrator started and either every node running the network shows state from before it or {} s have passed since placement ran with neither. To settle it now without a restart: set \"state\" in {RESET_FILE} to \"issued\" or \"lifted\" (read every minute). A forced restore of a chosen backup ({FORCE_RESTORE_ENV}) still loads",
                marker.reset_issued_at_ms,
                reset_settle_grace().as_secs()
            )),
            _ => None,
        }
    }

    /// The first sequence of the backups taken during the hold
    /// ([`Self::reset_hold`]), from the next one on when it begins; `None`
    /// (and forgotten) when nothing holds.
    pub fn hold_era_from(&mut self) -> Option<u64> {
        if self.reset_hold().is_none() {
            self.hold_from_seq = None;
            return None;
        }
        Some(*self.hold_from_seq.get_or_insert(self.next_seq))
    }

    /// The least stamp a new Reset of the network may carry: above its last
    /// Reset (lifted or not), its last replacement and every lineage its
    /// backups record, whatever the issuing orchestrator's clock says (one
    /// that took over may run behind), so that it is in force and its state
    /// is told from the earlier ones'. The caller adds the lineages the
    /// nodes report.
    pub fn next_reset_floor(&self) -> u64 {
        let lineage = self
            .entries
            .iter()
            .filter_map(|entry| entry.reset_lineage_ms)
            .max()
            .unwrap_or(0);
        self.reset
            .stamp()
            .unwrap_or(0)
            .max(self.replaced_at_ms)
            .max(lineage)
            .saturating_add(1)
    }

    /// What a load of `layers` from `source` (planned for `reason`) to
    /// `target` carries for the network's Reset. Fail closed: when the
    /// Reset, or the state the load would leave the node running, is not
    /// known, nothing is sent ([`ResetLoad::Hold`]); a load is rebuilt as
    /// the Reset did only when the Reset is issued and the state positively
    /// predates it.
    pub fn reset_load(
        &self,
        reason: LoadReason,
        source: &PlannedSource,
        layers: &[u32],
        target: ResetTarget,
    ) -> ResetLoad {
        // An operator's forced restore is the state they chose: kept and
        // taken as the network's line, never rebuilt. With a Reset in force
        // it is that Reset's state; with none, or while the Reset is not
        // known (round 2, N1: the way out of a hold), it records no Reset
        // (zero), and once a Reset issued before it is found in force the
        // orchestrator stamps it with that one rather than rebuild it
        // (round 4: `DistributedNode::settle_reset_state`).
        if reason == LoadReason::ForcedRestore && self.reset_in_force().is_none() {
            return ResetLoad::Send {
                reset: 0,
                mode: ResetHoldMode::Adopt,
            };
        }
        if let Some(hold) = self.reset_hold() {
            return ResetLoad::Hold(hold);
        }
        let Some(reset) = self.reset_in_force() else {
            return ResetLoad::Send {
                reset: 0,
                mode: match source {
                    PlannedSource::PlacementOnly => ResetHoldMode::ByLineage,
                    // Round 6 (N1): a backup of the network's own state
                    // keeps the lineage it records: one of a Reset this
                    // store withdrew proves it was issued, and the node
                    // that restores it must run it as that Reset's state
                    // once it is issued again, never be rebuilt by it.
                    PlannedSource::Backup(entry) if self.records_own_lineage(entry) => {
                        ResetHoldMode::ByLineage
                    }
                    // The held payload, an operator's replacement or an
                    // import (whose file may record another cluster's
                    // lineage, or one a clock ahead stamped), and a backup
                    // that records none: of no Reset (round 5, limit 4).
                    _ => ResetHoldMode::Predates,
                },
            };
        };
        if !target.capable {
            return ResetLoad::Hold(format!(
                "its Reset at {reset} ms is in force and the node runs a release that does not hold loads to a Reset: upgrade it (placement places the network on other nodes meanwhile)"
            ));
        }
        let uncertain_since = |after: Option<u64>| {
            self.uncertain_entries()
                .filter(|entry| entry.layers.iter().any(|layer| layers.contains(layer)))
                .filter(|entry| after.is_none_or(|seq| entry.seq > seq))
                .map(|entry| entry.seq)
                .max()
        };
        let uncertain = |seq: u64| {
            ResetLoad::Hold(format!(
                "owner backup {seq} of these layers was written since its Reset at {reset} ms without a recorded lineage (an older release wrote or rewrote it, or its node runs state an older release loaded): it is not known to descend from that Reset or to predate it, so neither it nor a rebuild is loaded in its place. To release the hold: force-restore a chosen backup of these layers ({FORCE_RESTORE_ENV}), or set \"state\" in {RESET_FILE} to \"lifted\""
            ))
        };
        let send = |mode| ResetLoad::Send { reset, mode };
        if reason == LoadReason::ForcedRestore {
            return send(ResetHoldMode::Adopt);
        }
        match source {
            PlannedSource::PlacementOnly => match target.lineage {
                Some(_) => send(ResetHoldMode::ByLineage),
                None => ResetLoad::Hold(format!(
                    "its Reset at {reset} ms is in force and the node reports no Reset lineage for the state it runs"
                )),
            },
            PlannedSource::Backup(entry) => {
                match self.lineage_of(entry).unwrap_or(ResetLineage::Uncertain) {
                    ResetLineage::Uncertain => uncertain(entry.seq),
                    lineage => match uncertain_since(Some(entry.seq)) {
                        Some(seq) => uncertain(seq),
                        None if lineage == ResetLineage::Built => send(ResetHoldMode::ByLineage),
                        None => send(ResetHoldMode::Predates),
                    },
                }
            }
            PlannedSource::Held => match uncertain_since(None) {
                Some(seq) => uncertain(seq),
                None => send(ResetHoldMode::Predates),
            },
        }
    }

    /// Whether a load issued at `issued_at_ms` predates the last operator
    /// replacement of the network.
    pub fn superseded(&self, issued_at_ms: u64) -> bool {
        issued_at_ms < self.replaced_at_ms
    }

    pub fn entry(&self, seq: u64) -> Option<&BackupEntry> {
        self.entries.iter().find(|entry| entry.seq == seq)
    }

    /// The restore point of `layer`: the newest valid entry naming it.
    pub fn latest_for_layer(&self, layer: u32) -> Option<&BackupEntry> {
        self.valid()
            .filter(|entry| entry.layers.contains(&layer))
            .max_by_key(|entry| entry.seq)
    }

    /// Whether `entry` is the restore point of `layer`.
    pub fn is_restore_point(&self, entry: &BackupEntry, layer: u32) -> bool {
        self.latest_for_layer(layer)
            .is_some_and(|latest| latest.seq == entry.seq)
    }

    /// The entry that is the restore point of every layer in `layers`
    /// (`None` for an empty set, or when their restore points differ).
    pub fn restore_point_for(&self, layers: &[u32]) -> Option<&BackupEntry> {
        let first = *layers.first()?;
        let entry = self.latest_for_layer(first)?;
        layers
            .iter()
            .all(|layer| self.is_restore_point(entry, *layer))
            .then_some(entry)
    }

    /// For a set of layers whose restore points differ: the entry that is the
    /// restore point of most of them (ties go to the newer entry), and the
    /// layers it holds only as a replica.
    pub fn best_partial_restore_point(&self, layers: &[u32]) -> Option<(&BackupEntry, Vec<u32>)> {
        let mut best: Option<(&BackupEntry, usize)> = None;
        for layer in layers {
            let Some(entry) = self.latest_for_layer(*layer) else {
                continue;
            };
            let covered = layers
                .iter()
                .filter(|other| self.is_restore_point(entry, **other))
                .count();
            if best.is_none_or(|(current, count)| {
                covered > count || (covered == count && entry.seq > current.seq)
            }) {
                best = Some((entry, covered));
            }
        }
        let (entry, _) = best?;
        let replicas = layers
            .iter()
            .copied()
            .filter(|layer| !self.is_restore_point(entry, *layer))
            .collect();
        Some((entry, replicas))
    }

    /// The restore points of `layers`, for a log line: each entry with the
    /// layers it is the restore point of, and whether they are of one
    /// backup round ([`BackupEntry::round`]).
    pub fn describe_restore_points(&self, layers: &[u32]) -> String {
        let mut points = BTreeMap::<u64, (Vec<u32>, Option<u64>)>::new();
        for layer in layers {
            if let Some(point) = self.latest_for_layer(*layer) {
                points
                    .entry(point.seq)
                    .or_insert_with(|| (Vec::new(), point.round))
                    .0
                    .push(*layer);
            }
        }
        let rounds = points
            .values()
            .map(|(_, round)| *round)
            .collect::<BTreeSet<_>>();
        let mut described = points
            .iter()
            .map(|(seq, (layers, _))| format!("{layers:?} backup {seq}"))
            .collect::<Vec<_>>()
            .join(", ");
        match rounds.first() {
            Some(Some(round)) if rounds.len() == 1 => {
                described.push_str(&format!(", one backup round ({round})"));
            }
            _ if points.len() > 1 => described.push_str(", not of one backup round"),
            _ => {}
        }
        described
    }

    /// Active layers per node for a network without issued loads: each layer
    /// on its restore point's source node (an entry's layers stay
    /// together); layers without a restore point go to the node holding most
    /// layers (ties: smallest id). Empty when no layer has a restore point.
    pub fn seed_placement(&self, num_layers: u32) -> BTreeMap<String, Vec<u32>> {
        let mut placement = BTreeMap::<String, Vec<u32>>::new();
        let mut orphans = Vec::new();
        for layer in 0..num_layers.max(1) {
            match self
                .latest_for_layer(layer)
                .filter(|entry| !entry.source_node.is_empty())
            {
                Some(entry) => placement
                    .entry(entry.source_node.clone())
                    .or_default()
                    .push(layer),
                None => orphans.push(layer),
            }
        }
        if let Some(home) = placement
            .iter()
            .max_by(|left, right| left.1.len().cmp(&right.1.len()).then(right.0.cmp(left.0)))
            .map(|(node_id, _)| node_id.clone())
            && let Some(layers) = placement.get_mut(&home)
        {
            layers.extend(orphans);
            layers.sort_unstable();
        }
        placement
    }

    /// The entry to hold as a network's whole-network payload after an
    /// orchestrator restart: the restore point of most layers, newest first.
    pub fn primary(&self, num_layers: u32) -> Option<&BackupEntry> {
        let layers = (0..num_layers.max(1)).collect::<Vec<_>>();
        self.best_partial_restore_point(&layers)
            .map(|(entry, _)| entry)
            .or_else(|| self.valid().max_by_key(|entry| entry.seq))
    }

    /// Age of the oldest restore point over execution layers
    /// `0..num_layers`, and the layers that have none.
    pub fn worst_age_ms(&self, num_layers: u32, now_ms: u64) -> (Option<u64>, Vec<u32>) {
        let mut worst = None::<u64>;
        let mut missing = Vec::new();
        for layer in 0..num_layers.max(1) {
            match self.latest_for_layer(layer) {
                Some(entry) => {
                    let age = now_ms.saturating_sub(entry.written_at_ms.max(entry.confirmed_at_ms));
                    worst = Some(worst.map_or(age, |current| current.max(age)));
                }
                None => missing.push(layer),
            }
        }
        (worst, missing)
    }

    /// Reserve the next sequence number and the file name for a backup of
    /// `layers`.
    pub fn reserve(&mut self, layers: &[u32]) -> (u64, String) {
        let seq = self.next_seq.max(1);
        self.next_seq = seq + 1;
        (seq, backup_file_name(seq, layers))
    }

    /// Record a complete backup.
    pub fn record(&mut self, entry: BackupEntry) {
        self.next_seq = self.next_seq.max(entry.seq + 1);
        self.entries.retain(|existing| existing.seq != entry.seq);
        self.entries.push(entry);
        self.entries.sort_by_key(|entry| entry.seq);
    }

    /// The owner is still at the entry's step: its file is current.
    pub fn confirm(&mut self, seq: u64, now_ms: u64) {
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.seq == seq) {
            entry.confirmed_at_ms = entry.confirmed_at_ms.max(now_ms);
        }
    }

    /// Mark an entry unusable; returns whether it was valid before.
    pub fn invalidate(&mut self, seq: u64) -> bool {
        match self.entries.iter_mut().find(|entry| entry.seq == seq) {
            Some(entry) if !entry.invalid => {
                entry.invalid = true;
                true
            }
            _ => false,
        }
    }

    /// Drop entries that are no longer needed and return them (their files
    /// can be deleted). Kept: every restore point, the newest `generations`
    /// valid entries of each distinct layer group, and `pinned` entries
    /// (files an in-flight load still streams).
    ///
    /// While the network's Reset is not known ([`Self::reset_hold`]) no
    /// entry can be told a restore point or not: every entry from before
    /// the hold is kept, and those taken during it are rotated by line of
    /// state ([`newest_per_line`]), so the store stays bounded however long
    /// the hold lasts (round 2, N2). Entries whose lineage is not known
    /// ([`Self::uncertain_entries`]) are rotated the same way, never by
    /// the restore points.
    pub fn prune(&mut self, generations: usize, pinned: &HashSet<u64>) -> Vec<BackupEntry> {
        let mut keep = pinned.clone();
        if let Some(from) = self.hold_era_from() {
            keep.extend(
                self.entries
                    .iter()
                    .filter(|entry| entry.seq < from)
                    .map(|entry| entry.seq),
            );
            keep.extend(newest_per_line(
                self.entries
                    .iter()
                    .filter(|entry| entry.seq >= from && !entry.invalid),
                generations,
            ));
            self.keep_delta_bases(&mut keep);
            let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
                .into_iter()
                .partition(|entry| keep.contains(&entry.seq));
            self.entries = kept;
            return dropped;
        }
        keep.extend(newest_per_line(self.uncertain_entries(), generations));
        let mut layers = BTreeSet::new();
        for entry in &self.entries {
            layers.extend(entry.layers.iter().copied());
        }
        for layer in layers {
            if let Some(entry) = self.latest_for_layer(layer) {
                keep.insert(entry.seq);
            }
        }
        let mut by_group = BTreeMap::<Vec<u32>, Vec<u64>>::new();
        // Backups from before an operator replacement keep their
        // generations until newer ones replace them (a mistaken replacement
        // can still be undone by hand).
        for entry in self.entries.iter().filter(|entry| !entry.invalid) {
            let mut group = entry.layers.clone();
            group.sort_unstable();
            by_group.entry(group).or_default().push(entry.seq);
        }
        for seqs in by_group.values_mut() {
            seqs.sort_unstable_by(|a, b| b.cmp(a));
            keep.extend(seqs.iter().take(generations.max(1)).copied());
        }
        self.keep_delta_bases(&mut keep);
        let (kept, dropped): (Vec<_>, Vec<_>) = std::mem::take(&mut self.entries)
            .into_iter()
            .partition(|entry| keep.contains(&entry.seq));
        self.entries = kept;
        dropped
    }

    /// Add to `keep` the base of every incremental backup in it: a delta is
    /// never left without its base (the full restore it composes).
    fn keep_delta_bases(&self, keep: &mut HashSet<u64>) {
        let bases = self
            .entries
            .iter()
            .filter(|entry| keep.contains(&entry.seq))
            .filter_map(|entry| entry.delta.as_ref().map(|delta| delta.base_seq))
            .collect::<Vec<_>>();
        keep.extend(bases);
    }
}

/// The newest `generations` (at least one) of `entries` of each line of
/// state: the same layer group from the same node with the same lineage.
/// A node's later backups of a line supersede its earlier ones as a
/// restore point would, while every line keeps its newest, whichever turns
/// out to be the state to restore.
fn newest_per_line<'a>(
    entries: impl Iterator<Item = &'a BackupEntry>,
    generations: usize,
) -> Vec<u64> {
    let mut lines = BTreeMap::<(Vec<u32>, &str, Option<u64>), Vec<u64>>::new();
    for entry in entries {
        let mut group = entry.layers.clone();
        group.sort_unstable();
        lines
            .entry((group, entry.source_node.as_str(), entry.reset_lineage_ms))
            .or_default()
            .push(entry.seq);
    }
    lines
        .into_values()
        .flat_map(|mut seqs| {
            seqs.sort_unstable_by(|a, b| b.cmp(a));
            seqs.truncate(generations.max(1));
            seqs
        })
        .collect()
}

/// `b00000012-l0-1.snapshot.json`: sequence and authoritative layers.
pub fn backup_file_name(seq: u64, layers: &[u32]) -> String {
    let mut sorted = layers.to_vec();
    sorted.sort_unstable();
    let layers = sorted
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join("-");
    format!("b{seq:08}-l{layers}.snapshot.json")
}

/// Whether `name` is a directory name [`safe_name`] gives some network id
/// (it gives itself), and not the archive of retired generations.
pub fn is_network_dir_name(name: &str) -> bool {
    name != RETIRED_ARCHIVE_DIR && safe_name(name) == name
}

/// A network id as a directory name: one path component directly under
/// the store root. Characters other than ASCII letters, digits, `-`, `_` and
/// `.` become `_`; an id that would then name the root itself or its parent
/// (empty, `.` or `..`), or the archive of retired generations
/// ([`RETIRED_ARCHIVE_DIR`], for example `#retired`), is prefixed with `_`.
pub fn safe_name(network_id: &str) -> String {
    let name: String = network_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    match name.as_str() {
        "" | "." | ".." | RETIRED_ARCHIVE_DIR => format!("_{name}"),
        _ => name,
    }
}

/// How [`link_new`] gave a file its new name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewName {
    /// A hard link, then the old name unlinked: never replaces a file.
    Linked,
    /// `renameat2(RENAME_NOREPLACE)`, where the filesystem has no hard
    /// links: never replaces a file.
    RenamedNoReplace,
    /// Neither is supported: a check that `to` is free, then a rename. A
    /// file created between the two would be replaced (logged once per
    /// filesystem as an `[alert]`).
    CheckedRename,
}

/// Give the file `from` the new name `to` without replacing a file already
/// there (`AlreadyExists` when `to` exists). Blocking. Both names must be on
/// one filesystem. Backups never stop for want of a filesystem feature:
///
/// 1. a hard link, then `from` is unlinked;
/// 2. where hard links are refused (`EPERM`, `EXDEV`, `ENOTSUP`),
///    `renameat2(RENAME_NOREPLACE)`;
/// 3. where that flag is unsupported (`EINVAL`, as the NFS client answers,
///    `ENOSYS`, `ENOTSUP`), a check that `to` is free and a rename, with an
///    `[alert]` once per filesystem that the guarantee is weakened. Only
///    `NotFound` means free: any other error of the check (`EIO`,
///    `ESTALE`, `EACCES`) is returned and nothing is renamed.
pub fn link_new(from: &Path, to: &Path) -> std::io::Result<NewName> {
    static WEAKENED: std::sync::OnceLock<std::sync::Mutex<HashSet<u64>>> =
        std::sync::OnceLock::new();
    link_new_with(
        from,
        to,
        NewNamePrimitives {
            link: |from: &Path, to: &Path| std::fs::hard_link(from, to),
            rename_noreplace,
            probe: |to: &Path| std::fs::symlink_metadata(to).map(|_| ()),
            weakened: WEAKENED.get_or_init(Default::default),
        },
    )
}

/// What [`link_new`] does to the filesystem (tests force each fallback).
struct NewNamePrimitives<'a, L, R, P> {
    link: L,
    rename_noreplace: R,
    /// `Ok` when `to` exists.
    probe: P,
    /// The filesystems (devices) already alerted as weakened.
    weakened: &'a std::sync::Mutex<HashSet<u64>>,
}

/// [`link_new`] with its primitives given.
fn link_new_with<L, R, P>(
    from: &Path,
    to: &Path,
    primitives: NewNamePrimitives<'_, L, R, P>,
) -> std::io::Result<NewName>
where
    L: FnOnce(&Path, &Path) -> std::io::Result<()>,
    R: FnOnce(&Path, &Path) -> std::io::Result<()>,
    P: FnOnce(&Path) -> std::io::Result<()>,
{
    let NewNamePrimitives {
        link,
        rename_noreplace,
        probe,
        weakened,
    } = primitives;
    let how = match link(from, to) {
        Ok(()) => {
            if let Err(error) = std::fs::remove_file(from) {
                // The file is in place under `to`; `from` is only a second
                // name.
                nm_err!(
                    "[warn] cannot unlink {} after linking it to {}: {}",
                    from.display(),
                    to.display(),
                    error
                );
            }
            NewName::Linked
        }
        Err(link_error) if hard_links_refused(&link_error) => match rename_noreplace(from, to) {
            Ok(()) => NewName::RenamedNoReplace,
            Err(rename_error) if no_replace_unsupported(&rename_error) => {
                if weakened_on(weakened, to) {
                    nm_err!(
                        "[alert] Owner backups: in {} neither a hard link ({}) nor RENAME_NOREPLACE ({}) places a new file; new files there are placed with a check, then a rename, so the guarantee that no file is ever replaced is weakened (a file created between the two would be replaced)",
                        to.parent().unwrap_or(to).display(),
                        link_error,
                        rename_error
                    );
                }
                // Only a name that does not exist is free: a check that
                // fails any other way (EIO, ESTALE, EACCES) says nothing,
                // and a rename then could replace a file.
                match probe(to) {
                    Ok(()) => {
                        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
                std::fs::rename(from, to)?;
                NewName::CheckedRename
            }
            Err(error) => return Err(error),
        },
        Err(error) => return Err(error),
    };
    if let Some(parent) = to.parent()
        && let Ok(directory) = std::fs::File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(how)
}

/// The filesystem refuses hard links (as opposed to `to` existing or
/// `from` missing). `EPERM` is also what `fs.protected_hardlinks` gives
/// for a file this user does not own, and what an immutable or append-only
/// file gives: not a filesystem without links, but falling through is
/// still safe, since neither later step ever replaces a file (the logged
/// errno tells them apart).
fn hard_links_refused(error: &std::io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::EPERM | libc::EXDEV | libc::EOPNOTSUPP)
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        matches!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied
                | std::io::ErrorKind::Unsupported
                | std::io::ErrorKind::CrossesDevices
        )
    }
}

/// `RENAME_NOREPLACE` is not supported here (the NFS client answers
/// `EINVAL`): never a hard failure, the next step is taken.
fn no_replace_unsupported(error: &std::io::Error) -> bool {
    #[cfg(target_os = "linux")]
    {
        matches!(
            error.raw_os_error(),
            Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
        ) || error.kind() == std::io::ErrorKind::Unsupported
    }
    #[cfg(not(target_os = "linux"))]
    {
        error.kind() == std::io::ErrorKind::Unsupported
    }
}

/// Rename `from` to `to` unless `to` exists (`renameat2`, Linux 3.15+).
#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let from = std::ffi::CString::new(from.as_os_str().as_bytes())?;
    let to = std::ffi::CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both paths are NUL-terminated and outlive the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(_from: &Path, _to: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Whether the weakened guarantee is news for the filesystem of `to` (its
/// first check-then-rename there), as recorded in `seen`.
fn weakened_on(seen: &std::sync::Mutex<HashSet<u64>>, to: &Path) -> bool {
    #[cfg(unix)]
    let device = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(to.parent().unwrap_or(to)).map_or(0, |metadata| metadata.dev())
    };
    #[cfg(not(unix))]
    let device = 0;
    seen.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(device)
}

pub fn network_dir(root: &Path, network_id: &str) -> PathBuf {
    root.join(safe_name(network_id))
}

pub fn entry_path(root: &Path, network_id: &str, entry: &BackupEntry) -> PathBuf {
    network_dir(root, network_id).join(&entry.file)
}

/// Write `bytes` to `path` through a temporary file in the same directory,
/// flushed and renamed into place, then flush the directory.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = parent.join(format!(
        ".{name}.partial-{}-{}",
        std::process::id(),
        fastrand::u32(..)
    ));
    let result = (|| {
        let mut file = std::fs::File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)?;
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

/// A network's catalog file.
pub fn catalog_path(root: &Path, network_id: &str) -> PathBuf {
    network_dir(root, network_id).join(CATALOG_FILE)
}

/// Why a network's catalog, which exists, could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogUnavailable {
    /// It could not be read: an I/O error, the backup root on an
    /// unavailable or hung mount. Reading it again may work.
    Unreadable(String),
    /// It was read but does not decode, or belongs to another network: it
    /// is used once it changes.
    Undecodable(String),
}

impl std::fmt::Display for CatalogUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(reason) | Self::Undecodable(reason) => f.write_str(reason),
        }
    }
}

/// Read a network's catalog (`Ok(None)` when it has none yet).
pub fn load_catalog(root: &Path, network_id: &str) -> Result<Option<BackupCatalog>, String> {
    read_catalog(root, network_id).map_err(|error| error.to_string())
}

/// [`load_catalog`], saying whether a failure was a read or a decode. The
/// catalog carries the network's last Reset ([`RESET_FILE`]): a network
/// Reset before it had any backup has a catalog with no entries, and a
/// marker that cannot be read gives [`ResetStatus::Unknown`] (its loads
/// hold), never a guess. A catalog that cannot be read is an error, never
/// an empty catalog. A retired network's directory (it holds
/// [`RETIRED_FILE`], even unreadable) has no Reset: its marker is not read,
/// as [`load_catalogs`] skips the directory. Transient read errors are
/// retried ([`STORE_READ_ATTEMPTS`]).
pub fn read_catalog(
    root: &Path,
    network_id: &str,
) -> Result<Option<BackupCatalog>, CatalogUnavailable> {
    let catalog = read_catalog_file(root, network_id)?;
    if std::fs::symlink_metadata(tombstone_path(root, network_id)).is_ok() {
        return Ok(catalog);
    }
    let reset = match read_reset_marker(&network_dir(root, network_id), Some(network_id)) {
        Ok(None) => return Ok(catalog),
        Ok(Some(marker)) => Ok(marker),
        Err(error) => Err(error.to_string()),
    };
    let mut catalog = catalog.unwrap_or_else(|| BackupCatalog::new(network_id));
    catalog.reset = match reset {
        Ok(marker) => ResetStatus::of_marker(Some(marker), catalog.replaced_at_ms),
        Err(error) => ResetStatus::Unknown(error),
    };
    catalog.hold_era_from();
    Ok(Some(catalog))
}

/// Whether a store root entry is a directory: its type from the listing,
/// a link followed. Gone meanwhile (`NotFound`) is not one; any other error
/// is returned (the caller holds, round 4).
fn store_entry_is_dir(entry: &std::fs::DirEntry) -> std::io::Result<bool> {
    #[cfg(test)]
    if read_faults::take(&entry.path()) {
        return Err(std::io::Error::other(format!(
            "injected EIO reading the type of {}",
            entry.path().display()
        )));
    }
    let file_type = match entry.file_type() {
        Ok(file_type) => file_type,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !file_type.is_symlink() {
        return Ok(file_type.is_dir());
    }
    match std::fs::metadata(entry.path()) {
        Ok(metadata) => Ok(metadata.is_dir()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

/// [`read_catalog`] of the network whose directory under `root` is
/// `directory` (its catalog, or its Reset marker, names it): for a
/// directory [`load_catalogs_holding`] held. `Ok(None)`: neither is there
/// any more.
pub fn read_catalog_dir(
    root: &Path,
    directory: &str,
) -> Result<Option<BackupCatalog>, CatalogUnavailable> {
    let path = root.join(directory);
    let catalog = path.join(CATALOG_FILE);
    let network_id = match read_store_file(&catalog) {
        Ok(bytes) => {
            serde_json::from_slice::<BackupCatalog>(&bytes)
                .map_err(|error| {
                    CatalogUnavailable::Undecodable(format!(
                        "cannot parse {}: {error}",
                        catalog.display()
                    ))
                })?
                .network_id
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match read_reset_marker(&path, None)? {
                Some(marker) => marker.network_id,
                None => return Ok(None),
            }
        }
        // Round 4: held because its type could not be told, and it turns
        // out to be no directory: no network's.
        Err(error) if error.kind() == std::io::ErrorKind::NotADirectory => return Ok(None),
        Err(error) => {
            return Err(CatalogUnavailable::Unreadable(format!(
                "cannot read {}: {error}",
                catalog.display()
            )));
        }
    };
    if safe_name(&network_id) != directory {
        return Err(CatalogUnavailable::Undecodable(format!(
            "{} names network {network_id:?}, whose directory is not {directory}",
            path.display()
        )));
    }
    read_catalog(root, &network_id)
}

/// A store file's bytes, a transient error retried: up to
/// [`STORE_READ_ATTEMPTS`] reads, a short pause apart (blocking). Not found
/// is returned at once.
fn read_store_file(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut attempt = 1;
    loop {
        match read_store_file_once(path) {
            Err(error)
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) && attempt < STORE_READ_ATTEMPTS =>
            {
                std::thread::sleep(STORE_READ_RETRY * attempt);
                attempt += 1;
            }
            read => return read,
        }
    }
}

fn read_store_file_once(path: &Path) -> std::io::Result<Vec<u8>> {
    #[cfg(test)]
    if let Some(delay) = read_faults::take_delay(path) {
        std::thread::sleep(delay);
    }
    #[cfg(test)]
    if read_faults::take(path) {
        return Err(std::io::Error::other(format!(
            "injected EIO reading {}",
            path.display()
        )));
    }
    std::fs::read(path)
}

/// Tests: read errors injected per file ([`read_store_file`]).
#[cfg(test)]
pub(crate) mod read_faults {
    use std::path::{Path, PathBuf};

    static FAULTS: std::sync::Mutex<Vec<(PathBuf, u32)>> = std::sync::Mutex::new(Vec::new());

    /// The next `count` reads of `path` fail (`u32::MAX`: every read).
    pub(crate) fn inject(path: &Path, count: u32) {
        let mut faults = FAULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        faults.retain(|(faulty, _)| faulty != path);
        if count > 0 {
            faults.push((path.to_owned(), count));
        }
    }

    /// Reads of `path` that still fail.
    pub(crate) fn pending(path: &Path) -> u32 {
        FAULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|(faulty, _)| faulty == path)
            .map_or(0, |(_, count)| *count)
    }

    static DELAYS: std::sync::Mutex<Vec<(PathBuf, std::time::Duration)>> =
        std::sync::Mutex::new(Vec::new());

    /// The next read of `path` takes `delay` first (a hung NFS read).
    pub(crate) fn delay(path: &Path, delay: std::time::Duration) {
        let mut delays = DELAYS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        delays.retain(|(slow, _)| slow != path);
        delays.push((path.to_owned(), delay));
    }

    pub(super) fn take_delay(path: &Path) -> Option<std::time::Duration> {
        let mut delays = DELAYS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = delays.iter().position(|(slow, _)| slow == path)?;
        Some(delays.remove(index).1)
    }

    pub(super) fn take(path: &Path) -> bool {
        let mut faults = FAULTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(index) = faults.iter().position(|(faulty, _)| faulty == path) else {
            return false;
        };
        if faults[index].1 != u32::MAX {
            faults[index].1 -= 1;
            if faults[index].1 == 0 {
                faults.remove(index);
            }
        }
        true
    }
}

/// The catalog file alone, without the network's [`RESET_FILE`].
fn read_catalog_file(
    root: &Path,
    network_id: &str,
) -> Result<Option<BackupCatalog>, CatalogUnavailable> {
    let path = catalog_path(root, network_id);
    let bytes = match read_store_file(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CatalogUnavailable::Unreadable(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let catalog: BackupCatalog = serde_json::from_slice(&bytes).map_err(|error| {
        CatalogUnavailable::Undecodable(format!("cannot parse {}: {error}", path.display()))
    })?;
    if catalog.network_id != network_id {
        return Err(CatalogUnavailable::Undecodable(format!(
            "{} belongs to network {}, not {network_id}",
            path.display(),
            catalog.network_id
        )));
    }
    Ok(Some(catalog))
}

pub fn save_catalog(root: &Path, catalog: &BackupCatalog) -> Result<(), String> {
    let path = network_dir(root, &catalog.network_id).join(CATALOG_FILE);
    let bytes = serde_json::to_vec_pretty(catalog).map_err(|error| error.to_string())?;
    atomic_write(&path, &bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Every catalog under `root` (unreadable ones are reported, not fatal):
/// [`load_catalogs_holding`] without the directories it holds.
#[cfg(test)]
pub fn load_catalogs(root: &Path) -> (Vec<BackupCatalog>, Vec<String>) {
    let loaded = load_catalogs_holding(root);
    (loaded.catalogs, loaded.errors)
}

/// What [`load_catalogs_holding`] read.
#[derive(Debug, Default)]
pub struct LoadedCatalogs {
    pub catalogs: Vec<BackupCatalog>,
    pub errors: Vec<String>,
    /// Network directories (by name, [`safe_name`]) whose catalog cannot
    /// be used now, and why: one that cannot be read, or one with a Reset
    /// marker that does not decode. Never an empty catalog in its place (a
    /// backup would write it over the real one): no catalog is registered,
    /// the network's loads hold, and it is read again later.
    pub held: BTreeMap<String, String>,
    /// Round 5: the store's directory could not be listed in full, and why.
    pub listing_error: Option<String>,
}

/// Every catalog under `root`, each with its network's last Reset
/// ([`RESET_FILE`]; a network Reset before it had any backup has a catalog
/// with no entries). A Reset marker that cannot be read gives
/// [`ResetStatus::Unknown`]: its network's loads hold and nothing of it is
/// pruned until it is read again. A catalog that cannot be read (after
/// [`STORE_READ_ATTEMPTS`] tries) is skipped, as before Resets were
/// recorded, and its directory held ([`LoadedCatalogs::held`]); so is one
/// that does not decode (round 5: with or without a Reset marker), and a
/// listing that fails is reported incomplete
/// ([`LoadedCatalogs::listing_error`]). A retired network's directory (it
/// holds [`RETIRED_FILE`]) and the archive of retired generations
/// ([`RETIRED_ARCHIVE_DIR`]) are skipped, Reset marker included: a retired
/// network is never restored (see [`load_tombstones`]).
pub fn load_catalogs_holding(root: &Path) -> LoadedCatalogs {
    let mut loaded = LoadedCatalogs::default();
    // Round 5: a listing that fails, at the start or part way (the listing
    // stops at its first error), is incomplete: the networks it may have
    // missed hold ([`OwnerBackupStore::listing_error`]), never load with no
    // catalog. A store not created yet has no networks.
    let mut incomplete = |error: std::io::Error| {
        let error = format!(
            "cannot list the owner backup store {} in full: {error}",
            root.display()
        );
        loaded.errors.push(error.clone());
        loaded.listing_error = Some(error);
    };
    let directories = match std::fs::read_dir(root) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return loaded,
        Err(error) => {
            incomplete(error);
            return loaded;
        }
    };
    let mut listed = Vec::new();
    for directory in directories {
        #[cfg(test)]
        let directory = if read_faults::take(root) {
            Err(std::io::Error::other("injected EIO listing the store"))
        } else {
            directory
        };
        match directory {
            Ok(directory) => listed.push(directory),
            Err(error) => {
                incomplete(error);
                break;
            }
        }
    }
    for directory in listed {
        // `symlink_metadata`: a dangling or unreadable tombstone still
        // retires its directory (fail closed).
        if directory.file_name() == RETIRED_ARCHIVE_DIR
            || std::fs::symlink_metadata(directory.path().join(RETIRED_FILE)).is_ok()
        {
            continue;
        }
        let name = directory.file_name().to_string_lossy().into_owned();
        // Only a network's directory: a stray file or a directory no
        // network id names (`lost+found`) is no catalog, and an error
        // reading inside it holds nothing.
        if !is_network_dir_name(&name) {
            continue;
        }
        // Round 4: fail closed. What a network's entry is comes from the
        // directory listing (a link is followed); when that cannot be told
        // (EIO), it may be a network's directory: held, never skipped, so
        // no load of that network goes ahead with no catalog and no Reset.
        match store_entry_is_dir(&directory) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error) => {
                let error = format!(
                    "cannot tell what {} is ({error}); no catalog is registered in its place and the network's loads hold until it is read",
                    directory.path().display()
                );
                loaded.held.insert(name, error.clone());
                loaded.errors.push(error);
                continue;
            }
        }
        let path = directory.path().join(CATALOG_FILE);
        let marker = directory.path().join(RESET_FILE);
        let has_marker = std::fs::symlink_metadata(&marker).is_ok();
        let catalog = match read_store_file(&path) {
            Ok(bytes) => match serde_json::from_slice::<BackupCatalog>(&bytes) {
                Ok(catalog) => Some(catalog),
                // Round 5: held with or without a Reset marker. Skipped, the
                // network would load with no catalog and no Reset, and its
                // next backup would write a fresh catalog over this one.
                Err(error) => {
                    let error = format!(
                        "cannot parse {}: {error}; no catalog is registered in its place and the network's loads hold until it reads",
                        path.display()
                    );
                    loaded.held.insert(name, error.clone());
                    loaded.errors.push(error);
                    continue;
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                let error = format!(
                    "cannot read {}: {error}; no catalog is registered in its place and the network's loads hold until it is read",
                    path.display()
                );
                loaded.held.insert(name, error.clone());
                loaded.errors.push(error);
                continue;
            }
        };
        if !has_marker {
            loaded.catalogs.extend(catalog);
            continue;
        }
        let expected = catalog.as_ref().map(|catalog| catalog.network_id.clone());
        let (network_id, reset) = match read_reset_marker(&directory.path(), expected.as_deref()) {
            Ok(Some(marker)) => (marker.network_id.clone(), Ok(marker)),
            Ok(None) => {
                loaded.catalogs.extend(catalog);
                continue;
            }
            Err(error) => {
                loaded.errors.push(format!(
                    "{error}: its network's Reset is not known; its loads hold (nothing is restored or rebuilt) and none of its backups is pruned until the marker is read"
                ));
                // No catalog names it: the directory does (as a retired
                // network's tombstone is read).
                (expected.unwrap_or(name), Err(error.to_string()))
            }
        };
        let mut catalog = catalog.unwrap_or_else(|| BackupCatalog::new(&network_id));
        catalog.reset = match reset {
            Ok(marker) => ResetStatus::of_marker(Some(marker), catalog.replaced_at_ms),
            Err(error) => ResetStatus::Unknown(error),
        };
        catalog.hold_era_from();
        loaded.catalogs.push(catalog);
    }
    loaded
        .catalogs
        .sort_by(|a, b| a.network_id.cmp(&b.network_id));
    loaded
}

/// A retired network's tombstone, inside its backup directory. Its
/// directory is kept as it was (catalog and backup files included): nothing
/// is ever deleted, and the network is never restored or registered again
/// until a new release of the same id moves the directory aside
/// ([`archive_retired_generation`]).
pub const RETIRED_FILE: &str = "retired.json";
/// A retired network's catalog, renamed from [`CATALOG_FILE`] once it is
/// retired so that a release that predates tombstones (a rollback) does not
/// restore it. Renamed back by hand to undo a retire.
pub const RETIRED_CATALOG_FILE: &str = "catalog.retired.json";
/// Directory under the store root that holds retired generations, each
/// moved aside when a new release of its network id arrived.
pub const RETIRED_ARCHIVE_DIR: &str = "_retired";
/// Current tombstone format.
pub const TOMBSTONE_VERSION: u32 = 1;
/// [`RetiredNetwork::backup_used`]: a backup the retire took (or confirmed
/// current) itself.
pub const RETIRE_BACKUP_FINAL: &str = "final";
/// [`RetiredNetwork::backup_used`]: the newest confirmed backups already in
/// the store.
pub const RETIRE_BACKUP_LATEST: &str = "latest";

/// Which source a network release was built from, as its startup (fleet)
/// spec declares it: the pinned SHA-256 of the source snapshot and of the
/// prepared (staged) copy. Lower-case hex.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prepared_sha256: Option<String>,
}

impl ReleaseIdentity {
    /// The declared digests, if any.
    pub fn hashes(&self) -> impl Iterator<Item = &str> {
        self.source_sha256
            .iter()
            .chain(self.prepared_sha256.iter())
            .map(String::as_str)
    }

    pub fn is_known(&self) -> bool {
        self.hashes().next().is_some()
    }
}

/// A declared SHA-256: 64 hexadecimal digits, returned in lower case.
pub fn normalize_sha256(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(format!(
            "{value:?} is not a SHA-256 (64 hexadecimal digits)"
        ))
    }
}

/// One layer group's restore point when its network was retired.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetiredRestorePoint {
    pub seq: u64,
    pub sha256: String,
    pub layers: Vec<u32>,
    pub file: String,
    pub step: u64,
    pub source_node: String,
}

/// A retired network's tombstone ([`RETIRED_FILE`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RetiredNetwork {
    pub version: u32,
    pub network_id: String,
    pub retired_at_ms: u64,
    pub reason: String,
    /// [`RETIRE_BACKUP_FINAL`] or [`RETIRE_BACKUP_LATEST`].
    pub backup_used: String,
    /// The newest of its restore points.
    pub last_backup_seq: u64,
    pub last_backup_sha256: String,
    /// The restore point of every layer when it was retired.
    #[serde(default)]
    pub restore_points: Vec<RetiredRestorePoint>,
    /// The retired generation's source identity, when the spec it was
    /// registered from declared one (`null`: unknown, for example a
    /// network registered from a worker's report).
    #[serde(default)]
    pub source_sha256: Option<String>,
    #[serde(default)]
    pub prepared_sha256: Option<String>,
    /// Nodes sent the unload when it was retired.
    #[serde(default)]
    pub holders: Vec<String>,
    /// The tombstone could not be read: the network stays retired, its
    /// identity unknown.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
    /// The directory (under the store root) the tombstone is in.
    #[serde(skip)]
    pub directory: String,
}

/// Whether a spec for a retired network id is a new release of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReleaseDecision {
    /// Its declared source differs from the retired generation's: the old
    /// directory is moved aside and the network starts fresh.
    NewRelease,
    /// The same generation, or one that cannot be told from it: it stays
    /// retired (the reason says which).
    StaysRetired(String),
}

impl RetiredNetwork {
    /// Every digest that identifies the retired generation: its declared
    /// source and prepared copy, and its backups.
    fn digests(&self) -> BTreeSet<&str> {
        self.source_sha256
            .iter()
            .chain(self.prepared_sha256.iter())
            .map(String::as_str)
            .chain(std::iter::once(self.last_backup_sha256.as_str()))
            .chain(
                self.restore_points
                    .iter()
                    .map(|point| point.sha256.as_str()),
            )
            .filter(|digest| !digest.is_empty())
            .collect()
    }

    /// A spec declaring `declared` for this network id: a new release only
    /// when its deciding digest is none of the retired generation's
    /// ([`Self::digests`]). The prepared (staged) copy is what is loaded, so
    /// when the spec declares `prepared_sha256` that alone decides: the same
    /// source prepared anew (a fixed import) is a new release. Otherwise its
    /// `source_sha256` decides. A spec that declares neither cannot be told
    /// from the retired generation, so it stays retired; so does a network
    /// whose tombstone is unreadable (its generation is unknown).
    pub fn release_decision(&self, declared: &ReleaseIdentity) -> ReleaseDecision {
        if self.unreadable {
            // Fail closed: its generation cannot be compared with any spec.
            return ReleaseDecision::StaysRetired(format!(
                "its tombstone is unreadable ({}); repair it, or move its directory aside by hand, before a new release",
                self.reason
            ));
        }
        if !declared.is_known() {
            return ReleaseDecision::StaysRetired(
                "its spec declares no source_sha256 or prepared_sha256, so it cannot be told from the retired generation".to_owned(),
            );
        }
        let (kind, digest) = match (&declared.prepared_sha256, &declared.source_sha256) {
            (Some(prepared), _) => ("prepared_sha256", prepared.as_str()),
            (None, Some(source)) => ("source_sha256", source.as_str()),
            (None, None) => unreachable!("a known identity declares a digest"),
        };
        if self.digests().contains(digest) {
            return ReleaseDecision::StaysRetired(format!(
                "its spec's {kind} {digest} is the retired generation's"
            ));
        }
        ReleaseDecision::NewRelease
    }
}

/// A network's tombstone file.
pub fn tombstone_path(root: &Path, network_id: &str) -> PathBuf {
    network_dir(root, network_id).join(RETIRED_FILE)
}

/// Write a tombstone into its network's directory (blocking, atomic).
pub fn write_tombstone(root: &Path, tombstone: &RetiredNetwork) -> Result<PathBuf, String> {
    let path = tombstone_path(root, &tombstone.network_id);
    let bytes = serde_json::to_vec_pretty(tombstone).map_err(|error| error.to_string())?;
    atomic_write(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(path)
}

/// Rename a retired network's catalog to [`RETIRED_CATALOG_FILE`]
/// (blocking), so a release that predates tombstones does not restore it.
/// A rename that never replaces a file; nothing is deleted. Returns whether
/// a catalog was renamed.
pub fn retire_catalog(root: &Path, directory: &str) -> Result<bool, String> {
    let from = root.join(directory).join(CATALOG_FILE);
    let to = root.join(directory).join(RETIRED_CATALOG_FILE);
    match link_new(&from, &to) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "cannot rename {} to {}: {error}",
            from.display(),
            to.display()
        )),
    }
}

/// Every tombstone under `root`, by network id (blocking). A tombstone that
/// cannot be read still retires its directory's network (fail closed): its
/// id is taken from the directory's catalog, else from the directory name.
pub fn load_tombstones(root: &Path) -> (BTreeMap<String, RetiredNetwork>, Vec<String>) {
    let mut retired = BTreeMap::new();
    let mut errors = Vec::new();
    let directories = match std::fs::read_dir(root) {
        Ok(directories) => directories,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (retired, errors);
        }
        Err(error) => {
            errors.push(format!(
                "cannot list {}: {error}; its retired networks are not known, so a worker reporting one would register it again",
                root.display()
            ));
            return (retired, errors);
        }
    };
    for directory in directories.flatten() {
        let name = directory.file_name().to_string_lossy().into_owned();
        if name == RETIRED_ARCHIVE_DIR {
            continue;
        }
        let path = directory.path().join(RETIRED_FILE);
        // Present at all (even a dangling link): the directory is retired.
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                errors.push(format!("cannot read {}: {error}", path.display()));
                Vec::new()
            }
        };
        let mut tombstone = match serde_json::from_slice::<RetiredNetwork>(&bytes) {
            Ok(tombstone) if !tombstone.network_id.is_empty() => tombstone,
            parsed => {
                match parsed {
                    Err(error) if !bytes.is_empty() => {
                        errors.push(format!("cannot parse {}: {error}", path.display()));
                    }
                    Ok(_) => errors.push(format!("{} names no network", path.display())),
                    Err(_) => {}
                }
                let network_id = [CATALOG_FILE, RETIRED_CATALOG_FILE]
                    .into_iter()
                    .find_map(|file| {
                        std::fs::read(directory.path().join(file))
                            .ok()
                            .and_then(|bytes| serde_json::from_slice::<BackupCatalog>(&bytes).ok())
                    })
                    .map_or_else(|| name.clone(), |catalog| catalog.network_id);
                RetiredNetwork {
                    version: TOMBSTONE_VERSION,
                    network_id,
                    retired_at_ms: 0,
                    reason: format!("unreadable tombstone {}", path.display()),
                    backup_used: String::new(),
                    last_backup_seq: 0,
                    last_backup_sha256: String::new(),
                    restore_points: Vec::new(),
                    source_sha256: None,
                    prepared_sha256: None,
                    holders: Vec::new(),
                    unreadable: true,
                    directory: String::new(),
                }
            }
        };
        if safe_name(&tombstone.network_id) != name {
            errors.push(format!(
                "{} names network {}, whose directory is {}; it retires that network",
                path.display(),
                tombstone.network_id,
                safe_name(&tombstone.network_id)
            ));
        }
        tombstone.directory = name;
        retired.insert(tombstone.network_id.clone(), tombstone);
    }
    (retired, errors)
}

/// `20261223T000000Z`: a UTC time as a path component.
pub fn utc_stamp(now_ms: u64) -> String {
    let at = i64::try_from(now_ms / 1000)
        .ok()
        .and_then(|secs| time::OffsetDateTime::from_unix_timestamp(secs).ok())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second()
    )
}

/// Move a retired generation's directory (`directory`, under `root`) aside
/// to `<root>/_retired/<directory>-<UTC time>/` with one rename, before a
/// new release of its network id starts fresh (blocking). Nothing is
/// deleted, and an existing archive is never replaced.
pub fn archive_retired_generation(
    root: &Path,
    directory: &str,
    now_ms: u64,
) -> Result<PathBuf, String> {
    let from = root.join(directory);
    let archive = root.join(RETIRED_ARCHIVE_DIR);
    std::fs::create_dir_all(&archive)
        .map_err(|error| format!("cannot create {}: {error}", archive.display()))?;
    let stamp = utc_stamp(now_ms);
    let mut to = archive.join(format!("{directory}-{stamp}"));
    let mut attempt = 1;
    // rename(2) would replace an empty directory: never reuse a name.
    while std::fs::symlink_metadata(&to).is_ok() {
        to = archive.join(format!("{directory}-{stamp}-{attempt}"));
        attempt += 1;
    }
    std::fs::rename(&from, &to).map_err(|error| {
        format!(
            "cannot move {} to {}: {error}",
            from.display(),
            to.display()
        )
    })?;
    for parent in [&archive, &root.to_path_buf()] {
        if let Ok(directory) = std::fs::File::open(parent) {
            let _ = directory.sync_all();
        }
    }
    Ok(to)
}

/// A network's last operator Reset ([`RESET_FILE`]), written (blocking,
/// atomically) before any node is sent the Reset, as a retired network's
/// tombstone is before it is unloaded, and settled once it is: issued, or
/// withdrawn (the marker it replaced is put back). It is read with the
/// catalog ([`read_catalog`], [`load_catalogs`]), so a restarted
/// orchestrator, or one that takes over, knows that only backups of the
/// state the Reset built are restore points; one recorded and never
/// settled (the orchestrator stopped between) holds the network's loads
/// until the nodes' reports and the backups tell whether it was issued. A
/// release that predates it does not read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetMarker {
    pub version: u32,
    pub network_id: String,
    /// The Reset's `NetworkCommand::control_issued_at_ms`, which the nodes
    /// that apply it record as their state's reset lineage.
    pub reset_issued_at_ms: u64,
    /// The orchestrator that issued it (provenance only).
    #[serde(default)]
    pub issued_by: String,
    /// Recorded (not known to be issued), issued, or lifted by a later
    /// replacement. A version-1 marker has none: it is not known to be
    /// issued.
    #[serde(default)]
    pub state: ResetMarkerState,
    /// The catalog's next sequence when the Reset was issued (recorded):
    /// a backup reserved before it was taken before the Reset, so its state
    /// predates it whatever wrote it.
    #[serde(default)]
    pub catalog_seq: u64,
    /// The catalog's `replaced_at_ms` then: a later replacement, written by
    /// any release (one that predates this marker included), lifts it.
    #[serde(default)]
    pub replaced_at_ms: u64,
    /// The marker this one replaced, while it is only recorded: put back
    /// if it is withdrawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Box<ResetMarker>>,
}

/// Where a recorded Reset stands ([`ResetMarker::state`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResetMarkerState {
    /// Recorded before any node was sent it: not known to be issued.
    #[default]
    Recorded,
    /// Issued to the nodes running the network: in force.
    Issued,
    /// Lifted by a later replacement of the network.
    Lifted,
}

impl ResetMarker {
    /// A Reset recorded at catalog position `catalog_seq` of a catalog last
    /// replaced at `replaced_at_ms`, not issued yet.
    pub fn recorded(
        network_id: &str,
        reset_issued_at_ms: u64,
        issued_by: &str,
        catalog_seq: u64,
        replaced_at_ms: u64,
    ) -> Self {
        Self {
            version: RESET_MARKER_VERSION,
            network_id: network_id.to_owned(),
            reset_issued_at_ms,
            issued_by: issued_by.to_owned(),
            state: ResetMarkerState::Recorded,
            catalog_seq,
            replaced_at_ms,
            previous: None,
        }
    }

    /// This Reset, issued: in force from catalog position `catalog_seq` of
    /// a catalog last replaced at `replaced_at_ms`.
    pub fn issued(&self, catalog_seq: u64, replaced_at_ms: u64) -> Self {
        Self {
            version: RESET_MARKER_VERSION,
            state: ResetMarkerState::Issued,
            catalog_seq,
            replaced_at_ms,
            previous: None,
            ..self.clone()
        }
    }

    /// A Reset stamped `reset_issued_at_ms`, lifted by a replacement at
    /// `replaced_at_ms`.
    pub fn lifted(network_id: &str, reset_issued_at_ms: u64, replaced_at_ms: u64) -> Self {
        Self {
            state: ResetMarkerState::Lifted,
            ..Self::recorded(network_id, reset_issued_at_ms, "", 0, replaced_at_ms)
        }
    }
}

/// A network's Reset marker file.
pub fn reset_marker_path(root: &Path, network_id: &str) -> PathBuf {
    network_dir(root, network_id).join(RESET_FILE)
}

/// Serialises this process's Reset marker writes, so each conditional
/// write reads what it replaces and nothing lands between.
static RESET_MARKER_WRITES: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn reset_marker_writes() -> std::sync::MutexGuard<'static, ()> {
    RESET_MARKER_WRITES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Write a network's Reset marker (blocking, atomic). Returns its path.
#[cfg(test)]
pub fn write_reset_marker(root: &Path, marker: &ResetMarker) -> Result<PathBuf, String> {
    let _writes = reset_marker_writes();
    write_reset_marker_file(root, marker)
}

/// Record a Reset ([`ResetMarker::recorded`]) before any node is sent it
/// (blocking): the marker it replaces is kept in it, to be put back if it
/// is withdrawn. Refused when the marker there cannot be read: what it
/// records is not known, so it could not be put back. Returns the marker
/// written.
pub fn record_reset_marker(root: &Path, marker: &ResetMarker) -> Result<ResetMarker, String> {
    let _writes = reset_marker_writes();
    let previous = read_reset_marker(
        &network_dir(root, &marker.network_id),
        Some(&marker.network_id),
    )
    .map_err(|error| error.to_string())?;
    let mut marker = marker.clone();
    marker.state = ResetMarkerState::Recorded;
    // Round 5: in full. A Reset recorded over one still recorded (its
    // withdrawal not yet written) keeps the marker that one replaced, so
    // withdrawing both puts the last issued one back.
    marker.previous = previous.map(Box::new);
    write_reset_marker_file(root, &marker)?;
    Ok(marker)
}

/// How a recorded Reset is settled ([`settle_reset_marker`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResetSettlement {
    /// It was issued: this marker (state issued) replaces it.
    Issued(ResetMarker),
    /// It was not: the marker it replaced is put back (none: removed).
    Withdrawn,
    /// A Reset the store did not know, found applied (a node or backup
    /// runs its state): this marker (state issued) is written over any
    /// marker of an earlier Reset, never over one of the same or a later
    /// one (round 4).
    Adopted(ResetMarker),
}

/// Settle the Reset recorded with stamp `stamp` (blocking): only while the
/// marker there is still that Reset, recorded; once anything else replaced
/// it (it was settled, lifted, or a later Reset was recorded) nothing is
/// written. Returns whether it was written; an error is retried later.
pub fn settle_reset_marker(
    root: &Path,
    network_id: &str,
    stamp: u64,
    settlement: &ResetSettlement,
) -> Result<bool, String> {
    let _writes = reset_marker_writes();
    let current = read_reset_marker(&network_dir(root, network_id), Some(network_id))
        .map_err(|error| error.to_string())?;
    if let ResetSettlement::Adopted(marker) = settlement {
        if current.is_some_and(|current| current.reset_issued_at_ms >= marker.reset_issued_at_ms) {
            return Ok(false);
        }
        return write_reset_marker_file(root, marker).map(|_| true);
    }
    let Some(current) = current.filter(|current| {
        current.reset_issued_at_ms == stamp && current.state == ResetMarkerState::Recorded
    }) else {
        return Ok(false);
    };
    match settlement {
        ResetSettlement::Issued(marker) | ResetSettlement::Adopted(marker) => {
            write_reset_marker_file(root, marker).map(|_| true)
        }
        ResetSettlement::Withdrawn => match current.previous {
            Some(previous) => write_reset_marker_file(root, &previous).map(|_| true),
            None => {
                let path = reset_marker_path(root, network_id);
                match std::fs::remove_file(&path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        Err(format!("cannot remove {}: {error}", path.display()))
                    }
                    _ => Ok(true),
                }
            }
        },
    }
}

/// Write `marker` (a lifted Reset, [`ResetMarker::lifted`]) unless the
/// marker there records a later Reset, which it must not lift: over one
/// that cannot be read, none, or one of the same or an earlier Reset.
/// Returns whether it was written.
fn lift_reset_marker(root: &Path, marker: &ResetMarker) -> Result<bool, String> {
    let _writes = reset_marker_writes();
    if let Ok(Some(current)) = read_reset_marker(
        &network_dir(root, &marker.network_id),
        Some(&marker.network_id),
    ) && current.reset_issued_at_ms > marker.reset_issued_at_ms
    {
        return Ok(false);
    }
    write_reset_marker_file(root, marker).map(|_| true)
}

fn write_reset_marker_file(root: &Path, marker: &ResetMarker) -> Result<PathBuf, String> {
    let path = reset_marker_path(root, &marker.network_id);
    let bytes = serde_json::to_vec_pretty(marker).map_err(|error| error.to_string())?;
    atomic_write(&path, &bytes)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    Ok(path)
}

/// The Reset marker in a network's directory (`Ok(None)`: never Reset).
/// One that cannot be read (after [`STORE_READ_ATTEMPTS`] tries), does not
/// decode, or names another network than `network_id` (when known) is an
/// error: the network's Reset is not known.
pub fn read_reset_marker(
    directory: &Path,
    network_id: Option<&str>,
) -> Result<Option<ResetMarker>, CatalogUnavailable> {
    let path = directory.join(RESET_FILE);
    let bytes = match read_store_file(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(CatalogUnavailable::Unreadable(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let marker: ResetMarker = serde_json::from_slice(&bytes).map_err(|error| {
        CatalogUnavailable::Undecodable(format!("cannot parse {}: {error}", path.display()))
    })?;
    if marker.network_id.is_empty()
        || network_id.is_some_and(|network_id| marker.network_id != network_id)
    {
        return Err(CatalogUnavailable::Undecodable(format!(
            "{} names network {:?} Reset at {} ms",
            path.display(),
            marker.network_id,
            marker.reset_issued_at_ms
        )));
    }
    Ok(Some(marker))
}

/// The load the orchestrator issued to one worker: what it carries and how
/// the worker's reported fingerprint is recognised. Persisted so a restarted
/// orchestrator does not reload healthy workers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LoadSourceRecord {
    pub hosted: Vec<u32>,
    pub redundant: Vec<u32>,
    pub desired_aarnn_depth: u32,
    pub neuron_model: String,
    pub learning_rule: String,
    /// Fingerprint seed of the payload bytes.
    pub seed: u64,
    /// Fingerprint of the complete load command.
    pub fingerprint: u64,
    /// Backup entry the payload came from; `None` for the held payload. For
    /// a placement-only load, the entry the live state it keeps came from.
    pub backup_seq: Option<u64>,
    pub issued_at_ms: u64,
    /// A placement-only load (empty payload): the load fingerprint of the
    /// live state it changes, which the node reports until it applies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placement_base: Option<u64>,
    /// Active layers whose live state on the node continues their
    /// authoritative line: restored from their restore point (or from the
    /// held payload when they had none), forced by an operator, adopted from
    /// the node the restore point came from, or kept through placement-only
    /// changes. Only these are backed up from the node. `None` for records
    /// written before 12 Dec 2026 (see [`LoadSourceRecord::authoritative_layers`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authoritative: Option<Vec<u32>>,
    /// A placement-only load: earlier fingerprints of the same live state
    /// (earlier bases, and placement-only loads the worker may have applied
    /// meanwhile), newest last. A node reporting one still runs that state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placement_chain: Vec<u64>,
    /// Layers the node gained from a warm copy it held, and when that line
    /// started (the change was issued): another node's backup of such a
    /// layer written before then does not overtake the record.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub promoted_at_ms: BTreeMap<u32, u64>,
    /// The operator's forced restore from this backup issued this load: a
    /// restarted orchestrator confirms it when the node reports the load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_seq: Option<u64>,
    /// Rounds 4 and 5: an operator's forced restore issued the live state
    /// this record describes while no Reset of the network was known in
    /// force (a hold, a withdrawal, or none): the floor of the next Reset
    /// then ([`OwnerBackupStore::forced_reset_bound`]). The state the
    /// operator chose is taken as the state of any Reset below it (one the
    /// hold resolves to, or a withdrawn one issued again) and never rebuilt
    /// by it ([`OwnerBackupStore::adopts`]); a Reset issued after it is
    /// above it ([`OwnerBackupStore::next_reset_floor`]), so it rebuilds
    /// that state like any other, whatever was written before a crash.
    /// Kept through placement-only changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_reset_bound: Option<u64>,
}

/// How many earlier fingerprints a placement-only record remembers.
pub const PLACEMENT_CHAIN_MAX: usize = 8;

impl LoadSourceRecord {
    /// Whether a node reporting `reported` runs the live state this record
    /// describes: its load, or (for a placement-only load) the state that
    /// load changes, before or after an earlier change was applied.
    pub fn runs_live_state(&self, reported: u64) -> bool {
        reported != 0
            && (reported == self.fingerprint
                || self.placement_base == Some(reported)
                || self.placement_chain.contains(&reported))
    }

    pub fn describes(
        &self,
        hosted: &[u32],
        redundant: &[u32],
        desired_aarnn_depth: u32,
        neuron_model: &str,
        learning_rule: &str,
    ) -> bool {
        self.hosted == hosted
            && self.redundant == redundant
            && self.desired_aarnn_depth == desired_aarnn_depth
            && self.neuron_model == neuron_model
            && self.learning_rule == learning_rule
    }
}

pub fn load_load_sources(root: &Path, network_id: &str) -> BTreeMap<String, LoadSourceRecord> {
    let path = network_dir(root, network_id).join(LOAD_SOURCES_FILE);
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_load_sources(
    root: &Path,
    network_id: &str,
    records: &BTreeMap<String, LoadSourceRecord>,
) -> Result<(), String> {
    let path = network_dir(root, network_id).join(LOAD_SOURCES_FILE);
    let bytes = serde_json::to_vec_pretty(records).map_err(|error| error.to_string())?;
    atomic_write(&path, &bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// The operator-configured settings of a network, recorded beside its
/// backups (`desired.json`) when the orchestrator registers it.
///
/// A restarted orchestrator holds an owner backup instead of the configured
/// file, and a backup's `aarnn_layer_depth` is the depth the worker's
/// automatic depth controller was running at (1, or even 0, while it lags),
/// not the configured one. Taking the desired depth from it ratcheted the
/// configured depth down on every restart; this record keeps the configured
/// value instead (see [`resolve_desired_aarnn_depth`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NetworkDesired {
    pub desired_aarnn_depth: u32,
    #[serde(default)]
    pub neuron_model: String,
    #[serde(default)]
    pub learning_rule: String,
    /// Where the depth came from (for the operator).
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub recorded_at_ms: u64,
}

/// Desired settings file inside a network's backup directory.
pub const DESIRED_FILE: &str = "desired.json";

pub fn load_desired(root: &Path, network_id: &str) -> Option<NetworkDesired> {
    let path = network_dir(root, network_id).join(DESIRED_FILE);
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub fn save_desired(root: &Path, network_id: &str, desired: &NetworkDesired) -> Result<(), String> {
    let path = network_dir(root, network_id).join(DESIRED_FILE);
    let bytes = serde_json::to_vec_pretty(desired).map_err(|error| error.to_string())?;
    atomic_write(&path, &bytes).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// Operator pin of every network's desired AARNN depth.
pub const DESIRED_DEPTH_ENV: &str = "NM_ORCHESTRATOR_DESIRED_AARNN_DEPTH";

/// A plan warning starting with this is logged as an `[alert]`.
pub const ALERT_PREFIX: &str = "[alert] ";

/// A plan warning starting with this is logged as `[info]`: what the load
/// does is expected, and loses nothing.
pub const NOTE_PREFIX: &str = "[info] ";

/// `NM_ORCHESTRATOR_DESIRED_AARNN_DEPTH`: `Ok(None)` when unset or empty,
/// an error for anything but a whole number.
pub fn desired_depth_env_pin() -> Result<Option<u32>, String> {
    match std::env::var(DESIRED_DEPTH_ENV) {
        Ok(value) if !value.trim().is_empty() => value
            .trim()
            .parse::<u32>()
            .map(Some)
            .map_err(|_| format!("{DESIRED_DEPTH_ENV}={value:?} is not a whole number")),
        _ => Ok(None),
    }
}

/// The depth a startup network's configured file (`network_path`, else
/// `config_path`) names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfiguredDepth {
    /// A network configuration: the operator's depth.
    Config(u32),
    /// A snapshot (a backup's or an autosave's runtime state): the depth
    /// its depth controller was running at, not the operator's.
    RuntimeState(u32),
}

/// The desired AARNN depth of a startup network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DesiredDepth {
    pub depth: u32,
    pub source: &'static str,
    /// Record it in `desired.json` (only a spec's or a configuration's).
    pub record: bool,
    /// No operator depth is known: a runtime depth is used.
    pub alert: bool,
}

/// Bytes of a snapshot's leading `net` object read at most to find its
/// AARNN depth.
const NET_PREFIX_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// The AARNN depth a snapshot ran at, read from its leading `net` object
/// only (a snapshot writes `net` first): the weights after it are never
/// read. `None` when the file does not start with `net` or its `net` names
/// no depth (a full decode backfills one from its profile).
pub fn snapshot_aarnn_depth(path: &Path) -> Option<u32> {
    use serde::de::{Deserializer as _, MapAccess, Visitor};
    use std::io::Read as _;
    #[derive(Deserialize)]
    struct Net {
        aarnn_layer_depth: Option<u64>,
    }
    struct LeadingNet<'a>(&'a mut Option<u32>);
    impl<'de> Visitor<'de> for LeadingNet<'_> {
        type Value = ();
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a snapshot object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
            if map.next_key::<String>()?.as_deref() == Some("net") {
                let net = map.next_value::<Net>()?;
                *self.0 = net
                    .aarnn_layer_depth
                    .and_then(|depth| u32::try_from(depth).ok());
            }
            // Stop: the rest of the file is never read.
            Err(serde::de::Error::custom("stop after net"))
        }
    }
    // An incremental backup's composed snapshot, read from its start.
    let file = crate::backup_delta::open_snapshot(path).ok()?.reader;
    let reader = std::io::BufReader::with_capacity(64 * 1024, file).take(NET_PREFIX_MAX_BYTES);
    let mut depth = None;
    let mut deserializer = serde_json::Deserializer::from_reader(reader);
    let _ = (&mut deserializer).deserialize_map(LeadingNet(&mut depth));
    depth
}

/// `NM_AARNN_MIN_DEPTH` as the floor of a fallback desired depth (default
/// 1, never below 1).
pub fn minimum_fallback_depth() -> u32 {
    std::env::var("NM_AARNN_MIN_DEPTH")
        .ok()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(1)
        .max(1)
}

/// The configured depth of a startup network (step 3 below): the first of
/// its configured files (`network_path`, then `config_path`) that is a
/// network configuration, else the first snapshot's runtime depth (`None`
/// when none is readable). A spec naming no file has the orchestrator's own
/// configuration (`fallback`: a runtime depth when it came from a snapshot).
pub fn configured_startup_depth(
    paths: &[String],
    depth_of: impl Fn(&str) -> Option<ConfiguredDepth>,
    fallback: ConfiguredDepth,
) -> Option<ConfiguredDepth> {
    if paths.is_empty() {
        return Some(fallback);
    }
    let mut runtime = None;
    for path in paths {
        match depth_of(path) {
            Some(ConfiguredDepth::Config(depth)) => return Some(ConfiguredDepth::Config(depth)),
            Some(state) => {
                runtime.get_or_insert(state);
            }
            None => {}
        }
    }
    runtime
}

/// The desired AARNN depth of a startup network, and where it came from.
///
/// Precedence, first match wins:
/// 1. the network spec's `desired_aarnn_depth` (recorded);
/// 2. `NM_ORCHESTRATOR_DESIRED_AARNN_DEPTH` (every network; never recorded);
/// 3. the configured file, when it is readable and a network configuration
///    (recorded);
/// 4. the depth recorded at an earlier start (`desired.json`), used when the
///    configured file is gone, unreadable or a snapshot;
/// 5. a configured snapshot's runtime depth (`[alert]`, not recorded);
/// 6. the loaded payload's runtime depth (`[alert]`, not recorded).
///
/// `configured` is read only when neither pin is set.
pub fn resolve_desired_aarnn_depth(
    spec: Option<u32>,
    env: Option<u32>,
    configured: impl FnOnce() -> Option<ConfiguredDepth>,
    recorded: Option<u32>,
    loaded: u32,
) -> DesiredDepth {
    let pick = |depth, source, record, alert| DesiredDepth {
        depth,
        source,
        record,
        alert,
    };
    if let Some(depth) = spec {
        return pick(depth, "network spec desired_aarnn_depth", true, false);
    }
    if let Some(depth) = env {
        return pick(depth, DESIRED_DEPTH_ENV, false, false);
    }
    let configured = configured();
    if let Some(ConfiguredDepth::Config(depth)) = configured {
        return pick(depth, "configured file", true, false);
    }
    if let Some(depth) = recorded {
        return pick(
            depth,
            "recorded configured depth (desired.json)",
            false,
            false,
        );
    }
    if let Some(ConfiguredDepth::RuntimeState(depth)) = configured {
        return pick(
            depth,
            "configured snapshot's runtime depth (configured depth unknown)",
            false,
            true,
        );
    }
    pick(
        loaded,
        "loaded payload's runtime depth (configured depth unknown)",
        false,
        true,
    )
}

/// Streaming form of the payload part of the load-command fingerprint
/// (FNV-1a over the length prefix, then the bytes).
#[derive(Clone, Copy, Debug)]
pub struct LoadSeed {
    state: u64,
}

impl LoadSeed {
    pub fn new(len: u64) -> Self {
        let mut seed = Self {
            state: 0xcbf2_9ce4_8422_2325,
        };
        seed.update(&len.to_le_bytes());
        seed
    }

    pub fn update(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.state ^= u64::from(*byte);
            self.state = self.state.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    pub fn finish(self) -> u64 {
        self.state
    }
}

/// Size, SHA-256 and load seed of a snapshot file, read once in bounded
/// chunks: of the snapshot an incremental backup composes with its base
/// ([`crate::backup_delta::open_snapshot`]), of any other file its bytes.
pub fn digest_file(path: &Path) -> Result<(u64, String, u64), String> {
    let opened = crate::backup_delta::open_snapshot(path)
        .map_err(|error| format!("cannot open {}: {error}", path.display()))?;
    let len = opened.len;
    let mut file = opened.reader;
    let mut seed = LoadSeed::new(len);
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut read_total = 0u64;
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        if read == 0 {
            break;
        }
        seed.update(&buffer[..read]);
        hasher.update(&buffer[..read]);
        read_total += read as u64;
    }
    if read_total != len {
        return Err(format!("{} changed while it was read", path.display()));
    }
    Ok((
        len,
        crate::snapshot_transfer::hex_digest(&hasher.finalize()),
        seed.finish(),
    ))
}

/// Check an entry's file against its recorded size and SHA-256.
pub fn verify_entry(root: &Path, network_id: &str, entry: &BackupEntry) -> Result<(), String> {
    let path = entry_path(root, network_id, entry);
    let (len, sha256, _) = digest_file(&path)?;
    if len != entry.bytes || sha256 != entry.sha256 {
        return Err(format!(
            "{} does not match its catalog entry ({len} of {} bytes, SHA-256 {})",
            path.display(),
            entry.bytes,
            if sha256 == entry.sha256 {
                "equal"
            } else {
                "different"
            }
        ));
    }
    Ok(())
}

/// Register an existing snapshot file (for example one fetched with
/// `--fetch-network-snapshot` from an owner) as a backup authoritative for
/// `layers`: the file is copied into the network's directory under its
/// sequence name, digested on the way, and recorded in the catalog.
pub fn register_file(
    root: &Path,
    network_id: &str,
    source: &Path,
    layers: &[u32],
    source_node: &str,
    now_ms: u64,
) -> Result<BackupEntry, String> {
    if layers.is_empty() {
        return Err("a backup must be authoritative for at least one layer".to_owned());
    }
    let mut catalog =
        load_catalog(root, network_id)?.unwrap_or_else(|| BackupCatalog::new(network_id));
    let copy = CopiedSnapshot::copy(root, network_id, source)?;
    let entry = copy.register(root, &mut catalog, layers, source_node, now_ms)?;
    save_catalog(root, &catalog)?;
    Ok(entry)
}

/// Whether two paths are on one filesystem (a rename between them is
/// quick and atomic).
#[cfg(unix)]
fn same_filesystem(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_filesystem(_left: &Path, _right: &Path) -> bool {
    false
}

/// A snapshot digested and ready to be renamed into a network's backup
/// directory, not yet in the catalog: a copy under a temporary name, or the
/// operator's file itself when it is on the store's filesystem (moved only
/// when it is registered, so a failure or a crash leaves it in place).
#[derive(Debug)]
pub struct CopiedSnapshot {
    temp: PathBuf,
    /// `temp` is the operator's file, not a copy.
    in_place: bool,
    step: u64,
    sim_time_ms: f64,
    bytes: u64,
    sha256: String,
    load_seed: u64,
    aarnn_depth: u32,
    load_peaks: SnapshotLoadPeaks,
    reset_lineage_ms: Option<u64>,
}

/// An operator's file is imported only as a full snapshot: an incremental
/// backup is a delta against a base in its own directory, which the import
/// does not bring along.
fn refuse_delta_import(source: &Path) -> Result<(), String> {
    if crate::backup_delta::is_delta_file(source) {
        return Err(format!(
            "{} is an incremental backup (a delta against its base); import the snapshot it composes instead",
            source.display()
        ));
    }
    Ok(())
}

impl CopiedSnapshot {
    fn copy(root: &Path, network_id: &str, source: &Path) -> Result<Self, String> {
        refuse_delta_import(source)?;
        let metadata = crate::runner::decode_snapshot_metadata_from_path(source)
            .map_err(|error| format!("{} is not a network snapshot: {error}", source.display()))?;
        let dir = network_dir(root, network_id);
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create the backup directory: {error}"))?;
        let temp = dir.join(format!(
            "copy-{}-{}.partial",
            std::process::id(),
            fastrand::u64(..)
        ));
        let copy = (|| -> Result<(), String> {
            let mut input = std::fs::File::open(source)
                .map_err(|error| format!("cannot open {}: {error}", source.display()))?;
            let mut output = std::fs::File::create(&temp)
                .map_err(|error| format!("cannot create {}: {error}", temp.display()))?;
            std::io::copy(&mut input, &mut output)
                .map_err(|error| format!("cannot copy {}: {error}", source.display()))?;
            output
                .sync_all()
                .map_err(|error| format!("cannot flush {}: {error}", temp.display()))?;
            Ok(())
        })();
        let digest = copy.and_then(|()| digest_file(&temp));
        let (bytes, sha256, load_seed) = match digest {
            Ok(digest) => digest,
            Err(error) => {
                let _ = std::fs::remove_file(&temp);
                return Err(error);
            }
        };
        Ok(Self {
            temp,
            in_place: false,
            step: metadata.t as u64,
            sim_time_ms: metadata.t_ms,
            bytes,
            sha256,
            load_seed,
            aarnn_depth: metadata.net.aarnn_layer_depth as u32,
            // An operator's file: its network's model is not known here,
            // so a full AARNN load (the default) is charged.
            load_peaks: SnapshotLoadPeaks::of(
                &metadata,
                bytes,
                crate::runner::LegacyBuild::FullAarnn,
            ),
            reset_lineage_ms: metadata.reset_lineage_ms,
        })
    }

    /// Digest `source` where it is when it is on the network directory's
    /// filesystem (the store's `imports/` is): registering renames it into
    /// place. Otherwise, or when another directive claims the same file
    /// (`shared`), copy it into the directory first. A symbolic link is
    /// refused: it is never renamed or followed.
    fn take(root: &Path, network_id: &str, source: &Path, shared: bool) -> Result<Self, String> {
        let link = std::fs::symlink_metadata(source)
            .map_err(|error| format!("cannot read {}: {error}", source.display()))?;
        if link.file_type().is_symlink() {
            return Err(format!(
                "{} is a symbolic link; an import must be a regular file",
                source.display()
            ));
        }
        let dir = network_dir(root, network_id);
        std::fs::create_dir_all(&dir)
            .map_err(|error| format!("cannot create the backup directory: {error}"))?;
        if shared || !same_filesystem(source, &dir) {
            return Self::copy(root, network_id, source);
        }
        refuse_delta_import(source)?;
        let metadata = crate::runner::decode_snapshot_metadata_from_path(source)
            .map_err(|error| format!("{} is not a network snapshot: {error}", source.display()))?;
        let (bytes, sha256, load_seed) = digest_file(source)?;
        Ok(Self {
            temp: source.to_path_buf(),
            in_place: true,
            step: metadata.t as u64,
            sim_time_ms: metadata.t_ms,
            bytes,
            sha256,
            load_seed,
            aarnn_depth: metadata.net.aarnn_layer_depth as u32,
            // An operator's file: its network's model is not known here,
            // so a full AARNN load (the default) is charged.
            load_peaks: SnapshotLoadPeaks::of(
                &metadata,
                bytes,
                crate::runner::LegacyBuild::FullAarnn,
            ),
            reset_lineage_ms: metadata.reset_lineage_ms,
        })
    }

    /// Not registered: a copy is removed, the operator's file stays.
    fn discard(self) {
        if !self.in_place {
            let _ = std::fs::remove_file(&self.temp);
        }
    }

    /// Move the copy to its sequence name and record it in `catalog` as
    /// the backup of `layers` (the caller writes the catalog).
    fn register(
        self,
        root: &Path,
        catalog: &mut BackupCatalog,
        layers: &[u32],
        source_node: &str,
        now_ms: u64,
    ) -> Result<BackupEntry, String> {
        let (seq, file) = catalog.reserve(layers);
        let target = network_dir(root, &catalog.network_id).join(&file);
        // Never over a file already there (a backup file is never replaced).
        if let Err(error) = link_new(&self.temp, &target).map(|_| ()) {
            self.discard();
            return Err(format!("cannot move to {}: {error}", target.display()));
        }
        let mut sorted = layers.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut entry = BackupEntry {
            seq,
            file,
            layers: sorted,
            step: self.step,
            sim_time_ms: self.sim_time_ms,
            written_at_ms: now_ms,
            confirmed_at_ms: 0,
            bytes: self.bytes,
            sha256: self.sha256,
            load_seed: self.load_seed,
            source_node: source_node.to_owned(),
            invalid: false,
            aarnn_depth: Some(self.aarnn_depth),
            load_memory_bytes: None,
            current_load_memory_bytes: None,
            load_memory_model: None,
            point_reconstruction: None,
            reset_lineage_ms: self.reset_lineage_ms,
            delta: None,
            round: None,
            extra: BTreeMap::new(),
        };
        entry.set_load_memory(Some(self.load_peaks));
        catalog.record(entry.clone());
        Ok(entry)
    }
}

/// Settings of the central owner backups, from the environment.
#[derive(Clone, Debug, PartialEq)]
pub struct OwnerBackupConfig {
    /// `NM_OWNER_BACKUP_DIR`: the store. Setting it is the one switch that
    /// turns backups, restores and copy refreshes from backups on.
    pub root: PathBuf,
    /// `NM_OWNER_BACKUP_SECS` (default 900, at least 60): wall time between
    /// two backups of one owner's layers.
    pub interval: std::time::Duration,
    /// `NM_OWNER_BACKUP_STALE_SECS` (default three intervals): age of the
    /// oldest per-layer restore point that raises the stale alert.
    pub stale_after: std::time::Duration,
    /// `NM_OWNER_BACKUP_COPY_REFRESH_SECS` (default 1800, 0 = never): how
    /// long a warm copy keeps its state before the orchestrator reloads it
    /// from a newer owner backup.
    pub copy_refresh: Option<std::time::Duration>,
    /// `NM_OWNER_BACKUP_GENERATIONS` (default 2): backups kept per layer
    /// group besides every restore point and every file a load still uses.
    pub generations: usize,
    /// `NM_OWNER_BACKUP_RESTORE` (default on): load restarted owners, newly
    /// placed layers and a restarted orchestrator from the backups. Off
    /// keeps taking backups but loads from the held payload as before.
    pub restore: bool,
    /// `NM_OWNER_BACKUP_DELTA` (default on): incremental backups. A backup
    /// is written as a delta against its line's newest full backup (its
    /// base) when [`BackupCatalog::delta_base_for`] finds one; `None`
    /// writes every backup full.
    pub delta: Option<DeltaPolicy>,
}

/// When incremental backups start a new base ([`BackupCatalog::delta_base_for`]).
#[derive(Clone, Debug, PartialEq)]
pub struct DeltaPolicy {
    /// `NM_OWNER_BACKUP_DELTA_REBASE_SECS` (default 21600, at least the
    /// backup interval): a base older than this is not used; the next
    /// backup is full. It bounds how much a delta grows, and what a
    /// rollback to a release without deltas restores (the newest base).
    pub rebase_after: std::time::Duration,
    /// `NM_OWNER_BACKUP_DELTA_MAX_RATIO` (default 0.5, 0.01 to 1): a delta
    /// larger than this share of its snapshot makes the next backup full.
    pub max_ratio: f64,
}

pub const DEFAULT_DELTA_REBASE_SECS: u64 = 6 * 3600;
pub const DEFAULT_DELTA_MAX_RATIO: f64 = 0.5;

impl DeltaPolicy {
    /// The defaults for backups every `interval`.
    pub fn with_interval(interval: std::time::Duration) -> Self {
        Self {
            rebase_after: std::time::Duration::from_secs(DEFAULT_DELTA_REBASE_SECS).max(interval),
            max_ratio: DEFAULT_DELTA_MAX_RATIO,
        }
    }

    fn from_env(interval: std::time::Duration) -> Option<Self> {
        let on = std::env::var("NM_OWNER_BACKUP_DELTA").map_or(true, |value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        });
        if !on {
            return None;
        }
        let mut policy = Self::with_interval(interval);
        if let Some(secs) = env_u64("NM_OWNER_BACKUP_DELTA_REBASE_SECS") {
            policy.rebase_after = std::time::Duration::from_secs(secs).max(interval);
        }
        if let Some(ratio) = std::env::var("NM_OWNER_BACKUP_DELTA_MAX_RATIO")
            .ok()
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|ratio| ratio.is_finite())
        {
            policy.max_ratio = ratio.clamp(0.01, 1.0);
        }
        Some(policy)
    }
}

pub const DEFAULT_INTERVAL_SECS: u64 = 900;
pub const MIN_INTERVAL_SECS: u64 = 60;
pub const DEFAULT_COPY_REFRESH_SECS: u64 = 1800;

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

impl OwnerBackupConfig {
    pub fn from_env() -> Option<Self> {
        let root = std::env::var("NM_OWNER_BACKUP_DIR")
            .ok()
            .map(|dir| dir.trim().to_owned())
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)?;
        let interval = env_u64("NM_OWNER_BACKUP_SECS")
            .unwrap_or(DEFAULT_INTERVAL_SECS)
            .max(MIN_INTERVAL_SECS);
        let stale_after = env_u64("NM_OWNER_BACKUP_STALE_SECS")
            .filter(|secs| *secs > 0)
            .unwrap_or(interval * 3)
            .max(interval);
        let copy_refresh =
            env_u64("NM_OWNER_BACKUP_COPY_REFRESH_SECS").unwrap_or(DEFAULT_COPY_REFRESH_SECS);
        let restore = std::env::var("NM_OWNER_BACKUP_RESTORE").map_or(true, |value| {
            !matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
        });
        Some(Self {
            root,
            interval: std::time::Duration::from_secs(interval),
            stale_after: std::time::Duration::from_secs(stale_after),
            copy_refresh: (copy_refresh > 0)
                .then(|| std::time::Duration::from_secs(copy_refresh.max(MIN_INTERVAL_SECS))),
            generations: env_u64("NM_OWNER_BACKUP_GENERATIONS")
                .map_or(DEFAULT_GENERATIONS, |value| value.clamp(1, 64) as usize),
            restore,
            delta: DeltaPolicy::from_env(std::time::Duration::from_secs(interval)),
        })
    }

    /// Defaults for `root` (tests and tools; unused by the binary's own
    /// copy of this module).
    #[allow(dead_code)]
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            root,
            interval: std::time::Duration::from_secs(DEFAULT_INTERVAL_SECS),
            stale_after: std::time::Duration::from_secs(DEFAULT_INTERVAL_SECS * 3),
            copy_refresh: Some(std::time::Duration::from_secs(DEFAULT_COPY_REFRESH_SECS)),
            generations: DEFAULT_GENERATIONS,
            restore: true,
            // Full backups only, as before deltas: a test turns them on.
            delta: None,
        }
    }
}

/// One-shot operator restores (`NM_OWNER_BACKUP_FORCE_RESTORE`, JSON
/// `{"network": {"node": <seq> | <import>}}`): at the node's placement it
/// loads exactly that backup with its planned layers, overriding its live
/// state. The directive stays pending until the node reports that load;
/// then the catalog records it and a later start skips it even if the
/// variable is still set. An import (`{"import": "<path under
/// NM_OWNER_BACKUP_DIR>", "layers": [..], "source_node": "..", "sha256":
/// ".."}`) is registered as a backup at startup first.
pub const FORCE_RESTORE_ENV: &str = "NM_OWNER_BACKUP_FORCE_RESTORE";

/// A preserved snapshot the orchestrator registers at startup.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForceRestoreImport {
    /// Path relative to `NM_OWNER_BACKUP_DIR`.
    pub import: String,
    /// The layers it is the restore point of (the worker runs the
    /// command's layers, whatever the file's own layer range).
    pub layers: Vec<u32>,
    pub source_node: String,
    /// Checked when given; lower-case hex.
    #[serde(default)]
    pub sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ForceRestoreTarget {
    Seq(u64),
    Import(ForceRestoreImport),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForceRestores {
    pub networks: BTreeMap<String, BTreeMap<String, ForceRestoreTarget>>,
    /// Entries that were not understood (logged as `[alert]`s, ignored).
    pub rejected: Vec<String>,
}

impl ForceRestores {
    /// Malformed JSON is an error; a bad entry is rejected and ignored.
    pub fn parse(json: &str) -> Result<Self, String> {
        let raw: BTreeMap<String, BTreeMap<String, serde_json::Value>> = serde_json::from_str(json)
            .map_err(|error| {
                format!(
                    "{FORCE_RESTORE_ENV} is not {{\"network\": {{\"node\": seq or import}}}}: {error}"
                )
            })?;
        let mut parsed = Self::default();
        for (network_id, nodes) in raw {
            let network_id = network_id.trim().to_owned();
            for (node, value) in nodes {
                let node = node.trim().to_owned();
                if network_id.is_empty() || node.is_empty() {
                    parsed.rejected.push(format!(
                        "{FORCE_RESTORE_ENV}: empty network or node id ({network_id:?}, {node:?})"
                    ));
                    continue;
                }
                let target = if let Some(seq) = value.as_u64() {
                    Ok(ForceRestoreTarget::Seq(seq))
                } else {
                    serde_json::from_value::<ForceRestoreImport>(value.clone())
                        .map_err(|error| error.to_string())
                        .and_then(|import| {
                            if import.layers.is_empty() || import.source_node.trim().is_empty() {
                                return Err("an import needs layers and a source_node".to_owned());
                            }
                            let path = Path::new(import.import.trim());
                            if import.import.trim().is_empty()
                                || path.is_absolute()
                                || path
                                    .components()
                                    .any(|part| matches!(part, std::path::Component::ParentDir))
                            {
                                return Err(format!(
                                    "import {:?} is not a path inside NM_OWNER_BACKUP_DIR",
                                    import.import
                                ));
                            }
                            Ok(ForceRestoreTarget::Import(ForceRestoreImport {
                                import: import.import.trim().to_owned(),
                                source_node: import.source_node.trim().to_owned(),
                                sha256: import
                                    .sha256
                                    .map(|sha256| sha256.trim().to_ascii_lowercase())
                                    .filter(|sha256| !sha256.is_empty()),
                                layers: import.layers,
                            }))
                        })
                };
                match target {
                    Ok(target) => {
                        parsed
                            .networks
                            .entry(network_id.clone())
                            .or_default()
                            .insert(node, target);
                    }
                    Err(error) => parsed.rejected.push(format!(
                        "{FORCE_RESTORE_ENV}: network {network_id}, node {node}: {value} is neither a backup seq nor an import ({error})"
                    )),
                }
            }
        }
        Ok(parsed)
    }

    /// `NM_OWNER_BACKUP_FORCE_RESTORE` (empty when unset); rejected entries
    /// are logged.
    pub fn from_env() -> Result<Self, String> {
        let parsed = match std::env::var(FORCE_RESTORE_ENV) {
            Ok(json) if !json.trim().is_empty() => Self::parse(&json)?,
            _ => Self::default(),
        };
        for rejected in &parsed.rejected {
            nm_err!("[alert] {}; ignored", rejected);
        }
        Ok(parsed)
    }
}

/// A forced restore waiting to be applied: the backup, and an import's
/// SHA-256 (its key in `forced_restores`).
#[derive(Clone, Debug, PartialEq)]
pub struct PendingForcedRestore {
    pub seq: u64,
    pub sha256: Option<String>,
    /// The import file, recorded when the restore is applied.
    pub import: Option<ImportSource>,
}

/// One forced-restore target resolved off the cluster lock
/// ([`prepare_force_restores`]).
#[derive(Debug)]
pub enum PreparedTarget {
    Seq(u64),
    /// An import the catalog holds already (by its SHA-256 or its file), or
    /// one an earlier directive of the same start registers.
    Registered {
        import: ForceRestoreImport,
        sha256: String,
        source: Option<ImportSource>,
    },
    /// A new import, moved or copied into the network's directory.
    New {
        import: ForceRestoreImport,
        copy: CopiedSnapshot,
        source: ImportSource,
    },
}

#[derive(Debug, Default)]
pub struct PreparedForceRestores {
    pub networks: BTreeMap<String, BTreeMap<String, PreparedTarget>>,
}

/// Resolve this start's forced restores without the cluster lock (blocking:
/// a new import is moved into the store, or copied when it is on another
/// filesystem, and digested). A directive for a network the orchestrator
/// neither runs nor holds backups of, an import that is missing or does not
/// match its SHA-256, and one already applied are logged and left out.
/// An import is recognised without being read again by its SHA-256, or by
/// its path, size and modification time (or its path, once moved).
pub fn prepare_force_restores(
    root: &Path,
    catalogs: &HashMap<String, BackupCatalog>,
    known: &BTreeSet<String>,
    directives: ForceRestores,
) -> PreparedForceRestores {
    let mut prepared = PreparedForceRestores::default();
    // A file more than one network names is copied for each: a rename
    // could serve only one of them.
    let mut claims = HashMap::<String, BTreeSet<String>>::new();
    for (network_id, nodes) in &directives.networks {
        for target in nodes.values() {
            if let ForceRestoreTarget::Import(import) = target {
                claims
                    .entry(import.import.clone())
                    .or_default()
                    .insert(network_id.clone());
            }
        }
    }
    for (network_id, nodes) in directives.networks {
        let catalog = catalogs.get(&network_id);
        if !known.contains(&network_id) && catalog.is_none() {
            nm_err!(
                "[alert] {}: network {} is neither configured nor in the owner backups; its directives are ignored",
                FORCE_RESTORE_ENV,
                network_id
            );
            continue;
        }
        // Imports this start registers: file -> SHA-256, and the digests.
        let mut batch = HashMap::<String, String>::new();
        for (node, target) in nodes {
            let target = match target {
                ForceRestoreTarget::Seq(seq) => Some(PreparedTarget::Seq(seq)),
                ForceRestoreTarget::Import(import) => {
                    let file = import.import.clone();
                    let shared = claims.get(&file).is_some_and(|networks| networks.len() > 1);
                    match prepare_import(
                        root,
                        &network_id,
                        &node,
                        catalog,
                        import,
                        shared,
                        &mut batch,
                    ) {
                        Ok(target) => target,
                        Err(error) => {
                            nm_err!(
                                "[alert] {}: network {}, node {}: import {} not registered ({}); the directive is ignored",
                                FORCE_RESTORE_ENV,
                                network_id,
                                node,
                                file,
                                error
                            );
                            None
                        }
                    }
                }
            };
            if let Some(target) = target {
                prepared
                    .networks
                    .entry(network_id.clone())
                    .or_default()
                    .insert(node, target);
            }
        }
    }
    prepared
}

fn prepare_import(
    root: &Path,
    network_id: &str,
    node: &str,
    catalog: Option<&BackupCatalog>,
    import: ForceRestoreImport,
    shared: bool,
    batch: &mut HashMap<String, String>,
) -> Result<Option<PreparedTarget>, String> {
    let now = ImportSource::stat(root, &import.import);
    let skipped = |applied: &AppliedForcedRestore| {
        nm_err!(
            "[startup] network {}: forced restore of {} from import {} (backup {}) was applied at {} ms; skipped",
            network_id,
            node,
            import.import,
            applied.seq,
            applied.applied_at_ms
        );
    };
    let known_sha256 = import
        .sha256
        .clone()
        .or_else(|| batch.get(&import.import).cloned())
        .or_else(|| {
            catalog
                .and_then(|catalog| catalog.imported_sha256(&import.import, now.as_ref()))
                .map(str::to_owned)
        });
    if let Some(catalog) = catalog {
        // Known content is matched by its digest (every applied import
        // records one); the file only identifies it when its digest is not
        // known (its entry is gone).
        let applied = match &known_sha256 {
            Some(sha256) => catalog.forced_import_applied(node, sha256),
            None => catalog.forced_import_file_applied(node, &import.import, now.as_ref()),
        };
        if let Some(applied) = applied {
            skipped(applied);
            return Ok(None);
        }
    }
    let registered = |sha256: &str, batch: &HashMap<String, String>| {
        catalog.is_some_and(|catalog| catalog.newest_with_sha256(sha256).is_some())
            || batch.values().any(|known| known == sha256)
    };
    if let Some(sha256) = known_sha256
        && registered(&sha256, batch)
    {
        return Ok(Some(PreparedTarget::Registered {
            import,
            sha256,
            source: now,
        }));
    }
    let Some(source) = now else {
        return Err(format!(
            "{} is missing",
            root.join(&import.import).display()
        ));
    };
    let copy = CopiedSnapshot::take(root, network_id, &root.join(&import.import), shared)?;
    if let Some(expected) = import.sha256.as_deref()
        && copy.sha256 != expected
    {
        let actual = copy.sha256.clone();
        copy.discard();
        return Err(format!(
            "{} has SHA-256 {actual}, not {expected}; it is left where it is",
            root.join(&import.import).display()
        ));
    }
    let sha256 = copy.sha256.clone();
    if let Some(applied) = catalog.and_then(|catalog| catalog.forced_import_applied(node, &sha256))
    {
        copy.discard();
        skipped(applied);
        return Ok(None);
    }
    if registered(&sha256, batch) {
        copy.discard();
        return Ok(Some(PreparedTarget::Registered {
            import,
            sha256,
            source: Some(source),
        }));
    }
    batch.insert(import.import.clone(), sha256);
    Ok(Some(PreparedTarget::New {
        import,
        copy,
        source,
    }))
}

/// A forced load in progress for one node.
#[derive(Clone, Copy, Debug)]
struct ForcedInflight {
    seq: u64,
    fingerprint: u64,
    /// The node unloads the network first (it may run the forced bytes).
    unloading: bool,
    /// The node was seen not running the forced load since it was issued:
    /// only a report after that confirms the restore.
    cleared: bool,
}

/// What a pending forced restore needs from the placement pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForcedStep {
    /// Unload the network from the node first.
    Unload,
    /// Send, or keep queued, the forced load.
    Load,
}

/// One lock per network directory (keyed by its path, so a write and a
/// rename of the same directory always meet), held across its catalog I/O
/// (writes and the retire's rename). The cluster state lock never waits on
/// one: what it reads ([`OwnerBackupStore::unwritten_confirmations`]) is
/// the generations map, whose mutex is never held across I/O.
type CatalogIoLocks = std::sync::Mutex<HashMap<PathBuf, Arc<std::sync::Mutex<()>>>>;

/// The I/O lock of the network directory at `directory`.
fn catalog_io_lock(locks: &CatalogIoLocks, directory: PathBuf) -> Arc<std::sync::Mutex<()>> {
    locks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(directory)
        .or_default()
        .clone()
}

/// A catalog to write, taken from the store under its lock. Writes of one
/// network are serialised and an older catalog never replaces a newer one.
#[derive(Debug)]
pub struct CatalogWrite {
    root: PathBuf,
    generation: u64,
    catalog: BackupCatalog,
    written: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    io: Arc<CatalogIoLocks>,
    /// A replacement lifted the network's Reset: once the catalog recording
    /// the replacement is written, this marker (lifted) replaces the one
    /// there, unless that one records a later Reset ([`lift_reset_marker`]).
    reset_marker: Option<ResetMarker>,
}

impl CatalogWrite {
    /// Write it (blocking), unless a newer one was already written or the
    /// network was retired meanwhile: a retired network's catalog is never
    /// written again (its tombstone, even unreadable, says so). Then the
    /// Reset marker a replacement lifted, if any, says so.
    pub fn write(self) -> Result<(), String> {
        let network_id = &self.catalog.network_id;
        // The directory `save_catalog` writes into.
        let io = catalog_io_lock(&self.io, network_dir(&self.root, network_id));
        let _io = io.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let newer_written = self
            .written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(network_id)
            .is_some_and(|generation| *generation >= self.generation);
        if std::fs::symlink_metadata(tombstone_path(&self.root, network_id)).is_ok() {
            return Ok(());
        }
        if !newer_written {
            save_catalog(&self.root, &self.catalog)?;
            let mut written = self
                .written
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let newest = written.entry(network_id.clone()).or_default();
            *newest = (*newest).max(self.generation);
        }
        // Written, or a newer catalog was (one taken later records the
        // replacement too). Should this marker write fail, the catalog's
        // later replacement still lifts the Reset on any orchestrator that
        // reads them (`ResetMarker::replaced_at_ms`).
        if let Some(marker) = &self.reset_marker {
            lift_reset_marker(&self.root, marker)?;
        }
        Ok(())
    }
}

/// A retired network's catalog rename, taken from the store (see
/// [`OwnerBackupStore::catalog_retire`]).
#[derive(Debug)]
pub struct CatalogRetire {
    root: PathBuf,
    directory: String,
    io: Arc<CatalogIoLocks>,
}

impl CatalogRetire {
    /// Rename it (blocking); returns whether a catalog was renamed.
    pub fn rename(self) -> Result<bool, String> {
        // The directory `retire_catalog` renames in.
        let io = catalog_io_lock(&self.io, self.root.join(&self.directory));
        let _io = io.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        retire_catalog(&self.root, &self.directory)
    }
}

/// The orchestrator's view of the store: every network's catalog and the
/// loads it issued, kept in memory and written back when they change.
#[derive(Debug)]
pub struct OwnerBackupStore {
    pub config: OwnerBackupConfig,
    pub catalogs: HashMap<String, BackupCatalog>,
    pub load_sources: HashMap<String, BTreeMap<String, LoadSourceRecord>>,
    /// Networks whose load-source records changed since they were written.
    pub dirty_load_sources: BTreeSet<String>,
    /// Networks with an active stale alert, and when it was last logged.
    pub stale_alerts: HashMap<String, std::time::Instant>,
    /// When the orchestrator first saw each network (grace before a network
    /// without any backup counts as stale).
    pub first_seen: HashMap<String, std::time::Instant>,
    /// Recorded operator settings per network (`desired.json`), so a network
    /// a worker reports before it is registered never gets depth 0.
    pub desired: HashMap<String, NetworkDesired>,
    /// Runtime AARNN depths read from older backups that do not record
    /// theirs (`None`: unknown), looked up only when needed.
    pub runtime_depths: HashMap<String, Option<u32>>,
    /// Forced restores not yet applied ([`ForceRestores`]): network ->
    /// node -> backup.
    pub force_restores: BTreeMap<String, BTreeMap<String, PendingForcedRestore>>,
    /// Forced loads in progress, not yet confirmed: (network, node).
    forced_inflight: HashMap<(String, String), ForcedInflight>,
    /// Catalogs holding an applied forced restore not known to be written
    /// yet: network -> (the write generation holding it, last attempt).
    confirmations_unwritten: HashMap<String, (u64, std::time::Instant)>,
    /// Forced restores refused for a placement, already alerted.
    forced_refusals: HashSet<(String, String, Vec<u32>)>,
    /// Nodes whose load is unavailable, already alerted.
    pub unavailable_alerts: HashSet<(String, String)>,
    catalog_generation: u64,
    /// Newest catalog generation written per network.
    catalogs_written: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    /// Serialises each network's catalog I/O ([`CatalogIoLocks`]).
    catalog_io: Arc<CatalogIoLocks>,
    load_source_generation: u64,
    /// Newest generation written per network (writes may finish out of
    /// order; an older one never replaces a newer file).
    load_sources_written: Arc<std::sync::Mutex<HashMap<String, u64>>>,
    /// Retired networks, by id ([`RETIRED_FILE`]): never restored, never
    /// registered from a worker's report, and a startup spec registers one
    /// only as a new release ([`RetiredNetwork::release_decision`]).
    pub retired: BTreeMap<String, RetiredNetwork>,
    /// Networks being retired (their tombstone is being written), with the
    /// backup sequences it names: never backed up again, those never
    /// pruned.
    pub retiring: BTreeMap<String, BTreeSet<u64>>,
    /// Network directories (by name, [`safe_name`]) whose catalog could not
    /// be used when read ([`LoadedCatalogs::held`]), and why: no catalog of
    /// theirs is registered, their networks' loads hold, and they are read
    /// again (`DistributedNode::refresh_reset_state`, and before a backup).
    pub reset_held_dirs: BTreeMap<String, String>,
    /// Round 5: the store's directory could not be listed in full when it
    /// was read ([`LoadedCatalogs::listing_error`]): a network without a
    /// catalog here may have one there, so its loads hold
    /// ([`Self::catalog_unread`]) until a listing completes
    /// (`DistributedNode::refresh_reset_state`, every minute).
    pub listing_error: Option<String>,
    /// Round 5: networks read from disk while [`Self::listing_error`]
    /// held, and found to have neither a catalog nor a Reset marker there
    /// ([`Self::install_read_catalog`]).
    pub catalog_absent: HashSet<String>,
    /// Loads held for a Reset not known, and when last alerted:
    /// (network, node) ([`hold_alert_due`]).
    pub reset_hold_alerts: HashMap<(String, String), std::time::Instant>,
    /// Networks whose Reset or catalog holds every load, by network id (a
    /// held directory by its name), and when last alerted.
    pub reset_status_alerts: HashMap<String, std::time::Instant>,
    /// Networks placement cannot place while their Reset is in force or
    /// not known (only nodes of an older release are candidates), and when
    /// last alerted.
    pub reset_placement_alerts: HashMap<String, std::time::Instant>,
    /// When the start's placement had run and this orchestrator found each
    /// network's Reset recorded and not settled ([`ResetStatus::Recorded`]):
    /// it is withdrawn after [`reset_settle_grace`] when nothing shows its
    /// state, and no node it is placed on has stayed silent (round 4).
    pub reset_recorded_since: HashMap<String, std::time::Instant>,
    /// Recorded Resets this orchestrator withdrew, by network: if a node
    /// or backup later shows the state of one, it is issued again from the
    /// catalog position it was recorded at (round 4).
    pub reset_withdrawn: HashMap<String, ResetMarker>,
    /// Networks whose recorded Reset cannot be withdrawn because a node it
    /// is placed on has not reported since the start, and when last
    /// alerted.
    pub reset_silent_alerts: HashMap<String, std::time::Instant>,
    /// (node, network) pairs alerted once: a node of this release runs
    /// state that records no Reset lineage (loaded under an orchestrator
    /// that predates it; the rollout order is the orchestrator first).
    pub reset_lineage_unknown_alerts: HashSet<(String, String)>,
    /// Reset markers to settle, retried until written: network -> (the
    /// recorded Reset's stamp, how).
    pub reset_settlements: BTreeMap<String, (u64, ResetSettlement)>,
    /// Backups whose file was read for a lineage their entry lost (an
    /// older release rewrote the catalog), so it is not read again:
    /// (network, seq).
    pub lineage_reread: HashSet<(String, u64)>,
}

/// What the store keeps of a network beside its catalog
/// ([`OwnerBackupStore::open`] reads it with each catalog): read with a
/// catalog found after the store was opened (round 5).
#[derive(Debug, Default)]
pub struct NetworkFiles {
    pub load_sources: BTreeMap<String, LoadSourceRecord>,
    pub desired: Option<NetworkDesired>,
}

impl NetworkFiles {
    /// Read `network_id`'s files under `root` (blocking).
    pub fn read(root: &Path, network_id: &str) -> Self {
        Self {
            load_sources: load_load_sources(root, network_id),
            desired: load_desired(root, network_id),
        }
    }
}

/// Load-source files to write, taken from the store under its lock.
#[derive(Debug)]
pub struct LoadSourceWrites {
    root: PathBuf,
    generation: u64,
    files: Vec<(String, BTreeMap<String, LoadSourceRecord>)>,
    written: Arc<std::sync::Mutex<HashMap<String, u64>>>,
}

impl LoadSourceWrites {
    /// Write the files (blocking), skipping any a newer write already
    /// replaced.
    pub fn write(self) -> Vec<String> {
        let mut errors = Vec::new();
        let mut written = self
            .written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (network_id, records) in self.files {
            if written
                .get(&network_id)
                .is_some_and(|generation| *generation >= self.generation)
            {
                continue;
            }
            match save_load_sources(&self.root, &network_id, &records) {
                Ok(()) => {
                    written.insert(network_id, self.generation);
                }
                Err(error) => errors.push(error),
            }
        }
        errors
    }
}

impl OwnerBackupStore {
    /// Read every catalog and load-source file under the store (blocking).
    pub fn open(config: OwnerBackupConfig) -> (Self, Vec<String>) {
        let LoadedCatalogs {
            mut catalogs,
            mut errors,
            held: reset_held_dirs,
            listing_error,
        } = load_catalogs_holding(&config.root);
        // Retired networks are never restored: their directories are
        // skipped above, and so is any other catalog naming them.
        let (retired, tombstone_errors) = load_tombstones(&config.root);
        errors.extend(tombstone_errors);
        // A retire that stopped before its catalog rename (or a catalog a
        // rolled-back release wrote beside the tombstone): finish it, so a
        // release that predates tombstones does not restore the network.
        for tombstone in retired.values() {
            if tombstone.directory.is_empty()
                || std::fs::symlink_metadata(
                    config.root.join(&tombstone.directory).join(CATALOG_FILE),
                )
                .is_err()
            {
                continue;
            }
            match retire_catalog(&config.root, &tombstone.directory) {
                Ok(true) => nm_err!(
                    "[startup] Owner backups: retired network {}: its catalog is renamed to {} now",
                    tombstone.network_id,
                    RETIRED_CATALOG_FILE
                ),
                Ok(false) => {}
                Err(error) => errors.push(format!(
                    "retired network {}: {error}; both catalogs are kept",
                    tombstone.network_id
                )),
            }
        }
        catalogs.retain(|catalog| !retired.contains_key(&catalog.network_id));
        let mut load_sources = HashMap::new();
        let mut desired = HashMap::new();
        // No backup file is read here: a runtime depth is looked up only
        // when a network a worker reports needs it.
        for catalog in &catalogs {
            let records = load_load_sources(&config.root, &catalog.network_id);
            if !records.is_empty() {
                load_sources.insert(catalog.network_id.clone(), records);
            }
            if let Some(recorded) = load_desired(&config.root, &catalog.network_id) {
                desired.insert(catalog.network_id.clone(), recorded);
            }
        }
        (
            Self {
                catalogs: catalogs
                    .into_iter()
                    .map(|catalog| (catalog.network_id.clone(), catalog))
                    .collect(),
                load_sources,
                config,
                dirty_load_sources: BTreeSet::new(),
                stale_alerts: HashMap::new(),
                first_seen: HashMap::new(),
                desired,
                runtime_depths: HashMap::new(),
                force_restores: BTreeMap::new(),
                forced_inflight: HashMap::new(),
                confirmations_unwritten: HashMap::new(),
                forced_refusals: HashSet::new(),
                unavailable_alerts: HashSet::new(),
                catalog_generation: 0,
                catalogs_written: Arc::default(),
                catalog_io: Arc::default(),
                load_source_generation: 0,
                load_sources_written: Arc::default(),
                retired,
                retiring: BTreeMap::new(),
                reset_held_dirs,
                listing_error,
                catalog_absent: HashSet::new(),
                reset_hold_alerts: HashMap::new(),
                reset_status_alerts: HashMap::new(),
                reset_placement_alerts: HashMap::new(),
                reset_recorded_since: HashMap::new(),
                reset_withdrawn: HashMap::new(),
                reset_silent_alerts: HashMap::new(),
                reset_lineage_unknown_alerts: HashSet::new(),
                reset_settlements: BTreeMap::new(),
                lineage_reread: HashSet::new(),
            },
            errors,
        )
    }

    /// Whether loads use the backups as their source.
    pub fn restores(&self) -> bool {
        self.config.restore
    }

    /// Whether `network_id` is retired (it has a tombstone).
    pub fn is_retired(&self, network_id: &str) -> bool {
        self.retired.contains_key(network_id)
    }

    /// Whether `network_id` is retired or being retired: it is never
    /// backed up again, and nothing of it is pruned.
    pub fn is_retired_or_retiring(&self, network_id: &str) -> bool {
        self.retired.contains_key(network_id) || self.retiring.contains_key(network_id)
    }

    /// Forget everything the store holds in memory for `network_id` (a
    /// retired network). Nothing on disk is touched: its directory, with its
    /// catalog, load sources and backup files, stays as it is.
    pub fn forget_network(&mut self, network_id: &str) {
        self.catalogs.remove(network_id);
        self.load_sources.remove(network_id);
        self.dirty_load_sources.remove(network_id);
        self.stale_alerts.remove(network_id);
        self.first_seen.remove(network_id);
        self.desired.remove(network_id);
        self.runtime_depths.remove(network_id);
        self.force_restores.remove(network_id);
        self.forced_inflight
            .retain(|(network, _), _| network != network_id);
        self.confirmations_unwritten.remove(network_id);
        self.forced_refusals
            .retain(|(network, _, _)| network != network_id);
        self.unavailable_alerts
            .retain(|(network, _)| network != network_id);
    }

    /// The AARNN depth the newest intact backup of `network_id` ran at: as
    /// its entry records it, else read once from the leading `net` object
    /// of an older entry's file (bounded, no weights). The last resort for
    /// a network a worker reports without a configured depth.
    pub fn fallback_runtime_depth(&mut self, network_id: &str) -> Option<u32> {
        let entry = self
            .catalogs
            .get(network_id)?
            .entries
            .iter()
            .filter(|entry| !entry.invalid)
            .max_by_key(|entry| entry.seq)?;
        if let Some(depth) = entry.aarnn_depth {
            return Some(depth);
        }
        let path = entry_path(&self.config.root, network_id, entry);
        *self
            .runtime_depths
            .entry(network_id.to_owned())
            .or_insert_with(|| snapshot_aarnn_depth(&path))
    }

    /// Catalog writes to try again: an applied forced restore whose catalog
    /// was not written within `retry_after` of its last attempt (a write
    /// failed). Ones written since are forgotten.
    pub fn unwritten_confirmations(
        &mut self,
        retry_after: std::time::Duration,
    ) -> Vec<CatalogWrite> {
        if self.confirmations_unwritten.is_empty() {
            return Vec::new();
        }
        let written = self
            .catalogs_written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        self.confirmations_unwritten
            .retain(|network_id, (generation, _)| {
                written
                    .get(network_id)
                    .is_none_or(|written| written < generation)
            });
        let now = std::time::Instant::now();
        let due = self
            .confirmations_unwritten
            .iter()
            .filter(|(_, (_, tried))| now.duration_since(*tried) >= retry_after)
            .map(|(network_id, _)| network_id.clone())
            .collect::<Vec<_>>();
        due.into_iter()
            .filter_map(|network_id| {
                nm_err!(
                    "[alert] network {}: the catalog recording its applied forced restore is not written yet; writing it again",
                    network_id
                );
                let write = self.catalog_write(&network_id)?;
                self.confirmations_unwritten
                    .insert(network_id, (write.generation, now));
                Some(write)
            })
            .collect()
    }

    /// Whether an applied forced restore of `network_id` is not yet known
    /// to be written to its catalog.
    #[cfg(test)]
    pub fn confirmation_unwritten(&self, network_id: &str) -> bool {
        self.confirmations_unwritten.contains_key(network_id)
    }

    /// Catalog of `network_id` used for loads (`None` when restore is off).
    pub fn restore_catalog(&self, network_id: &str) -> Option<&BackupCatalog> {
        self.restores()
            .then(|| self.catalogs.get(network_id))
            .flatten()
    }

    pub fn record(&self, network_id: &str, node_id: &str) -> Option<&LoadSourceRecord> {
        self.load_sources.get(network_id)?.get(node_id)
    }

    pub fn set_record(&mut self, network_id: &str, node_id: &str, record: LoadSourceRecord) {
        let records = self.load_sources.entry(network_id.to_owned()).or_default();
        if records.get(node_id) != Some(&record) {
            records.insert(node_id.to_owned(), record);
            self.dirty_load_sources.insert(network_id.to_owned());
        }
    }

    /// Forget the issued load of one node, so the next plan restores it
    /// from the best remaining source.
    pub fn forget_record(&mut self, network_id: &str, node_id: &str) {
        if let Some(records) = self.load_sources.get_mut(network_id)
            && records.remove(node_id).is_some()
        {
            self.dirty_load_sources.insert(network_id.to_owned());
        }
    }

    /// Forget the issued loads of nodes no longer placed for `network_id`.
    pub fn retain_records(&mut self, network_id: &str, placed: &HashSet<&str>) {
        if let Some(records) = self.load_sources.get_mut(network_id) {
            let before = records.len();
            records.retain(|node_id, _| placed.contains(node_id.as_str()));
            if records.len() != before {
                self.dirty_load_sources.insert(network_id.to_owned());
            }
        }
    }

    /// Backup sequences that loads still reference, or a forced restore
    /// still has to load: never pruned.
    pub fn referenced_seqs(&self, network_id: &str) -> HashSet<u64> {
        self.load_sources
            .get(network_id)
            .into_iter()
            .flat_map(|records| records.values())
            .filter_map(|record| record.backup_seq)
            .chain(
                self.force_restores
                    .get(network_id)
                    .into_iter()
                    .flat_map(|nodes| nodes.values().map(|pending| pending.seq)),
            )
            // A tombstone's restore points, from the moment it is written.
            .chain(self.retiring.get(network_id).into_iter().flatten().copied())
            .chain(
                self.retired
                    .get(network_id)
                    .into_iter()
                    .flat_map(|tombstone| tombstone.restore_points.iter().map(|point| point.seq)),
            )
            .collect()
    }

    /// The rename of a retired network's catalog in `directory` (see
    /// [`retire_catalog`]), serialised with every [`CatalogWrite`] of that
    /// network: a write either lands before it (and is renamed with it) or
    /// after it, when it finds the tombstone and is skipped.
    pub fn catalog_retire(&self, directory: &str) -> CatalogRetire {
        CatalogRetire {
            root: self.config.root.clone(),
            directory: directory.to_owned(),
            io: Arc::clone(&self.catalog_io),
        }
    }

    /// The catalog of `network_id` to write (see [`CatalogWrite`]).
    pub fn catalog_write(&mut self, network_id: &str) -> Option<CatalogWrite> {
        let catalog = self.catalogs.get(network_id)?.clone();
        self.catalog_generation += 1;
        Some(CatalogWrite {
            root: self.config.root.clone(),
            generation: self.catalog_generation,
            catalog,
            written: Arc::clone(&self.catalogs_written),
            io: Arc::clone(&self.catalog_io),
            reset_marker: None,
        })
    }

    /// Accept the forced restores of this start in one step (blocking: the
    /// imports are moved or copied and digested). Tests only: the
    /// orchestrator uses [`prepare_force_restores`] off the cluster lock and
    /// [`Self::install_force_restores`] under it.
    #[cfg(test)]
    pub fn set_force_restores(
        &mut self,
        directives: ForceRestores,
        known: &BTreeSet<String>,
        now_ms: u64,
    ) {
        let prepared = prepare_force_restores(&self.config.root, &self.catalogs, known, directives);
        for write in self.install_force_restores(prepared, now_ms) {
            if let Err(error) = write.write() {
                nm_err!("[alert] Owner backups: {}", error);
            }
        }
    }

    /// Install prepared forced restores (quick: an import is renamed to its
    /// sequence name within its directory). A seq the catalog does not hold
    /// is logged as an `[alert]` and ignored; one already applied is
    /// skipped. Returns the catalogs to write.
    pub fn install_force_restores(
        &mut self,
        prepared: PreparedForceRestores,
        now_ms: u64,
    ) -> Vec<CatalogWrite> {
        let mut pending = BTreeMap::new();
        let mut changed = BTreeSet::new();
        for (network_id, nodes) in prepared.networks {
            // Round 5: never a fresh catalog (an import's) over one not read.
            if let Some(why) = self.catalog_unread(&network_id) {
                nm_err!(
                    "[alert] {}: network {}: its directives are ignored: {}",
                    FORCE_RESTORE_ENV,
                    network_id,
                    why
                );
                for target in nodes.into_values() {
                    if let PreparedTarget::New { copy, .. } = target {
                        copy.discard();
                    }
                }
                continue;
            }
            for (node, target) in nodes {
                let resolved = match target {
                    PreparedTarget::Seq(seq) => {
                        let catalog = self.catalogs.get(&network_id);
                        if let Some(applied) =
                            catalog.and_then(|catalog| catalog.forced_restore_applied(&node, seq))
                        {
                            nm_err!(
                                "[startup] network {}: forced restore of {} from backup {} was applied at {} ms; skipped",
                                network_id,
                                node,
                                seq,
                                applied.applied_at_ms
                            );
                            continue;
                        }
                        if catalog
                            .and_then(|catalog| catalog.entry(seq))
                            .is_none_or(|entry| entry.invalid)
                        {
                            nm_err!(
                                "[alert] {}: network {} has no valid backup {}; the directive for {} is ignored",
                                FORCE_RESTORE_ENV,
                                network_id,
                                seq,
                                node
                            );
                            continue;
                        }
                        PendingForcedRestore {
                            seq,
                            sha256: None,
                            import: None,
                        }
                    }
                    PreparedTarget::Registered {
                        import,
                        sha256,
                        source,
                    } => {
                        let Some(catalog) = self.catalogs.get_mut(&network_id) else {
                            continue;
                        };
                        let Some(seq) = catalog.newest_with_sha256(&sha256).map(|entry| entry.seq)
                        else {
                            nm_err!(
                                "[alert] {}: network {}, node {}: import {} (SHA-256 {}) is no longer in the catalog; the directive is ignored",
                                FORCE_RESTORE_ENV,
                                network_id,
                                node,
                                import.import,
                                sha256
                            );
                            continue;
                        };
                        // A file moved into the store keeps the identity
                        // it was registered with.
                        let source = source.or_else(|| {
                            catalog
                                .imports
                                .iter()
                                .filter(|imported| {
                                    imported.sha256 == sha256
                                        && imported.source.path == import.import
                                })
                                .max_by_key(|imported| imported.seq)
                                .map(|imported| imported.source.clone())
                        });
                        if let Some(source) = &source
                            && !catalog.imports.iter().any(|imported| {
                                imported.source == *source && imported.sha256 == sha256
                            })
                        {
                            catalog.imports.push(ImportedFile {
                                source: source.clone(),
                                seq,
                                sha256: sha256.clone(),
                            });
                            changed.insert(network_id.clone());
                        }
                        nm_err!(
                            "[startup] network {}: import {} is already backup {} (SHA-256 {}); not registered again",
                            network_id,
                            import.import,
                            seq,
                            sha256
                        );
                        PendingForcedRestore {
                            seq,
                            sha256: Some(sha256),
                            import: source,
                        }
                    }
                    PreparedTarget::New {
                        import,
                        copy,
                        source,
                    } => {
                        let root = self.config.root.clone();
                        let moved = copy.in_place;
                        let catalog = self
                            .catalogs
                            .entry(network_id.clone())
                            .or_insert_with(|| BackupCatalog::new(&network_id));
                        let entry = match copy.register(
                            &root,
                            catalog,
                            &import.layers,
                            &import.source_node,
                            now_ms,
                        ) {
                            Ok(entry) => entry,
                            Err(error) => {
                                nm_err!(
                                    "[alert] {}: network {}, node {}: import {} not registered ({}); the directive is ignored",
                                    FORCE_RESTORE_ENV,
                                    network_id,
                                    node,
                                    import.import,
                                    error
                                );
                                continue;
                            }
                        };
                        catalog.imports.push(ImportedFile {
                            source: source.clone(),
                            seq: entry.seq,
                            sha256: entry.sha256.clone(),
                        });
                        changed.insert(network_id.clone());
                        nm_err!(
                            "[startup] network {}: imported {} as backup {} (layers {:?} from {}, step {}, SHA-256 {}); {}",
                            network_id,
                            import.import,
                            entry.seq,
                            entry.layers,
                            entry.source_node,
                            entry.step,
                            entry.sha256,
                            if moved {
                                "the file was moved into the store"
                            } else {
                                "the file was copied and can be removed"
                            }
                        );
                        PendingForcedRestore {
                            seq: entry.seq,
                            sha256: Some(entry.sha256),
                            import: Some(source),
                        }
                    }
                };
                nm_err!(
                    "[startup] network {}: {} will be restored from backup {} at its placement (pending until it reports that load)",
                    network_id,
                    node,
                    resolved.seq
                );
                pending
                    .entry(network_id.clone())
                    .or_insert_with(BTreeMap::new)
                    .insert(node, resolved);
            }
        }
        self.force_restores = pending;
        changed
            .into_iter()
            .filter_map(|network_id| self.catalog_write(&network_id))
            .collect()
    }

    /// The backup `node_id` must load now under a pending forced restore,
    /// or `None`: no directive, or (alerted once per placement) the backup
    /// does not hold every planned active layer, in which case the node is
    /// handled normally and the directive stays pending.
    pub fn forced_restore_for(
        &mut self,
        network_id: &str,
        node_id: &str,
        active: &[u32],
    ) -> Option<BackupEntry> {
        let pending = self.force_restores.get(network_id)?.get(node_id)?.clone();
        let entry = self
            .catalogs
            .get(network_id)
            .and_then(|catalog| catalog.entry(pending.seq))
            .filter(|entry| !entry.invalid)
            .cloned();
        let Some(entry) = entry else {
            nm_err!(
                "[alert] network {}: forced restore of {} dropped: backup {} is gone or invalid",
                network_id,
                node_id,
                pending.seq
            );
            if let Some(nodes) = self.force_restores.get_mut(network_id) {
                nodes.remove(node_id);
            }
            return None;
        };
        if active.is_empty() || !active.iter().all(|layer| entry.layers.contains(layer)) {
            if self.forced_refusals.insert((
                network_id.to_owned(),
                node_id.to_owned(),
                active.to_vec(),
            )) {
                nm_err!(
                    "[alert] network {}: forced restore of {} not applied: backup {} holds layers {:?}, its planned active layers are {:?}; handled normally, the directive stays pending",
                    network_id,
                    node_id,
                    pending.seq,
                    entry.layers,
                    active
                );
            }
            return None;
        }
        Some(entry)
    }

    /// The next step of a forced restore of `node_id` from backup `seq`,
    /// whose load has `fingerprint`. A worker never re-applies the bytes it
    /// last loaded (any release: identical bytes only change placement), so
    /// when the node may run these bytes already (`same_bytes`, or it
    /// reports the forced load) it unloads the network first and is sent
    /// the forced load once it no longer reports one.
    pub fn forced_step(
        &mut self,
        network_id: &str,
        node_id: &str,
        seq: u64,
        fingerprint: u64,
        reported: Option<u64>,
        same_bytes: bool,
    ) -> ForcedStep {
        let running = reported.filter(|reported| *reported != 0);
        let key = (network_id.to_owned(), node_id.to_owned());
        if let Some(inflight) = self.forced_inflight.get_mut(&key)
            && inflight.seq == seq
        {
            if inflight.unloading {
                if running.is_some() {
                    return ForcedStep::Unload;
                }
                nm_err!(
                    "[info] network {}: {} unloaded it; its forced restore from backup {} is sent",
                    network_id,
                    node_id,
                    seq
                );
                inflight.unloading = false;
                inflight.cleared = true;
                inflight.fingerprint = fingerprint;
                return ForcedStep::Load;
            }
            if inflight.fingerprint != fingerprint {
                inflight.fingerprint = fingerprint;
            }
            if running != Some(fingerprint) {
                inflight.cleared = true;
            }
            return ForcedStep::Load;
        }
        // The node applied this forced load before the orchestrator
        // restarted (its persisted record is that load and it reports it):
        // confirmed, never unloaded and applied again.
        if running == Some(fingerprint)
            && self.record(network_id, node_id).is_some_and(|record| {
                record.forced_seq == Some(seq) && record.fingerprint == fingerprint
            })
        {
            nm_err!(
                "[info] network {}: {} reports the forced load of backup {} its record holds; confirmed without loading again",
                network_id,
                node_id,
                seq
            );
            self.forced_inflight.insert(
                key,
                ForcedInflight {
                    seq,
                    fingerprint,
                    unloading: false,
                    cleared: true,
                },
            );
            return ForcedStep::Load;
        }
        let unload = running.is_some() && (same_bytes || running == Some(fingerprint));
        if unload {
            nm_err!(
                "[info] network {}: {} may run the bytes of backup {} already, which a worker never re-applies: it unloads the network first",
                network_id,
                node_id,
                seq
            );
        }
        self.forced_inflight.insert(
            key,
            ForcedInflight {
                seq,
                fingerprint,
                unloading: unload,
                cleared: !unload && running != Some(fingerprint),
            },
        );
        if unload {
            ForcedStep::Unload
        } else {
            ForcedStep::Load
        }
    }

    /// `node_id` reports `reported` for `network_id`: if that is its forced
    /// load, sent after the node was seen not running it, the directive is
    /// applied: recorded in the catalog (returned to write) and never
    /// applied again.
    pub fn confirm_forced_restore(
        &mut self,
        network_id: &str,
        node_id: &str,
        reported: u64,
        now_ms: u64,
    ) -> Option<CatalogWrite> {
        let key = (network_id.to_owned(), node_id.to_owned());
        let inflight = *self.forced_inflight.get(&key)?;
        if inflight.unloading || !inflight.cleared || inflight.fingerprint != reported {
            return None;
        }
        self.forced_inflight.remove(&key);
        let pending = self
            .force_restores
            .get_mut(network_id)
            .and_then(|nodes| nodes.remove(node_id))?;
        let catalog = self.catalogs.get_mut(network_id)?;
        catalog.forced_restores.push(AppliedForcedRestore {
            node: node_id.to_owned(),
            seq: inflight.seq,
            applied_at_ms: now_ms,
            sha256: pending.sha256,
            import: pending.import,
        });
        nm_err!(
            "[info] network {}: forced restore of {} from backup {} applied (it reports the load); recorded, never applied again",
            network_id,
            node_id,
            inflight.seq
        );
        let write = self.catalog_write(network_id)?;
        self.confirmations_unwritten.insert(
            network_id.to_owned(),
            (write.generation, std::time::Instant::now()),
        );
        Some(write)
    }

    /// The load-source files to write, cleared from the dirty set. Write
    /// them with [`LoadSourceWrites::write`] (off the cluster lock).
    pub fn take_dirty_load_sources(&mut self) -> Option<LoadSourceWrites> {
        if self.dirty_load_sources.is_empty() {
            return None;
        }
        self.load_source_generation += 1;
        let files = std::mem::take(&mut self.dirty_load_sources)
            .into_iter()
            .map(|network_id| {
                let records = self
                    .load_sources
                    .get(&network_id)
                    .cloned()
                    .unwrap_or_default();
                (network_id, records)
            })
            .collect();
        Some(LoadSourceWrites {
            root: self.config.root.clone(),
            generation: self.load_source_generation,
            files,
            written: Arc::clone(&self.load_sources_written),
        })
    }

    /// Where `network_id` was placed when its loads were last issued, from
    /// the records: `node -> (active layers, warm layers)`. A restarted
    /// orchestrator resumes this placement, so healthy workers keep running.
    pub fn recorded_placement(&self, network_id: &str) -> BTreeMap<String, (Vec<u32>, Vec<u32>)> {
        self.load_sources
            .get(network_id)
            .into_iter()
            .flatten()
            .map(|(node_id, record)| (node_id.clone(), (record.active(), record.redundant.clone())))
            .collect()
    }

    /// An operator replaced the network's payload: earlier backups are no
    /// restore points and every node is sent the new payload, as before D7.
    /// It lifts the network's Reset, in force or not known
    /// ([`ResetStatus::Lifted`]), here and, once the catalog is written, in
    /// its marker. `replaced_at_ms` is this orchestrator's clock only, never
    /// raised to the Reset's stamp: a stamp from an orchestrator whose clock
    /// ran ahead would make every later load look superseded
    /// ([`BackupCatalog::superseded`]). Returns the catalog to write.
    pub fn mark_replaced(&mut self, network_id: &str, now_ms: u64) -> Option<CatalogWrite> {
        // Round 5: never a fresh catalog in place of one not read (it would
        // be written over the real one). The caller reads it first
        // (`DistributedNode::ensure_catalog_read`) or refuses the
        // replacement.
        if let Some(why) = self.catalog_unread(network_id) {
            nm_err!(
                "[alert] Network {}: its replacement is not recorded in its owner backups: {}",
                network_id,
                why
            );
            return None;
        }
        if self.load_sources.remove(network_id).is_some() {
            self.dirty_load_sources.insert(network_id.to_owned());
        }
        let catalog = self
            .catalogs
            .entry(network_id.to_owned())
            .or_insert_with(|| BackupCatalog::new(network_id));
        catalog.replaced_at_ms = catalog.replaced_at_ms.max(now_ms);
        catalog.replaced_at_seq = catalog.next_seq;
        let lifted = match &catalog.reset {
            ResetStatus::None | ResetStatus::Lifted { .. } => None,
            // Not a time known: the floor of the next Reset stands for it
            // (its marker is replaced only while it cannot be read or
            // records no later Reset).
            ResetStatus::Unknown(_) => Some(catalog.next_reset_floor().saturating_sub(1)),
            reset => reset.stamp(),
        };
        let replaced_at_ms = catalog.replaced_at_ms;
        if let Some(stamp) = lifted {
            catalog.reset = ResetStatus::Lifted { stamp };
        }
        self.lineage_reread
            .retain(|(network, _)| network != network_id);
        let mut write = self.catalog_write(network_id)?;
        write.reset_marker =
            lifted.map(|stamp| ResetMarker::lifted(network_id, stamp, replaced_at_ms));
        Some(write)
    }

    /// The Reset of `network_id` recorded as `marker`
    /// ([`record_reset_marker`]) is issued now: in force from here. Returns
    /// the marker that settles it (issued from the catalog's position now).
    pub fn note_reset(&mut self, marker: &ResetMarker) -> ResetMarker {
        let network_id = &marker.network_id;
        let catalog = self
            .catalogs
            .entry(network_id.clone())
            .or_insert_with(|| BackupCatalog::new(network_id));
        let catalog_seq = catalog.next_seq.max(1);
        catalog.reset = ResetStatus::Issued {
            stamp: marker.reset_issued_at_ms,
            catalog_seq,
        };
        let issued = marker.issued(catalog_seq, catalog.replaced_at_ms);
        self.reset_withdrawn.remove(network_id);
        issued
    }

    /// The bound of the Resets a forced restore sent now with no Reset
    /// known in force is taken to descend from
    /// ([`LoadSourceRecord::forced_reset_bound`]): above every Reset the
    /// store knows of the network (one recorded and not settled, the last
    /// it withdrew) and this orchestrator's clock, so a Reset the hold
    /// resolves to is below it; every later Reset is at or above it
    /// ([`Self::next_reset_floor`]).
    pub fn forced_reset_bound(&self, network_id: &str, now_ms: u64) -> u64 {
        self.next_reset_floor(network_id)
            .max(
                self.reset_withdrawn
                    .get(network_id)
                    .map_or(0, |marker| marker.reset_issued_at_ms.saturating_add(1)),
            )
            .max(now_ms.saturating_add(1))
    }

    /// Whether `node_id`'s live state of `network_id` (it reports
    /// `reported`) is an operator's forced restore that the Reset `reset`
    /// adopts: one sent while no Reset was known in force, below whose
    /// bound `reset` is ([`LoadSourceRecord::forced_reset_bound`]). That
    /// Reset is delivered to it as [`ResetHoldMode::Adopt`], so the state
    /// the operator chose is kept and stamped with it, never rebuilt
    /// (rounds 4 and 5).
    pub fn adopts(&self, network_id: &str, node_id: &str, reported: u64, reset: u64) -> bool {
        self.record(network_id, node_id).is_some_and(|record| {
            record.forced_reset_bound.is_some_and(|bound| reset < bound)
                && record.runs_live_state(reported)
        })
    }

    /// [`BackupCatalog::reset_in_force`] of `network_id`, whether or not
    /// loads restore from the backups.
    #[cfg(test)]
    pub fn reset_in_force(&self, network_id: &str) -> Option<u64> {
        self.catalogs
            .get(network_id)
            .and_then(BackupCatalog::reset_in_force)
    }

    /// Why a Reset of `network_id` cannot be recorded or its loads sent
    /// now: its catalog cannot be used ([`Self::reset_held_dirs`]) or its
    /// Reset is not known ([`BackupCatalog::reset_hold`]).
    pub fn reset_hold(&self, network_id: &str) -> Option<String> {
        if let Some(why) = self.catalog_unread(network_id) {
            return Some(why);
        }
        self.catalogs
            .get(network_id)
            .and_then(BackupCatalog::reset_hold)
    }

    /// Why `network_id` may have a catalog on disk that is not read here
    /// (`None`: it is read, or it has none): its directory is held, or
    /// (round 5) it has no catalog here while the store's listing was
    /// incomplete. Until it is read, its loads hold, and no Reset,
    /// replacement or fresh catalog is recorded for it (one would be
    /// written over the real catalog).
    pub fn catalog_unread(&self, network_id: &str) -> Option<String> {
        if let Some(error) = self.reset_held_dirs.get(&safe_name(network_id)) {
            return Some(format!("its owner backup catalog cannot be used ({error})"));
        }
        if self.catalogs.contains_key(network_id)
            || self.retired.contains_key(network_id)
            || self.catalog_absent.contains(network_id)
        {
            return None;
        }
        self.listing_error.as_ref().map(|error| {
            format!(
                "the owner backup store could not be listed in full ({error}), so its catalog may be there unread; the listing is retried every minute. To release the hold: repair the store's directory"
            )
        })
    }

    /// A listing of the store read again while [`Self::listing_error`]
    /// holds ([`load_catalogs_holding`], with the files beside each catalog
    /// it found that is not registered here, [`NetworkFiles::read`]): those
    /// are registered, directories it held are held, and once a listing
    /// completes nothing holds for it. Returns the networks registered.
    pub fn install_listing(
        &mut self,
        loaded: LoadedCatalogs,
        mut files: HashMap<String, NetworkFiles>,
    ) -> Vec<String> {
        let mut registered = Vec::new();
        for catalog in loaded.catalogs {
            let network_id = catalog.network_id.clone();
            let beside = files.remove(&network_id).unwrap_or_default();
            if self.register_catalog(catalog, beside) {
                registered.push(network_id);
            }
        }
        for (directory, error) in loaded.held {
            let registered = self
                .catalogs
                .keys()
                .any(|network_id| safe_name(network_id) == directory);
            if !registered {
                self.reset_held_dirs.insert(directory, error);
            }
        }
        self.listing_error = loaded.listing_error;
        if self.listing_error.is_none() {
            self.catalog_absent.clear();
        }
        registered
    }

    /// Whether `network_id` has no catalog here only because the store's
    /// listing was incomplete ([`Self::listing_error`]): not held, not
    /// retired, and not read since. Its catalog is read from disk before a
    /// Reset, replacement or new network is recorded for it
    /// (`DistributedNode::ensure_catalog_read`).
    pub fn catalog_unlisted(&self, network_id: &str) -> bool {
        self.listing_error.is_some()
            && !self.reset_held_dirs.contains_key(&safe_name(network_id))
            && !self.catalogs.contains_key(network_id)
            && !self.retired.contains_key(network_id)
            && !self.catalog_absent.contains(network_id)
    }

    /// `network_id`'s catalog read from disk ([`read_catalog`], with
    /// [`NetworkFiles::read`]) because it was not listed
    /// ([`Self::catalog_unlisted`]): registered, unless one is already;
    /// `None` (neither a catalog nor a Reset marker there) records that it
    /// has none, so nothing holds for it. Returns whether one was
    /// registered.
    pub fn install_read_catalog(
        &mut self,
        network_id: &str,
        catalog: Option<BackupCatalog>,
        files: NetworkFiles,
    ) -> bool {
        match catalog {
            Some(catalog) if catalog.network_id == network_id => {
                self.register_catalog(catalog, files)
            }
            Some(_) => false,
            None => {
                if !self.catalogs.contains_key(network_id) {
                    self.catalog_absent.insert(network_id.to_owned());
                }
                false
            }
        }
    }

    /// Register `catalog`, read after the store was opened, with the files
    /// beside it, as [`Self::open`] does: never over one registered here,
    /// nor for a retired network.
    fn register_catalog(&mut self, catalog: BackupCatalog, files: NetworkFiles) -> bool {
        let network_id = catalog.network_id.clone();
        self.reset_held_dirs.remove(&safe_name(&network_id));
        if self.retired.contains_key(&network_id) || self.catalogs.contains_key(&network_id) {
            return false;
        }
        self.catalog_absent.remove(&network_id);
        if !files.load_sources.is_empty() {
            self.load_sources
                .entry(network_id.clone())
                .or_insert(files.load_sources);
        }
        if let Some(desired) = files.desired {
            self.desired.entry(network_id.clone()).or_insert(desired);
        }
        self.catalogs.insert(network_id, catalog);
        true
    }

    /// Whether `network_id`'s Reset is in force or not known (held): its
    /// loads then carry it, or hold, so only a node that holds loads to a
    /// Reset can take one (round 2, N4).
    pub fn reset_binds(&self, network_id: &str) -> bool {
        self.reset_hold(network_id).is_some()
            || self
                .catalogs
                .get(network_id)
                .is_some_and(|catalog| catalog.reset_in_force().is_some())
    }

    /// [`BackupCatalog::reset_load`] of `network_id`; [`Self::reset_hold`]
    /// holds every load, and a network without a catalog has no Reset.
    pub fn reset_load(
        &self,
        network_id: &str,
        reason: LoadReason,
        source: &PlannedSource,
        layers: &[u32],
        target: ResetTarget,
    ) -> ResetLoad {
        if let Some(why) = self.catalog_unread(network_id) {
            return ResetLoad::Hold(why);
        }
        match self.catalogs.get(network_id) {
            Some(catalog) => catalog.reset_load(reason, source, layers, target),
            None => BackupCatalog::new(network_id).reset_load(reason, source, layers, target),
        }
    }

    /// A catalog read again ([`read_catalog_dir`]) for the held directory
    /// `directory`: it is registered unless one is already, with the files
    /// beside it (round 5: the forced restores' Reset bounds among them),
    /// and the directory is no longer held. Returns whether it was
    /// registered.
    pub fn install_reread_catalog(
        &mut self,
        directory: &str,
        catalog: BackupCatalog,
        files: NetworkFiles,
    ) -> bool {
        self.reset_held_dirs.remove(directory);
        self.register_catalog(catalog, files)
    }

    /// [`BackupCatalog::next_reset_floor`] of `network_id` (1 when it has
    /// no catalog), and at least the bound of every forced restore its load
    /// records keep ([`LoadSourceRecord::forced_reset_bound`]): a Reset
    /// issued after one never adopts it (round 5).
    pub fn next_reset_floor(&self, network_id: &str) -> u64 {
        let forced = self
            .load_sources
            .get(network_id)
            .into_iter()
            .flat_map(|records| records.values())
            .filter_map(|record| record.forced_reset_bound)
            .max()
            .unwrap_or(0);
        self.catalogs
            .get(network_id)
            .map_or(1, BackupCatalog::next_reset_floor)
            .max(forced)
    }
}

/// The backup a restarted orchestrator holds as `network_id`'s payload: the
/// restore point of most execution layers, checked against its size and
/// SHA-256 (a damaged file is marked invalid and the next is tried). Each
/// layer's own restore point is logged. While a Reset is in force and no
/// backup of the state it built is valid, the newest backup since the last
/// replacement is held for its configuration only (every load of it
/// rebuilds the network as the Reset did, `NetworkCommand::reset_issued_at_ms`),
/// not the configured file, whose configuration may be an older one.
/// `Ok(None)` (logged loudly) means no catalog, or no valid backup in it:
/// the caller keeps the pre-D7 restore file. A catalog that exists but cannot be read or decoded is an error:
/// falling back would register an older checkpoint in place of the latest
/// backup, so the caller waits for it instead. (A backup root on a mount
/// that is not mounted, seen as an empty directory, has no catalog: that
/// cannot be told from a network with no backups yet.)
pub fn startup_restore_path(
    config: &OwnerBackupConfig,
    network_id: &str,
) -> Result<Option<PathBuf>, CatalogUnavailable> {
    // A retired network is never restored, nor built from its configured
    // file in place of its backups: its startup spec is a new release only
    // once its old directory has been moved aside (it then has no
    // tombstone here).
    let tombstone = tombstone_path(&config.root, network_id);
    if std::fs::symlink_metadata(&tombstone).is_ok() {
        nm_err!(
            "[alert] network {}: it is retired ({}); it is neither restored nor built",
            network_id,
            tombstone.display()
        );
        return Err(CatalogUnavailable::Undecodable(format!(
            "network {network_id} is retired ({})",
            tombstone.display()
        )));
    }
    if !config.restore {
        nm_err!(
            "[startup] network {}: NM_OWNER_BACKUP_RESTORE=0, not restoring from the owner backups",
            network_id
        );
        return Ok(None);
    }
    let mut catalog = match read_catalog(&config.root, network_id) {
        Ok(Some(catalog)) => catalog,
        Ok(None) => {
            nm_err!(
                "[alert] network {}: no owner backups in {}; restoring from the configured file (pre-D7 path)",
                network_id,
                config.root.display()
            );
            return Ok(None);
        }
        Err(error) => {
            nm_err!(
                "[alert] network {}: its owner backup catalog is not usable ({}); it is not restored from the configured file in its place, and waits",
                network_id,
                error
            );
            return Err(error);
        }
    };
    let layers = catalog
        .entries
        .iter()
        .flat_map(|entry| entry.layers.iter().copied())
        .max()
        .map_or(1, |layer| layer + 1);
    let mut invalidated = false;
    let mut choose = |catalog: &mut BackupCatalog| loop {
        let Some(entry) = catalog.primary(layers).cloned() else {
            break None;
        };
        match verify_entry(&config.root, network_id, &entry) {
            Ok(()) => break Some(entry),
            Err(error) => {
                nm_err!(
                    "[alert] network {}: owner backup {} is not usable ({}); trying the next",
                    network_id,
                    entry.seq,
                    error
                );
                catalog.invalidate(entry.seq);
                invalidated = true;
            }
        }
    };
    if let Some(hold) = catalog.reset_hold() {
        nm_err!(
            "[alert] network {}: {}; no node loads it (nothing is restored or rebuilt) until that is known",
            network_id,
            hold
        );
    }
    let mut chosen = choose(&mut catalog);
    if chosen.is_none()
        && let Some(reset) = catalog.reset_basis().map(|(stamp, _)| stamp)
    {
        // The configuration's source: its state is never restored.
        let mut before_reset = catalog.clone();
        before_reset.reset = ResetStatus::None;
        chosen = choose(&mut before_reset);
        for entry in before_reset.entries.iter().filter(|entry| entry.invalid) {
            catalog.invalidate(entry.seq);
        }
        if let Some(entry) = &chosen {
            nm_err!(
                "[alert] network {}: no owner backup of the state its Reset ({} ms) built; holding backup {} from before it for its configuration only: every node that loads it rebuilds the network as the Reset did",
                network_id,
                reset,
                entry.seq
            );
        }
    }
    if invalidated && let Err(error) = save_catalog(&config.root, &catalog) {
        nm_err!("[warn] network {}: {}", network_id, error);
    }
    let Some(entry) = chosen else {
        nm_err!(
            "[alert] network {}: no valid owner backup; restoring from the configured file (pre-D7 path)",
            network_id
        );
        return Ok(None);
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    for layer in 0..layers {
        match catalog.latest_for_layer(layer) {
            Some(point) => nm_err!(
                "[startup] network {}: layer {} restores from owner backup {} ({} at step {}, {} s old)",
                network_id,
                layer,
                point.seq,
                point.source_node,
                point.step,
                now.saturating_sub(point.written_at_ms.max(point.confirmed_at_ms)) / 1000
            ),
            None => nm_err!(
                "[alert] network {}: layer {} has no owner backup; nodes load it from the held payload",
                network_id,
                layer
            ),
        }
    }
    let path = held_snapshot_path(&config.root, network_id, &entry).map_err(|error| {
        nm_err!(
            "[alert] network {}: owner backup {} cannot be held ({}); it waits",
            network_id,
            entry.seq,
            error
        );
        CatalogUnavailable::Unreadable(error)
    })?;
    nm_err!(
        "[startup] network {}: holding owner backup {} ({}) instead of the configured file",
        network_id,
        entry.seq,
        path.display()
    );
    Ok(Some(path))
}

/// Name prefix of a composed copy of an incremental backup a restarted
/// orchestrator holds ([`held_snapshot_path`]).
pub const RESTORE_COPY_PREFIX: &str = ".restore-";

/// The file a restarted orchestrator holds for `entry`: its own file, or,
/// for an incremental backup, the snapshot it composes with its base,
/// written once beside it (`.restore-<name>.snapshot.json`, checked against
/// the entry's size and SHA-256): the startup build reads the held file in
/// several ways, all of them as a plain snapshot. Composed copies held for
/// other entries are removed (copies, never backups). Blocking.
pub fn held_snapshot_path(
    root: &Path,
    network_id: &str,
    entry: &BackupEntry,
) -> Result<PathBuf, String> {
    let dir = network_dir(root, network_id);
    let name = entry.delta.as_ref().map(|_| {
        format!(
            "{RESTORE_COPY_PREFIX}{}",
            entry
                .file
                .strip_suffix(crate::backup_delta::DELTA_EXTENSION)
                .map_or_else(
                    || entry.file.clone(),
                    |stem| format!("{stem}.snapshot.json")
                )
        )
    });
    if let Ok(files) = std::fs::read_dir(&dir) {
        for file in files.flatten() {
            let file_name = file.file_name().to_string_lossy().into_owned();
            if file_name.starts_with(RESTORE_COPY_PREFIX)
                && file_name.ends_with(".snapshot.json")
                && name.as_deref() != Some(file_name.as_str())
            {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
    let Some(name) = name else {
        return Ok(entry_path(root, network_id, entry));
    };
    let held = dir.join(&name);
    if digest_file(&held).is_ok_and(|(len, sha256, _)| len == entry.bytes && sha256 == entry.sha256)
    {
        return Ok(held);
    }
    let source = entry_path(root, network_id, entry);
    let temp = dir.join(format!(
        ".{name}.partial-{}-{}",
        std::process::id(),
        fastrand::u32(..)
    ));
    let written = (|| -> Result<(), String> {
        let mut opened = crate::backup_delta::open_snapshot(&source)
            .map_err(|error| format!("cannot open {}: {error}", source.display()))?;
        let mut output = std::fs::File::create_new(&temp)
            .map_err(|error| format!("cannot create {}: {error}", temp.display()))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut total = 0u64;
        loop {
            let read = opened
                .reader
                .read(&mut buffer)
                .map_err(|error| format!("cannot compose {}: {error}", source.display()))?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            std::io::Write::write_all(&mut output, &buffer[..read])
                .map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
            total += read as u64;
        }
        let sha256 = crate::snapshot_transfer::hex_digest(&hasher.finalize());
        if total != entry.bytes || sha256 != entry.sha256 {
            return Err(format!(
                "{} composes {total} bytes that do not match its catalog entry ({} bytes)",
                source.display(),
                entry.bytes
            ));
        }
        output
            .sync_all()
            .map_err(|error| format!("cannot flush {}: {error}", temp.display()))?;
        std::fs::rename(&temp, &held)
            .map_err(|error| format!("cannot rename to {}: {error}", held.display()))?;
        if let Ok(directory) = std::fs::File::open(&dir) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(held)
}

/// The Reset lineage `entry`'s file records (blocking: its metadata is
/// decoded, streamed), for an entry whose lineage an older release's
/// rewrite of the catalog dropped. `Ok(None)`: the file records none (an
/// older release wrote it).
pub fn reread_entry_lineage(
    root: &Path,
    network_id: &str,
    entry: &BackupEntry,
) -> Result<Option<u64>, String> {
    let path = entry_path(root, network_id, entry);
    crate::runner::decode_snapshot_metadata_from_path(&path)
        .map(|metadata| metadata.reset_lineage_ms)
        .map_err(|error| format!("cannot read the metadata of {}: {error}", path.display()))
}

/// Where a load's payload comes from.
#[derive(Clone, Debug, PartialEq)]
pub enum PlannedSource {
    /// The orchestrator's held payload (the pre-D7 source).
    Held,
    /// A central owner backup.
    Backup(BackupEntry),
    /// No payload: a placement-only change the worker applies to the
    /// network it runs, keeping its live state (supported by every release
    /// that fetches payloads by reference: an empty payload is never decoded).
    PlacementOnly,
}

/// Load seed of an empty payload: the fingerprint seed of a placement-only
/// load, as a worker computes it over the empty bytes it receives.
pub fn empty_payload_seed() -> u64 {
    LoadSeed::new(0).finish()
}

/// Why a load is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadReason {
    /// The node has no live state of these layers (new placement, restarted
    /// node or orchestrator, promoted warm copy): restore from backups.
    Restore,
    /// A running node's placement changed: an empty payload, so the worker
    /// changes placement only and keeps its live state (owner, or a warm
    /// copy that stays warm).
    KeepLiveState,
    /// A held warm copy is reloaded from a newer owner backup.
    CopyRefresh,
    /// An operator forced this backup onto the node
    /// (`NM_OWNER_BACKUP_FORCE_RESTORE`), whatever it runs.
    ForcedRestore,
    /// A node without a record that the catalog names as the source of its
    /// layers' restore points keeps what it runs (placement-only).
    AdoptLiveState,
}

/// What the scheduler does for one node's assignment of a network.
#[derive(Clone, Debug, PartialEq)]
pub enum LoadPlan {
    /// The node runs exactly this load: nothing to send.
    Ready { fingerprint: u64 },
    /// The load issued for this assignment is still queued.
    Queued { fingerprint: u64 },
    /// Nothing can be sent: the layers have no owner backup and the
    /// orchestrator holds no payload. An empty "held payload" is never sent
    /// as a restore: a worker applies an empty payload as a placement-only
    /// change, so whatever copy it holds would become the owner.
    Unavailable { warning: String },
    /// Send a load from `source` and record it.
    Issue {
        source: PlannedSource,
        record: LoadSourceRecord,
        reason: LoadReason,
        /// Something an operator must know (logged loudly).
        warning: Option<String>,
    },
}

impl LoadPlan {
    pub fn fingerprint(&self) -> u64 {
        match self {
            Self::Ready { fingerprint } | Self::Queued { fingerprint } => *fingerprint,
            Self::Unavailable { .. } => 0,
            Self::Issue { record, .. } => record.fingerprint,
        }
    }
}

/// One node's assignment of a network, and what the scheduler knows of it.
pub struct LoadPlanInput<'a> {
    pub hosted: &'a [u32],
    pub redundant: &'a [u32],
    pub desired_aarnn_depth: u32,
    pub neuron_model: &'a str,
    pub learning_rule: &'a str,
    /// The load last issued to this node for this network.
    pub record: Option<&'a LoadSourceRecord>,
    /// The load fingerprint the node reports for this network.
    pub reported: Option<u64>,
    /// Fingerprint of the load queued for this node and network.
    pub queued: Option<u64>,
    /// Load seed of the orchestrator's held payload (computed on demand:
    /// one pass over the payload, cached by the payload).
    pub held_seed: &'a dyn Fn() -> u64,
    /// The orchestrator holds no payload for the network.
    pub held_empty: bool,
    /// An operator's forced restore of this node, already checked to hold
    /// every planned active layer: loaded whatever the node runs.
    pub forced: Option<&'a BackupEntry>,
    /// The node, and the layers it reports hosting (empty: unknown).
    pub node_id: &'a str,
    pub reported_layers: &'a [u32],
    /// Every layer the node reports but is not planned to own is reported by
    /// its planned owner on another node (worked out by the caller across
    /// the network's nodes). A node of a network only workers run is adopted
    /// only then: its placement-only change stops it running those layers
    /// live, and without a payload or a backup the owner's copy is the only
    /// other one.
    pub reported_layers_owned: bool,
    pub catalog: Option<&'a BackupCatalog>,
    /// A warm copy may be refreshed now (interval and per-network slot
    /// checked by the caller).
    pub copy_refresh_after: Option<std::time::Duration>,
    pub copy_refresh_slot_free: bool,
    /// The worker fetches payloads by reference (0.1.40 and later) and so
    /// applies an empty payload as a placement-only change. Otherwise a
    /// placement change resends the bytes its live state came from, as
    /// before (identical bytes: the worker changes placement only).
    pub allow_placement_only: bool,
    pub now_ms: u64,
}

impl LoadPlanInput<'_> {
    fn active(&self) -> Vec<u32> {
        self.hosted
            .iter()
            .copied()
            .filter(|layer| !self.redundant.contains(layer))
            .collect()
    }

    fn record_for(
        &self,
        source: PlannedSource,
        reason: LoadReason,
        warning: Option<String>,
    ) -> LoadPlan {
        let (seed, backup_seq) = match &source {
            PlannedSource::Held => ((self.held_seed)(), None),
            PlannedSource::Backup(entry) => (entry.load_seed, Some(entry.seq)),
            PlannedSource::PlacementOnly => (empty_payload_seed(), None),
        };
        let record = LoadSourceRecord {
            hosted: self.hosted.to_vec(),
            redundant: self.redundant.to_vec(),
            desired_aarnn_depth: self.desired_aarnn_depth,
            neuron_model: self.neuron_model.to_owned(),
            learning_rule: self.learning_rule.to_owned(),
            seed,
            fingerprint: crate::distributed::network_load_command_fingerprint_from_seed(
                seed,
                self.hosted,
                self.redundant,
                self.desired_aarnn_depth,
                self.neuron_model,
                self.learning_rule,
            ),
            backup_seq,
            issued_at_ms: self.now_ms,
            placement_base: None,
            authoritative: None,
            placement_chain: Vec::new(),
            promoted_at_ms: BTreeMap::new(),
            forced_seq: match (&source, reason) {
                (PlannedSource::Backup(entry), LoadReason::ForcedRestore) => Some(entry.seq),
                _ => None,
            },
            forced_reset_bound: None,
        };
        let active = record.active();
        let authoritative = match (&source, reason) {
            (_, LoadReason::CopyRefresh) | (PlannedSource::PlacementOnly, _) => Vec::new(),
            (PlannedSource::Backup(_), LoadReason::ForcedRestore) => active,
            (PlannedSource::Backup(entry), _) => active
                .into_iter()
                .filter(|layer| {
                    self.catalog
                        .is_none_or(|catalog| catalog.is_restore_point(entry, *layer))
                })
                .collect(),
            // The held payload is the source of layers without a backup.
            (PlannedSource::Held, _) => active
                .into_iter()
                .filter(|layer| {
                    self.catalog
                        .is_none_or(|catalog| catalog.latest_for_layer(*layer).is_none())
                })
                .collect(),
        };
        let record = LoadSourceRecord {
            authoritative: Some(authoritative),
            ..record
        };
        LoadPlan::Issue {
            source,
            record,
            reason,
            warning,
        }
    }

    /// The record of a node without one that runs the restore points of its
    /// planned active layers: the catalog names it as their source, it
    /// reports a load, and hosts them. Its placement is not known (it is
    /// corrected by a placement-only load); its state is the restore point's
    /// age or newer. For a network only workers run, every node that reports
    /// running it and hosts its planned layers is adopted, warm copies too.
    fn adopted(&self) -> Option<LoadSourceRecord> {
        let reported = self.reported.filter(|fingerprint| *fingerprint != 0)?;
        let active = self.active();
        // A network only workers hold (no payload, no backup of any planned
        // layer: NM_BRAINS without a spec): the running node's live state is
        // the only one there is.
        let worker_only = self.held_empty
            && self.catalog.is_none_or(|catalog| {
                self.hosted
                    .iter()
                    .all(|layer| catalog.latest_for_layer(*layer).is_none())
            });
        // A node planned as a warm copy of such a network is adopted too:
        // nothing could load it, and left alone it would keep running the
        // layers it owned before beside their new owner. Anything else
        // planned as a warm copy is loaded from its backups.
        let adoptable = if active.is_empty() {
            worker_only
                && !self.hosted.is_empty()
                && self
                    .hosted
                    .iter()
                    .all(|layer| self.reported_layers.contains(layer))
        } else {
            active
                .iter()
                .all(|layer| self.reported_layers.contains(layer))
        };
        // Never the only live copy of a layer (left as it is until the
        // planned owners of the layers it reports run them).
        if !adoptable || (worker_only && !self.reported_layers_owned) {
            return None;
        }
        let (backup_seq, issued_at_ms) = if worker_only {
            (None, self.now_ms)
        } else {
            let catalog = self.catalog?;
            let mut newest: Option<&BackupEntry> = None;
            for layer in &active {
                let entry = catalog
                    .latest_for_layer(*layer)
                    .filter(|entry| entry.source_node == self.node_id)?;
                if newest.is_none_or(|current| entry.seq > current.seq) {
                    newest = Some(entry);
                }
            }
            let newest = newest?;
            (Some(newest.seq), newest.written_at_ms)
        };
        let mut hosted = self.reported_layers.to_vec();
        hosted.sort_unstable();
        Some(LoadSourceRecord {
            hosted,
            redundant: Vec::new(),
            // Unknown: never describes a plan, so the placement is corrected.
            desired_aarnn_depth: u32::MAX,
            neuron_model: String::new(),
            learning_rule: String::new(),
            seed: 0,
            fingerprint: reported,
            backup_seq,
            issued_at_ms,
            placement_base: None,
            authoritative: Some(active),
            placement_chain: Vec::new(),
            promoted_at_ms: BTreeMap::new(),
            forced_seq: None,
            forced_reset_bound: None,
        })
    }

    /// The first layer the plan keeps active here whose authoritative line
    /// this record holds, but whose restore point another node has written
    /// since the record was issued (not the backup it loaded), with that
    /// node. The node's live state of that layer has diverged from the
    /// backups (its record outlived an eviction, G, or a record write was
    /// lost), so the record is not trusted. An owner's own backups never
    /// overtake it.
    fn overtaken(&self, record: &LoadSourceRecord) -> Option<(u32, String)> {
        let catalog = self.catalog?;
        let active = self.active();
        record
            .authoritative_layers()
            .into_iter()
            .filter(|layer| active.contains(layer))
            .find_map(|layer| {
                // A layer promoted from a warm copy started its line when
                // the change was issued: the previous owner's earlier
                // backups do not overtake it.
                let since = record
                    .promoted_at_ms
                    .get(&layer)
                    .copied()
                    .unwrap_or(record.issued_at_ms);
                catalog
                    .latest_for_layer(layer)
                    .filter(|entry| {
                        !entry.source_node.is_empty()
                            && entry.source_node != self.node_id
                            && Some(entry.seq) != record.backup_seq
                            && entry.written_at_ms > since
                    })
                    .map(|entry| (layer, entry.source_node.clone()))
            })
    }

    /// A placement-only load of a node that runs `previous` (or its base):
    /// the record keeps where the live state came from and when.
    fn placement_only(
        &self,
        previous: &LoadSourceRecord,
        base: u64,
        reason: LoadReason,
        warning: Option<String>,
    ) -> LoadPlan {
        let LoadPlan::Issue {
            source,
            mut record,
            reason,
            warning,
        } = self.record_for(PlannedSource::PlacementOnly, reason, warning)
        else {
            unreachable!("record_for always issues");
        };
        record.backup_seq = previous.backup_seq;
        record.issued_at_ms = previous.issued_at_ms;
        record.placement_base = Some(base);
        record.forced_reset_bound = previous.forced_reset_bound;
        // Every fingerprint of this live state the worker may still report
        // (an earlier change may be in flight): a second change before the
        // first applied is placement-only too, whichever it reports.
        let mut chain = previous.placement_chain.clone();
        chain.extend(previous.placement_base);
        chain.push(previous.fingerprint);
        let mut seen = HashSet::new();
        let mut chain = chain
            .into_iter()
            .rev()
            .filter(|fingerprint| {
                *fingerprint != 0
                    && *fingerprint != base
                    && *fingerprint != record.fingerprint
                    && seen.insert(*fingerprint)
            })
            .take(PLACEMENT_CHAIN_MAX)
            .collect::<Vec<_>>();
        chain.reverse();
        record.placement_chain = chain;
        // Layers it already ran keep their line. A layer it gains as the
        // planned active owner while it holds a warm copy of it continues
        // from that copy: from when the change applies (backups wait for the
        // node to report it), its live state is the layer's truth. A copy is
        // trusted unless it came from an empty held payload (a legacy
        // record). A gained layer it did not hold warm keeps its line only
        // if its replica came from the layer's restore point.
        let kept = previous.authoritative_layers();
        let previously_active = previous.active();
        let trusted_copy = previous.authoritative.is_some()
            || previous.backup_seq.is_some()
            || previous.seed != empty_payload_seed();
        let mut promoted = Vec::new();
        let mut replica = Vec::new();
        let authoritative = record
            .active()
            .into_iter()
            .filter(|layer| {
                if kept.contains(layer) {
                    return true;
                }
                if previously_active.contains(layer) {
                    return false;
                }
                if trusted_copy && previous.hosted.contains(layer) {
                    promoted.push(*layer);
                    return true;
                }
                let latest = self
                    .catalog
                    .and_then(|catalog| catalog.latest_for_layer(*layer))
                    .map(|entry| entry.seq);
                if latest.is_some() && latest != previous.backup_seq {
                    replica.push(*layer);
                }
                self.catalog.is_some() && latest == previous.backup_seq
            })
            .collect();
        record.authoritative = Some(authoritative);
        let still = record.authoritative_layers();
        record.promoted_at_ms = previous
            .promoted_at_ms
            .iter()
            .map(|(layer, since)| (*layer, *since))
            .chain(promoted.iter().map(|layer| (*layer, self.now_ms)))
            .filter(|(layer, _)| still.contains(layer))
            .collect();
        let note = (!replica.is_empty()).then(|| {
            format!(
                "newly owned layers {replica:?} continue from its own replica, not from their newer owner backups, and are not backed up from it (per-layer merge into a running runner is M4)"
            )
        });
        let warning = match (note, warning) {
            (Some(note), Some(warning)) => Some(format!("{warning}; {note}")),
            (note, warning) => note.or(warning),
        };
        let alert = (!promoted.is_empty()).then(|| {
            let copy = previous.backup_seq.map_or_else(
                || "the held payload".to_owned(),
                |seq| format!("backup {seq}"),
            );
            let points = promoted
                .iter()
                .map(|layer| {
                    match self
                        .catalog
                        .and_then(|catalog| catalog.latest_for_layer(*layer))
                    {
                        Some(point) => format!(
                            "layer {layer} diverges from its restore point {} ({} at step {})",
                            point.seq, point.source_node, point.step
                        ),
                        None => format!("layer {layer} has no restore point"),
                    }
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!(
                "{ALERT_PREFIX}promotes its warm copy of layers {promoted:?} (last loaded from {copy}): they are authoritative here once the change applies; {points}"
            )
        });
        let warning = match (alert, warning) {
            (Some(alert), Some(warning)) => Some(format!("{alert}; {warning}")),
            (alert, warning) => alert.or(warning),
        };
        if !self.allow_placement_only {
            return self.resend(previous, record, reason, warning);
        }
        LoadPlan::Issue {
            source,
            record,
            reason,
            warning,
        }
    }

    /// A worker that cannot fetch payloads by reference (before 0.1.40) is
    /// never sent an empty payload: it is sent the bytes its live state came
    /// from again, as before placement-only loads existed. Identical bytes
    /// change its placement only; `record` keeps the provenance computed for
    /// the placement-only change.
    fn resend(
        &self,
        previous: &LoadSourceRecord,
        mut record: LoadSourceRecord,
        reason: LoadReason,
        warning: Option<String>,
    ) -> LoadPlan {
        let from_backup = previous
            .backup_seq
            .and_then(|seq| self.catalog?.entry(seq))
            .filter(|entry| !entry.invalid);
        let (source, seed) = match from_backup {
            Some(entry) => (PlannedSource::Backup(entry.clone()), entry.load_seed),
            None if previous.backup_seq.is_none() && !self.held_empty => {
                (PlannedSource::Held, (self.held_seed)())
            }
            None => {
                return LoadPlan::Unavailable {
                    warning: "the worker cannot fetch payloads by reference and the payload its live state came from is gone: its placement is not changed".to_owned(),
                };
            }
        };
        record.seed = seed;
        record.fingerprint = crate::distributed::network_load_command_fingerprint_from_seed(
            seed,
            &record.hosted,
            &record.redundant,
            record.desired_aarnn_depth,
            &record.neuron_model,
            &record.learning_rule,
        );
        record.placement_base = None;
        record.placement_chain = Vec::new();
        LoadPlan::Issue {
            source,
            record,
            reason,
            warning,
        }
    }
}

impl LoadSourceRecord {
    /// Layers the node actively owns under this load.
    pub fn active(&self) -> Vec<u32> {
        self.hosted
            .iter()
            .copied()
            .filter(|layer| !self.redundant.contains(layer))
            .collect()
    }

    /// Active layers the node may be backed up for (see `authoritative`).
    /// A record from before 12 Dec 2026 is trusted for its active layers if
    /// it carried a payload; an empty "held payload" restore made whatever
    /// copy the worker held the owner, so it is not.
    pub fn authoritative_layers(&self) -> Vec<u32> {
        let active = self.active();
        match &self.authoritative {
            Some(layers) => active
                .into_iter()
                .filter(|layer| layers.contains(layer))
                .collect(),
            None if self.backup_seq.is_some() || self.seed != empty_payload_seed() => active,
            None => Vec::new(),
        }
    }
}

/// Decide one node's load of a network from the central backups (D7).
///
/// The fingerprint a worker must report is the one of the load issued to
/// it, not one derived from whatever the restore source is now: a new
/// backup never reloads a healthy worker. A node without live state of its
/// layers loads each from its newest authoritative backup; a running owner
/// whose placement changes is sent the same bytes again, which the worker
/// applies as a placement-only change; a held warm copy is reloaded from a
/// newer backup at most once per `copy_refresh_after`.
pub fn plan_load(input: &LoadPlanInput<'_>) -> LoadPlan {
    if let Some(entry) = input.forced {
        return input.record_for(
            PlannedSource::Backup(entry.clone()),
            LoadReason::ForcedRestore,
            None,
        );
    }
    let adopted = input.record.is_none().then(|| input.adopted()).flatten();
    let overtaken = input.record.and_then(|record| input.overtaken(record));
    let record = input.record.or(adopted.as_ref()).filter(|record| {
        !input
            .catalog
            .is_some_and(|catalog| catalog.superseded(record.issued_at_ms))
            && overtaken.is_none()
    });
    let describes = record.is_some_and(|record| {
        record.describes(
            input.hosted,
            input.redundant,
            input.desired_aarnn_depth,
            input.neuron_model,
            input.learning_rule,
        )
    });
    // The node runs the issued load, or still runs the live state an issued
    // placement-only change applies to.
    let runs_record = record.is_some_and(|record| input.reported == Some(record.fingerprint));
    let healthy = runs_record
        || record.is_some_and(|record| {
            input
                .reported
                .is_some_and(|reported| record.runs_live_state(reported))
        });
    let active = input.active();
    let mut warning = overtaken.map(|(layer, source)| {
        format!(
            "{ALERT_PREFIX}its live state of layer {layer} is behind the backup {source} wrote since its load: restored"
        )
    });
    if let Some(record) = record {
        if describes && runs_record {
            if active.is_empty()
                && input.copy_refresh_slot_free
                && input.copy_refresh_after.is_some_and(|after| {
                    input.now_ms.saturating_sub(record.issued_at_ms) >= after.as_millis() as u64
                })
                && let Some(catalog) = input.catalog
                && let Some(entry) = catalog.restore_point_for(input.hosted).or_else(|| {
                    catalog
                        .best_partial_restore_point(input.hosted)
                        .map(|(entry, _)| entry)
                })
                && record.backup_seq.is_none_or(|seq| entry.seq > seq)
            {
                return input.record_for(
                    PlannedSource::Backup(entry.clone()),
                    LoadReason::CopyRefresh,
                    None,
                );
            }
            return LoadPlan::Ready {
                fingerprint: record.fingerprint,
            };
        }
        if describes && input.queued == Some(record.fingerprint) {
            return LoadPlan::Queued {
                fingerprint: record.fingerprint,
            };
        }
        let live = record.active();
        let base = input.reported.unwrap_or(record.fingerprint);
        if healthy && !live.is_empty() {
            let reason = if adopted.is_some() {
                LoadReason::AdoptLiveState
            } else {
                LoadReason::KeepLiveState
            };
            return input.placement_only(record, base, reason, None);
        }
        if healthy && active.is_empty() {
            // A warm copy that stays warm: its held state is kept (a copy
            // refresh replaces it when one is due).
            return input.placement_only(record, base, LoadReason::KeepLiveState, None);
        }
    }
    let warm_only = active.is_empty();
    let load_layers = if warm_only {
        input.hosted.to_vec()
    } else {
        active
    };
    if let Some(catalog) = input.catalog {
        if let Some(entry) = catalog.restore_point_for(&load_layers) {
            return input.record_for(
                PlannedSource::Backup(entry.clone()),
                LoadReason::Restore,
                warning,
            );
        }
        if let Some((entry, replicas)) = catalog.best_partial_restore_point(&load_layers) {
            let note = format!(
                "layers {load_layers:?} have different restore points ({}): loading backup {} (authoritative for {:?}); layers {replicas:?} come from its replicas (per-layer assembly into one runner is M4){}",
                catalog.describe_restore_points(&load_layers),
                entry.seq,
                entry.layers,
                if warm_only {
                    "; a warm copy, which is never a restore point"
                } else {
                    ""
                }
            );
            // A warm copy of a network with several owners always spans
            // their lines: expected, and nothing is lost (it is never backed
            // up). Active layers from replicas lose their line: a warning.
            let warning = match warning {
                Some(warning) => format!("{warning}; {note}"),
                None if warm_only => format!("{NOTE_PREFIX}{note}"),
                None => note,
            };
            return input.record_for(
                PlannedSource::Backup(entry.clone()),
                LoadReason::Restore,
                Some(warning),
            );
        }
        let note = format!(
            "no owner backup holds layers {load_layers:?}: loading the held payload (the pre-D7 source)"
        );
        warning = Some(warning.map_or(note.clone(), |warning| format!("{warning}; {note}")));
    }
    if input.held_empty {
        let left = if input.record.is_none() && !input.reported_layers_owned {
            "; it keeps running what it runs: adopting it would stop the only live copy of layers it reports whose planned owners do not run them"
        } else {
            ""
        };
        return LoadPlan::Unavailable {
            warning: format!(
                "no owner backup holds layers {load_layers:?} and the orchestrator holds no payload: nothing is loaded{left}"
            ),
        };
    }
    input.record_for(PlannedSource::Held, LoadReason::Restore, warning)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A network id never resolves to the store root or outside it.
    #[test]
    fn every_network_id_names_one_directory_under_the_root() {
        let root = Path::new("/srv/owner-backups");
        for (network_id, expected) in [
            ("", "_"),
            (".", "_."),
            ("..", "_.."),
            ("...", "..."),
            ("../etc", ".._etc"),
            ("a/../..", "a_.._.."),
            ("shared_brain_1", "shared_brain_1"),
            ("fly.v2", "fly.v2"),
            // Never the archive of retired generations, sanitised or not.
            ("_retired", "__retired"),
            ("#retired", "__retired"),
            ("_retired_", "_retired_"),
        ] {
            let dir = network_dir(root, network_id);
            assert_eq!(dir, root.join(expected), "{network_id:?}");
            assert_eq!(dir.parent(), Some(root), "{network_id:?}");
            assert_eq!(
                dir.components().count(),
                root.components().count() + 1,
                "{network_id:?}"
            );
            assert!(
                matches!(
                    dir.components().next_back(),
                    Some(std::path::Component::Normal(_))
                ),
                "{network_id:?}"
            );
        }
    }

    fn entry(seq: u64, layers: &[u32], written_at_ms: u64) -> BackupEntry {
        BackupEntry {
            seq,
            file: backup_file_name(seq, layers),
            layers: layers.to_vec(),
            step: seq * 100,
            sim_time_ms: seq as f64,
            written_at_ms,
            confirmed_at_ms: 0,
            bytes: 10,
            sha256: String::new(),
            load_seed: seq,
            source_node: format!("node-{seq}"),
            invalid: false,
            aarnn_depth: None,
            load_memory_bytes: None,
            current_load_memory_bytes: None,
            load_memory_model: None,
            point_reconstruction: None,
            reset_lineage_ms: None,
            delta: None,
            round: None,
            extra: BTreeMap::new(),
        }
    }

    /// An issued Reset's marker (stamp, catalog position), as
    /// `DistributedNode::record_reset` and the settle after the issue
    /// write it.
    fn issued_marker(network_id: &str, stamp: u64, catalog_seq: u64) -> ResetMarker {
        ResetMarker::recorded(network_id, stamp, "orch", catalog_seq, 0).issued(catalog_seq, 0)
    }

    fn issued_reset(stamp: u64, catalog_seq: u64) -> ResetStatus {
        ResetStatus::Issued { stamp, catalog_seq }
    }

    fn catalog(entries: Vec<BackupEntry>) -> BackupCatalog {
        let mut catalog = BackupCatalog::new("net");
        for entry in entries {
            catalog.record(entry);
        }
        catalog
    }

    /// An entry's cheaper figure is declared only by the build whose load
    /// path it was estimated for. Any other build, an older one rolled back
    /// to or a newer one with more bits, reads the legacy figure, in the
    /// field every release reads.
    #[test]
    fn an_entry_declares_its_current_peak_only_for_its_own_model() {
        use crate::runner::LOAD_MEMORY_MODEL_CURRENT;
        let peaks = SnapshotLoadPeaks {
            legacy: 45 << 30,
            current: 6 << 30,
            reconstruction: Default::default(),
        };
        let mut written = entry(1, &[0], 1);
        written.set_load_memory(Some(peaks));
        assert_eq!(written.load_memory_bytes, Some(peaks.legacy));
        assert_eq!(written.current_load_memory_bytes, Some(peaks.current));
        assert_eq!(written.load_memory_model, Some(LOAD_MEMORY_MODEL_CURRENT));
        assert_eq!(
            written.load_memory_bytes_for_this_build(),
            Some(peaks.current)
        );

        // A newer build's figure, estimated for a path with a bit this build
        // lacks, may be below this build's path.
        let newer = BackupEntry {
            load_memory_model: Some(LOAD_MEMORY_MODEL_CURRENT | 1 << 30),
            ..written.clone()
        };
        assert_eq!(newer.load_memory_bytes_for_this_build(), Some(peaks.legacy));
        // An older build's (fewer bits) is not this path's either.
        let older = BackupEntry {
            load_memory_model: Some(0),
            ..written.clone()
        };
        assert_eq!(older.load_memory_bytes_for_this_build(), Some(peaks.legacy));

        // What a release from before the model reads from the same entry:
        // `load_memory_bytes`, the legacy peak, safe for its own workers.
        #[derive(Deserialize)]
        struct OlderRelease {
            #[serde(default)]
            load_memory_bytes: Option<u64>,
        }
        let json = serde_json::to_string(&written).expect("entry json");
        let read: OlderRelease = serde_json::from_str(&json).expect("an older release reads it");
        assert_eq!(read.load_memory_bytes, Some(peaks.legacy));

        written.set_load_memory(None);
        assert_eq!(written.load_memory_bytes_for_this_build(), None);
        assert_eq!(written.load_memory_model, None);
    }

    /// An entry an older release wrote (no current figure, no model) parses,
    /// and its one figure is the legacy path's, as it was estimated.
    #[test]
    fn an_older_catalog_entry_reads_its_peak_as_the_legacy_one() {
        let mut json = serde_json::to_value(entry(4, &[0, 1], 9)).expect("entry json");
        let object = json.as_object_mut().expect("an object");
        assert!(!object.contains_key("current_load_memory_bytes"));
        assert!(!object.contains_key("load_memory_model"));
        object.insert("load_memory_bytes".to_owned(), (7u64 << 30).into());
        let read: BackupEntry = serde_json::from_value(json).expect("an older entry parses");
        assert_eq!(read.load_memory_bytes_for_this_build(), Some(7 << 30));
        assert_eq!(read.current_load_memory_bytes, None);

        let bare: BackupEntry =
            serde_json::from_value(serde_json::to_value(entry(5, &[0], 9)).expect("entry json"))
                .expect("an entry without peaks parses");
        assert_eq!(bare.load_memory_bytes_for_this_build(), None);
    }

    #[test]
    fn each_layer_restores_from_its_newest_authoritative_backup() {
        // Two owners: {0, 1} and {2}; then {0, 1} again.
        let catalog = catalog(vec![
            entry(1, &[0, 1], 1_000),
            entry(2, &[2], 2_000),
            entry(3, &[0, 1], 3_000),
        ]);
        assert_eq!(catalog.latest_for_layer(0).map(|e| e.seq), Some(3));
        assert_eq!(catalog.latest_for_layer(2).map(|e| e.seq), Some(2));
        assert_eq!(catalog.restore_point_for(&[0, 1]).map(|e| e.seq), Some(3));
        assert_eq!(catalog.restore_point_for(&[1]).map(|e| e.seq), Some(3));
        assert_eq!(catalog.restore_point_for(&[2]).map(|e| e.seq), Some(2));
        // Spanning two owners' groups: no single restore point.
        assert_eq!(catalog.restore_point_for(&[1, 2]), None);
        let (best, replicas) = catalog.best_partial_restore_point(&[0, 1, 2]).unwrap();
        assert_eq!((best.seq, replicas), (3, vec![2]));
        assert_eq!(catalog.primary(3).map(|e| e.seq), Some(3));
        assert_eq!(catalog.restore_point_for(&[]), None);
        assert_eq!(catalog.restore_point_for(&[7]), None);
    }

    #[test]
    fn a_repartition_moves_restore_points_with_the_layers() {
        // {0, 1} saved together, then the placement split them.
        let catalog = catalog(vec![
            entry(1, &[0, 1], 1_000),
            entry(2, &[1], 2_000),
            entry(3, &[0], 3_000),
        ]);
        assert_eq!(catalog.restore_point_for(&[0, 1]), None);
        assert_eq!(catalog.restore_point_for(&[0]).map(|e| e.seq), Some(3));
        assert_eq!(catalog.restore_point_for(&[1]).map(|e| e.seq), Some(2));
    }

    #[test]
    fn invalid_entries_are_never_selected() {
        let mut catalog = catalog(vec![entry(1, &[0], 1_000), entry(2, &[0], 2_000)]);
        assert!(catalog.invalidate(2));
        assert!(!catalog.invalidate(2));
        assert_eq!(catalog.restore_point_for(&[0]).map(|e| e.seq), Some(1));
        assert!(catalog.invalidate(1));
        assert_eq!(catalog.restore_point_for(&[0]), None);
    }

    #[test]
    fn worst_age_is_the_oldest_restore_point() {
        let catalog = catalog(vec![entry(1, &[0, 1], 1_000), entry(2, &[2], 5_000)]);
        assert_eq!(catalog.worst_age_ms(3, 10_000), (Some(9_000), vec![]));
        assert_eq!(catalog.worst_age_ms(4, 10_000), (Some(9_000), vec![3]));
        assert_eq!(
            BackupCatalog::new("x").worst_age_ms(2, 10),
            (None, vec![0, 1])
        );
    }

    #[test]
    fn pruning_keeps_restore_points_generations_and_pinned_files() {
        let mut catalog = catalog(vec![
            entry(1, &[0, 1], 1),
            entry(2, &[2], 2),
            entry(3, &[0, 1], 3),
            entry(4, &[0, 1], 4),
            entry(5, &[0, 1], 5),
        ]);
        let dropped = catalog.prune(2, &HashSet::from([1]));
        assert_eq!(dropped.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3]);
        assert_eq!(
            catalog.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 4, 5]
        );
        // The only backup of layer 2 is always kept.
        let dropped = catalog.prune(1, &HashSet::new());
        assert_eq!(
            dropped.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 4]
        );
        assert_eq!(catalog.restore_point_for(&[2]).map(|e| e.seq), Some(2));
    }

    /// Follow-up 9: a Reset replaces the earlier backups, scoped to the
    /// backups older than it by lineage, not by time: an export the owner
    /// took before it applied the Reset is written after the Reset was
    /// issued, and is no restore point either. The first backup of the
    /// state the Reset built is.
    #[test]
    fn a_reset_keeps_only_backups_of_the_state_it_built_as_restore_points() {
        const RESET: u64 = 4_500;
        let mut catalog = two_owner_catalog();
        assert_eq!(catalog.reset_in_force(), None);
        catalog.reset = issued_reset(RESET, catalog.next_seq);
        assert_eq!(catalog.reset_in_force(), Some(RESET));
        // The owner's export from before it applied the Reset (a release
        // that records lineage: never Reset).
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(0),
            ..entry(5, &[0, 1], 5_000)
        });
        for layer in 0..3 {
            assert_eq!(catalog.latest_for_layer(layer), None, "layer {layer}");
        }
        assert_eq!(catalog.restore_point_for(&[0, 1]), None);
        assert_eq!(catalog.best_partial_restore_point(&[0, 1, 2]), None);
        assert_eq!(catalog.primary(3), None);
        assert!(catalog.seed_placement(3).is_empty());
        assert_eq!(catalog.worst_age_ms(3, 6_000), (None, vec![0, 1, 2]));
        assert_eq!(catalog.uncertain_entries().count(), 0);
        // A node without live state is loaded from the held payload, which
        // it rebuilds as the Reset did: nothing from before the Reset.
        let (source, reason, ..) = {
            let (source, _, reason, warning) = issued(plan_load(&input(
                &[0, 1],
                &[],
                None,
                None,
                Some(&catalog),
                6_000,
            )));
            (source, reason, warning)
        };
        assert_eq!(source, PlannedSource::Held);
        let capable = ResetTarget {
            capable: true,
            lineage: None,
        };
        assert_eq!(
            catalog.reset_load(reason, &source, &[0, 1], capable),
            ResetLoad::Send {
                reset: RESET,
                mode: ResetHoldMode::Predates
            }
        );

        // The first backup of the state the Reset built.
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(RESET),
            ..entry(6, &[0, 1], 6_000)
        });
        assert_eq!(catalog.latest_for_layer(0).map(|entry| entry.seq), Some(6));
        assert_eq!(
            catalog.restore_point_for(&[0, 1]).map(|entry| entry.seq),
            Some(6)
        );
        assert_eq!(catalog.latest_for_layer(2), None, "layer 2 not yet");
        assert_eq!(catalog.primary(3).map(|entry| entry.seq), Some(6));
        let (source, _, reason, _) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            7_000,
        )));
        assert_eq!(seq_of(&source), Some(6));
        assert_eq!(
            catalog.reset_load(reason, &source, &[0, 1], capable),
            ResetLoad::Send {
                reset: RESET,
                mode: ResetHoldMode::ByLineage
            }
        );
        // A forced restore is adopted; a node that cannot hold to the
        // Reset gets nothing, nor a placement-only change to state whose
        // lineage it does not report.
        assert_eq!(
            catalog.reset_load(LoadReason::ForcedRestore, &source, &[0, 1], capable),
            ResetLoad::Send {
                reset: RESET,
                mode: ResetHoldMode::Adopt
            }
        );
        assert!(matches!(
            catalog.reset_load(
                reason,
                &source,
                &[0, 1],
                ResetTarget {
                    capable: false,
                    lineage: Some(RESET)
                }
            ),
            ResetLoad::Hold(_)
        ));
        assert!(matches!(
            catalog.reset_load(
                LoadReason::KeepLiveState,
                &PlannedSource::PlacementOnly,
                &[0, 1],
                capable
            ),
            ResetLoad::Hold(_)
        ));
        assert_eq!(
            catalog.reset_load(
                LoadReason::KeepLiveState,
                &PlannedSource::PlacementOnly,
                &[0, 1],
                ResetTarget {
                    capable: true,
                    lineage: Some(1)
                }
            ),
            ResetLoad::Send {
                reset: RESET,
                mode: ResetHoldMode::ByLineage
            }
        );
        // Backups from before it keep their generations until newer ones
        // replace them, as after a New (a forced restore may undo it).
        catalog.prune(DEFAULT_GENERATIONS, &HashSet::new());
        assert!(catalog.entry(5).is_some() && catalog.entry(4).is_some());

        // A later Reset replaces that backup too, and is stamped above
        // every lineage the backups record.
        catalog.reset = issued_reset(8_000, catalog.next_seq);
        assert_eq!(catalog.latest_for_layer(0), None);
        assert_eq!(catalog.next_reset_floor(), 8_001);
        catalog.reset = ResetStatus::None;
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(9_000),
            ..entry(7, &[0, 1], 7_000)
        });
        assert_eq!(catalog.next_reset_floor(), 9_001);
        // With no Reset in force a load carries none. The held payload is
        // then taken as never Reset; a backup of the network's own state
        // that records a Reset keeps it (round 6, N1: should that Reset be
        // issued again, the state is its own, never rebuilt by it).
        assert_eq!(
            catalog.reset_load(reason, &PlannedSource::Held, &[0, 1], capable),
            ResetLoad::Send {
                reset: 0,
                mode: ResetHoldMode::Predates
            }
        );
        assert_eq!(
            catalog.reset_load(reason, &source, &[0, 1], capable),
            ResetLoad::Send {
                reset: 0,
                mode: ResetHoldMode::ByLineage
            }
        );
    }

    /// Follow-up 9: a warm copy is never refreshed from a backup of the
    /// state before a Reset, however recently it was written.
    #[test]
    fn a_warm_copy_is_never_refreshed_from_before_a_reset() {
        const RESET: u64 = 1_500;
        let all = [0u32, 1];
        let mut catalog = catalog(vec![entry(1, &[0, 1], 1_000)]);
        let (_, record, ..) = issued(plan_load(&input(
            &all,
            &all,
            None,
            None,
            Some(&catalog),
            1_000,
        )));
        let fp = Some(record.fingerprint);
        catalog.reset = issued_reset(RESET, catalog.next_seq);
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(0),
            ..entry(2, &[0, 1], 2_000)
        });
        let later = 1_000 + 1_800_000;
        assert_eq!(
            plan_load(&input(&all, &all, Some(&record), fp, Some(&catalog), later)),
            LoadPlan::Ready {
                fingerprint: record.fingerprint
            },
            "its copy is kept"
        );
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(RESET),
            ..entry(3, &[0, 1], 3_000)
        });
        let (source, _, reason, _) = issued(plan_load(&input(
            &all,
            &all,
            Some(&record),
            fp,
            Some(&catalog),
            later,
        )));
        assert_eq!(
            (seq_of(&source), reason),
            (Some(3), LoadReason::CopyRefresh)
        );
    }

    /// Review finding 6: a New, a configuration update or an import lifts
    /// the Reset in force without moving the replacement time to the
    /// Reset's stamp. A stamp from an orchestrator whose clock ran ahead
    /// would otherwise make every load a later orchestrator issues look
    /// superseded, and be reissued every pass. A later Reset is still
    /// stamped above both, and the lift survives a restart.
    #[test]
    fn a_replacement_lifts_a_reset_without_moving_the_replacement_time() {
        let root = std::env::temp_dir().join(format!("nm-reset-lift-{}", fastrand::u64(..)));
        let config = OwnerBackupConfig::with_root(root.clone());
        let (mut store, errors) = OwnerBackupStore::open(config.clone());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(store.next_reset_floor("net"), 1);
        // A Reset stamped far ahead of this orchestrator's clock.
        let marker = record_reset_marker(
            &root,
            &ResetMarker::recorded("net", 9_000_000, "ahead", 1, 0),
        )
        .unwrap();
        let settled = store.note_reset(&marker);
        assert!(
            settle_reset_marker(&root, "net", 9_000_000, &ResetSettlement::Issued(settled))
                .unwrap()
        );
        assert_eq!(store.reset_in_force("net"), Some(9_000_000));
        assert_eq!(store.next_reset_floor("net"), 9_000_001);
        store
            .mark_replaced("net", 5_000)
            .expect("catalog write")
            .write()
            .unwrap();
        assert_eq!(store.reset_in_force("net"), None);
        let catalog = &store.catalogs["net"];
        assert_eq!(catalog.replaced_at_ms, 5_000, "never raised to the stamp");
        assert_eq!(catalog.reset, ResetStatus::Lifted { stamp: 9_000_000 });
        // A load this orchestrator issues after the replacement is current.
        assert!(!catalog.superseded(6_000));
        assert!(catalog.superseded(4_000));
        assert_eq!(catalog.next_reset_floor(), 9_000_001);
        // The marker says it was lifted: a restarted orchestrator agrees.
        let (store, errors) = OwnerBackupStore::open(config.clone());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(store.reset_in_force("net"), None);
        assert_eq!(store.catalogs["net"].replaced_at_ms, 5_000);
        assert_eq!(store.next_reset_floor("net"), 9_000_001);
        assert!(!store.catalogs["net"].superseded(6_000));

        // A replacement an older release wrote (it knows no marker) lifts
        // it too: the catalog's replacement is later than the marker's.
        write_reset_marker(&root, &issued_marker("old", 7_000, 1)).unwrap();
        let mut replaced = BackupCatalog::new("old");
        replaced.replaced_at_ms = 3_000;
        save_catalog(&root, &replaced).unwrap();
        let (store, _) = OwnerBackupStore::open(config.clone());
        assert_eq!(store.reset_in_force("old"), None);
        assert_eq!(store.next_reset_floor("old"), 7_001);

        // A marker that cannot be read is lifted, and stamps a floor.
        save_catalog(&root, &BackupCatalog::new("other")).unwrap();
        std::fs::write(reset_marker_path(&root, "other"), "{ not json").unwrap();
        let (mut other, _) = OwnerBackupStore::open(config.clone());
        assert!(matches!(
            other.catalogs["other"].reset,
            ResetStatus::Unknown(_)
        ));
        other
            .mark_replaced("other", 5_000)
            .expect("catalog write")
            .write()
            .unwrap();
        assert_eq!(other.reset_in_force("other"), None);
        assert_eq!(other.reset_hold("other"), None);
        assert_eq!(other.catalogs["other"].replaced_at_ms, 5_000);
        let (other, errors) = OwnerBackupStore::open(config);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(other.reset_hold("other"), None);
        assert_eq!(other.next_reset_floor("other"), 5_001);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 1: the Reset marker is written beside the catalog,
    /// never in it, and read with it: an orchestrator that takes over from
    /// the store knows the Reset, also of a network with no backup yet. A
    /// transient read error is retried; one that persists, or a marker that
    /// does not decode, leaves the Reset not known: every load of the
    /// network is held (none is stamped, so none rebuilds anything),
    /// nothing is pruned, and once it reads again it is in force.
    #[test]
    fn a_reset_marker_not_read_holds_its_loads_until_it_is_read() {
        let root = std::env::temp_dir().join(format!("nm-reset-marker-{}", fastrand::u64(..)));
        let config = OwnerBackupConfig::with_root(root.clone());
        save_catalog(&root, &catalog(vec![entry(1, &[0], 1_000)])).unwrap();
        let path = write_reset_marker(&root, &issued_marker("net", 2_000, 2)).unwrap();
        assert_eq!(path, reset_marker_path(&root, "net"));
        write_reset_marker(&root, &issued_marker("fresh", 3_000, 1)).unwrap();

        let (store, errors) = OwnerBackupStore::open(config.clone());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(store.reset_in_force("net"), Some(2_000));
        assert_eq!(store.catalogs["net"].latest_for_layer(0), None);
        assert_eq!(store.reset_in_force("fresh"), Some(3_000));
        assert!(store.catalogs["fresh"].entries.is_empty());
        let read = read_catalog(&root, "net").unwrap().unwrap();
        assert_eq!(read.reset_in_force(), Some(2_000));
        // A catalog write never carries it, nor drops it.
        save_catalog(&root, &store.catalogs["net"]).unwrap();
        let text = std::fs::read_to_string(catalog_path(&root, "net")).unwrap();
        assert!(!text.contains("reset"), "{text}");
        assert_eq!(
            read_catalog(&root, "net")
                .unwrap()
                .unwrap()
                .reset_in_force(),
            Some(2_000)
        );

        // A transient error (an NFS EIO) is retried.
        read_faults::inject(&path, STORE_READ_ATTEMPTS - 1);
        let (store, errors) = OwnerBackupStore::open(config.clone());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(read_faults::pending(&path), 0);
        assert_eq!(store.reset_in_force("net"), Some(2_000));

        // One that persists: not known, never a guess.
        read_faults::inject(&path, u32::MAX);
        let (mut store, errors) = OwnerBackupStore::open(config.clone());
        assert_eq!(errors.len(), 1, "{errors:?}");
        let catalog = &store.catalogs["net"];
        assert!(matches!(catalog.reset, ResetStatus::Unknown(_)));
        assert_eq!(catalog.reset_in_force(), None);
        assert!(catalog.reset_hold().is_some());
        assert!(store.reset_hold("net").is_some());
        let target = ResetTarget {
            capable: true,
            lineage: Some(2_000),
        };
        for (reason, source) in [
            (LoadReason::Restore, PlannedSource::Held),
            (
                LoadReason::Restore,
                PlannedSource::Backup(entry(1, &[0], 1_000)),
            ),
            (LoadReason::KeepLiveState, PlannedSource::PlacementOnly),
            (LoadReason::AdoptLiveState, PlannedSource::PlacementOnly),
        ] {
            assert!(
                matches!(
                    store.reset_load("net", reason, &source, &[0], target),
                    ResetLoad::Hold(_)
                ),
                "{reason:?} {source:?}"
            );
        }
        // Round 2: but an operator's forced restore, the way out of the
        // hold, loads the backup they chose as it is, rebuilding nothing
        // (round 4: adopted, recording no Reset).
        assert_eq!(
            store.reset_load(
                "net",
                LoadReason::ForcedRestore,
                &PlannedSource::Backup(entry(1, &[0], 1_000)),
                &[0],
                target
            ),
            ResetLoad::Send {
                reset: 0,
                mode: ResetHoldMode::Adopt
            }
        );
        // Nothing from before the hold is pruned meanwhile, and each line
        // of state taken during it keeps its newest backups.
        let catalog = store.catalogs.get_mut("net").unwrap();
        for seq in 2..6 {
            catalog.record(BackupEntry {
                reset_lineage_ms: Some(2_000),
                ..entry(seq, &[0], seq * 1_000)
            });
        }
        assert!(catalog.prune(1, &HashSet::new()).is_empty());
        // Read again once it reads: in force, nothing guessed meanwhile.
        read_faults::inject(&path, 0);
        let read = read_catalog(&root, "net").unwrap().unwrap();
        assert_eq!(read.reset_in_force(), Some(2_000));

        // A marker that does not decode, or names another network, is as
        // unknown: the network's start goes on, its loads hold.
        std::fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            read_catalog(&root, "net").unwrap().unwrap().reset,
            ResetStatus::Unknown(_)
        ));
        assert!(startup_restore_path(&config, "net").is_ok());
        write_reset_marker(&root, &issued_marker("other", 2_000, 1)).unwrap();
        std::fs::rename(
            reset_marker_path(&root, "other"),
            reset_marker_path(&root, "net"),
        )
        .unwrap();
        let (store, _) = OwnerBackupStore::open(config.clone());
        assert!(store.reset_hold("net").is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    /// An entry of layers `layers` written by `node`, of the state the
    /// Reset `lineage` built.
    fn entry_of(seq: u64, layers: &[u32], node: &str, lineage: Option<u64>) -> BackupEntry {
        BackupEntry {
            source_node: node.to_owned(),
            reset_lineage_ms: lineage,
            ..entry(seq, layers, 1_000 + seq)
        }
    }

    fn seqs(catalog: &BackupCatalog) -> Vec<u64> {
        catalog.entries.iter().map(|entry| entry.seq).collect()
    }

    /// Round 2, N2: while a network's Reset is not known nothing tells a
    /// restore point from a backup to drop, so every backup from before the
    /// hold is kept; but the owners' backups go on every interval, so those
    /// taken during the hold are rotated by line of state (layer group,
    /// node, lineage), the newest of each kept: the store stays bounded
    /// however long the hold lasts. Once it ends the usual rules apply.
    #[test]
    fn a_hold_rotates_the_backups_taken_during_it_and_keeps_the_rest() {
        let mut catalog = BackupCatalog::new("net");
        for seq in 1..=3 {
            catalog.record(entry_of(seq, &[0], "a", Some(0)));
        }
        catalog.reset = ResetStatus::Unknown("injected".to_owned());
        assert_eq!(catalog.hold_era_from(), Some(4), "the hold begins here");
        for seq in 4..=8 {
            catalog.record(entry_of(seq, &[0], "a", Some(0)));
        }
        for seq in 9..=11 {
            catalog.record(entry_of(seq, &[0], "b", None));
        }
        let mut broken = entry_of(12, &[0], "a", Some(0));
        broken.invalid = true;
        catalog.record(broken);
        let dropped = catalog.prune(2, &HashSet::from([4]));
        assert_eq!(seqs(&catalog), vec![1, 2, 3, 4, 7, 8, 10, 11]);
        assert_eq!(
            dropped.iter().map(|entry| entry.seq).collect::<Vec<_>>(),
            vec![5, 6, 9, 12]
        );
        // However many more are taken, each line keeps its newest two.
        for seq in 13..=40 {
            catalog.record(entry_of(seq, &[0], "a", Some(0)));
        }
        catalog.prune(2, &HashSet::new());
        assert_eq!(seqs(&catalog), vec![1, 2, 3, 10, 11, 39, 40]);
        // The hold ends: the usual rules, and the next one starts afresh.
        catalog.reset = ResetStatus::None;
        catalog.prune(2, &HashSet::new());
        assert_eq!(catalog.hold_from_seq, None);
        assert_eq!(seqs(&catalog), vec![39, 40]);
    }

    /// Round 2, N3: backups whose lineage is not known (a node runs state
    /// an older release loaded, and exports it every interval) are never
    /// restore points and never dropped by the restore points, but they are
    /// rotated by line too: the newest of each node's are kept, the store
    /// stays bounded.
    #[test]
    fn backups_of_unknown_lineage_are_rotated_never_all_kept() {
        const RESET: u64 = 5_000;
        let mut catalog = BackupCatalog::new("net");
        catalog.record(entry_of(1, &[0], "a", Some(0)));
        catalog.reset = issued_reset(RESET, catalog.next_seq);
        for seq in 2..=6 {
            catalog.record(entry_of(seq, &[0], "b", None));
        }
        assert_eq!(catalog.uncertain_entries().count(), 5);
        catalog.record(entry_of(7, &[0], "a", Some(RESET)));
        catalog.record(entry_of(8, &[0], "a", Some(RESET)));
        catalog.prune(2, &HashSet::new());
        assert_eq!(seqs(&catalog), vec![5, 6, 7, 8]);
        assert_eq!(catalog.latest_for_layer(0).map(|entry| entry.seq), Some(8));
    }

    /// Round 2, N1: an operator's forced restore is the way out of a hold:
    /// while the Reset is not known it loads the backup they chose as it
    /// is, with no Reset (nothing rebuilt); every other load still holds.
    /// Round 4: it is adopted (the node records no Reset, whatever the
    /// file's lineage, until the orchestrator stamps it with the Reset the
    /// hold resolves to), and so it is with no Reset in force; with one in
    /// force it is adopted as that Reset's state.
    #[test]
    fn a_forced_restore_loads_through_a_hold_and_rebuilds_nothing() {
        let backup = entry_of(1, &[0], "a", Some(7_000));
        let target = ResetTarget {
            capable: true,
            lineage: None,
        };
        for reset in [
            ResetStatus::Unknown("injected".to_owned()),
            ResetStatus::Recorded(ResetMarker::recorded("net", 9_000, "old", 1, 0)),
            ResetStatus::None,
            ResetStatus::Lifted { stamp: 9_000 },
        ] {
            let held = matches!(reset, ResetStatus::Unknown(_) | ResetStatus::Recorded(_));
            let mut catalog = BackupCatalog::new("net");
            catalog.record(backup.clone());
            catalog.reset = reset;
            assert_eq!(
                catalog.reset_load(
                    LoadReason::ForcedRestore,
                    &PlannedSource::Backup(backup.clone()),
                    &[0],
                    target
                ),
                ResetLoad::Send {
                    reset: 0,
                    mode: ResetHoldMode::Adopt
                }
            );
            for source in [PlannedSource::Backup(backup.clone()), PlannedSource::Held] {
                let load = catalog.reset_load(LoadReason::Restore, &source, &[0], target);
                assert_eq!(
                    matches!(&load, ResetLoad::Hold(why) if why.contains("To ")),
                    held,
                    "{load:?}"
                );
            }
        }
        let mut catalog = BackupCatalog::new("net");
        catalog.record(backup.clone());
        catalog.reset = ResetStatus::Issued {
            stamp: 9_000,
            catalog_seq: 1,
        };
        assert_eq!(
            catalog.reset_load(
                LoadReason::ForcedRestore,
                &PlannedSource::Backup(backup),
                &[0],
                target
            ),
            ResetLoad::Send {
                reset: 9_000,
                mode: ResetHoldMode::Adopt
            }
        );
    }

    /// Round 2: a hold that lasts is alerted when it begins and again every
    /// interval while it lasts, never only once.
    #[test]
    fn a_lasting_hold_is_alerted_again_every_interval() {
        let mut alerted = HashMap::new();
        let now = std::time::Instant::now();
        assert!(hold_alert_due(&mut alerted, "net", now));
        assert!(!hold_alert_due(&mut alerted, "net", now));
        assert!(!hold_alert_due(
            &mut alerted,
            "net",
            now + RESET_HOLD_ALERT_EVERY - std::time::Duration::from_secs(1)
        ));
        assert!(hold_alert_due(
            &mut alerted,
            "net",
            now + RESET_HOLD_ALERT_EVERY
        ));
        assert!(hold_alert_due(&mut alerted, "other", now));
    }

    /// Round 2: only a network's directory in the store root is read as
    /// one. A stray file, or a directory no network id names
    /// (`lost+found`), raises no hold and no error, whatever reading inside
    /// it gives.
    #[test]
    fn stray_entries_in_the_store_root_hold_nothing() {
        let root = std::env::temp_dir().join(format!("nm-store-stray-{}", fastrand::u64(..)));
        save_catalog(&root, &BackupCatalog::new("net")).unwrap();
        std::fs::write(root.join("notes.txt"), "not a network").unwrap();
        let lost = root.join("lost+found");
        std::fs::create_dir_all(&lost).unwrap();
        read_faults::inject(&lost.join(CATALOG_FILE), u32::MAX);
        let loaded = load_catalogs_holding(&root);
        read_faults::inject(&lost.join(CATALOG_FILE), 0);
        assert!(loaded.held.is_empty(), "{:?}", loaded.held);
        assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
        assert_eq!(loaded.catalogs.len(), 1);
        // A network's own directory that cannot be read still holds.
        read_faults::inject(&catalog_path(&root, "net"), u32::MAX);
        let loaded = load_catalogs_holding(&root);
        read_faults::inject(&catalog_path(&root, "net"), 0);
        assert!(loaded.held.contains_key("net"));
        let _ = std::fs::remove_dir_all(root);
    }

    /// Round 4: the store root's listing fails closed. A network's entry
    /// whose type cannot be told (EIO) may be its directory: it is held,
    /// never skipped, so its network's loads hold rather than go out with
    /// no catalog and no Reset. Read again, it registers; an entry held so
    /// that turns out to be no directory holds nothing.
    #[test]
    fn a_store_entry_whose_type_cannot_be_told_holds_its_network() {
        let root = std::env::temp_dir().join(format!("nm-store-eio-{}", fastrand::u64(..)));
        let mut real = BackupCatalog::new("net");
        real.record(entry(1, &[0], 1_000));
        save_catalog(&root, &real).unwrap();
        let directory = network_dir(&root, "net");
        read_faults::inject(&directory, 1);
        let loaded = load_catalogs_holding(&root);
        read_faults::inject(&directory, 0);
        assert!(loaded.held.contains_key("net"), "{:?}", loaded.held);
        assert!(
            loaded
                .catalogs
                .iter()
                .all(|catalog| catalog.network_id != "net")
        );
        assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
        let reread = read_catalog_dir(&root, "net")
            .unwrap()
            .expect("its catalog");
        assert_eq!(reread.entries.len(), 1);
        std::fs::write(root.join("notes.txt"), "not a network").unwrap();
        assert!(read_catalog_dir(&root, "notes.txt").unwrap().is_none());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Rounds 4 and 5 (finding 1): a forced restore sent while no Reset is
    /// known in force records the bound of the Resets it is taken to
    /// descend from ([`LoadSourceRecord::forced_reset_bound`]): a Reset
    /// below it (the one a hold resolves to) adopts it while the node runs
    /// it; every Reset recorded later is at or above it and never does,
    /// also after the orchestrator restarts (the bound is on disk, not
    /// cleared in memory by the Reset's issue).
    #[test]
    fn a_reset_issued_after_a_forced_restore_never_adopts_it_even_after_a_restart() {
        let root = std::env::temp_dir().join(format!("nm-forced-bound-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        save_catalog(&root, &BackupCatalog::new("net")).unwrap();
        let (mut store, errors) =
            OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert!(errors.is_empty(), "{errors:?}");
        let record = LoadSourceRecord {
            hosted: vec![0],
            redundant: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            seed: 1,
            fingerprint: 77,
            backup_seq: Some(3),
            issued_at_ms: 1,
            placement_base: None,
            authoritative: None,
            placement_chain: Vec::new(),
            promoted_at_ms: BTreeMap::new(),
            forced_seq: Some(3),
            forced_reset_bound: Some(10_000),
        };
        store.set_record("net", "a", record.clone());
        store.set_record(
            "net",
            "b",
            LoadSourceRecord {
                forced_reset_bound: None,
                ..record
            },
        );
        assert!(
            store.adopts("net", "a", 77, 9_000),
            "the Reset a hold resolves to"
        );
        assert!(!store.adopts("net", "a", 78, 9_000), "not what it runs");
        assert!(!store.adopts("net", "b", 77, 9_000), "no forced restore");
        assert!(!store.adopts("net", "a", 77, 10_000), "issued after it");
        assert!(store.referenced_seqs("net").contains(&3));
        // Every later Reset is stamped at or above the bound, and so is the
        // bound of a later forced restore (above a withdrawn Reset too).
        let floor = store.next_reset_floor("net");
        assert!(floor >= 10_000);
        assert!(store.forced_reset_bound("net", 5) >= floor);
        store.reset_withdrawn.insert(
            "net".to_owned(),
            ResetMarker::recorded("net", 20_000, "orch", 1, 0),
        );
        assert!(store.forced_reset_bound("net", 5) > 20_000);
        store.reset_withdrawn.clear();
        let errors = store.take_dirty_load_sources().unwrap().write();
        assert!(errors.is_empty(), "{errors:?}");
        // R2 is issued, and the orchestrator stops before anything else is
        // written: the one that takes over reads the bound, not a flag the
        // issue cleared in memory only, and never adopts R2.
        store.note_reset(&ResetMarker::recorded("net", floor, "orch", 1, 0));
        assert!(!store.adopts("net", "a", 77, floor));
        let (store, errors) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            store.record("net", "a").unwrap().forced_reset_bound,
            Some(10_000)
        );
        assert!(!store.adopts("net", "a", 77, floor));
        assert!(store.adopts("net", "a", 77, 9_000));
        assert!(store.next_reset_floor("net") >= 10_000);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Round 5 (finding 3): a store listing that fails part way (the
    /// listing stops at its first error) or at once is incomplete, never a
    /// store without the networks it missed: those hold, no replacement or
    /// fresh catalog is recorded over theirs, and once read (on its own, or
    /// by a listing that completes) each is registered with its load
    /// records.
    #[test]
    fn an_incomplete_store_listing_holds_the_networks_it_missed() {
        let root = std::env::temp_dir().join(format!("nm-listing-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let mut catalog = BackupCatalog::new("net");
        catalog.replaced_at_ms = 500;
        catalog.next_seq = 9;
        save_catalog(&root, &catalog).unwrap();
        let record = LoadSourceRecord {
            hosted: vec![0],
            redundant: Vec::new(),
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            seed: 1,
            fingerprint: 77,
            backup_seq: Some(3),
            issued_at_ms: 1,
            placement_base: None,
            authoritative: None,
            placement_chain: Vec::new(),
            promoted_at_ms: BTreeMap::new(),
            forced_seq: Some(3),
            forced_reset_bound: Some(10_000),
        };
        save_load_sources(&root, "net", &BTreeMap::from([("a".to_owned(), record)])).unwrap();
        let open_missing = || {
            read_faults::inject(&root, 1);
            let (store, errors) =
                OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
            read_faults::inject(&root, 0);
            assert!(
                errors.iter().any(|error| error.contains("in full")),
                "{errors:?}"
            );
            store
        };
        let mut store = open_missing();
        assert!(store.listing_error.is_some());
        assert!(store.catalogs.is_empty());
        assert!(store.catalog_unlisted("net"));
        assert!(store.reset_hold("net").is_some());
        assert!(matches!(
            store.reset_load(
                "net",
                LoadReason::Restore,
                &PlannedSource::Held,
                &[0],
                ResetTarget {
                    capable: true,
                    lineage: Some(0)
                }
            ),
            ResetLoad::Hold(_)
        ));
        assert!(
            store.mark_replaced("net", 1_000).is_none(),
            "no fresh catalog over the real one"
        );
        assert!(store.catalogs.is_empty());
        // One the store never had: read, found absent, no longer held.
        assert!(!store.install_read_catalog("other", None, NetworkFiles::default()));
        assert_eq!(store.catalog_unread("other"), None);
        // Read on its own: registered, with its load records.
        let read = read_catalog(&root, "net").unwrap();
        assert!(store.install_read_catalog("net", read, NetworkFiles::read(&root, "net")));
        assert_eq!(store.catalog_unread("net"), None);
        assert_eq!(store.catalogs["net"].next_seq, 9);
        assert_eq!(
            store.record("net", "a").unwrap().forced_reset_bound,
            Some(10_000)
        );
        // Or by a listing that completes.
        let mut store = open_missing();
        let loaded = load_catalogs_holding(&root);
        assert!(loaded.listing_error.is_none());
        let files = loaded
            .catalogs
            .iter()
            .map(|catalog| {
                (
                    catalog.network_id.clone(),
                    NetworkFiles::read(&root, &catalog.network_id),
                )
            })
            .collect();
        assert_eq!(store.install_listing(loaded, files), vec!["net".to_owned()]);
        assert!(store.listing_error.is_none());
        assert_eq!(store.reset_hold("net"), None);
        assert_eq!(store.catalogs["net"].replaced_at_ms, 500);
        assert!(store.record("net", "a").is_some());
        assert_eq!(store.catalog_unread("never-listed"), None, "complete: none");
        // A root that cannot be listed at all.
        let file = root.join("not-a-directory");
        std::fs::write(&file, b"x").unwrap();
        assert!(load_catalogs_holding(&file).listing_error.is_some());
        assert!(
            load_catalogs_holding(&root.join("missing"))
                .listing_error
                .is_none(),
            "a store not created yet has no networks"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Round 6: a replacement records the catalog position it was made
    /// at; the re-check's evidence leaves out backups below it, by position
    /// alone. The position is written with the catalog (a zero is not).
    #[test]
    fn a_replacement_records_its_catalog_position() {
        let mut catalog = catalog(vec![entry(1, &[0], 1_000), entry(2, &[0], 2_000)]);
        for entry in &mut catalog.entries {
            entry.reset_lineage_ms = Some(9_000);
        }
        assert!(
            !serde_json::to_string(&catalog)
                .unwrap()
                .contains("replaced_at_seq")
        );
        assert_eq!(catalog.lineage_evidence_since_replacement().count(), 2);
        let mut store = OwnerBackupStore::open(OwnerBackupConfig::with_root(
            std::env::temp_dir().join(format!("nm-replaced-seq-{}", fastrand::u64(..))),
        ))
        .0;
        store.catalogs.insert("net".to_owned(), catalog);
        let _ = store.mark_replaced("net", 500);
        let mut catalog = store.catalogs.remove("net").unwrap();
        assert_eq!(catalog.replaced_at_seq, 3);
        assert_eq!(catalog.lineage_evidence().count(), 2);
        assert_eq!(catalog.lineage_evidence_since_replacement().count(), 0);
        catalog.record(BackupEntry {
            reset_lineage_ms: Some(9_000),
            ..entry(3, &[0], 600)
        });
        assert_eq!(
            catalog
                .lineage_evidence_since_replacement()
                .map(|(_, entry)| entry.seq)
                .collect::<Vec<_>>(),
            vec![3]
        );
        let read: BackupCatalog =
            serde_json::from_str(&serde_json::to_string(&catalog).unwrap()).unwrap();
        assert_eq!(read.replaced_at_seq, 3);
    }

    /// Round 5 (finding 4): a Reset recorded over one still recorded (its
    /// withdrawal not yet written) keeps the whole chain of markers it
    /// replaced: withdrawing both puts the last issued Reset back, never
    /// none (which would make backups from before it restore points again).
    #[test]
    fn a_reset_recorded_over_a_recorded_one_keeps_the_whole_chain() {
        let root = std::env::temp_dir().join(format!("nm-chain-{}", fastrand::u64(..)));
        let r0 = ResetMarker::recorded("net", 1_000, "orch", 1, 0).issued(1, 0);
        write_reset_marker(&root, &r0).unwrap();
        let r1 =
            record_reset_marker(&root, &ResetMarker::recorded("net", 2_000, "orch", 1, 0)).unwrap();
        let r2 =
            record_reset_marker(&root, &ResetMarker::recorded("net", 3_000, "orch", 1, 0)).unwrap();
        assert_eq!(
            r2.previous
                .as_ref()
                .and_then(|r1| r1.previous.as_ref())
                .map(|r0| (r0.reset_issued_at_ms, r0.state)),
            Some((1_000, ResetMarkerState::Issued))
        );
        let read = |root: &Path| {
            read_reset_marker(&network_dir(root, "net"), Some("net"))
                .unwrap()
                .unwrap()
        };
        assert!(settle_reset_marker(&root, "net", 3_000, &ResetSettlement::Withdrawn).unwrap());
        assert_eq!(read(&root), r1, "R1, still recorded, with R0 behind it");
        assert!(settle_reset_marker(&root, "net", 2_000, &ResetSettlement::Withdrawn).unwrap());
        let back = read(&root);
        assert_eq!(
            (back.reset_issued_at_ms, back.state),
            (1_000, ResetMarkerState::Issued),
            "R0 back"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 3: a catalog that cannot be read is never replaced
    /// by an empty one in the store (the first backup would write it over
    /// the real catalog: its entries, replacement and applied forced
    /// restores). A transient error is retried; one that persists skips
    /// the directory, as before Resets were recorded, and holds it: the
    /// network's loads hold until it is read again.
    #[test]
    fn an_unreadable_catalog_is_held_never_replaced_by_an_empty_one() {
        let root = std::env::temp_dir().join(format!("nm-catalog-held-{}", fastrand::u64(..)));
        let config = OwnerBackupConfig::with_root(root.clone());
        let mut real = catalog(vec![entry(1, &[0], 1_000), entry(2, &[0], 2_000)]);
        real.replaced_at_ms = 500;
        real.forced_restores.push(AppliedForcedRestore {
            node: "node-1".to_owned(),
            seq: 1,
            applied_at_ms: 1_500,
            sha256: None,
            import: None,
        });
        save_catalog(&root, &real).unwrap();
        // Issued after the replacement at 500 (which it records).
        let marker =
            ResetMarker::recorded("net", 1_200, "orch", 2, 500).issued(2, real.replaced_at_ms);
        write_reset_marker(&root, &marker).unwrap();
        let path = catalog_path(&root, "net");

        read_faults::inject(&path, STORE_READ_ATTEMPTS - 1);
        let (store, errors) = OwnerBackupStore::open(config.clone());
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(store.catalogs["net"].entries.len(), 2, "retried");

        read_faults::inject(&path, u32::MAX);
        let (mut store, errors) = OwnerBackupStore::open(config.clone());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(!store.catalogs.contains_key("net"), "no empty catalog");
        assert!(store.reset_held_dirs.contains_key(&safe_name("net")));
        assert!(store.reset_hold("net").is_some());
        assert!(matches!(
            store.reset_load(
                "net",
                LoadReason::Restore,
                &PlannedSource::Held,
                &[0],
                ResetTarget {
                    capable: true,
                    lineage: Some(0)
                }
            ),
            ResetLoad::Hold(_)
        ));
        assert!(matches!(
            read_catalog(&root, "net"),
            Err(CatalogUnavailable::Unreadable(_))
        ));
        // Nothing is written over it meanwhile.
        assert!(store.catalog_write("net").is_none());
        // Read again: registered, no longer held; the real catalog intact.
        read_faults::inject(&path, 0);
        let read = read_catalog_dir(&root, &safe_name("net")).unwrap().unwrap();
        assert!(store.install_reread_catalog(&safe_name("net"), read, NetworkFiles::default()));
        assert!(store.reset_held_dirs.is_empty());
        assert_eq!(store.reset_hold("net"), None);
        let catalog = &store.catalogs["net"];
        assert_eq!(catalog.entries.len(), 2);
        assert_eq!(catalog.replaced_at_ms, 500);
        assert_eq!(catalog.forced_restores.len(), 1);
        assert_eq!(catalog.reset_in_force(), Some(1_200));

        // A catalog that does not decode beside a marker is held too, and
        // (round 5) so is one without a marker: skipped, its network would
        // load with no catalog and its next backup write over it.
        std::fs::write(&path, "{ not json").unwrap();
        let loaded = load_catalogs_holding(&root);
        assert!(loaded.held.contains_key(&safe_name("net")));
        std::fs::remove_file(reset_marker_path(&root, "net")).unwrap();
        let loaded = load_catalogs_holding(&root);
        assert!(loaded.held.contains_key(&safe_name("net")) && loaded.catalogs.is_empty());
        assert_eq!(loaded.errors.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 4 (catalogs): a release that predates lineage drops
    /// it when it rewrites the catalog. Rolled forward, the backups it
    /// dropped it from (and any it wrote) are not known to descend from the
    /// Reset or predate it: they are kept, never pruned, and no load of
    /// their layers restores or rebuilds anything, rather than all of them
    /// counting as older than the Reset and being wiped. The backups from
    /// before the Reset are still told by their sequence. And fields a newer
    /// release wrote are kept when this one rewrites the catalog.
    #[test]
    fn a_catalog_an_older_release_rewrote_holds_rather_than_wipes() {
        const RESET: u64 = 3_000;
        let root = std::env::temp_dir().join(format!("nm-catalog-older-{}", fastrand::u64(..)));
        let config = OwnerBackupConfig::with_root(root.clone());
        let mut written = catalog(vec![entry(1, &[0], 1_000)]);
        write_reset_marker(&root, &issued_marker("net", RESET, written.next_seq)).unwrap();
        for seq in 2..4 {
            written.record(BackupEntry {
                reset_lineage_ms: Some(RESET),
                ..entry(seq, &[0], seq * 1_000)
            });
        }
        save_catalog(&root, &written).unwrap();
        let (store, _) = OwnerBackupStore::open(config.clone());
        assert_eq!(
            store.catalogs["net"].latest_for_layer(0).map(|e| e.seq),
            Some(3)
        );
        // The older release's rewrite: no lineage, and its own backup.
        let mut older: serde_json::Value =
            serde_json::from_slice(&std::fs::read(catalog_path(&root, "net")).unwrap()).unwrap();
        for entry in older["entries"].as_array_mut().unwrap() {
            entry.as_object_mut().unwrap().remove("reset_lineage_ms");
        }
        older["entries"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(entry(4, &[0], 4_000)).unwrap());
        older["next_seq"] = 5.into();
        std::fs::write(catalog_path(&root, "net"), older.to_string()).unwrap();

        let (mut store, _) = OwnerBackupStore::open(config.clone());
        let catalog = store.catalogs.get_mut("net").unwrap();
        assert_eq!(catalog.reset_in_force(), Some(RESET));
        assert_eq!(
            catalog
                .uncertain_entries()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(
            catalog.lineage_of(catalog.entry(1).unwrap()),
            Some(ResetLineage::Predates)
        );
        assert_eq!(catalog.latest_for_layer(0), None);
        let target = ResetTarget {
            capable: true,
            lineage: Some(RESET),
        };
        assert!(matches!(
            catalog.reset_load(LoadReason::Restore, &PlannedSource::Held, &[0], target),
            ResetLoad::Hold(_)
        ));
        // A newer backup of the state the Reset built does not lift the
        // hold over the older ones, nor do they get pruned.
        for seq in 5..9 {
            catalog.record(BackupEntry {
                reset_lineage_ms: Some(RESET),
                ..entry(seq, &[0], seq * 1_000)
            });
        }
        let newest = catalog.entry(8).unwrap().clone();
        assert_eq!(
            catalog.reset_load(
                LoadReason::Restore,
                &PlannedSource::Backup(newest.clone()),
                &[0],
                target
            ),
            ResetLoad::Send {
                reset: RESET,
                mode: ResetHoldMode::ByLineage
            },
            "newer than every backup of a lineage not known"
        );
        let dropped = catalog.prune(1, &HashSet::new());
        assert!(
            dropped.iter().all(|e| ![2, 3, 4].contains(&e.seq)),
            "{dropped:?}"
        );
        for seq in [2, 3, 4, 8] {
            assert!(catalog.entry(seq).is_some(), "{seq}");
        }

        // Fields a newer release wrote are kept.
        let mut newer: serde_json::Value =
            serde_json::from_slice(&std::fs::read(catalog_path(&root, "net")).unwrap()).unwrap();
        newer["future_catalog_field"] = "kept".into();
        newer["entries"][0]["future_entry_field"] = 7.into();
        std::fs::write(catalog_path(&root, "net"), newer.to_string()).unwrap();
        let read = read_catalog(&root, "net").unwrap().unwrap();
        save_catalog(&root, &read).unwrap();
        let rewritten: serde_json::Value =
            serde_json::from_slice(&std::fs::read(catalog_path(&root, "net")).unwrap()).unwrap();
        assert_eq!(rewritten["future_catalog_field"], "kept");
        assert_eq!(rewritten["entries"][0]["future_entry_field"], 7);
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review finding 2 (markers): a Reset is recorded before any node is
    /// sent it, keeping the marker it replaced, then settled exactly once:
    /// issued, or withdrawn (the marker it replaced put back). A settle
    /// never lands over anything that replaced the recorded marker (a
    /// settle already made, a lift, a later Reset). One never settled holds
    /// the network's loads on the next start until it is known.
    #[test]
    fn a_recorded_reset_is_settled_once_and_never_over_a_later_one() {
        let root = std::env::temp_dir().join(format!("nm-reset-settle-{}", fastrand::u64(..)));
        let read = || read_reset_marker(&network_dir(&root, "net"), Some("net")).unwrap();
        // Over none: withdrawn, removed.
        let first =
            record_reset_marker(&root, &ResetMarker::recorded("net", 1_000, "o", 1, 0)).unwrap();
        assert_eq!(
            (first.state, first.previous.as_ref()),
            (ResetMarkerState::Recorded, None)
        );
        assert!(settle_reset_marker(&root, "net", 1_000, &ResetSettlement::Withdrawn).unwrap());
        assert_eq!(read(), None);
        // Over an issued Reset: withdrawn, that one is back.
        write_reset_marker(&root, &issued_marker("net", 2_000, 1)).unwrap();
        let second =
            record_reset_marker(&root, &ResetMarker::recorded("net", 3_000, "o", 4, 0)).unwrap();
        assert_eq!(
            second.previous.as_ref().map(|p| p.reset_issued_at_ms),
            Some(2_000)
        );
        let (store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert!(matches!(
            store.catalogs["net"].reset,
            ResetStatus::Recorded(_)
        ));
        assert!(store.reset_hold("net").is_some());
        assert!(matches!(
            store.reset_load(
                "net",
                LoadReason::KeepLiveState,
                &PlannedSource::PlacementOnly,
                &[0],
                ResetTarget {
                    capable: true,
                    lineage: Some(2_000)
                }
            ),
            ResetLoad::Hold(_)
        ));
        assert!(settle_reset_marker(&root, "net", 3_000, &ResetSettlement::Withdrawn).unwrap());
        assert_eq!(read(), Some(issued_marker("net", 2_000, 1)));
        // Issued: settled once; a later withdrawal finds nothing to settle.
        let third =
            record_reset_marker(&root, &ResetMarker::recorded("net", 4_000, "o", 5, 0)).unwrap();
        let issued = third.issued(6, 0);
        assert!(
            settle_reset_marker(
                &root,
                "net",
                4_000,
                &ResetSettlement::Issued(issued.clone())
            )
            .unwrap()
        );
        assert!(!settle_reset_marker(&root, "net", 4_000, &ResetSettlement::Withdrawn).unwrap());
        assert_eq!(read(), Some(issued));
        // Lifted meanwhile, or a later Reset recorded: nothing is settled.
        let fourth =
            record_reset_marker(&root, &ResetMarker::recorded("net", 5_000, "o", 7, 0)).unwrap();
        assert!(lift_reset_marker(&root, &ResetMarker::lifted("net", 5_000, 9)).unwrap());
        assert!(
            !settle_reset_marker(
                &root,
                "net",
                5_000,
                &ResetSettlement::Issued(fourth.issued(7, 0))
            )
            .unwrap()
        );
        assert_eq!(read().map(|m| m.state), Some(ResetMarkerState::Lifted));
        record_reset_marker(&root, &ResetMarker::recorded("net", 6_000, "o", 7, 9)).unwrap();
        assert!(!lift_reset_marker(&root, &ResetMarker::lifted("net", 5_500, 9)).unwrap());
        assert!(!settle_reset_marker(&root, "net", 5_000, &ResetSettlement::Withdrawn).unwrap());
        assert_eq!(read().map(|m| m.reset_issued_at_ms), Some(6_000));
        // Never recorded over a marker that cannot be read.
        std::fs::write(reset_marker_path(&root, "net"), "{ not json").unwrap();
        assert!(
            record_reset_marker(&root, &ResetMarker::recorded("net", 7_000, "o", 7, 9)).is_err()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// Follow-up 9 with retire (#204): a tombstone retires its directory,
    /// Reset marker included. `load_catalogs` skips it and `read_catalog`
    /// does not read its marker, even an unreadable one, so a network
    /// retired after a Reset (or before any backup) is never registered or
    /// held again from its marker.
    #[test]
    fn a_retired_networks_reset_marker_is_never_read() {
        let root = std::env::temp_dir().join(format!("nm-reset-retired-{}", fastrand::u64(..)));
        save_catalog(&root, &catalog(vec![entry(1, &[0], 1_000)])).unwrap();
        let marker = write_reset_marker(&root, &issued_marker("net", 2_000, 2)).unwrap();
        write_reset_marker(&root, &issued_marker("fresh", 3_000, 1)).unwrap();
        assert_eq!(load_catalogs(&root).0.len(), 2);
        // Retired: the tombstone (here unreadable, which retires as well),
        // then the catalog renamed.
        for network_id in ["net", "fresh"] {
            std::fs::write(tombstone_path(&root, network_id), "{ not json").unwrap();
        }
        assert!(retire_catalog(&root, &safe_name("net")).unwrap());
        let retired = || {
            let loaded = load_catalogs_holding(&root);
            assert!(loaded.catalogs.is_empty(), "{:?}", loaded.catalogs);
            assert!(loaded.errors.is_empty(), "{:?}", loaded.errors);
            assert!(loaded.held.is_empty(), "{:?}", loaded.held);
            assert_eq!(read_catalog(&root, "net").unwrap(), None);
            assert_eq!(read_catalog(&root, "fresh").unwrap(), None);
        };
        retired();
        std::fs::write(&marker, "{ not json").unwrap();
        retired();
        let _ = std::fs::remove_dir_all(root);
    }

    /// Follow-up 9: after a Reset, a restarted orchestrator holds the
    /// newest backup of the state it built; before there is one, the newest
    /// backup since the last replacement, for its configuration only (its
    /// loads rebuild), never the configured file. The lineage is read from
    /// each file; one that records none is not known.
    #[test]
    fn a_restart_after_a_reset_holds_a_backup_of_its_state_or_of_its_configuration() {
        let root = std::env::temp_dir().join(format!("nm-reset-startup-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let config = OwnerBackupConfig::with_root(root.clone());
        let register = |name: &str, lineage: Option<u64>, now_ms: u64| {
            let mut runner = crate::runner::Runner::new(
                crate::config::LIFParams::default(),
                crate::config::STDPParams::default(),
                crate::config::NetworkConfig::default(),
                crate::sim::NeuronModel::Aarnn,
                crate::sim::Learning::Aarnn,
            );
            runner.reset_lineage_ms = lineage;
            let source = root.join(format!("{name}.snapshot.json"));
            std::fs::write(&source, runner.export_network_json().unwrap()).unwrap();
            let entry = register_file(&root, "net", &source, &[0], "cpu-c", now_ms).unwrap();
            assert_eq!(entry.reset_lineage_ms, lineage, "read from the file");
            entry
        };
        let first = register("first", None, 1_000);
        let before = register("before", Some(0), 2_000);
        write_reset_marker(&root, &issued_marker("net", 3_000, before.seq + 1)).unwrap();
        // An export from before the owner applied it: not held as state.
        let late = register("late", Some(0), 4_000);
        assert!(late.seq > before.seq && first.seq < before.seq);
        assert_eq!(
            startup_restore_path(&config, "net"),
            Ok(Some(entry_path(&root, "net", &late))),
            "the newest since the last replacement, for its configuration"
        );
        let after = register("after", Some(3_000), 5_000);
        let newer_late = register("newer-late", Some(0), 6_000);
        assert!(newer_late.seq > after.seq);
        assert_eq!(
            startup_restore_path(&config, "net"),
            Ok(Some(entry_path(&root, "net", &after))),
            "the backup of the state the Reset built"
        );
        // A file that records no lineage written since: not known.
        let unknown = register("unknown", None, 7_000);
        let catalog = read_catalog(&root, "net").unwrap().unwrap();
        assert_eq!(
            catalog
                .uncertain_entries()
                .map(|e| e.seq)
                .collect::<Vec<_>>(),
            vec![unknown.seq]
        );
        assert_eq!(
            reread_entry_lineage(&root, "net", &unknown),
            Ok(None),
            "its file records none"
        );
        assert_eq!(reread_entry_lineage(&root, "net", &after), Ok(Some(3_000)));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn the_streaming_seed_matches_the_load_command_fingerprint_seed() {
        let payload = b"{\"net\":{}}".repeat(1000);
        let mut seed = LoadSeed::new(payload.len() as u64);
        for chunk in payload.chunks(333) {
            seed.update(chunk);
        }
        assert_eq!(
            seed.finish(),
            crate::distributed::network_load_command_fingerprint_seed(&payload)
        );
    }

    /// Review of #154 (third round): a catalog that exists but cannot be
    /// read or decoded is never a reason to restore from the configured
    /// file (an older checkpoint in place of the latest backup): the start
    /// waits for it. Only a network with no catalog, or no valid backup in
    /// it, keeps the pre-D7 path.
    #[test]
    fn an_unusable_catalog_never_falls_back_to_the_configured_file() {
        let root = std::env::temp_dir().join(format!("nm-catalog-unusable-{}", fastrand::u64(..)));
        let config = OwnerBackupConfig::with_root(root.clone());
        assert_eq!(
            startup_restore_path(&config, "net"),
            Ok(None),
            "no catalog: the pre-D7 path"
        );
        let path = catalog_path(&root, "net");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        assert!(matches!(
            startup_restore_path(&config, "net"),
            Err(CatalogUnavailable::Undecodable(_))
        ));
        std::fs::write(
            &path,
            serde_json::to_vec(&BackupCatalog::new("other")).unwrap(),
        )
        .unwrap();
        assert!(
            matches!(
                startup_restore_path(&config, "net"),
                Err(CatalogUnavailable::Undecodable(_))
            ),
            "another network's catalog"
        );
        // Reading a directory fails (EISDIR) as an unreadable file does.
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(matches!(
            startup_restore_path(&config, "net"),
            Err(CatalogUnavailable::Unreadable(_))
        ));
        std::fs::remove_dir(&path).unwrap();
        save_catalog(&root, &BackupCatalog::new("net")).unwrap();
        assert_eq!(
            startup_restore_path(&config, "net"),
            Ok(None),
            "no valid backup in it: the pre-D7 path"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn catalogs_round_trip_and_files_are_named_by_sequence_and_layers() {
        let root = std::env::temp_dir().join(format!("nm-catalog-{}", fastrand::u64(..)));
        let mut catalog = BackupCatalog::new("shared brain/1");
        let (seq, file) = catalog.reserve(&[1, 0]);
        assert_eq!((seq, file.as_str()), (1, "b00000001-l0-1.snapshot.json"));
        catalog.record(entry(seq, &[0, 1], 7));
        save_catalog(&root, &catalog).unwrap();
        assert!(root.join("shared_brain_1").join(CATALOG_FILE).exists());
        assert_eq!(
            load_catalog(&root, "shared brain/1").unwrap(),
            Some(catalog.clone())
        );
        assert_eq!(load_catalog(&root, "other").unwrap(), None);
        let (catalogs, errors) = load_catalogs(&root);
        assert_eq!((catalogs, errors.len()), (vec![catalog], 0));
        let mut records = BTreeMap::new();
        records.insert(
            "cpu-c".to_owned(),
            LoadSourceRecord {
                hosted: vec![0, 1],
                redundant: vec![],
                desired_aarnn_depth: 5,
                neuron_model: "aarnn".to_owned(),
                learning_rule: "aarnn".to_owned(),
                seed: 1,
                fingerprint: 2,
                backup_seq: Some(1),
                issued_at_ms: 3,
                placement_base: None,
                authoritative: None,
                placement_chain: vec![4],
                promoted_at_ms: BTreeMap::from([(1, 5)]),
                forced_seq: Some(6),
                forced_reset_bound: Some(7),
            },
        );
        save_load_sources(&root, "shared brain/1", &records).unwrap();
        assert_eq!(load_load_sources(&root, "shared brain/1"), records);
        let _ = std::fs::remove_dir_all(root);
    }

    const MODEL: &str = "aarnn";
    const HELD_SEED: u64 = 0xbeef;

    fn held_seed() -> u64 {
        HELD_SEED
    }

    fn input<'a>(
        hosted: &'a [u32],
        redundant: &'a [u32],
        record: Option<&'a LoadSourceRecord>,
        reported: Option<u64>,
        catalog: Option<&'a BackupCatalog>,
        now_ms: u64,
    ) -> LoadPlanInput<'a> {
        LoadPlanInput {
            hosted,
            redundant,
            desired_aarnn_depth: 5,
            neuron_model: MODEL,
            learning_rule: MODEL,
            record,
            reported,
            queued: None,
            held_seed: &held_seed,
            held_empty: false,
            forced: None,
            node_id: "node-3",
            reported_layers: &[],
            reported_layers_owned: true,
            catalog,
            copy_refresh_after: Some(std::time::Duration::from_secs(1800)),
            copy_refresh_slot_free: true,
            allow_placement_only: true,
            now_ms,
        }
    }

    fn issued(plan: LoadPlan) -> (PlannedSource, LoadSourceRecord, LoadReason, Option<String>) {
        match plan {
            LoadPlan::Issue {
                source,
                record,
                reason,
                warning,
            } => (source, record, reason, warning),
            other => panic!("expected a load, got {other:?}"),
        }
    }

    fn seq_of(source: &PlannedSource) -> Option<u64> {
        match source {
            PlannedSource::Held | PlannedSource::PlacementOnly => None,
            PlannedSource::Backup(entry) => Some(entry.seq),
        }
    }

    /// The shared brain today: cpu-c owns layers 0-1, cpu-a layer 2.
    fn two_owner_catalog() -> BackupCatalog {
        catalog(vec![
            entry(1, &[0, 1], 1_000),
            entry(2, &[2], 2_000),
            entry(3, &[0, 1], 3_000),
            entry(4, &[2], 4_000),
        ])
    }

    #[test]
    fn a_node_without_live_state_loads_its_layers_newest_authoritative_backup() {
        let catalog = two_owner_catalog();
        // A restarted owner (the record of its old load, nothing reported).
        let old = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            0,
        )))
        .1;
        let restarted = plan_load(&input(&[0, 1], &[], Some(&old), None, Some(&catalog), 9));
        let (source, record, reason, warning) = issued(restarted);
        assert_eq!(
            (seq_of(&source), reason, warning),
            (Some(3), LoadReason::Restore, None)
        );
        assert_eq!(record.backup_seq, Some(3));
        assert_eq!(record.seed, 3, "the backup's load seed");
        assert_eq!(
            record.fingerprint,
            crate::distributed::network_load_command_fingerprint_from_seed(
                3,
                &[0, 1],
                &[],
                5,
                MODEL,
                MODEL
            )
        );
        // The output stage restores from its own owner's backup.
        let (source, ..) = issued(plan_load(&input(&[2], &[], None, None, Some(&catalog), 9)));
        assert_eq!(seq_of(&source), Some(4));
        // A warm-only copy restores the restore point of its hosted layers.
        let (source, _, reason, _) =
            issued(plan_load(&input(&[2], &[2], None, None, Some(&catalog), 9)));
        assert_eq!((seq_of(&source), reason), (Some(4), LoadReason::Restore));
    }

    #[test]
    fn restores_place_layers_on_any_node_set() {
        // Backups taken on cpu-c and cpu-a restore onto gpu-a and cpu-d (D9):
        // only the layers matter, never the node a backup came from.
        let catalog = two_owner_catalog();
        for (hosted, expected) in [
            (&[0u32, 1][..], 3),
            (&[0][..], 3),
            (&[1][..], 3),
            (&[2][..], 4),
        ] {
            let (source, ..) = issued(plan_load(&input(
                hosted,
                &[],
                None,
                None,
                Some(&catalog),
                9,
            )));
            assert_eq!(seq_of(&source), Some(expected), "layers {hosted:?}");
        }
        // One node given every layer: the restore point of most of them,
        // loudly, with the replicas named.
        let (source, _, _, warning) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            None,
            None,
            Some(&catalog),
            9,
        )));
        assert_eq!(seq_of(&source), Some(3));
        assert!(
            warning
                .unwrap()
                .contains("layers [2] come from its replicas")
        );
    }

    /// 29 Dec 2026: a warm copy of every layer of a network with two owners
    /// loads one owner's file and runs the other's layers from its
    /// replicas, as an active load does, but logged as information (it is
    /// never a restore point and never backed up), naming each layer's
    /// restore point and whether they are of one backup round.
    #[test]
    fn a_warm_copy_spanning_owner_lines_is_noted_with_its_restore_points() {
        let mut catalog = two_owner_catalog();
        let (source, _, _, warning) = issued(plan_load(&input(
            &[0, 1, 2],
            &[0, 1, 2],
            None,
            None,
            Some(&catalog),
            9,
        )));
        assert_eq!(seq_of(&source), Some(3));
        let warning = warning.expect("noted");
        let note = warning.strip_prefix(NOTE_PREFIX).expect("information");
        assert!(
            note.contains("([0, 1] backup 3, [2] backup 4, not of one backup round)"),
            "{note}"
        );
        assert!(note.contains("layers [2] come from its replicas"), "{note}");
        // Backed up in one round: said so.
        for entry in &mut catalog.entries {
            if entry.seq >= 3 {
                entry.round = Some(5_000);
            }
        }
        assert_eq!(
            catalog.describe_restore_points(&[0, 1, 2]),
            "[0, 1] backup 3, [2] backup 4, one backup round (5000)"
        );
        // An owner of every layer from replicas: still a warning.
        let (_, _, _, warning) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            None,
            None,
            Some(&catalog),
            9,
        )));
        let warning = warning.expect("warned");
        assert!(!warning.starts_with(NOTE_PREFIX) && !warning.starts_with(ALERT_PREFIX));
        assert!(
            warning.contains("have different restore points"),
            "{warning}"
        );
    }

    #[test]
    fn a_newer_backup_never_reloads_a_healthy_worker() {
        let mut catalog = catalog(vec![entry(1, &[0, 1], 1_000)]);
        let (_, record, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            1,
        )));
        // The owner's own newer backup.
        let mut own = entry(2, &[0, 1], 2_000);
        own.source_node = "node-3".to_owned();
        catalog.record(own);
        assert_eq!(
            plan_load(&input(
                &[0, 1],
                &[],
                Some(&record),
                Some(record.fingerprint),
                Some(&catalog),
                99_000_000
            )),
            LoadPlan::Ready {
                fingerprint: record.fingerprint
            }
        );
        // A load still queued is waited for, not reissued.
        let mut queued = input(&[0, 1], &[], Some(&record), None, Some(&catalog), 5);
        queued.queued = Some(record.fingerprint);
        assert_eq!(
            plan_load(&queued),
            LoadPlan::Queued {
                fingerprint: record.fingerprint
            }
        );
    }

    #[test]
    fn a_running_owner_whose_placement_changes_keeps_its_live_state() {
        let catalog = two_owner_catalog();
        let (_, record, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            1,
        )));
        // cpu-a failed: cpu-c now also owns layer 2. It is sent no payload (a
        // placement-only change on the worker), and told layer 2 lags.
        let (source, moved, reason, warning) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&record),
            Some(record.fingerprint),
            Some(&catalog),
            5,
        )));
        assert_eq!(
            (&source, reason),
            (&PlannedSource::PlacementOnly, LoadReason::KeepLiveState)
        );
        assert_eq!(moved.seed, empty_payload_seed());
        assert_eq!(
            moved.seed,
            crate::distributed::network_load_command_fingerprint_seed(&[])
        );
        assert_eq!(
            (moved.backup_seq, moved.issued_at_ms, moved.placement_base),
            (Some(3), record.issued_at_ms, Some(record.fingerprint)),
            "the live state's origin and age are kept"
        );
        assert!(warning.unwrap().contains("newly owned layers [2]"));
        // Placement changes again before it applied the first: it still runs
        // the base state, so it is not reloaded.
        let (source, again, ..) = issued(plan_load(&input(
            &[0, 1],
            &[1],
            Some(&moved),
            Some(record.fingerprint),
            Some(&catalog),
            6,
        )));
        assert_eq!(source, PlannedSource::PlacementOnly);
        assert_eq!(again.placement_base, Some(record.fingerprint));
        // Its bytes were pruned (only its own newer backup is left): no
        // bytes are needed to keep the live state.
        let mut own = entry(5, &[0, 1], 5_000);
        own.source_node = "node-3".to_owned();
        let pruned = self::catalog(vec![own]);
        let (source, _, reason, _) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&record),
            Some(record.fingerprint),
            Some(&pruned),
            6,
        )));
        assert_eq!(
            (source, reason),
            (PlannedSource::PlacementOnly, LoadReason::KeepLiveState)
        );
        // Demoted to a warm copy, and a warm copy whose warm layers change:
        // placement-only too.
        let (source, demoted, ..) = issued(plan_load(&input(
            &[0, 1],
            &[0, 1],
            Some(&record),
            Some(record.fingerprint),
            Some(&catalog),
            7,
        )));
        assert_eq!(source, PlannedSource::PlacementOnly);
        let (source, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[0, 1, 2],
            Some(&demoted),
            Some(demoted.fingerprint),
            Some(&catalog),
            8,
        )));
        assert_eq!(source, PlannedSource::PlacementOnly);
        // A restarted node (it reports neither) is restored from the backups.
        let (source, _, reason, _) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&moved),
            Some(0),
            Some(&catalog),
            9,
        )));
        assert_eq!(reason, LoadReason::Restore);
        assert!(matches!(source, PlannedSource::Backup(_)));
    }

    #[test]
    fn warm_copies_refresh_from_newer_backups_at_most_once_per_interval() {
        let mut catalog = catalog(vec![entry(1, &[0, 1], 1_000)]);
        let all = [0u32, 1];
        let (_, record, ..) = issued(plan_load(&input(
            &all,
            &all,
            None,
            None,
            Some(&catalog),
            1_000,
        )));
        let fp = Some(record.fingerprint);
        catalog.record(entry(2, &[0, 1], 2_000));
        let ready = LoadPlan::Ready {
            fingerprint: record.fingerprint,
        };
        // Before the interval: kept.
        assert_eq!(
            plan_load(&input(
                &all,
                &all,
                Some(&record),
                fp,
                Some(&catalog),
                1_000 + 1_799_000
            )),
            ready
        );
        // After it: reloaded from the newer backup.
        let later = 1_000 + 1_800_000;
        let (source, refreshed, reason, _) = issued(plan_load(&input(
            &all,
            &all,
            Some(&record),
            fp,
            Some(&catalog),
            later,
        )));
        assert_eq!(
            (seq_of(&source), reason),
            (Some(2), LoadReason::CopyRefresh)
        );
        assert_eq!(refreshed.issued_at_ms, later);
        // One refresh at a time per network, and never for an owner.
        let mut busy = input(&all, &all, Some(&record), fp, Some(&catalog), later);
        busy.copy_refresh_slot_free = false;
        assert_eq!(plan_load(&busy), ready);
        let (_, owner, ..) = issued(plan_load(&input(
            &all,
            &[],
            None,
            None,
            Some(&catalog),
            1_000,
        )));
        assert_eq!(
            plan_load(&input(
                &all,
                &[],
                Some(&owner),
                Some(owner.fingerprint),
                Some(&catalog),
                later + 9_000_000
            )),
            LoadPlan::Ready {
                fingerprint: owner.fingerprint
            }
        );
        // Nothing newer: nothing to do.
        let (_, current, ..) = issued(plan_load(&input(
            &all,
            &all,
            None,
            None,
            Some(&catalog),
            later,
        )));
        assert_eq!(
            plan_load(&input(
                &all,
                &all,
                Some(&current),
                Some(current.fingerprint),
                Some(&catalog),
                later * 10
            )),
            LoadPlan::Ready {
                fingerprint: current.fingerprint
            }
        );
    }

    #[test]
    fn without_a_backup_the_held_payload_is_loaded_loudly() {
        let (source, record, _, warning) =
            issued(plan_load(&input(&[0], &[], None, None, None, 1)));
        assert_eq!(
            (source, record.seed, record.backup_seq, warning),
            (PlannedSource::Held, HELD_SEED, None, None)
        );
        let empty = BackupCatalog::new("net");
        let (source, _, _, warning) =
            issued(plan_load(&input(&[0], &[], None, None, Some(&empty), 1)));
        assert_eq!(source, PlannedSource::Held);
        assert!(
            warning
                .unwrap()
                .contains("no owner backup holds layers [0]")
        );
    }

    #[test]
    fn an_operator_replacement_supersedes_backups_and_issued_loads() {
        let mut catalog = two_owner_catalog();
        let (_, record, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            4_500,
        )));
        catalog.replaced_at_ms = 5_000;
        // Every node is sent the operator's payload, healthy or not.
        let (source, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            Some(&record),
            Some(record.fingerprint),
            Some(&catalog),
            5_001,
        )));
        assert_eq!(source, PlannedSource::Held);
        assert_eq!(catalog.primary(3), None);
        // Backups after the replacement are restore points again.
        catalog.record(entry(5, &[0, 1], 6_000));
        let (source, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            7_000,
        )));
        assert_eq!(seq_of(&source), Some(5));
    }

    #[test]
    fn registered_files_are_copied_digested_and_restorable() {
        let root = std::env::temp_dir().join(format!("nm-register-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("cpu-c.snapshot.json");
        let snapshot = crate::runner::Runner::new(
            crate::config::LIFParams::default(),
            crate::config::STDPParams::default(),
            crate::config::NetworkConfig::default(),
            crate::sim::NeuronModel::Aarnn,
            crate::sim::Learning::Aarnn,
        )
        .export_network_json()
        .unwrap();
        std::fs::write(&source, &snapshot).unwrap();
        let entry = register_file(&root, "shared", &source, &[1, 0], "native-cpu-c", 42).unwrap();
        assert_eq!(entry.layers, vec![0, 1]);
        assert_eq!(entry.bytes, snapshot.len() as u64);
        assert_eq!(
            entry.load_seed,
            crate::distributed::network_load_command_fingerprint_seed(snapshot.as_bytes())
        );
        verify_entry(&root, "shared", &entry).unwrap();
        let catalog = load_catalog(&root, "shared").unwrap().unwrap();
        assert_eq!(catalog.restore_point_for(&[0, 1]), Some(&entry));
        assert!(register_file(&root, "shared", &source, &[], "x", 1).is_err());
        std::fs::write(entry_path(&root, "shared", &entry), "{}").unwrap();
        assert!(verify_entry(&root, "shared", &entry).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_forced_restore_stays_pending_until_the_node_reports_it() {
        let root = std::env::temp_dir().join(format!("nm-forced-{}", fastrand::u64(..)));
        let mut catalog = catalog(vec![entry(1, &[0, 1], 1_000), entry(5, &[0], 5_000)]);
        catalog.network_id = "shared".to_owned();
        save_catalog(&root, &catalog).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        let known = BTreeSet::from(["shared".to_owned()]);
        let directives =
            ForceRestores::parse(r#"{"shared":{"native-cpu-c":5,"native-cpu-a":5}}"#).unwrap();
        store.set_force_restores(directives.clone(), &known, 9);
        assert!(store.referenced_seqs("shared").contains(&5));
        // cpu-a is planned to own layer 1, which backup 5 does not hold: it
        // is handled normally and the directive stays pending...
        assert!(
            store
                .forced_restore_for("shared", "native-cpu-a", &[1])
                .is_none()
        );
        assert!(store.force_restores["shared"].contains_key("native-cpu-a"));
        // ...until a placement the backup covers.
        assert_eq!(
            store
                .forced_restore_for("shared", "native-cpu-a", &[0])
                .map(|entry| entry.seq),
            Some(5)
        );
        let entry = store
            .forced_restore_for("shared", "native-cpu-c", &[0])
            .expect("forced");
        assert_eq!(entry.seq, 5);
        // Planned is not applied: only the forced load's fingerprint
        // confirms it.
        assert_eq!(
            store.forced_step("shared", "native-cpu-c", 5, 77, Some(70), false),
            ForcedStep::Load
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-c", 76, 10)
                .is_none()
        );
        assert!(
            store
                .forced_restore_for("shared", "native-cpu-c", &[0])
                .is_some()
        );
        let write = store
            .confirm_forced_restore("shared", "native-cpu-c", 77, 11)
            .expect("applied");
        // One-shot within the process...
        assert!(
            store
                .forced_restore_for("shared", "native-cpu-c", &[0])
                .is_none()
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-c", 77, 12)
                .is_none()
        );
        write.write().unwrap();
        let written = load_catalog(&root, "shared").unwrap().unwrap();
        assert_eq!(
            written
                .forced_restore_applied("native-cpu-c", 5)
                .map(|applied| applied.applied_at_ms),
            Some(11)
        );
        // ...and across a restart once recorded; cpu-a never reported it.
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(directives, &known, 13);
        assert!(
            store
                .forced_restore_for("shared", "native-cpu-c", &[0])
                .is_none()
        );
        assert!(
            store
                .forced_restore_for("shared", "native-cpu-a", &[0])
                .is_some()
        );
        // Fix 2: a node that may run the forced bytes already (it reports
        // the forced load, or its load came from the same bytes) unloads the
        // network first: no worker re-applies the bytes it last loaded. A
        // report from before the unload never confirms the restore.
        assert_eq!(
            store.forced_step("shared", "native-cpu-d", 5, 66, Some(50), true),
            ForcedStep::Unload
        );
        assert_eq!(
            store.forced_step("shared", "native-cpu-a", 5, 88, Some(88), false),
            ForcedStep::Unload
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-a", 88, 14)
                .is_none()
        );
        assert_eq!(
            store.forced_step("shared", "native-cpu-a", 5, 88, Some(88), false),
            ForcedStep::Unload,
            "until it no longer reports the network"
        );
        assert_eq!(
            store.forced_step("shared", "native-cpu-a", 5, 88, None, false),
            ForcedStep::Load
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-a", 87, 14)
                .is_none()
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-a", 88, 15)
                .is_some(),
            "the forced load, reported after the unload"
        );
        // Unknown networks and backups are ignored, never fatal.
        store.set_force_restores(
            ForceRestores::parse(r#"{"other":{"a":1},"shared":{"a":99}}"#).unwrap(),
            &known,
            14,
        );
        assert!(store.force_restores.is_empty());
        // A bad entry is rejected (and ignored); malformed JSON fails.
        let parsed = ForceRestores::parse(
            r#"{"shared":{"a":"five","b":{"import":"../x","layers":[0],"source_node":"n"},
                "c":{"import":"x","layers":[],"source_node":"n"},"d":3}}"#,
        )
        .unwrap();
        assert_eq!(parsed.rejected.len(), 3);
        assert_eq!(
            parsed.networks["shared"].get("d"),
            Some(&ForceRestoreTarget::Seq(3))
        );
        assert!(ForceRestores::parse("{\"shared\":").is_err());
        // A forced plan loads the entry whatever the node runs.
        let healthy = issued(plan_load(&input(&[0], &[], None, None, Some(&catalog), 1))).1;
        let mut plan = input(
            &[0, 2],
            &[2],
            Some(&healthy),
            Some(healthy.fingerprint),
            Some(&catalog),
            2,
        );
        plan.forced = Some(&entry);
        let (source, _, reason, _) = issued(plan_load(&plan));
        assert_eq!(
            (seq_of(&source), reason),
            (Some(5), LoadReason::ForcedRestore)
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_forced_import_is_registered_once_by_digest_and_checked() {
        let root = std::env::temp_dir().join(format!("nm-import-{}", fastrand::u64(..)));
        std::fs::create_dir_all(root.join("imports")).unwrap();
        let snapshot = crate::runner::Runner::new(
            crate::config::LIFParams::default(),
            crate::config::STDPParams::default(),
            crate::config::NetworkConfig::default(),
            crate::sim::NeuronModel::Aarnn,
            crate::sim::Learning::Aarnn,
        )
        .export_network_json()
        .unwrap();
        let source = root.join("imports/l0-cpu-c.snapshot.json");
        std::fs::write(&source, &snapshot).unwrap();
        let sha256 = digest_file(&source).unwrap().1;
        let known = BTreeSet::from(["shared".to_owned()]);
        let directive = |file: &str, sha256: Option<&str>| {
            let sha256 = sha256.map_or(String::new(), |sha256| {
                format!(r#","sha256":"{}""#, sha256.to_ascii_uppercase())
            });
            ForceRestores::parse(&format!(
                r#"{{"shared":{{"native-cpu-c":{{"import":"{file}","layers":[0],"source_node":"native-cpu-c"{sha256}}}}}}}"#
            ))
            .unwrap()
        };
        let entries = |store: &OwnerBackupStore| {
            store
                .catalogs
                .get("shared")
                .map_or(0, |catalog| catalog.entries.len())
        };
        let leftovers = || {
            std::fs::read_dir(network_dir(&root, "shared"))
                .map(|dir| {
                    dir.filter_map(Result::ok)
                        .filter(|file| file.file_name().to_string_lossy().ends_with(".partial"))
                        .count()
                })
                .unwrap_or(0)
        };
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        // A digest mismatch or a missing file: [alert], skipped, running.
        store.set_force_restores(
            directive("imports/l0-cpu-c.snapshot.json", Some(&"0".repeat(64))),
            &known,
            1,
        );
        store.set_force_restores(directive("imports/gone.snapshot.json", None), &known, 1);
        assert!(store.force_restores.is_empty());
        assert_eq!((entries(&store), leftovers()), (0, 0));
        assert!(source.is_file(), "a mismatching file is left where it is");
        // Fix 4: a matching import is digested without the store (the
        // cluster lock), in place on the store's filesystem; installing it
        // renames it to its sequence name. It is a backup of the given
        // layers only, pending.
        let prepared = prepare_force_restores(
            &root,
            &store.catalogs.clone(),
            &known,
            directive("imports/l0-cpu-c.snapshot.json", Some(&sha256)),
        );
        assert!(source.is_file() && entries(&store) == 0, "not yet moved");
        assert_eq!(leftovers(), 0, "digested in place, not copied");
        for write in store.install_force_restores(prepared, 2) {
            write.write().unwrap();
        }
        let pending = store.force_restores["shared"]["native-cpu-c"].clone();
        assert_eq!(pending.sha256.as_deref(), Some(sha256.as_str()));
        let entry = store.catalogs["shared"].entry(pending.seq).unwrap().clone();
        assert_eq!(
            (entry.layers.as_slice(), entry.source_node.as_str()),
            (&[0][..], "native-cpu-c")
        );
        assert_eq!(entry.sha256, sha256);
        verify_entry(&root, "shared", &entry).unwrap();
        // Never pruned before it is applied; the file was moved.
        assert!(store.referenced_seqs("shared").contains(&pending.seq));
        assert!(!source.is_file());
        assert_eq!(leftovers(), 0);
        // A restart reuses the entry, with or without the digest given: the
        // file is recognised by its path once moved, never read again.
        for sha256 in [None, Some(sha256.as_str())] {
            let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
            store.set_force_restores(
                directive("imports/l0-cpu-c.snapshot.json", sha256),
                &known,
                3,
            );
            assert_eq!(store.force_restores["shared"]["native-cpu-c"], pending);
            assert_eq!((entries(&store), leftovers()), (1, 0));
        }
        // Applied once the node reports it; never again after a restart.
        assert_eq!(
            store.forced_step("shared", "native-cpu-c", pending.seq, 5, None, false),
            ForcedStep::Load
        );
        store
            .confirm_forced_restore("shared", "native-cpu-c", 5, 4)
            .expect("applied")
            .write()
            .unwrap();
        for sha256 in [None, Some(sha256.as_str())] {
            let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
            store.set_force_restores(
                directive("imports/l0-cpu-c.snapshot.json", sha256),
                &known,
                6,
            );
            assert!(store.force_restores.is_empty());
            assert_eq!((entries(&store), leftovers()), (1, 0));
        }
        let applied = load_catalog(&root, "shared").unwrap().unwrap();
        assert_eq!(
            applied
                .forced_import_applied("native-cpu-c", &sha256)
                .map(|applied| applied.seq),
            Some(pending.seq)
        );
        // Other bytes placed at the same path, given without a digest, are a
        // new import (a different size or time); then reused by path.
        std::fs::write(&source, format!("{snapshot}\n")).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(directive("imports/l0-cpu-c.snapshot.json", None), &known, 7);
        let second = store.force_restores["shared"]["native-cpu-c"].clone();
        assert_ne!(second.seq, pending.seq);
        assert_ne!(second.sha256.as_deref(), Some(sha256.as_str()));
        assert!(!source.is_file());
        assert_eq!((entries(&store), leftovers()), (2, 0));
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(directive("imports/l0-cpu-c.snapshot.json", None), &known, 8);
        assert_eq!(store.force_restores["shared"]["native-cpu-c"], second);
        assert_eq!(entries(&store), 2);
        let _ = std::fs::remove_dir_all(root);
    }

    fn snapshot_with_depth(depth: usize) -> String {
        let net = crate::config::NetworkConfig {
            aarnn_layer_depth: depth,
            ..crate::config::NetworkConfig::default()
        };
        crate::runner::Runner::new(
            crate::config::LIFParams::default(),
            crate::config::STDPParams::default(),
            net,
            crate::sim::NeuronModel::Aarnn,
            crate::sim::Learning::Aarnn,
        )
        .export_network_json()
        .unwrap()
    }

    fn import_directive(network_node: &[(&str, &str)], file: &str) -> ForceRestores {
        let networks = network_node
            .iter()
            .map(|(network, node)| {
                format!(
                    r#""{network}":{{"{node}":{{"import":"{file}","layers":[0],"source_node":"{node}"}}}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        ForceRestores::parse(&format!("{{{networks}}}")).unwrap()
    }

    // Third review, fix 4: a symbolic link is never renamed (or followed).
    #[cfg(unix)]
    #[test]
    fn a_symlinked_import_is_refused() {
        let root = std::env::temp_dir().join(format!("nm-import-link-{}", fastrand::u64(..)));
        std::fs::create_dir_all(root.join("imports")).unwrap();
        let target = root.join("elsewhere.snapshot.json");
        std::fs::write(&target, snapshot_with_depth(3)).unwrap();
        let link = root.join("imports/link.snapshot.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(
            import_directive(&[("shared", "native-cpu-c")], "imports/link.snapshot.json"),
            &BTreeSet::from(["shared".to_owned()]),
            1,
        );
        assert!(store.force_restores.is_empty());
        assert!(
            store
                .catalogs
                .get("shared")
                .is_none_or(|catalog| catalog.entries.is_empty())
        );
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(target.is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    // Third review, fix 6: a file two networks name is copied for each (a
    // rename could serve only one); each entry records its runtime depth.
    #[test]
    fn an_import_two_networks_name_is_copied_for_each() {
        let root = std::env::temp_dir().join(format!("nm-import-shared-{}", fastrand::u64(..)));
        std::fs::create_dir_all(root.join("imports")).unwrap();
        let source = root.join("imports/shared.snapshot.json");
        std::fs::write(&source, snapshot_with_depth(3)).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(
            import_directive(&[("a", "n1"), ("b", "n2")], "imports/shared.snapshot.json"),
            &BTreeSet::from(["a".to_owned(), "b".to_owned()]),
            1,
        );
        for (network, node) in [("a", "n1"), ("b", "n2")] {
            let seq = store.force_restores[network][node].seq;
            let entry = store.catalogs[network].entry(seq).unwrap().clone();
            verify_entry(&root, network, &entry).unwrap();
            assert_eq!(entry.aarnn_depth, Some(3));
        }
        assert!(source.is_file(), "copied: the operator's file stays");
        let _ = std::fs::remove_dir_all(root);
    }

    // Third review, fix 5: the orchestrator restarted after the node applied
    // its forced load and before it was confirmed. Its persisted record is
    // that load and the node reports it: confirmed, never unloaded and
    // applied again. A normal load of the same bytes is still unloaded.
    #[test]
    fn a_forced_load_applied_before_a_restart_is_confirmed_from_its_record() {
        let root = std::env::temp_dir().join(format!("nm-forced-restart-{}", fastrand::u64(..)));
        let mut catalog = catalog(vec![entry(1, &[0], 1_000), entry(5, &[0], 5_000)]);
        catalog.network_id = "shared".to_owned();
        save_catalog(&root, &catalog).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(
            ForceRestores::parse(r#"{"shared":{"native-cpu-c":5,"native-cpu-a":5}}"#).unwrap(),
            &BTreeSet::from(["shared".to_owned()]),
            9,
        );
        let forced = store
            .forced_restore_for("shared", "native-cpu-c", &[0])
            .expect("forced");
        let mut plan = input(&[0], &[], None, None, Some(&catalog), 10);
        plan.forced = Some(&forced);
        let (_, record, ..) = issued(plan_load(&plan));
        assert_eq!(record.forced_seq, Some(5));
        let fingerprint = record.fingerprint;
        let mut normal = record.clone();
        store.set_record("shared", "native-cpu-c", record);
        assert_eq!(
            store.forced_step(
                "shared",
                "native-cpu-c",
                5,
                fingerprint,
                Some(fingerprint),
                true
            ),
            ForcedStep::Load
        );
        assert!(
            store
                .confirm_forced_restore("shared", "native-cpu-c", fingerprint, 11)
                .is_some()
        );
        normal.forced_seq = None;
        store.set_record("shared", "native-cpu-a", normal);
        assert_eq!(
            store.forced_step(
                "shared",
                "native-cpu-a",
                5,
                fingerprint,
                Some(fingerprint),
                true
            ),
            ForcedStep::Unload
        );
        let _ = std::fs::remove_dir_all(root);
    }

    // Third review, fix 5: an applied forced restore whose catalog write
    // fails stays pending in memory and is written again until it lands.
    #[test]
    fn an_applied_forced_restore_is_written_again_until_its_catalog_is() {
        let root = std::env::temp_dir().join(format!("nm-forced-write-{}", fastrand::u64(..)));
        let mut catalog = catalog(vec![entry(5, &[0], 5_000)]);
        catalog.network_id = "shared".to_owned();
        save_catalog(&root, &catalog).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        store.set_force_restores(
            ForceRestores::parse(r#"{"shared":{"native-cpu-c":5}}"#).unwrap(),
            &BTreeSet::from(["shared".to_owned()]),
            9,
        );
        assert_eq!(
            store.forced_step("shared", "native-cpu-c", 5, 77, None, false),
            ForcedStep::Load
        );
        let write = store
            .confirm_forced_restore("shared", "native-cpu-c", 77, 11)
            .expect("applied");
        assert!(store.confirmation_unwritten("shared"));
        // The write fails: the catalog's path is a directory.
        let catalog_path = network_dir(&root, "shared").join(CATALOG_FILE);
        std::fs::remove_file(&catalog_path).unwrap();
        std::fs::create_dir_all(catalog_path.join("blocked")).unwrap();
        assert!(write.write().is_err());
        let hour = std::time::Duration::from_secs(3_600);
        assert!(
            store.unwritten_confirmations(hour).is_empty(),
            "not yet due"
        );
        assert!(store.confirmation_unwritten("shared"));
        let retry = store.unwritten_confirmations(std::time::Duration::ZERO);
        assert_eq!(retry.len(), 1);
        std::fs::remove_dir_all(&catalog_path).unwrap();
        for write in retry {
            write.write().unwrap();
        }
        assert!(
            store
                .unwritten_confirmations(std::time::Duration::ZERO)
                .is_empty()
        );
        assert!(!store.confirmation_unwritten("shared"));
        assert!(
            load_catalog(&root, "shared")
                .unwrap()
                .unwrap()
                .forced_restore_applied("native-cpu-c", 5)
                .is_some()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    // Third review, fix 8: opening the store reads no backup file. A runtime
    // depth is the entry's own, else read once, only when needed, from the
    // leading `net` object of an older entry's file (never its weights).
    #[test]
    fn runtime_depths_are_read_only_when_needed_and_only_from_the_net_prefix() {
        let root = std::env::temp_dir().join(format!("nm-depths-{}", fastrand::u64(..)));
        let mut old = catalog(vec![entry(1, &[0], 1_000), entry(2, &[0], 2_000)]);
        old.network_id = "old".to_owned();
        let file = entry_path(&root, "old", &old.entries[1]);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        // The rest of the file is not even JSON: it is never read.
        std::fs::write(
            &file,
            r#"{"net":{"num_hidden_layers":2,"aarnn_layer_depth":4},"weights":[1,2,"#,
        )
        .unwrap();
        save_catalog(&root, &old).unwrap();
        let mut new = catalog(vec![entry(1, &[0], 1_000)]);
        new.network_id = "new".to_owned();
        new.entries[0].aarnn_depth = Some(6);
        save_catalog(&root, &new).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert!(store.runtime_depths.is_empty(), "nothing read at open");
        // Recorded in the entry: its file (absent here) is not read.
        assert_eq!(store.fallback_runtime_depth("new"), Some(6));
        assert!(store.runtime_depths.is_empty());
        assert_eq!(store.fallback_runtime_depth("old"), Some(4));
        assert_eq!(store.runtime_depths.get("old"), Some(&Some(4)));
        assert_eq!(store.fallback_runtime_depth("unknown"), None);
        // A real snapshot: the prefix agrees with the full decode.
        let real = root.join("real.snapshot.json");
        std::fs::write(&real, snapshot_with_depth(3)).unwrap();
        assert_eq!(snapshot_aarnn_depth(&real), Some(3));
        assert_eq!(
            crate::runner::decode_snapshot_metadata_from_path(&real)
                .unwrap()
                .net
                .aarnn_layer_depth,
            3
        );
        // `net` not first, or naming no depth: unknown.
        std::fs::write(&real, r#"{"t":1,"net":{"aarnn_layer_depth":2}}"#).unwrap();
        assert_eq!(snapshot_aarnn_depth(&real), None);
        std::fs::write(&real, r#"{"net":{"num_hidden_layers":2},"t":1}"#).unwrap();
        assert_eq!(snapshot_aarnn_depth(&real), None);
        let _ = std::fs::remove_dir_all(root);
    }

    // Third review, fixes 2 and 3: a configuration's depth wins over a
    // snapshot's (the network file may be a snapshot, the config file not);
    // a spec naming no file has the orchestrator's own configuration, a
    // runtime depth (never recorded) when it came from a snapshot.
    #[test]
    fn the_configured_depth_prefers_a_configuration_over_a_snapshot() {
        use ConfiguredDepth::{Config, RuntimeState};
        let files = |path: &str| match path {
            "snapshot" => Some(RuntimeState(1)),
            "config" => Some(Config(6)),
            _ => None,
        };
        let paths = |list: &[&str]| {
            list.iter()
                .map(|path| (*path).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            configured_startup_depth(&paths(&["snapshot", "config"]), files, Config(5)),
            Some(Config(6))
        );
        assert_eq!(
            configured_startup_depth(&paths(&["gone", "config"]), files, Config(5)),
            Some(Config(6))
        );
        assert_eq!(
            configured_startup_depth(&paths(&["snapshot", "gone"]), files, Config(5)),
            Some(RuntimeState(1))
        );
        assert_eq!(
            configured_startup_depth(&paths(&["gone"]), files, Config(5)),
            None
        );
        assert_eq!(
            configured_startup_depth(&[], files, Config(5)),
            Some(Config(5))
        );
        let from_snapshot = resolve_desired_aarnn_depth(
            None,
            None,
            || configured_startup_depth(&[], files, RuntimeState(1)),
            None,
            1,
        );
        assert_eq!(from_snapshot.depth, 1);
        assert!(!from_snapshot.record && from_snapshot.alert);
    }

    #[test]
    fn an_older_catalog_write_never_replaces_a_newer_one() {
        let root = std::env::temp_dir().join(format!("nm-catalog-gen-{}", fastrand::u64(..)));
        let mut catalog = catalog(vec![entry(1, &[0], 1_000)]);
        catalog.network_id = "shared".to_owned();
        save_catalog(&root, &catalog).unwrap();
        let (mut store, _) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        let older = store.catalog_write("shared").unwrap();
        store
            .catalogs
            .get_mut("shared")
            .unwrap()
            .record(entry(2, &[0], 2_000));
        let newer = store.catalog_write("shared").unwrap();
        // The newer write finishes first; the older one is skipped.
        newer.write().unwrap();
        older.write().unwrap();
        let written = load_catalog(&root, "shared").unwrap().unwrap();
        assert!(written.entry(2).is_some());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn without_records_each_layer_is_seeded_on_its_restore_points_source() {
        let mut entries = vec![
            entry(1, &[0, 1], 1_000),
            entry(2, &[2], 2_000),
            entry(3, &[0], 3_000),
        ];
        entries[0].source_node = "cpu-c".to_owned();
        entries[1].source_node = "cpu-a".to_owned();
        entries[2].source_node = "cpu-d".to_owned();
        let catalog = catalog(entries);
        assert_eq!(
            catalog.seed_placement(4),
            BTreeMap::from([
                ("cpu-a".to_owned(), vec![2, 3]),
                ("cpu-c".to_owned(), vec![1]),
                ("cpu-d".to_owned(), vec![0]),
            ]),
            "layer 3 has no backup: it joins the node with most layers (tie: smallest id)"
        );
        assert!(BackupCatalog::new("x").seed_placement(3).is_empty());
    }

    #[test]
    fn the_catalog_source_keeps_its_live_state_without_a_record() {
        // two_owner_catalog: entries 3 ([0, 1], node-3) and 4 ([2], node-4).
        let catalog = two_owner_catalog();
        let mut plan = input(&[0, 1, 2], &[2], None, Some(77), Some(&catalog), 9_000);
        plan.reported_layers = &[0, 1, 2];
        let (source, record, reason, _) = issued(plan_load(&plan));
        assert_eq!(
            (source, reason),
            (PlannedSource::PlacementOnly, LoadReason::AdoptLiveState)
        );
        assert_eq!(record.placement_base, Some(77));
        assert_eq!(record.backup_seq, Some(3));
        assert_eq!(record.authoritative_layers(), vec![0, 1]);
        // Not the source of every active layer, no load reported, or not
        // hosting them: restored as before.
        for (hosted, redundant, reported, layers) in [
            (&[0u32, 1, 2][..], &[][..], Some(77), &[0u32, 1, 2][..]),
            (&[0, 1], &[], Some(0), &[0, 1]),
            (&[0, 1], &[], Some(77), &[2]),
        ] {
            let mut plan = input(hosted, redundant, None, reported, Some(&catalog), 9_000);
            plan.reported_layers = layers;
            let (_, _, reason, _) = issued(plan_load(&plan));
            assert_eq!(reason, LoadReason::Restore);
        }
    }

    #[test]
    fn a_record_overtaken_by_another_nodes_backup_is_not_trusted() {
        // node-3 restored layers 0-1 from entry 3 at 3.5 s.
        let mut catalog = two_owner_catalog();
        let (_, record, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            3_500,
        )));
        let plan = |catalog: &BackupCatalog, hosted: &[u32], redundant: &[u32]| {
            plan_load(&input(
                hosted,
                redundant,
                Some(&record),
                Some(record.fingerprint),
                Some(catalog),
                9_000,
            ))
        };
        assert!(matches!(
            plan(&catalog, &[0, 1], &[]),
            LoadPlan::Ready { .. }
        ));
        // Its own newer backup changes nothing.
        let mut own = entry(5, &[0, 1], 5_000);
        own.source_node = "node-3".to_owned();
        catalog.record(own);
        assert!(matches!(
            plan(&catalog, &[0, 1], &[]),
            LoadPlan::Ready { .. }
        ));
        // While it was away (evicted), node-6 owned layer 0 and backed it
        // up: kept active, it restores instead of keeping a diverged line.
        catalog.record(entry(6, &[0], 6_000));
        let (source, _, reason, warning) = issued(plan(&catalog, &[0, 1], &[]));
        assert_eq!(reason, LoadReason::Restore);
        assert!(matches!(source, PlannedSource::Backup(_)));
        assert!(warning.is_some_and(|warning| warning.contains("layer 0")));
        // Kept only as a warm copy, its held state stays.
        let (source, _, reason, _) = issued(plan(&catalog, &[0, 1], &[0, 1]));
        assert_eq!(
            (source, reason),
            (PlannedSource::PlacementOnly, LoadReason::KeepLiveState)
        );
        // Kept active for layer 1 only, whose line is still its own.
        let (source, _, reason, _) = issued(plan(&catalog, &[0, 1], &[0]));
        assert_eq!(
            (source, reason),
            (PlannedSource::PlacementOnly, LoadReason::KeepLiveState)
        );
    }

    #[test]
    fn only_layers_with_an_authoritative_line_are_backed_up() {
        let catalog = two_owner_catalog();
        // Restored from the restore point of [0, 1]: both are authoritative.
        let (_, restored, ..) = issued(plan_load(&input(
            &[0, 1],
            &[],
            None,
            None,
            Some(&catalog),
            1,
        )));
        assert_eq!(restored.authoritative_layers(), vec![0, 1]);
        // A partial restore: layer 2 comes from a replica.
        let (_, partial, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            None,
            None,
            Some(&catalog),
            1,
        )));
        assert_eq!(partial.authoritative_layers(), vec![0, 1]);
        // Kept through a placement-only change; gained layer 2's restore
        // point is another entry, so it is not authoritative here.
        let (_, moved, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&restored),
            Some(restored.fingerprint),
            Some(&catalog),
            2,
        )));
        assert_eq!(moved.authoritative_layers(), vec![0, 1]);
        // A warm copy refresh is never authoritative.
        let (_, warm, ..) = issued(plan_load(&input(
            &[0, 1],
            &[0, 1],
            None,
            None,
            Some(&catalog),
            1,
        )));
        assert!(warm.authoritative_layers().is_empty());
        // Legacy records: trusted if they carried a payload, not if they
        // were an empty held payload.
        let mut legacy = restored.clone();
        legacy.authoritative = None;
        assert_eq!(legacy.authoritative_layers(), vec![0, 1]);
        legacy.backup_seq = None;
        legacy.seed = empty_payload_seed();
        assert!(legacy.authoritative_layers().is_empty());
    }

    // Fix 1: a layer a running node gains as its planned active owner, from
    // a warm copy it holds, continues from that copy: authoritative once the
    // change applies, with one alert naming the restore point it leaves.
    #[test]
    fn a_warm_copy_promoted_placement_only_is_authoritative_and_alerted() {
        let catalog = two_owner_catalog();
        // node-3 owns [0, 1] (restored from backup 3) and holds 2 warm.
        let (_, owner, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[2],
            None,
            None,
            Some(&catalog),
            1,
        )));
        assert_eq!(owner.authoritative_layers(), vec![0, 1]);
        // Layer 2's owner failed after its backup 4: node-3 owns it now.
        let (source, promoted, reason, warning) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&owner),
            Some(owner.fingerprint),
            Some(&catalog),
            5_000,
        )));
        assert_eq!(
            (source, reason),
            (PlannedSource::PlacementOnly, LoadReason::KeepLiveState)
        );
        assert_eq!(promoted.authoritative_layers(), vec![0, 1, 2]);
        let warning = warning.expect("alerted");
        assert!(warning.starts_with(ALERT_PREFIX), "{warning}");
        assert!(
            warning.contains("promotes its warm copy of layers [2] (last loaded from backup 3)"),
            "{warning}"
        );
        assert!(
            warning.contains("layer 2 diverges from its restore point 4 (node-4 at step 400)"),
            "{warning}"
        );
        assert_eq!(promoted.promoted_at_ms, BTreeMap::from([(2, 5_000)]));
        // The node applies the change and reports it: the old owner's backup
        // from before the promotion does not overtake the promoted layer, so
        // the next pass keeps it (no reload, its other layers stay live).
        let ready = LoadPlan::Ready {
            fingerprint: promoted.fingerprint,
        };
        assert_eq!(
            plan_load(&input(
                &[0, 1, 2],
                &[],
                Some(&promoted),
                Some(promoted.fingerprint),
                Some(&catalog),
                6_000
            )),
            ready
        );
        // ...also while the change is queued and it still reports the state
        // the change applies to.
        let mut queued = input(
            &[0, 1, 2],
            &[],
            Some(&promoted),
            Some(owner.fingerprint),
            Some(&catalog),
            6_000,
        );
        queued.queued = Some(promoted.fingerprint);
        assert_eq!(
            plan_load(&queued),
            LoadPlan::Queued {
                fingerprint: promoted.fingerprint
            }
        );
        // A backup another node writes after the promotion still does.
        let mut later = catalog.clone();
        later.record(entry(5, &[2], 5_500));
        let (source, _, reason, _) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&promoted),
            Some(promoted.fingerprint),
            Some(&later),
            6_000,
        )));
        assert_eq!(reason, LoadReason::Restore);
        assert!(matches!(source, PlannedSource::Backup(_)));
        // The E guard stays for a copy an empty held payload made (legacy).
        let mut legacy = owner.clone();
        legacy.authoritative = None;
        legacy.backup_seq = None;
        legacy.seed = empty_payload_seed();
        let (_, from_legacy, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[],
            Some(&legacy),
            Some(legacy.fingerprint),
            Some(&catalog),
            2,
        )));
        assert!(from_legacy.authoritative_layers().is_empty());
        // A pure warm copy made the owner has no live layer to continue: it
        // is restored from the restore point, not promoted.
        let (_, warm, ..) = issued(plan_load(&input(&[2], &[2], None, None, Some(&catalog), 1)));
        let (source, restored, reason, _) = issued(plan_load(&input(
            &[2],
            &[],
            Some(&warm),
            Some(warm.fingerprint),
            Some(&catalog),
            2,
        )));
        assert_eq!((seq_of(&source), reason), (Some(4), LoadReason::Restore));
        assert_eq!(restored.authoritative_layers(), vec![2]);
    }

    // A warm copy of a network only workers run that reports a layer whose
    // planned owner does not run it is not adopted: its placement-only
    // change would stop the only live copy of that layer.
    #[test]
    fn a_worker_only_warm_copy_is_adopted_only_when_its_layers_keep_an_owner() {
        for owned in [false, true] {
            let mut plan_input = input(&[0], &[0], None, Some(77), None, 1);
            plan_input.held_empty = true;
            plan_input.reported_layers = &[0, 1];
            plan_input.reported_layers_owned = owned;
            match plan_load(&plan_input) {
                LoadPlan::Issue { source, reason, .. } if owned => {
                    assert_eq!(
                        (source, reason),
                        (PlannedSource::PlacementOnly, LoadReason::AdoptLiveState)
                    );
                }
                LoadPlan::Unavailable { warning } if !owned => {
                    assert!(warning.contains("only live copy"), "{warning}");
                }
                other => panic!("owned {owned}: {other:?}"),
            }
        }
    }

    // Fix 5: a worker that cannot fetch payloads by reference (before
    // 0.1.40) is never sent a placement-only load: the bytes its live state
    // came from are sent again (identical bytes change its placement only).
    #[test]
    fn an_inline_worker_is_resent_its_bytes_instead_of_a_placement_change() {
        let catalog = two_owner_catalog();
        let (_, owner, ..) = issued(plan_load(&input(
            &[0, 1, 2],
            &[2],
            None,
            None,
            Some(&catalog),
            1,
        )));
        assert_eq!(owner.backup_seq, Some(3));
        let mut inline = input(
            &[0, 1, 2],
            &[1, 2],
            Some(&owner),
            Some(owner.fingerprint),
            Some(&catalog),
            2,
        );
        inline.allow_placement_only = false;
        let (source, record, reason, _) = issued(plan_load(&inline));
        assert_eq!(
            (seq_of(&source), reason),
            (Some(3), LoadReason::KeepLiveState)
        );
        assert_eq!((record.placement_base, record.backup_seq), (None, Some(3)));
        assert!(record.placement_chain.is_empty());
        // A load from the held payload is resent from it.
        let (_, held, ..) = issued(plan_load(&input(&[0], &[], None, None, None, 1)));
        let mut inline = input(&[0], &[0], Some(&held), Some(held.fingerprint), None, 2);
        inline.allow_placement_only = false;
        let (source, record, ..) = issued(plan_load(&inline));
        assert_eq!(source, PlannedSource::Held);
        assert_eq!(record.seed, HELD_SEED);
        // Nothing to resend: the placement is not changed.
        inline.held_empty = true;
        assert!(matches!(plan_load(&inline), LoadPlan::Unavailable { .. }));
    }

    #[test]
    fn an_empty_held_payload_is_never_sent_as_a_restore() {
        let mut plan = input(&[0], &[], None, None, None, 1_000);
        plan.held_empty = true;
        assert!(matches!(plan_load(&plan), LoadPlan::Unavailable { .. }));
        // A layer with a backup still restores from it.
        let catalog = catalog(vec![entry(1, &[0], 500)]);
        let mut plan = input(&[0], &[], None, None, Some(&catalog), 1_000);
        plan.held_empty = true;
        let (source, ..) = issued(plan_load(&plan));
        assert_eq!(seq_of(&source), Some(1));
    }

    #[test]
    fn desired_depth_never_comes_from_a_backups_runtime_depth() {
        use ConfiguredDepth::{Config, RuntimeState};
        let resolve = |spec, env, configured: Option<ConfiguredDepth>, recorded| {
            let got = resolve_desired_aarnn_depth(spec, env, || configured, recorded, 1);
            (got.depth, got.record, got.alert)
        };
        // The spec's pin wins and is recorded.
        assert_eq!(
            resolve(Some(6), Some(4), Some(Config(5)), Some(3)),
            (6, true, false)
        );
        // The environment's applies to every network and is never recorded
        // (the configured file is not even read).
        let env = resolve_desired_aarnn_depth(
            None,
            Some(6),
            || panic!("the configured file is not read"),
            Some(3),
            0,
        );
        assert_eq!(
            (env.depth, env.source, env.record, env.alert),
            (6, DESIRED_DEPTH_ENV, false, false)
        );
        // A readable configuration beats desired.json, and is recorded.
        assert_eq!(
            resolve(None, None, Some(Config(5)), Some(3)),
            (5, true, false)
        );
        // desired.json when the configured file is gone or a snapshot.
        assert_eq!(resolve(None, None, None, Some(3)), (3, false, false));
        assert_eq!(
            resolve(None, None, Some(RuntimeState(0)), Some(3)),
            (3, false, false)
        );
        // Only when no operator depth is known is a runtime depth used,
        // with an [alert].
        assert_eq!(
            resolve(None, None, Some(RuntimeState(0)), None),
            (0, false, true)
        );
        assert_eq!(resolve(None, None, None, None), (1, false, true));
    }

    #[test]
    fn desired_settings_round_trip_beside_the_backups() {
        let root = std::env::temp_dir().join(format!("nm-desired-{}", fastrand::u64(..)));
        assert_eq!(load_desired(&root, "shared"), None);
        let desired = NetworkDesired {
            desired_aarnn_depth: 6,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            source: "configured file".to_owned(),
            recorded_at_ms: 7,
        };
        save_desired(&root, "shared", &desired).unwrap();
        assert_eq!(load_desired(&root, "shared"), Some(desired.clone()));
        let mut catalog = BackupCatalog::new("shared");
        catalog.record(entry(1, &[0], 10));
        save_catalog(&root, &catalog).unwrap();
        let (store, errors) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert!(errors.is_empty());
        assert_eq!(store.desired.get("shared"), Some(&desired));
        let _ = std::fs::remove_dir_all(root);
    }

    const RETIRED_SOURCE: &str = "770f3b162872295ec2bf92460225bf433ce7b9b7a16f1b9725998ce3b4c3ad3b";
    const RETIRED_PREPARED: &str =
        "ff6372e9c1b492b3560250acb75afec7904e242d9b1605cb7f76bc9dc48346a3";
    const OTHER: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const BACKUP: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn retired(network_id: &str) -> RetiredNetwork {
        RetiredNetwork {
            version: TOMBSTONE_VERSION,
            network_id: network_id.to_owned(),
            retired_at_ms: 1_797_984_000_000,
            reason: "placeholder".to_owned(),
            backup_used: RETIRE_BACKUP_LATEST.to_owned(),
            last_backup_seq: 7,
            last_backup_sha256: BACKUP.to_owned(),
            restore_points: vec![RetiredRestorePoint {
                seq: 7,
                sha256: BACKUP.to_owned(),
                layers: vec![0],
                file: backup_file_name(7, &[0]),
                step: 700,
                source_node: "cpu-c".to_owned(),
            }],
            source_sha256: Some(RETIRED_SOURCE.to_owned()),
            prepared_sha256: Some(RETIRED_PREPARED.to_owned()),
            holders: vec!["cpu-c".to_owned()],
            unreadable: false,
            directory: safe_name(network_id),
        }
    }

    fn identity(source: Option<&str>, prepared: Option<&str>) -> ReleaseIdentity {
        ReleaseIdentity {
            source_sha256: source.map(str::to_owned),
            prepared_sha256: prepared.map(str::to_owned),
        }
    }

    #[test]
    fn only_a_spec_declaring_another_source_is_a_new_release() {
        let tombstone = retired("drosophila_banc_0");
        for (declared, new_release) in [
            (identity(Some(OTHER), None), true),
            (identity(None, Some(OTHER)), true),
            (identity(Some(OTHER), Some(OTHER)), true),
            // The retired generation's own source, prepared copy or backup.
            (identity(Some(RETIRED_SOURCE), None), false),
            (identity(None, Some(RETIRED_PREPARED)), false),
            (identity(Some(OTHER), Some(RETIRED_PREPARED)), false),
            // The prepared copy decides when declared: the same source
            // prepared anew is a new release.
            (identity(Some(RETIRED_SOURCE), Some(OTHER)), true),
            (identity(Some(BACKUP), None), false),
            // Nothing declared: it cannot be told from the retired one.
            (identity(None, None), false),
        ] {
            let decision = tombstone.release_decision(&declared);
            assert_eq!(
                decision == ReleaseDecision::NewRelease,
                new_release,
                "{declared:?}: {decision:?}"
            );
        }
        // A tombstone with no known source: any declared source differing
        // from its backups is a new release.
        let unknown = RetiredNetwork {
            source_sha256: None,
            prepared_sha256: None,
            ..retired("net")
        };
        assert_eq!(
            unknown.release_decision(&identity(Some(RETIRED_SOURCE), None)),
            ReleaseDecision::NewRelease
        );
        assert!(matches!(
            unknown.release_decision(&identity(None, Some(BACKUP))),
            ReleaseDecision::StaysRetired(_)
        ));
    }

    #[test]
    fn declared_digests_are_64_hex_digits_in_lower_case() {
        assert_eq!(
            normalize_sha256(&format!(" {} ", RETIRED_SOURCE.to_ascii_uppercase())),
            Ok(RETIRED_SOURCE.to_owned())
        );
        for bad in [
            "",
            "abc",
            &RETIRED_SOURCE[1..],
            &format!("{RETIRED_SOURCE}0"),
        ] {
            assert!(normalize_sha256(bad).is_err(), "{bad:?}");
        }
        assert!(normalize_sha256(&"g".repeat(64)).is_err());
    }

    #[test]
    fn utc_stamps_are_path_components() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_797_984_000_000), "20261223T000000Z");
        assert_eq!(utc_stamp(1_797_984_000_000 + 3_723_999), "20261223T010203Z");
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("nm-retired-{name}-{}", fastrand::u64(..)));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// A tombstoned directory is never loaded as a network: not its
    /// catalog, not its load sources; an unreadable tombstone still
    /// retires its network (fail closed), and the archive of retired
    /// generations is never read as a network.
    #[test]
    fn tombstoned_and_archived_directories_are_never_loaded() {
        let root = temp_root("load");
        for network_id in ["live", "gone", "broken", "dangling"] {
            let mut catalog = BackupCatalog::new(network_id);
            catalog.record(entry(1, &[0], 10));
            save_catalog(&root, &catalog).unwrap();
        }
        write_tombstone(&root, &retired("gone")).unwrap();
        std::fs::write(tombstone_path(&root, "broken"), b"{ not json").unwrap();
        // A tombstone that is a dangling link is no "not found": it retires.
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("nowhere.json"), tombstone_path(&root, "dangling"))
            .unwrap();
        #[cfg(not(unix))]
        std::fs::write(tombstone_path(&root, "dangling"), b"").unwrap();
        let archived = root.join(RETIRED_ARCHIVE_DIR).join("old-20261223T000000Z");
        std::fs::create_dir_all(&archived).unwrap();
        let mut catalog = BackupCatalog::new("old");
        catalog.record(entry(1, &[0], 10));
        std::fs::write(
            archived.join(CATALOG_FILE),
            serde_json::to_vec(&catalog).unwrap(),
        )
        .unwrap();

        let (catalogs, errors) = load_catalogs(&root);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            catalogs
                .iter()
                .map(|catalog| catalog.network_id.as_str())
                .collect::<Vec<_>>(),
            vec!["live"]
        );
        let (tombstones, errors) = load_tombstones(&root);
        assert_eq!(
            tombstones.keys().map(String::as_str).collect::<Vec<_>>(),
            vec!["broken", "dangling", "gone"]
        );
        assert_eq!(errors.len(), if cfg!(unix) { 2 } else { 1 }, "{errors:?}");
        assert!(tombstones["broken"].unreadable && tombstones["dangling"].unreadable);
        assert_eq!(tombstones["broken"].directory, "broken");
        assert_eq!(
            tombstones["gone"],
            RetiredNetwork {
                directory: "gone".to_owned(),
                ..retired("gone")
            }
        );
        // An unreadable tombstone stays retired whatever a spec declares.
        assert!(matches!(
            tombstones["broken"].release_decision(&identity(Some(OTHER), None)),
            ReleaseDecision::StaysRetired(_)
        ));

        let (store, errors) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        assert_eq!(errors.len(), if cfg!(unix) { 2 } else { 1 }, "{errors:?}");
        assert_eq!(store.catalogs.keys().collect::<Vec<_>>(), vec!["live"]);
        assert!(store.is_retired("gone") && store.is_retired("broken"));
        assert!(store.is_retired("dangling"));
        assert!(!store.is_retired("live") && !store.is_retired("old"));
        let config = OwnerBackupConfig::with_root(root.clone());
        assert!(startup_restore_path(&config, "gone").is_err());
        assert!(startup_restore_path(&config, "broken").is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Backup files and catalogs are given their names without ever
    /// replacing a file already there.
    #[test]
    fn a_new_name_never_replaces_a_file() {
        let root = temp_root("link-new");
        let (from, taken, free) = (root.join("a"), root.join("b"), root.join("c"));
        std::fs::write(&from, b"new").unwrap();
        std::fs::write(&taken, b"kept").unwrap();
        let error = link_new(&from, &taken).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&taken).unwrap(), b"kept");
        assert_eq!(std::fs::read(&from).unwrap(), b"new");
        assert_eq!(link_new(&from, &free).unwrap(), NewName::Linked);
        assert_eq!(std::fs::read(&free).unwrap(), b"new");
        assert!(!from.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// Backups never stop for want of a filesystem feature: without hard
    /// links the name is given by `renameat2(RENAME_NOREPLACE)`, and without
    /// that flag (the NFS client answers EINVAL) by a check and a rename.
    /// Each step still refuses a name that is taken; any other error is
    /// returned as it is.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_name_falls_back_when_the_filesystem_lacks_a_feature() {
        let root = temp_root("link-fallback");
        // This test's own record of alerted filesystems.
        let seen = std::sync::Mutex::new(HashSet::new());
        let errno = std::io::Error::from_raw_os_error;
        let place_with =
            |name: &str, link_error: i32, rename_error: Option<i32>, probe_error: Option<i32>| {
                let (from, to) = (root.join(format!("{name}.partial")), root.join(name));
                std::fs::write(&from, name).unwrap();
                let placed = link_new_with(
                    &from,
                    &to,
                    NewNamePrimitives {
                        link: |_: &Path, _: &Path| Err(errno(link_error)),
                        rename_noreplace: |from: &Path, to: &Path| match rename_error {
                            Some(code) => Err(errno(code)),
                            None => rename_noreplace(from, to),
                        },
                        probe: |to: &Path| match probe_error {
                            Some(code) => Err(errno(code)),
                            None => std::fs::symlink_metadata(to).map(|_| ()),
                        },
                        weakened: &seen,
                    },
                );
                (placed, from, to)
            };
        let place = |name: &str, link_error: i32, rename_error: Option<i32>| {
            place_with(name, link_error, rename_error, None)
        };
        // No hard links (EPERM, EXDEV, EOPNOTSUPP): the no-replace rename.
        for (name, code) in [
            ("eperm", libc::EPERM),
            ("exdev", libc::EXDEV),
            ("eopnotsupp", libc::EOPNOTSUPP),
        ] {
            let (placed, from, to) = place(name, code, None);
            assert_eq!(placed.unwrap(), NewName::RenamedNoReplace, "{name}");
            assert_eq!(std::fs::read(&to).unwrap(), name.as_bytes());
            assert!(!from.exists());
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing weakened yet");
        // Nor RENAME_NOREPLACE (EINVAL on NFS, ENOSYS, EOPNOTSUPP): a check
        // and a rename.
        for (name, code) in [
            ("einval", libc::EINVAL),
            ("enosys", libc::ENOSYS),
            ("enotsup", libc::EOPNOTSUPP),
        ] {
            let (placed, from, to) = place(name, libc::EPERM, Some(code));
            assert_eq!(placed.unwrap(), NewName::CheckedRename, "{name}");
            assert_eq!(std::fs::read(&to).unwrap(), name.as_bytes());
            assert!(!from.exists());
        }
        // A taken name is refused at every step.
        std::fs::write(root.join("taken"), b"kept").unwrap();
        for rename_error in [None, Some(libc::EINVAL)] {
            let (placed, from, to) = place("taken", libc::EXDEV, rename_error);
            assert_eq!(
                placed.unwrap_err().kind(),
                std::io::ErrorKind::AlreadyExists,
                "{rename_error:?}"
            );
            assert_eq!(std::fs::read(&to).unwrap(), b"kept");
            assert!(from.exists(), "the new file is left for its writer");
            std::fs::remove_file(from).unwrap();
        }
        // A check that fails other than with NotFound says nothing: the
        // error is returned and nothing is renamed over the file there.
        for code in [libc::EIO, libc::ESTALE, libc::EACCES] {
            let (placed, from, to) =
                place_with("taken", libc::EPERM, Some(libc::EINVAL), Some(code));
            assert_eq!(placed.unwrap_err().raw_os_error(), Some(code));
            assert_eq!(std::fs::read(&to).unwrap(), b"kept", "errno {code}");
            assert!(from.exists());
            std::fs::remove_file(from).unwrap();
        }
        // Other errors are not a missing feature: no fallback.
        let (placed, from, to) = place("enoent", libc::ENOENT, Some(libc::EINVAL));
        assert_eq!(placed.unwrap_err().raw_os_error(), Some(libc::ENOENT));
        assert!(from.exists() && !to.exists());
        let (placed, _, to) = place("eacces", libc::EXDEV, Some(libc::EACCES));
        assert_eq!(placed.unwrap_err().raw_os_error(), Some(libc::EACCES));
        assert!(!to.exists());
        // The weakened guarantee is logged once per filesystem: all of the
        // above were on one.
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(!weakened_on(&seen, &root.join("any")), "already logged");
        let _ = std::fs::remove_dir_all(root);
    }

    /// A retire that stopped before its catalog rename is finished at the
    /// next start; a catalog beside one already renamed is kept (both).
    #[test]
    fn a_start_renames_a_retired_networks_catalog() {
        let root = temp_root("redo-rename");
        for network_id in ["stopped", "rolled-back"] {
            let mut catalog = BackupCatalog::new(network_id);
            catalog.record(entry(1, &[0], 10));
            save_catalog(&root, &catalog).unwrap();
            write_tombstone(&root, &retired(network_id)).unwrap();
        }
        let rolled_back = network_dir(&root, "rolled-back");
        std::fs::write(rolled_back.join(RETIRED_CATALOG_FILE), b"retired").unwrap();
        let (store, errors) = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone()));
        let stopped = network_dir(&root, "stopped");
        assert!(!stopped.join(CATALOG_FILE).exists());
        assert!(stopped.join(RETIRED_CATALOG_FILE).exists());
        assert!(rolled_back.join(CATALOG_FILE).exists());
        assert_eq!(
            std::fs::read(rolled_back.join(RETIRED_CATALOG_FILE)).unwrap(),
            b"retired"
        );
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(store.is_retired("stopped") && store.is_retired("rolled-back"));
        assert!(store.catalogs.is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    /// A retired network's catalog is renamed (never deleted) so a release
    /// that predates tombstones does not restore it; it is never written
    /// again, and an unreadable tombstone still finds its network's id in it.
    #[test]
    fn a_retired_catalog_is_renamed_and_never_written_again() {
        let root = temp_root("retire-catalog");
        let mut store = OwnerBackupStore::open(OwnerBackupConfig::with_root(root.clone())).0;
        let mut catalog = BackupCatalog::new("net/1");
        catalog.record(entry(1, &[0], 10));
        store.catalogs.insert("net/1".to_owned(), catalog);
        store.catalog_write("net/1").unwrap().write().unwrap();
        let directory = network_dir(&root, "net/1");
        let before = std::fs::read(directory.join(CATALOG_FILE)).unwrap();
        let stale = store.catalog_write("net/1").unwrap();
        std::fs::write(tombstone_path(&root, "net/1"), b"{ not json").unwrap();

        assert_eq!(retire_catalog(&root, "net_1"), Ok(true));
        assert!(!directory.join(CATALOG_FILE).exists());
        assert_eq!(
            std::fs::read(directory.join(RETIRED_CATALOG_FILE)).unwrap(),
            before
        );
        // Nothing to rename the second time.
        assert_eq!(retire_catalog(&root, "net_1"), Ok(false));
        // A catalog write taken before the retire lands after it: skipped.
        stale.write().unwrap();
        assert!(!directory.join(CATALOG_FILE).exists());
        let (tombstones, _) = load_tombstones(&root);
        assert!(tombstones["net/1"].unreadable, "{tombstones:?}");
        assert_eq!(tombstones["net/1"].directory, "net_1");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_retired_generation_is_moved_aside_whole_and_never_replaces_another() {
        let root = temp_root("archive");
        let mut catalog = BackupCatalog::new("net");
        catalog.record(entry(1, &[0], 10));
        save_catalog(&root, &catalog).unwrap();
        std::fs::write(network_dir(&root, "net").join("b.json"), b"backup").unwrap();
        write_tombstone(&root, &retired("net")).unwrap();
        let at = 1_797_984_000_000;
        let first = archive_retired_generation(&root, "net", at).unwrap();
        assert_eq!(
            first,
            root.join(RETIRED_ARCHIVE_DIR).join("net-20261223T000000Z")
        );
        assert!(!network_dir(&root, "net").exists());
        assert_eq!(std::fs::read(first.join("b.json")).unwrap(), b"backup");
        assert!(first.join(RETIRED_FILE).exists() && first.join(CATALOG_FILE).exists());

        // A second generation retired and released within the same second.
        save_catalog(&root, &catalog).unwrap();
        write_tombstone(&root, &retired("net")).unwrap();
        let second = archive_retired_generation(&root, "net", at).unwrap();
        assert_eq!(
            second,
            root.join(RETIRED_ARCHIVE_DIR)
                .join("net-20261223T000000Z-1")
        );
        assert_eq!(std::fs::read(first.join("b.json")).unwrap(), b"backup");
        assert!(second.join(RETIRED_FILE).exists());
        // Nothing to move: an error, and nothing changed.
        assert!(archive_retired_generation(&root, "net", at).is_err());
        assert!(first.exists() && second.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    /// An entry of one line (layers [0], node "cpu-c"), full or a delta of
    /// `base`.
    fn line_entry(seq: u64, written_at_ms: u64, base: Option<&BackupEntry>) -> BackupEntry {
        let mut entry = entry(seq, &[0], written_at_ms);
        entry.source_node = "cpu-c".to_owned();
        entry.sha256 = format!("{seq:064x}");
        entry.bytes = 1_000;
        if let Some(base) = base {
            entry.file = crate::backup_delta::delta_file_name(&entry.file);
            entry.delta = Some(DeltaOf {
                base_seq: base.seq,
                base_file: base.file.clone(),
                base_bytes: base.bytes,
                base_sha256: base.sha256.clone(),
                file_bytes: 100,
            });
        }
        entry
    }

    fn policy() -> DeltaPolicy {
        DeltaPolicy::with_interval(std::time::Duration::from_secs(900))
    }

    /// Deltas are written in a list of their own: a release that predates
    /// them reads the full entries only (their bases), keeps the deltas
    /// among the fields it does not know, and this one reads them back.
    #[test]
    fn deltas_are_listed_apart_so_older_releases_see_only_full_backups() {
        let base = line_entry(1, 1_000, None);
        let delta = line_entry(2, 2_000, Some(&base));
        let catalog = catalog(vec![base.clone(), delta.clone()]);
        let value = serde_json::to_value(&catalog).unwrap();
        let full = value["entries"].as_array().unwrap();
        assert_eq!(full.len(), 1);
        assert_eq!(full[0]["seq"], 1);
        assert!(full[0].get("delta").is_none());
        let deltas = value["delta_entries"].as_array().unwrap();
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0]["delta"]["base_seq"], 1);

        // An older release: the same struct without delta support.
        #[derive(Serialize, Deserialize)]
        struct OlderCatalog {
            version: u32,
            network_id: String,
            next_seq: u64,
            entries: Vec<serde_json::Value>,
            #[serde(flatten)]
            extra: BTreeMap<String, serde_json::Value>,
        }
        let older: OlderCatalog = serde_json::from_value(value).unwrap();
        assert_eq!(older.entries.len(), 1, "an older release sees the base");
        assert_eq!(older.next_seq, 3);
        let rewritten = serde_json::to_vec(&older).unwrap();
        let back: BackupCatalog = serde_json::from_slice(&rewritten).unwrap();
        assert_eq!(
            back.entries, catalog.entries,
            "its rewrite keeps the deltas"
        );
        assert_eq!(back.restore_point_for(&[0]).map(|entry| entry.seq), Some(2));

        // A catalog without deltas is written as before.
        let plain = serde_json::to_value(super::tests::catalog(vec![base])).unwrap();
        assert!(plain.get("delta_entries").is_none());
    }

    /// A delta is a restore point only with its base listed, intact and
    /// full; retention keeps the base of every delta it keeps.
    #[test]
    fn a_delta_needs_its_base_and_retention_always_keeps_it() {
        let base = line_entry(1, 1_000, None);
        let mut catalog = catalog(vec![base.clone()]);
        for seq in 2..=5 {
            catalog.record(line_entry(seq, seq * 1_000, Some(&base)));
            let dropped = catalog.prune(2, &HashSet::new());
            assert!(
                dropped.iter().all(|entry| entry.seq != 1),
                "the base of kept deltas is never dropped"
            );
            assert!(catalog.entries.iter().any(|entry| entry.seq == 1));
            assert_eq!(
                catalog.restore_point_for(&[0]).map(|entry| entry.seq),
                Some(seq)
            );
        }
        // A new base: the old one goes once no kept delta needs it.
        let rebased = line_entry(6, 6_000, None);
        catalog.record(rebased.clone());
        catalog.prune(2, &HashSet::new());
        let kept = catalog
            .entries
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>();
        assert_eq!(kept, vec![1, 5, 6], "delta 5 (a generation) keeps base 1");
        catalog.record(line_entry(7, 7_000, Some(&rebased)));
        catalog.prune(2, &HashSet::new());
        let kept = catalog
            .entries
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>();
        assert_eq!(kept, vec![6, 7]);

        // A damaged or missing base makes its deltas no restore points:
        // the newest backup that composes is.
        let mut damaged = catalog.clone();
        damaged.invalidate(6);
        assert_eq!(damaged.restore_point_for(&[0]), None);
        let mut missing = catalog.clone();
        missing.entries.retain(|entry| entry.seq != 6);
        assert_eq!(missing.restore_point_for(&[0]), None);
        // A pinned delta pins its base too.
        let mut pinned = catalog.clone();
        pinned.record(line_entry(8, 8_000, None));
        pinned.record(line_entry(9, 9_000, None));
        pinned.prune(1, &HashSet::from([7]));
        let kept = pinned
            .entries
            .iter()
            .map(|entry| entry.seq)
            .collect::<Vec<_>>();
        assert_eq!(kept, vec![6, 7, 9]);
    }

    /// The delta policy: the newest full backup of the same line is the
    /// base until it ages past the rebase interval or the line's latest
    /// delta outgrows the ratio; another line, a replacement or a Reset in
    /// force start a new base.
    #[test]
    fn the_delta_policy_rebases_by_age_size_line_and_replacement() {
        let policy = policy();
        let mut catalog = BackupCatalog::new("net");
        assert_eq!(catalog.delta_base_for(&[0], "cpu-c", 2_000, &policy), None);
        let base = line_entry(1, 1_000, None);
        catalog.record(base.clone());
        let planned = catalog
            .delta_base_for(&[0], "cpu-c", 2_000, &policy)
            .expect("a base");
        assert_eq!(
            (planned.base_seq, planned.base_file.as_str()),
            (1, base.file.as_str())
        );
        assert_eq!(planned.base_sha256, base.sha256);
        // Another layer group or node is another line.
        assert_eq!(
            catalog.delta_base_for(&[0, 1], "cpu-c", 2_000, &policy),
            None
        );
        assert_eq!(catalog.delta_base_for(&[0], "cpu-d", 2_000, &policy), None);
        // Too old.
        let late = 1_000 + policy.rebase_after.as_millis() as u64;
        assert_eq!(catalog.delta_base_for(&[0], "cpu-c", late, &policy), None);
        // The latest delta outgrew the ratio.
        let mut grown = line_entry(2, 2_000, Some(&base));
        grown.delta.as_mut().unwrap().file_bytes = 600;
        let mut outgrown = catalog.clone();
        outgrown.record(grown);
        assert_eq!(outgrown.delta_base_for(&[0], "cpu-c", 3_000, &policy), None);
        let mut small = catalog.clone();
        small.record(line_entry(2, 2_000, Some(&base)));
        assert_eq!(
            small
                .delta_base_for(&[0], "cpu-c", 3_000, &policy)
                .map(|base| base.base_seq),
            Some(1)
        );
        // An operator replacement since the base.
        let mut replaced = catalog.clone();
        replaced.replaced_at_ms = 1_500;
        assert_eq!(replaced.delta_base_for(&[0], "cpu-c", 3_000, &policy), None);
        // A Reset in force that the base predates.
        let mut reset = catalog.clone();
        reset.reset = issued_reset(1_500, 2);
        assert_eq!(reset.delta_base_for(&[0], "cpu-c", 3_000, &policy), None);
    }

    /// Every reader of a backup file sees an incremental backup as the
    /// snapshot it composes: its digest (verification), its leading `net`
    /// object (depth), its metadata, a load streamed from it, and the file
    /// a restarted orchestrator holds, which is written once beside it.
    #[test]
    fn readers_see_an_incremental_backup_as_its_composed_snapshot() {
        let root = std::env::temp_dir().join(format!("nm-delta-readers-{}", fastrand::u64(..)));
        let dir = network_dir(&root, "net");
        std::fs::create_dir_all(&dir).unwrap();
        let runner = crate::runner::Runner::new(
            crate::config::LIFParams::default(),
            crate::config::STDPParams::default(),
            crate::config::NetworkConfig::default(),
            crate::sim::NeuronModel::Aarnn,
            crate::sim::Learning::Aarnn,
        );
        let base_bytes = serde_json::to_vec(&runner.snapshot()).unwrap();
        let mut later = runner.snapshot();
        later.t += 25;
        later.t_ms += 25.0;
        let new_bytes = serde_json::to_vec(&later).unwrap();
        let mut base = line_entry(1, 1_000, None);
        std::fs::write(dir.join(&base.file), &base_bytes).unwrap();
        let (bytes, sha256, load_seed) = digest_file(&dir.join(&base.file)).unwrap();
        (base.bytes, base.sha256, base.load_seed) = (bytes, sha256, load_seed);
        let mut delta = line_entry(2, 2_000, Some(&base));
        let new_sha256 = crate::snapshot_transfer::hex_digest(&Sha256::digest(&new_bytes));
        let stats = crate::backup_delta::encode_file(
            &dir.join(&base.file),
            base.bytes,
            &base.sha256,
            &new_bytes[..],
            new_bytes.len() as u64,
            &new_sha256,
            std::fs::File::create_new(dir.join(&delta.file)).unwrap(),
        )
        .unwrap();
        // Only the step and time changed: all but their digits is copied.
        assert!(stats.literal <= 64, "{stats:?}");
        delta.bytes = new_bytes.len() as u64;
        delta.sha256 = new_sha256.clone();
        delta.delta.as_mut().unwrap().file_bytes = stats.file_bytes;
        let path = entry_path(&root, "net", &delta);

        verify_entry(&root, "net", &delta).expect("the composed snapshot verifies");
        let (_, _, seed) = digest_file(&path).unwrap();
        let mut expected_seed = LoadSeed::new(new_bytes.len() as u64);
        expected_seed.update(&new_bytes);
        assert_eq!(seed, expected_seed.finish());
        assert_eq!(
            snapshot_aarnn_depth(&path),
            snapshot_aarnn_depth(&dir.join(&base.file))
        );
        let metadata = crate::runner::decode_snapshot_metadata_from_path(&path).unwrap();
        assert_eq!(metadata.t, later.t);

        let (sender, mut receiver) = tokio::sync::mpsc::channel(1024);
        crate::load_payload::stream_file_chunks(&path, delta.bytes, &sender).unwrap();
        drop(sender);
        let mut streamed = Vec::new();
        while let Some(chunk) = receiver.blocking_recv() {
            streamed.extend_from_slice(&chunk.unwrap().payload);
        }
        assert_eq!(streamed, new_bytes, "a load streams the composed bytes");

        let held = held_snapshot_path(&root, "net", &delta).unwrap();
        assert_ne!(held, path);
        assert_eq!(std::fs::read(&held).unwrap(), new_bytes);
        // Held again: reused; held for a full entry: the copy is removed.
        assert_eq!(held_snapshot_path(&root, "net", &delta).unwrap(), held);
        assert_eq!(
            held_snapshot_path(&root, "net", &base).unwrap(),
            dir.join(&base.file)
        );
        assert!(!held.exists());

        // A changed base is caught: the delta no longer verifies.
        std::fs::write(dir.join(&base.file), b"{}").unwrap();
        assert!(verify_entry(&root, "net", &delta).is_err());
        assert!(held_snapshot_path(&root, "net", &delta).is_err());
        // An operator never imports a delta file.
        assert!(refuse_delta_import(&path).is_err());
        assert!(refuse_delta_import(&dir.join(&base.file)).is_ok());
        let _ = std::fs::remove_dir_all(root);
    }
}
