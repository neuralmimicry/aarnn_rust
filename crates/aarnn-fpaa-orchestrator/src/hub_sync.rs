// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Pushes circuit provenance records to the AMES hub
//! (`POST /api/ames/v1/circuits`), so every validated, more optimal circuit a
//! node finds reaches the estate's registry, not only the node's own disk.
//!
//! - **Never blocks the orchestrator.** The worker offers each record it
//!   wrote with `try_send` into a bounded queue; a full queue drops only the
//!   announcement, never the record.
//! - **Persistent.** The circuit directory is the queue: a record is on
//!   disk before it is announced, and a ledger (`.hub-sync.jsonl` in the
//!   same directory) lists the files the hub has answered for. Anything
//!   not in the ledger is sent again after a failure, a full queue or a
//!   restart.
//! - **Backfill.** At start-up (and every `rescan_s`) the directory is
//!   scanned, so records written before this existed, or by another process
//!   sharing the directory, are sent too.
//! - **Retries with backoff.** A transport error, 429 or 5xx stops the cycle
//!   and backs off exponentially (5 s doubling to 10 min); 401/403 back off
//!   10 min (a credential problem); a record the hub refuses as invalid (400,
//!   413, 415, 422), or a file that is not a record, is written to the
//!   ledger as rejected and not sent again.
//! - **Idempotent.** Records carry global ids (`circuit::assign_global_id`);
//!   a legacy record without an origin is given one when it is sent (the file
//!   on disk is never changed), and the hub stores an event once by its body
//!   hash whatever id it arrives under.

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::circuit::{CircuitRecord, assign_global_id};

/// The ledger of files the hub has answered for, in the circuit directory.
pub const LEDGER: &str = ".hub-sync.jsonl";
/// Largest record file sent (the hub's default ingest cap is 1 MiB).
const MAX_RECORD_BYTES: u64 = 1024 * 1024;
/// Records kept in memory when there is no circuit directory.
const MEMORY_QUEUE: usize = 256;
/// Files waiting in memory (more are found again by the next rescan).
const FILE_QUEUE: usize = 4096;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CircuitPushConfig {
    /// The AMES hub base URL.
    pub hub_url: String,
    /// Bearer token (`ames:use`) file, re-read for every request.
    pub token_file: Option<PathBuf>,
    /// This node's host: names legacy records that have no origin.
    pub host: Option<String>,
    /// Send the records already in the directory at start-up.
    pub backfill: bool,
    /// Records sent per cycle at most.
    pub max_per_cycle: usize,
    /// Rescan the directory this often for records nobody announced.
    pub rescan_s: f64,
    /// Announcements buffered between the worker and the sender.
    pub queue: usize,
    /// First backoff after a failure (doubling to 10 min).
    pub retry_initial_s: f64,
}

impl CircuitPushConfig {
    pub fn new(hub_url: impl Into<String>) -> Self {
        Self {
            hub_url: hub_url.into(),
            token_file: None,
            host: None,
            backfill: true,
            max_per_cycle: 32,
            rescan_s: 300.0,
            queue: 256,
            retry_initial_s: 5.0,
        }
    }
}

/// Counters, shared with the runtime's stats.
#[derive(Debug, Default)]
pub struct PushStats {
    /// Records the hub stored (201).
    pub pushed: AtomicU64,
    /// Records the hub already had (200).
    pub duplicates: AtomicU64,
    /// Records the hub refused as invalid (not sent again).
    pub rejected: AtomicU64,
    /// Failed attempts (sent again later).
    pub errors: AtomicU64,
    /// Records waiting to be sent.
    pub pending: AtomicU64,
    /// Announcements or in-memory records dropped because a queue was full.
    pub dropped: AtomicU64,
    pub last_error: Mutex<Option<String>>,
}

impl PushStats {
    /// The reason is recorded before the failure is counted: whoever reads
    /// a count that includes it (`OrchestratorHandle::stats` loads the
    /// count, then takes this lock) also reads why.
    fn fail(&self, e: String) {
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(e);
        self.errors.fetch_add(1, Ordering::Relaxed);
    }
}

enum Item {
    File(PathBuf),
    Record(Box<CircuitRecord>),
}

/// Offers records to the sender; cheap to clone, never blocks.
#[derive(Clone)]
pub struct PushSender {
    tx: SyncSender<Item>,
    stats: Arc<PushStats>,
}

impl PushSender {
    /// A record file the log just wrote. False when the queue was full (the
    /// next rescan finds it).
    pub fn offer_file(&self, path: &Path) -> bool {
        self.offer(Item::File(path.to_path_buf()))
    }

    /// A record kept only in memory (no circuit directory).
    pub fn offer_record(&self, record: &CircuitRecord) -> bool {
        self.offer(Item::Record(Box::new(record.clone())))
    }

    fn offer(&self, item: Item) -> bool {
        match self.tx.try_send(item) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }
}

/// The sending thread. Dropping it asks the thread to stop after the
/// request in flight (at most one request timeout).
pub struct CircuitPusher {
    sender: PushSender,
    stop: Arc<AtomicBool>,
}

impl CircuitPusher {
    pub fn spawn(
        cfg: CircuitPushConfig,
        dir: Option<PathBuf>,
        stats: Arc<PushStats>,
    ) -> std::io::Result<Self> {
        let (tx, rx) = sync_channel::<Item>(cfg.queue.max(1));
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        let st = Arc::clone(&stats);
        std::thread::Builder::new()
            .name("fpaa-circuit-push".into())
            .spawn(move || run(cfg, dir, rx, st, s))?;
        Ok(Self {
            sender: PushSender { tx, stats },
            stop,
        })
    }

    pub fn sender(&self) -> PushSender {
        self.sender.clone()
    }
}

impl Drop for CircuitPusher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// What the hub said about one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Stored,
    Duplicate,
    /// Invalid: never sent again.
    Rejected,
    /// Try again after the backoff.
    Retry {
        auth: bool,
    },
}

fn classify(status: u16) -> Outcome {
    match status {
        201 => Outcome::Stored,
        200..=299 => Outcome::Duplicate,
        400 | 413 | 415 | 422 => Outcome::Rejected,
        401 | 403 => Outcome::Retry { auth: true },
        _ => Outcome::Retry { auth: false },
    }
}

/// Files the ledger says the hub has answered for (stored, duplicate or
/// rejected).
pub fn read_ledger(dir: &Path) -> HashSet<String> {
    let Ok(text) = std::fs::read_to_string(dir.join(LEDGER)) else {
        return HashSet::new();
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .filter_map(|v| v.get("file").and_then(|f| f.as_str()).map(str::to_string))
        .collect()
}

fn append_ledger(dir: &Path, line: &serde_json::Value) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LEDGER))?;
    // One write per line: concurrent writers sharing the directory append
    // whole lines.
    f.write_all(format!("{line}\n").as_bytes())
}

/// Record files in the directory (`*.json`, not hidden), oldest name first.
pub fn record_files(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = rd
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".json") && !n.starts_with('.'))
        .collect();
    names.sort();
    names
}

fn load(path: &Path) -> Result<CircuitRecord, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_RECORD_BYTES {
        return Err(format!("{} bytes (> {MAX_RECORD_BYTES})", meta.len()));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    serde_json::from_slice(&bytes).map_err(|e| format!("not a CircuitRecord: {e}"))
}

struct Sender {
    cfg: CircuitPushConfig,
    dir: Option<PathBuf>,
    http: reqwest::blocking::Client,
    url: String,
    stats: Arc<PushStats>,
    acked: HashSet<String>,
    files: VecDeque<String>,
    queued: HashSet<String>,
    records: VecDeque<CircuitRecord>,
    backoff: Duration,
    next_attempt: Instant,
}

impl Sender {
    fn pending(&self) -> u64 {
        (self.files.len() + self.records.len()) as u64
    }

    fn queue_file(&mut self, name: String) {
        if self.acked.contains(&name) || self.queued.contains(&name) {
            return;
        }
        if self.files.len() >= FILE_QUEUE {
            // Still on disk: the next rescan finds it.
            self.stats.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.queued.insert(name.clone());
        self.files.push_back(name);
    }

    fn scan(&mut self) {
        let Some(dir) = self.dir.clone() else {
            return;
        };
        for name in record_files(&dir) {
            self.queue_file(name);
        }
    }

    fn take(&mut self, item: Item) {
        match item {
            Item::File(p) => {
                let in_dir = self.dir.as_ref().is_some_and(|d| p.parent() == Some(d));
                match (in_dir, p.file_name().and_then(|n| n.to_str())) {
                    (true, Some(name)) => self.queue_file(name.to_string()),
                    // A file elsewhere: send its content from memory.
                    _ => match load(&p) {
                        Ok(r) => self.take(Item::Record(Box::new(r))),
                        Err(e) => self.stats.fail(format!("{}: {e}", p.display())),
                    },
                }
            }
            Item::Record(r) => {
                if self.records.len() >= MEMORY_QUEUE {
                    self.records.pop_front();
                    self.stats.dropped.fetch_add(1, Ordering::Relaxed);
                }
                self.records.push_back(*r);
            }
        }
    }

    fn post(&self, record: &CircuitRecord) -> Result<(u16, String), String> {
        let mut req = self.http.post(&self.url).json(record);
        if let Some(path) = &self.cfg.token_file {
            let token = std::fs::read_to_string(path)
                .map_err(|e| format!("hub token {}: {e}", path.display()))?;
            req = req.bearer_auth(token.trim());
        }
        let r = req.send().map_err(|e| e.without_url().to_string())?;
        let status = r.status().as_u16();
        let body: String = r
            .text()
            .unwrap_or_default()
            .chars()
            .filter(|c| !c.is_control())
            .take(240)
            .collect();
        Ok((status, body))
    }

    /// Sends one record; `Err(auth)` stops the cycle.
    fn send(&mut self, record: &mut CircuitRecord, file: Option<&str>) -> Result<(), bool> {
        // Legacy records (no origin) are named by this host when sent; the
        // file on disk keeps its old id.
        assign_global_id(record, None, self.cfg.host.as_deref());
        let (status, body) = match self.post(record) {
            Ok(x) => x,
            Err(e) => {
                self.stats.fail(e);
                return Err(false);
            }
        };
        let outcome = classify(status);
        match outcome {
            Outcome::Stored => {
                self.stats.pushed.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::Duplicate => {
                self.stats.duplicates.fetch_add(1, Ordering::Relaxed);
            }
            Outcome::Rejected => {
                self.stats.rejected.fetch_add(1, Ordering::Relaxed);
                *self
                    .stats
                    .last_error
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) =
                    Some(format!("hub refused {} ({status}): {body}", record.id));
            }
            Outcome::Retry { auth } => {
                self.stats.fail(format!("hub answered {status}: {body}"));
                return Err(auth);
            }
        }
        if let (Some(dir), Some(file)) = (&self.dir, file) {
            let hub_id = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(str::to_string));
            let line = json!({
                "file": file,
                "id": record.id,
                "hub_id": hub_id,
                "status": status,
                "unix_s": std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0),
            });
            if let Err(e) = append_ledger(dir, &line) {
                // The hub has it; a restart sends it again (idempotent).
                self.stats.fail(format!("ledger: {e}"));
            }
            self.acked.insert(file.to_string());
        }
        Ok(())
    }

    fn reject_local(&mut self, dir: &Path, name: &str, e: &str) {
        self.stats.rejected.fetch_add(1, Ordering::Relaxed);
        *self
            .stats
            .last_error
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(format!("{name}: {e}"));
        let line = json!({"file": name, "status": 0, "error": e});
        if let Err(e) = append_ledger(dir, &line) {
            self.stats.fail(format!("ledger: {e}"));
        }
        self.acked.insert(name.to_string());
    }

    fn cycle(&mut self) {
        let mut sent = 0;
        while sent < self.cfg.max_per_cycle.max(1) {
            let (mut record, file) = if let Some(r) = self.records.front() {
                (r.clone(), None)
            } else if let Some(name) = self.files.front().cloned() {
                let Some(dir) = self.dir.clone() else {
                    self.files.pop_front();
                    continue;
                };
                match load(&dir.join(&name)) {
                    Ok(r) => (r, Some(name)),
                    Err(e) => {
                        // Not a record (the log writes atomically, so it is
                        // not half written): never sent, noted once.
                        self.files.pop_front();
                        self.queued.remove(&name);
                        self.reject_local(&dir, &name, &e);
                        continue;
                    }
                }
            } else {
                break;
            };
            match self.send(&mut record, file.as_deref()) {
                Ok(()) => {
                    if file.is_some() {
                        if let Some(name) = self.files.pop_front() {
                            self.queued.remove(&name);
                        }
                    } else {
                        self.records.pop_front();
                    }
                    self.backoff = Duration::ZERO;
                    sent += 1;
                }
                Err(auth) => {
                    self.backoff = if auth {
                        Duration::from_secs(600)
                    } else if self.backoff.is_zero() {
                        Duration::from_secs_f64(self.cfg.retry_initial_s.clamp(0.01, 600.0))
                    } else {
                        (self.backoff * 2).min(Duration::from_secs(600))
                    };
                    self.next_attempt = Instant::now() + self.backoff;
                    break;
                }
            }
        }
    }
}

fn run(
    cfg: CircuitPushConfig,
    dir: Option<PathBuf>,
    rx: Receiver<Item>,
    stats: Arc<PushStats>,
    stop: Arc<AtomicBool>,
) {
    let http = match reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(h) => h,
        Err(e) => {
            stats.fail(format!("http client: {e}"));
            return;
        }
    };
    let url = format!("{}/api/ames/v1/circuits", cfg.hub_url.trim_end_matches('/'));
    let acked = dir.as_deref().map(read_ledger).unwrap_or_default();
    let rescan = Duration::from_secs_f64(cfg.rescan_s.clamp(1.0, 86_400.0));
    let mut s = Sender {
        cfg,
        dir,
        http,
        url,
        stats,
        acked,
        files: VecDeque::new(),
        queued: HashSet::new(),
        records: VecDeque::new(),
        backoff: Duration::ZERO,
        next_attempt: Instant::now(),
    };
    if s.cfg.backfill {
        s.scan();
    }
    let mut last_scan = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(item) => {
                s.take(item);
                while let Ok(item) = rx.try_recv() {
                    s.take(item);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // The orchestrator is gone: finish what is queued unless
                // asked to stop.
                if s.pending() == 0 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        if last_scan.elapsed() >= rescan {
            last_scan = Instant::now();
            s.scan();
        }
        if s.pending() > 0 && Instant::now() >= s.next_attempt {
            s.cycle();
        }
        s.stats.pending.store(s.pending(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_answers_are_classified() {
        assert_eq!(classify(201), Outcome::Stored);
        assert_eq!(classify(200), Outcome::Duplicate);
        assert_eq!(classify(422), Outcome::Rejected);
        assert_eq!(classify(400), Outcome::Rejected);
        assert_eq!(classify(401), Outcome::Retry { auth: true });
        assert_eq!(classify(403), Outcome::Retry { auth: true });
        assert_eq!(classify(429), Outcome::Retry { auth: false });
        assert_eq!(classify(503), Outcome::Retry { auth: false });
    }

    #[test]
    fn ledger_and_files() {
        let dir = std::env::temp_dir().join(format!(
            "aarnn-hub-sync-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["b.json", "a.json", ".a.json.tmp", "index.jsonl", "a.cir"] {
            std::fs::write(dir.join(f), "{}").unwrap();
        }
        assert_eq!(record_files(&dir), vec!["a.json", "b.json"]);
        append_ledger(&dir, &json!({"file": "a.json", "status": 201})).unwrap();
        std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join(LEDGER))
            .unwrap()
            .write_all(b"not json\n")
            .unwrap();
        let acked = read_ledger(&dir);
        assert!(acked.contains("a.json") && !acked.contains("b.json"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
