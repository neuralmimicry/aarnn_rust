// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The cluster state lock with a hold-time watchdog.
//!
//! Every RPC, heartbeat, placement pass and spike route of a distributed node
//! takes the one `RwLock` around its `NodeState`. A writer that parses or
//! copies a checkpoint while holding it stalls every network the node serves:
//! a 330 MB connectome held it for 54 s on 15 Dec 2026, long enough for
//! worker heartbeats to time out. [`ClusterLock`] wraps the Tokio lock with
//! the same methods and records, per call site, how long each acquisition
//! waited and was held:
//!
//! - a hold above `NM_CLUSTER_LOCK_WARN_MS` (default 50) logs a `[warn]`
//!   naming the call site (at most once per site every 10 s);
//! - per-site counts, totals and maxima and a hold-time histogram feed the
//!   orchestrator dashboard and the Prometheus endpoint.
//!
//! The fast path takes two clock readings and a few relaxed atomic updates in
//! a fixed table; it never allocates or locks.
//!
//! A hold of [`crate::node_liveness::STALL_MIN`] or more is also journaled in
//! the lock's [`StallJournal`] before the lock is released: no heartbeat can
//! be taken during it, and the orchestrator does not evict a worker for
//! silence it caused (see [`crate::node_liveness`]).

use std::future::Future;
use std::panic::Location;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard, TryLockError};

use crate::node_liveness::StallJournal;

/// `NM_CLUSTER_LOCK_WARN_MS`: hold time above which a `[warn]` names the
/// call site.
pub const WARN_ENV: &str = "NM_CLUSTER_LOCK_WARN_MS";
const WARN_DEFAULT_MS: u64 = 50;
/// The same call site warns again only after this long.
const WARN_EVERY: Duration = Duration::from_secs(10);
/// Distinct call sites tracked; a site beyond these counts only in the
/// histogram and [`untracked_holds`].
const SITE_SLOTS: usize = 1024;
/// Upper bounds (ms) of the histogram buckets; the last bucket is open.
pub const BUCKET_BOUNDS_MS: [u64; 9] = [1, 5, 10, 50, 100, 500, 1_000, 5_000, 30_000];
const BUCKETS: usize = BUCKET_BOUNDS_MS.len() + 1;

/// Shared or exclusive acquisition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockKind {
    Read = 0,
    Write = 1,
}

impl LockKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// The cluster state lock: a Tokio `RwLock` whose guards report how long
/// they were held (see the module documentation).
#[derive(Debug, Default)]
pub struct ClusterLock<T> {
    inner: RwLock<T>,
    stalls: StallJournal,
}

impl<T> ClusterLock<T> {
    pub fn new(value: T) -> Self {
        Self {
            inner: RwLock::new(value),
            stalls: StallJournal::default(),
        }
    }

    /// Spans of 1 s or more during which this lock was held, and any other
    /// stalls journaled with it (a heartbeat's long wait for it, a stalled
    /// runtime).
    pub fn stalls(&self) -> &StallJournal {
        &self.stalls
    }

    #[track_caller]
    pub fn read(&self) -> impl Future<Output = ClusterReadGuard<'_, T>> + '_ {
        let site = Location::caller();
        let requested = Instant::now();
        async move {
            let guard = self.inner.read().await;
            ClusterReadGuard {
                guard,
                _timer: HoldTimer::start(site, LockKind::Read, requested),
                stalls: &self.stalls,
            }
        }
    }

    #[track_caller]
    pub fn write(&self) -> impl Future<Output = ClusterWriteGuard<'_, T>> + '_ {
        let site = Location::caller();
        let requested = Instant::now();
        async move {
            let guard = self.inner.write().await;
            ClusterWriteGuard {
                guard,
                _timer: HoldTimer::start(site, LockKind::Write, requested),
                stalls: &self.stalls,
            }
        }
    }

    #[track_caller]
    pub fn try_read(&self) -> Result<ClusterReadGuard<'_, T>, TryLockError> {
        let site = Location::caller();
        let requested = Instant::now();
        let guard = self.inner.try_read()?;
        Ok(ClusterReadGuard {
            guard,
            _timer: HoldTimer::start(site, LockKind::Read, requested),
            stalls: &self.stalls,
        })
    }

    #[track_caller]
    pub fn try_write(&self) -> Result<ClusterWriteGuard<'_, T>, TryLockError> {
        let site = Location::caller();
        let requested = Instant::now();
        let guard = self.inner.try_write()?;
        Ok(ClusterWriteGuard {
            guard,
            _timer: HoldTimer::start(site, LockKind::Write, requested),
            stalls: &self.stalls,
        })
    }

    /// Blocking read for code outside the runtime, such as the UI's export
    /// thread (see [`RwLock::blocking_read`]).
    #[track_caller]
    pub fn blocking_read(&self) -> ClusterReadGuard<'_, T> {
        let site = Location::caller();
        let requested = Instant::now();
        let guard = self.inner.blocking_read();
        ClusterReadGuard {
            guard,
            _timer: HoldTimer::start(site, LockKind::Read, requested),
            stalls: &self.stalls,
        }
    }
}

/// Shared access to the cluster state; records its hold when dropped.
pub struct ClusterReadGuard<'a, T> {
    guard: RwLockReadGuard<'a, T>,
    // Declared after the guard: the lock is released before the hold is
    // recorded.
    _timer: HoldTimer,
    stalls: &'a StallJournal,
}

/// Exclusive access to the cluster state; records its hold when dropped.
pub struct ClusterWriteGuard<'a, T> {
    guard: RwLockWriteGuard<'a, T>,
    _timer: HoldTimer,
    stalls: &'a StallJournal,
}

// `drop` runs before the fields are dropped, so while the lock is still held:
// the hold's length is taken here (the timer records it once the lock is
// released), and a long hold is journaled before any waiter gets the lock.
impl<T> Drop for ClusterReadGuard<'_, T> {
    fn drop(&mut self) {
        self._timer.held = Some(self.stalls.note_hold(self._timer.acquired));
    }
}

impl<T> Drop for ClusterWriteGuard<'_, T> {
    fn drop(&mut self) {
        self._timer.held = Some(self.stalls.note_hold(self._timer.acquired));
    }
}

impl<T> std::ops::Deref for ClusterReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::Deref for ClusterWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> std::ops::DerefMut for ClusterWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}

struct HoldTimer {
    site: &'static Location<'static>,
    kind: LockKind,
    requested: Instant,
    acquired: Instant,
    /// The hold's length, taken by the guard just before it releases.
    held: Option<Duration>,
}

impl HoldTimer {
    fn start(site: &'static Location<'static>, kind: LockKind, requested: Instant) -> Self {
        Self {
            site,
            kind,
            requested,
            acquired: Instant::now(),
            held: None,
        }
    }
}

impl Drop for HoldTimer {
    fn drop(&mut self) {
        record(
            self.site,
            self.kind,
            self.held.unwrap_or_else(|| self.acquired.elapsed()),
            self.acquired.saturating_duration_since(self.requested),
        );
    }
}

struct KindStats {
    count: AtomicU64,
    total_ns: AtomicU64,
    max_ns: AtomicU64,
    /// Largest hold since the dashboard last took it.
    window_max_ns: AtomicU64,
    max_wait_ns: AtomicU64,
    /// Holds at or above the warning threshold.
    slow: AtomicU64,
}

impl KindStats {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            total_ns: AtomicU64::new(0),
            max_ns: AtomicU64::new(0),
            window_max_ns: AtomicU64::new(0),
            max_wait_ns: AtomicU64::new(0),
            slow: AtomicU64::new(0),
        }
    }
}

struct SiteSlot {
    site: AtomicPtr<Location<'static>>,
    kinds: [KindStats; 2],
    /// Milliseconds since [`epoch`] of this site's last warning, plus one
    /// (0: never warned).
    last_warn_ms: AtomicU64,
}

impl SiteSlot {
    const fn new() -> Self {
        Self {
            site: AtomicPtr::new(std::ptr::null_mut()),
            kinds: [KindStats::new(), KindStats::new()],
            last_warn_ms: AtomicU64::new(0),
        }
    }
}

static SITES: [SiteSlot; SITE_SLOTS] = [const { SiteSlot::new() }; SITE_SLOTS];
static HISTOGRAM: [[AtomicU64; BUCKETS]; 2] = [
    [const { AtomicU64::new(0) }; BUCKETS],
    [const { AtomicU64::new(0) }; BUCKETS],
];
static UNTRACKED: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn parse_warn_ms(value: Option<&str>) -> u64 {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(WARN_DEFAULT_MS)
}

/// The hold time above which a call site is named in a `[warn]`.
pub fn warn_threshold() -> Duration {
    static WARN_NS: OnceLock<u64> = OnceLock::new();
    Duration::from_nanos(*WARN_NS.get_or_init(|| {
        parse_warn_ms(std::env::var(WARN_ENV).ok().as_deref()).saturating_mul(1_000_000)
    }))
}

fn bucket(ns: u64) -> usize {
    let ms = ns / 1_000_000;
    BUCKET_BOUNDS_MS
        .iter()
        .position(|bound| ms < *bound)
        .unwrap_or(BUCKET_BOUNDS_MS.len())
}

fn site_hash(site: &Location<'static>) -> usize {
    let mut hash = site.file().len() as u64;
    for byte in site.file().bytes().rev().take(24) {
        hash = hash.wrapping_mul(31).wrapping_add(u64::from(byte));
    }
    hash = hash
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(u64::from(site.line()) << 16)
        .wrapping_add(u64::from(site.column()));
    (hash ^ (hash >> 29)) as usize % SITE_SLOTS
}

/// This call site's slot, claimed on first use. A site can be monomorphised
/// at more than one address, so a slot matches by file, line and column.
fn slot_for(site: &'static Location<'static>) -> Option<&'static SiteSlot> {
    let wanted = site as *const Location<'static> as *mut Location<'static>;
    let start = site_hash(site);
    for probe in 0..SITE_SLOTS {
        let slot = &SITES[(start + probe) % SITE_SLOTS];
        let current = slot.site.load(Ordering::Acquire);
        if current.is_null() {
            match slot.site.compare_exchange(
                std::ptr::null_mut(),
                wanted,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(slot),
                Err(claimed) => {
                    // SAFETY: slots only ever hold `&'static Location`s.
                    if claimed == wanted || unsafe { &*claimed } == site {
                        return Some(slot);
                    }
                    continue;
                }
            }
        }
        // SAFETY: as above.
        if current == wanted || unsafe { &*current } == site {
            return Some(slot);
        }
    }
    None
}

fn record(site: &'static Location<'static>, kind: LockKind, held: Duration, waited: Duration) {
    let ns = u64::try_from(held.as_nanos()).unwrap_or(u64::MAX);
    let wait_ns = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
    HISTOGRAM[kind as usize][bucket(ns)].fetch_add(1, Ordering::Relaxed);
    let slot = slot_for(site);
    match slot {
        Some(slot) => {
            let stats = &slot.kinds[kind as usize];
            stats.count.fetch_add(1, Ordering::Relaxed);
            stats.total_ns.fetch_add(ns, Ordering::Relaxed);
            stats.max_ns.fetch_max(ns, Ordering::Relaxed);
            stats.window_max_ns.fetch_max(ns, Ordering::Relaxed);
            stats.max_wait_ns.fetch_max(wait_ns, Ordering::Relaxed);
        }
        None => {
            UNTRACKED.fetch_add(1, Ordering::Relaxed);
        }
    }
    if held >= warn_threshold() {
        slow_hold(site, kind, held, waited, slot);
    }
}

#[cold]
fn slow_hold(
    site: &'static Location<'static>,
    kind: LockKind,
    held: Duration,
    waited: Duration,
    slot: Option<&'static SiteSlot>,
) {
    let slow = slot.map_or(1, |slot| {
        slot.kinds[kind as usize]
            .slow
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
    });
    let now_ms = u64::try_from(epoch().elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let due = slot.is_none_or(|slot| {
        let last = slot.last_warn_ms.load(Ordering::Relaxed);
        (last == 0 || now_ms.saturating_sub(last) >= WARN_EVERY.as_millis() as u64)
            && slot
                .last_warn_ms
                .compare_exchange(last, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    });
    if due {
        nm_err!(
            "[warn] Cluster state lock: {} held {:.1} ms at {} (waited {:.1} ms; {} holds at this site above {} ms; {})",
            kind.label(),
            held.as_secs_f64() * 1e3,
            site,
            waited.as_secs_f64() * 1e3,
            slow,
            warn_threshold().as_millis(),
            WARN_ENV
        );
    }
}

/// One call site's hold statistics for one kind of acquisition.
#[derive(Clone, Debug, PartialEq)]
pub struct SiteHolds {
    pub site: &'static Location<'static>,
    pub kind: LockKind,
    pub count: u64,
    pub total: Duration,
    pub max: Duration,
    /// Largest hold since the last [`take_window`] (equal to `max` in
    /// [`sites`]).
    pub window_max: Duration,
    pub max_wait: Duration,
    pub slow: u64,
}

fn collect(take_window: bool) -> Vec<SiteHolds> {
    let mut out = Vec::new();
    for slot in &SITES {
        let site = slot.site.load(Ordering::Acquire);
        if site.is_null() {
            continue;
        }
        // SAFETY: slots only ever hold `&'static Location`s.
        let site: &'static Location<'static> = unsafe { &*site };
        for kind in [LockKind::Read, LockKind::Write] {
            let stats = &slot.kinds[kind as usize];
            let count = stats.count.load(Ordering::Relaxed);
            if count == 0 {
                continue;
            }
            let window_max = if take_window {
                stats.window_max_ns.swap(0, Ordering::Relaxed)
            } else {
                stats.max_ns.load(Ordering::Relaxed)
            };
            out.push(SiteHolds {
                site,
                kind,
                count,
                total: Duration::from_nanos(stats.total_ns.load(Ordering::Relaxed)),
                max: Duration::from_nanos(stats.max_ns.load(Ordering::Relaxed)),
                window_max: Duration::from_nanos(window_max),
                max_wait: Duration::from_nanos(stats.max_wait_ns.load(Ordering::Relaxed)),
                slow: stats.slow.load(Ordering::Relaxed),
            });
        }
    }
    out.sort_by(|a, b| {
        b.window_max
            .cmp(&a.window_max)
            .then_with(|| a.site.file().cmp(b.site.file()))
            .then_with(|| a.site.line().cmp(&b.site.line()))
    });
    out
}

/// Every call site's statistics since the process started, longest hold
/// first.
pub fn sites() -> Vec<SiteHolds> {
    collect(false)
}

/// Every call site's statistics, with `window_max` the longest hold since the
/// previous call (which it resets), longest first.
pub fn take_window() -> Vec<SiteHolds> {
    collect(true)
}

/// Holds per histogram bucket ([`BUCKET_BOUNDS_MS`]) for one kind.
pub fn histogram(kind: LockKind) -> [u64; BUCKETS] {
    std::array::from_fn(|bucket| HISTOGRAM[kind as usize][bucket].load(Ordering::Relaxed))
}

/// Holds whose call site found no free slot (counted in the histogram only).
pub fn untracked_holds() -> u64 {
    UNTRACKED.load(Ordering::Relaxed)
}

/// Dashboard lines: the histogram and the `top` call sites by their longest
/// hold since the previous call.
pub fn dashboard_lines(top: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for kind in [LockKind::Write, LockKind::Read] {
        let buckets = histogram(kind);
        let total: u64 = buckets.iter().sum();
        let over: u64 = buckets
            .iter()
            .zip(
                BUCKET_BOUNDS_MS
                    .iter()
                    .map(|bound| Some(*bound))
                    .chain([None]),
            )
            .filter(|(_, bound)| bound.is_none_or(|bound| bound > 50))
            .map(|(count, _)| count)
            .sum();
        lines.push(format!(
            "Cluster lock {}: {} holds since start, {} at or above 50 ms",
            kind.label(),
            total,
            over
        ));
    }
    let untracked = untracked_holds();
    if untracked > 0 {
        lines.push(format!(
            "Cluster lock: {untracked} holds at call sites beyond the {SITE_SLOTS} tracked"
        ));
    }
    for holds in take_window().into_iter().take(top) {
        if holds.window_max.is_zero() {
            break;
        }
        lines.push(format!(
            " - {} {}: max {:.1} ms in this window (all-time max {:.1} ms, mean {:.2} ms over {} holds, max wait {:.1} ms, {} slow)",
            holds.kind.label(),
            holds.site,
            holds.window_max.as_secs_f64() * 1e3,
            holds.max.as_secs_f64() * 1e3,
            holds.total.as_secs_f64() * 1e3 / holds.count.max(1) as f64,
            holds.count,
            holds.max_wait.as_secs_f64() * 1e3,
            holds.slow
        ));
    }
    lines
}

/// Prometheus text: a hold-time histogram per kind and per-site counters.
pub fn prometheus_text() -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# HELP aarnn_cluster_lock_hold_seconds Cluster state lock hold time."
    );
    let _ = writeln!(out, "# TYPE aarnn_cluster_lock_hold_seconds histogram");
    for kind in [LockKind::Read, LockKind::Write] {
        let buckets = histogram(kind);
        let mut cumulative = 0u64;
        for (index, count) in buckets.iter().enumerate() {
            cumulative += count;
            let le = BUCKET_BOUNDS_MS
                .get(index)
                .map_or_else(|| "+Inf".to_owned(), |ms| format!("{}", *ms as f64 / 1e3));
            let _ = writeln!(
                out,
                "aarnn_cluster_lock_hold_seconds_bucket{{kind=\"{}\",le=\"{}\"}} {}",
                kind.label(),
                le,
                cumulative
            );
        }
        let sum: f64 = sites()
            .iter()
            .filter(|holds| holds.kind == kind)
            .map(|holds| holds.total.as_secs_f64())
            .sum();
        let _ = writeln!(
            out,
            "aarnn_cluster_lock_hold_seconds_sum{{kind=\"{}\"}} {}",
            kind.label(),
            sum
        );
        let _ = writeln!(
            out,
            "aarnn_cluster_lock_hold_seconds_count{{kind=\"{}\"}} {}",
            kind.label(),
            cumulative
        );
    }
    let _ = writeln!(
        out,
        "# HELP aarnn_cluster_lock_site_max_hold_seconds Longest cluster state lock hold per call site."
    );
    let _ = writeln!(out, "# TYPE aarnn_cluster_lock_site_max_hold_seconds gauge");
    for holds in sites() {
        let _ = writeln!(
            out,
            "aarnn_cluster_lock_site_max_hold_seconds{{kind=\"{}\",site=\"{}:{}\"}} {}",
            holds.kind.label(),
            holds.site.file(),
            holds.site.line(),
            holds.max.as_secs_f64()
        );
    }
    let _ = writeln!(
        out,
        "# HELP aarnn_cluster_lock_untracked_holds_total Cluster state lock holds at call sites beyond the tracked table."
    );
    let _ = writeln!(
        out,
        "# TYPE aarnn_cluster_lock_untracked_holds_total counter"
    );
    let _ = writeln!(
        out,
        "aarnn_cluster_lock_untracked_holds_total {}",
        untracked_holds()
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warn_threshold_parses_and_defaults() {
        assert_eq!(parse_warn_ms(None), 50);
        assert_eq!(parse_warn_ms(Some(" 20 ")), 20);
        assert_eq!(parse_warn_ms(Some("0")), 50);
        assert_eq!(parse_warn_ms(Some("x")), 50);
    }

    #[test]
    fn buckets_follow_their_bounds() {
        assert_eq!(bucket(0), 0);
        assert_eq!(bucket(999_999), 0);
        assert_eq!(bucket(1_000_000), 1);
        assert_eq!(bucket(49_000_000), 3);
        assert_eq!(bucket(50_000_000), 4);
        assert_eq!(bucket(u64::MAX), BUCKET_BOUNDS_MS.len());
    }

    fn holds_at(line: u32, kind: LockKind) -> Option<SiteHolds> {
        sites().into_iter().find(|holds| {
            holds.site.file() == file!() && holds.site.line() == line && holds.kind == kind
        })
    }

    #[tokio::test]
    async fn holds_are_recorded_per_call_site() {
        let lock = ClusterLock::new(0u32);
        let write_line = line!() + 2;
        {
            let mut guard = lock.write().await;
            *guard += 1;
            std::thread::sleep(Duration::from_millis(60));
        }
        let read_line = line!() + 1;
        let value = *lock.read().await;
        assert_eq!(value, 1);

        let write = holds_at(write_line, LockKind::Write).expect("write site recorded");
        assert_eq!(write.count, 1);
        assert!(write.max >= Duration::from_millis(60), "{write:?}");
        assert!(write.slow >= 1, "a 60 ms hold is above the 50 ms threshold");
        let read = holds_at(read_line, LockKind::Read).expect("read site recorded");
        assert_eq!(read.count, 1);
        assert_eq!(read.slow, 0);
        assert!(histogram(LockKind::Write).iter().sum::<u64>() >= 1);
    }

    /// A heartbeat waiting behind a long hold judges the workers' silence as
    /// soon as it gets the lock: the hold must be journaled by then.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_long_hold_is_journaled_before_a_waiter_gets_the_lock() {
        let lock = std::sync::Arc::new(ClusterLock::new(0u32));
        let started = Instant::now();
        let held = lock.write().await;
        let waiter = {
            let lock = std::sync::Arc::clone(&lock);
            tokio::spawn(async move {
                let _guard = lock.write().await;
                lock.stalls().overlap(started, Instant::now())
            })
        };
        tokio::time::sleep(Duration::from_millis(1100)).await;
        drop(held);
        let (covered, cause) = waiter.await.expect("waiter");
        assert!(covered >= Duration::from_millis(1100), "{covered:?}");
        assert_eq!(cause, Some(crate::node_liveness::StallCause::LockHold));
        // A short hold is not journaled.
        let quiet = ClusterLock::new(());
        let since = Instant::now();
        drop(quiet.try_write().expect("uncontended"));
        assert_eq!(
            quiet.stalls().overlap(since, Instant::now()).0,
            Duration::ZERO
        );
    }

    #[test]
    fn blocking_reads_are_recorded() {
        let lock = ClusterLock::new(0u8);
        *lock.try_write().expect("uncontended") = 1;
        let read_line = line!() + 1;
        assert_eq!(*lock.blocking_read(), 1);
        assert_eq!(
            holds_at(read_line, LockKind::Read).map(|holds| holds.count),
            Some(1)
        );
    }

    #[test]
    fn try_acquisitions_are_recorded() {
        let lock = ClusterLock::new(Vec::<u8>::new());
        let write_line = line!() + 1;
        lock.try_write().expect("uncontended").push(1);
        let read_line = line!() + 1;
        assert_eq!(lock.try_read().expect("uncontended").len(), 1);
        {
            let _held = lock.try_read().expect("uncontended");
            assert!(lock.try_write().is_err(), "a reader excludes a writer");
        }
        assert_eq!(
            holds_at(write_line, LockKind::Write).map(|holds| holds.count),
            Some(1)
        );
        assert_eq!(
            holds_at(read_line, LockKind::Read).map(|holds| holds.count),
            Some(1)
        );
    }

    #[test]
    fn the_window_maximum_resets_but_the_all_time_maximum_does_not() {
        let lock = ClusterLock::new(());
        let line = line!() + 2;
        {
            let _held = lock.try_write().expect("uncontended");
            std::thread::sleep(Duration::from_millis(2));
        }
        let first = take_window()
            .into_iter()
            .find(|holds| holds.site.file() == file!() && holds.site.line() == line)
            .expect("site in window");
        assert!(first.window_max >= Duration::from_millis(2));
        let second = take_window()
            .into_iter()
            .find(|holds| holds.site.file() == file!() && holds.site.line() == line)
            .expect("site still listed");
        assert!(second.window_max.is_zero());
        assert_eq!(second.max, first.max);
        let text = prometheus_text();
        assert!(text.contains("aarnn_cluster_lock_hold_seconds_bucket"));
        assert!(text.contains("aarnn_cluster_lock_untracked_holds_total"));
    }
}
