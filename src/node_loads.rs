// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! How a worker node loads networks without disturbing the ones it runs.
//!
//! - [`LoadBudget`]: loads are admitted by fit against a memory budget, not
//!   first come first served. A load that fits beside the running ones
//!   starts at once; a small load never waits; a load larger than the whole
//!   budget runs alone.
//! - [`run_command_lanes`]: the commands of each network still run in
//!   order, one lane per network, but one network's load no longer holds
//!   up another's commands (the node used to run every command of every
//!   network through one serial worker).
//! - [`run_background`]: the decode, the runner build and the import run off
//!   the async runtime on a dedicated pool whose threads run at the lowest
//!   CPU priority, so the stepping networks' own parallel work keeps the
//!   cores it had.
//! - [`ImportActivity`]: while an import runs, and for a settle window after
//!   it, the depth controllers of the networks on this node hold their
//!   depth. An import makes every co-hosted step slower for a while; that
//!   must never lower a network's biological depth.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A load whose estimated peak is at most this never waits for the budget.
pub const SMALL_LOAD_BYTES: u64 = 256 << 20;

/// A load that cannot fit has waited this long: loads admitted beside the
/// running ones stop until it has started, so a stream of medium loads
/// cannot starve it.
const STARVATION_AFTER: Duration = Duration::from_secs(120);

/// Peak memory a load needs: what the orchestrator declared
/// (`NetworkCommand::load_memory_bytes`, from the checkpoint's metadata),
/// else a conservative multiple of the payload size (the payload, its
/// decode and the runner built from it).
pub fn estimate_load_bytes(payload_bytes: u64, declared_peak_bytes: u64) -> u64 {
    if declared_peak_bytes > 0 {
        declared_peak_bytes
    } else {
        payload_bytes.saturating_mul(6).saturating_add(64 << 20)
    }
}

/// `NM_NODE_LOAD_BUDGET_MB`, else 80 % of the memory this process may still
/// allocate, sampled while no load runs. Zero (no headroom known): one load
/// beyond the small ones at a time.
fn capacity_now() -> u64 {
    if let Some(mb) = std::env::var("NM_NODE_LOAD_BUDGET_MB")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return mb.saturating_mul(1 << 20);
    }
    crate::monitor::resource_sample()
        .headroom_bytes
        .map_or(0, |headroom| headroom / 5 * 4)
}

#[derive(Default)]
struct BudgetState {
    capacity: u64,
    in_use: u64,
    running: usize,
    next_ticket: u64,
    /// Loads waiting: ticket -> (bytes, since).
    waiting: BTreeMap<u64, (u64, Instant)>,
}

impl BudgetState {
    fn admits(&self, ticket: u64, bytes: u64, now: Instant) -> bool {
        if self.running == 0 {
            // Nothing else is loading: even an oversize load may start.
            return true;
        }
        if self.in_use.saturating_add(bytes) > self.capacity {
            return false;
        }
        // A starved load that cannot fit beside the running ones holds back
        // later loads until it has started.
        !self.waiting.iter().any(|(other, (other_bytes, since))| {
            *other < ticket
                && now.saturating_duration_since(*since) >= STARVATION_AFTER
                && self.in_use.saturating_add(*other_bytes) > self.capacity
        })
    }
}

/// Memory budget for the loads of one node.
pub struct LoadBudget {
    state: Mutex<BudgetState>,
    changed: tokio::sync::Notify,
    capacity: Box<dyn Fn() -> u64 + Send + Sync>,
}

/// An admitted load; gives its bytes back when dropped.
pub struct LoadPermit {
    budget: Option<Arc<LoadBudget>>,
    bytes: u64,
    waited: Duration,
}

impl LoadPermit {
    /// How long the load waited for the budget.
    pub fn waited(&self) -> Duration {
        self.waited
    }
}

impl Drop for LoadPermit {
    fn drop(&mut self) {
        if let Some(budget) = self.budget.take() {
            if let Ok(mut state) = budget.state.lock() {
                state.in_use = state.in_use.saturating_sub(self.bytes);
                state.running = state.running.saturating_sub(1);
            }
            budget.changed.notify_waiters();
        }
    }
}

impl LoadBudget {
    fn with_capacity(capacity: impl Fn() -> u64 + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(BudgetState::default()),
            changed: tokio::sync::Notify::new(),
            capacity: Box::new(capacity),
        })
    }

    /// The node's budget.
    pub fn node() -> Arc<Self> {
        static BUDGET: OnceLock<Arc<LoadBudget>> = OnceLock::new();
        BUDGET
            .get_or_init(|| Self::with_capacity(capacity_now))
            .clone()
    }

    /// Waits until a load of `bytes` (its estimated peak) fits.
    pub async fn acquire(self: &Arc<Self>, bytes: u64) -> LoadPermit {
        let started = Instant::now();
        if bytes <= SMALL_LOAD_BYTES {
            return LoadPermit {
                budget: None,
                bytes: 0,
                waited: Duration::ZERO,
            };
        }
        let ticket = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.waiting.insert(ticket, (bytes, started));
            ticket
        };
        // Removes the ticket if this future is dropped while it waits.
        struct Waiting<'a>(&'a LoadBudget, u64, bool);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                if !self.2 {
                    if let Ok(mut state) = self.0.state.lock() {
                        state.waiting.remove(&self.1);
                    }
                    self.0.changed.notify_waiters();
                }
            }
        }
        let mut waiting = Waiting(self, ticket, false);
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.running == 0 {
                    // The budget follows the node's headroom between loads.
                    state.capacity = (self.capacity)();
                }
                if state.admits(ticket, bytes, Instant::now()) {
                    state.waiting.remove(&ticket);
                    state.in_use = state.in_use.saturating_add(bytes);
                    state.running += 1;
                    waiting.2 = true;
                    return LoadPermit {
                        budget: Some(Arc::clone(self)),
                        bytes,
                        waited: started.elapsed(),
                    };
                }
            }
            // Re-check now and then: the starvation rule depends on time.
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    }

    /// (bytes in use, loads running, loads waiting).
    pub fn usage(&self) -> (u64, usize, usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.in_use, state.running, state.waiting.len())
    }
}

static ACTIVE_IMPORTS: AtomicUsize = AtomicUsize::new(0);
/// Milliseconds since [`epoch`] at which the last import ended (0: none).
static LAST_IMPORT_END_MS: AtomicU64 = AtomicU64::new(0);
static DEPTH_FREEZES: AtomicU64 = AtomicU64::new(0);

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// `NM_IMPORT_SETTLE_MS`: how long depth stays held after an import ends
/// (default 10 s: the freed memory is returned and the caches refill).
fn settle_window() -> Duration {
    static SETTLE: OnceLock<Duration> = OnceLock::new();
    *SETTLE.get_or_init(|| {
        Duration::from_millis(
            std::env::var("NM_IMPORT_SETTLE_MS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(10_000),
        )
    })
}

/// A load in progress on this node, from the fetch of its payload to the
/// swap of the new runner.
pub struct ImportActivity(());

impl ImportActivity {
    pub fn begin() -> Self {
        let _ = epoch();
        ACTIVE_IMPORTS.fetch_add(1, Ordering::SeqCst);
        Self(())
    }
}

impl Drop for ImportActivity {
    fn drop(&mut self) {
        let now_ms = epoch().elapsed().as_millis() as u64;
        LAST_IMPORT_END_MS.fetch_max(now_ms.max(1), Ordering::SeqCst);
        ACTIVE_IMPORTS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Loads in progress on this node.
pub fn active_imports() -> usize {
    ACTIVE_IMPORTS.load(Ordering::SeqCst)
}

/// Whether depth decisions are held now: a load is in progress, or one
/// ended less than the settle window ago.
pub fn depth_held_for_imports() -> bool {
    if active_imports() > 0 {
        return true;
    }
    let ended = LAST_IMPORT_END_MS.load(Ordering::SeqCst);
    ended > 0 && epoch().elapsed().as_millis() as u64 <= ended + settle_window().as_millis() as u64
}

/// Count one depth decision held back for a load.
pub fn note_depth_freeze() -> u64 {
    DEPTH_FREEZES.fetch_add(1, Ordering::Relaxed) + 1
}

/// Depth decisions held back for loads since the node started.
pub fn depth_freezes() -> u64 {
    DEPTH_FREEZES.load(Ordering::Relaxed)
}

/// `NM_IMPORT_THREADS`: threads of the import pool (default half the
/// shared pool, at least one).
#[cfg(feature = "parallel")]
fn import_pool() -> Option<&'static rayon::ThreadPool> {
    static POOL: OnceLock<Option<rayon::ThreadPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::env::var("NM_IMPORT_THREADS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|threads| *threads > 0)
            .unwrap_or_else(|| (rayon::current_num_threads() / 2).max(1));
        match rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("nm-import-{index}"))
            .start_handler(|_| lower_this_thread_priority())
            .build()
        {
            Ok(pool) => {
                nm_log!(
                    "[info] Network imports run on {} low-priority thread(s)",
                    threads
                );
                Some(pool)
            }
            Err(error) => {
                nm_err!(
                    "[warn] Network imports share the main pool (no import pool: {})",
                    error
                );
                None
            }
        }
    })
    .as_ref()
}

/// Lowest CPU priority (nice 19) for the calling thread only.
fn lower_this_thread_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: plain syscalls on the calling thread's own id; no memory is
    // shared with the kernel.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let _ = libc::setpriority(libc::PRIO_PROCESS, tid, 19);
    }
}

/// Runs `work` off the async runtime, on the low-priority import pool:
/// any parallel work inside it (decode, runner build, import) uses that
/// pool's threads, never the threads the stepping networks compute on.
/// The whole closure runs on one thread, so a thread-local generator it
/// seeds (the import seeds `fastrand`) is the one it then draws from.
pub async fn run_background<R: Send + 'static>(
    work: impl FnOnce() -> R + Send + 'static,
) -> Result<R, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        #[cfg(feature = "parallel")]
        if let Some(pool) = import_pool() {
            return pool.install(work);
        }
        work()
    })
    .await
}

/// Runs the node's commands one lane per network: a network's commands in
/// the order they arrived, different networks' side by side. Returns when
/// `commands` closes or `shutdown` turns true; commands in progress finish on
/// their own. A command whose task panics still frees its lane.
pub async fn run_command_lanes<F, Fut>(
    mut commands: tokio::sync::mpsc::Receiver<crate::distributed::proto::NetworkCommand>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
    run: F,
) where
    F: Fn(crate::distributed::proto::NetworkCommand) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    use crate::distributed::proto::NetworkCommand;
    use std::collections::{HashMap, VecDeque};

    /// Tells the dispatcher the lane is free when the command's task ends,
    /// however it ends.
    struct LaneDone(String, tokio::sync::mpsc::UnboundedSender<String>);
    impl Drop for LaneDone {
        fn drop(&mut self) {
            let _ = self.1.send(std::mem::take(&mut self.0));
        }
    }

    let run = Arc::new(run);
    let mut lanes: HashMap<String, VecDeque<NetworkCommand>> = HashMap::new();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let start = |command: NetworkCommand| {
        let run = Arc::clone(&run);
        let done = LaneDone(command.network_id.clone(), done_tx.clone());
        tokio::spawn(async move {
            let _done = done;
            run(command).await;
        });
    };
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { break; };
                match lanes.get_mut(&command.network_id) {
                    Some(queued) => queued.push_back(command),
                    None => {
                        lanes.insert(command.network_id.clone(), VecDeque::new());
                        start(command);
                    }
                }
            }
            Some(network_id) = done_rx.recv() => {
                match lanes.get_mut(&network_id).and_then(VecDeque::pop_front) {
                    Some(next) => start(next),
                    None => {
                        lanes.remove(&network_id);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(network_id: &str, tag: u32) -> crate::distributed::proto::NetworkCommand {
        crate::distributed::proto::NetworkCommand {
            network_id: network_id.to_owned(),
            desired_aarnn_depth: tag,
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_network_never_waits_for_another_networks_command() {
        let (tx, rx) = tokio::sync::mpsc::channel(16);
        let (_shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        let (log_tx, mut log_rx) = tokio::sync::mpsc::unbounded_channel::<(String, u32)>();
        let release = Arc::new(tokio::sync::Notify::new());
        tokio::spawn(run_command_lanes(rx, shutdown_rx, {
            let release = Arc::clone(&release);
            move |command| {
                let log_tx = log_tx.clone();
                let release = Arc::clone(&release);
                async move {
                    if command.network_id == "large" && command.desired_aarnn_depth == 1 {
                        // A long load.
                        release.notified().await;
                    }
                    if command.network_id == "panics" && command.desired_aarnn_depth == 1 {
                        panic!("test: a command task panics");
                    }
                    let _ = log_tx.send((command.network_id, command.desired_aarnn_depth));
                }
            }
        }));
        tx.send(command("large", 1)).await.unwrap();
        tx.send(command("large", 2)).await.unwrap();
        tx.send(command("panics", 1)).await.unwrap();
        tx.send(command("panics", 2)).await.unwrap();
        tx.send(command("small", 1)).await.unwrap();
        tx.send(command("small", 2)).await.unwrap();
        let mut seen = Vec::new();
        while seen.len() < 3 {
            let entry = tokio::time::timeout(Duration::from_secs(2), log_rx.recv())
                .await
                .expect("the other networks run while the large one loads")
                .unwrap();
            seen.push(entry);
        }
        let small = seen
            .iter()
            .filter(|(network, _)| network == "small")
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(
            small,
            vec![("small".to_owned(), 1), ("small".to_owned(), 2)]
        );
        assert!(
            seen.contains(&("panics".to_owned(), 2)),
            "a panicked command frees its lane"
        );
        release.notify_one();
        let mut large = Vec::new();
        while large.len() < 2 {
            large.push(
                tokio::time::timeout(Duration::from_secs(2), log_rx.recv())
                    .await
                    .expect("the large network's commands run in order")
                    .unwrap(),
            );
        }
        assert_eq!(
            large,
            vec![("large".to_owned(), 1), ("large".to_owned(), 2)]
        );
    }

    const MB: u64 = 1 << 20;

    #[tokio::test]
    async fn a_small_load_never_waits_behind_a_large_one() {
        let budget = LoadBudget::with_capacity(|| 2048 * MB);
        let large = budget.acquire(4096 * MB).await;
        let small = tokio::time::timeout(Duration::from_millis(100), budget.acquire(64 * MB))
            .await
            .expect("a small load starts at once");
        assert_eq!(budget.usage(), (4096 * MB, 1, 0));
        drop((large, small));
        assert_eq!(budget.usage(), (0, 0, 0));
    }

    #[tokio::test]
    async fn loads_start_by_fit_not_by_arrival() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let first = budget.acquire(600 * MB).await;
        // Does not fit beside the first: waits.
        let big = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire(750 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!big.is_finished());
        // Arrives later but fits: starts now.
        let fits = tokio::time::timeout(Duration::from_millis(100), budget.acquire(300 * MB))
            .await
            .expect("a load that fits starts at once");
        assert_eq!(budget.usage(), (900 * MB, 2, 1));
        drop(first);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !big.is_finished(),
            "still does not fit beside the 300 MB load"
        );
        drop(fits);
        let big = tokio::time::timeout(Duration::from_secs(1), big)
            .await
            .expect("starts once it fits")
            .unwrap();
        assert_eq!(budget.usage(), (750 * MB, 1, 0));
        drop(big);
    }

    #[tokio::test]
    async fn an_oversize_load_runs_alone() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let oversize = tokio::time::timeout(Duration::from_millis(100), budget.acquire(5000 * MB))
            .await
            .expect("nothing else runs: it starts");
        let next = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire(400 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!next.is_finished());
        drop(oversize);
        let next = tokio::time::timeout(Duration::from_secs(1), next)
            .await
            .expect("starts after the oversize load")
            .unwrap();
        drop(next);
    }

    #[test]
    fn a_starved_load_holds_back_later_ones() {
        let now = Instant::now();
        let mut state = BudgetState {
            capacity: 1000 * MB,
            in_use: 400 * MB,
            running: 1,
            next_ticket: 3,
            waiting: BTreeMap::from([(1, (800 * MB, now - STARVATION_AFTER))]),
        };
        assert!(!state.admits(2, 300 * MB, now), "behind a starved load");
        state.waiting.insert(1, (800 * MB, now));
        assert!(
            state.admits(2, 300 * MB, now),
            "not starved yet: fits, starts"
        );
    }

    #[tokio::test]
    async fn an_abandoned_wait_leaves_no_ticket() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let running = budget.acquire(900 * MB).await;
        let abandoned =
            tokio::time::timeout(Duration::from_millis(50), budget.acquire(900 * MB)).await;
        assert!(abandoned.is_err());
        assert_eq!(budget.usage(), (900 * MB, 1, 0));
        drop(running);
    }

    #[test]
    fn the_estimate_prefers_the_declared_peak() {
        assert_eq!(estimate_load_bytes(100 * MB, 3000 * MB), 3000 * MB);
        assert_eq!(estimate_load_bytes(100 * MB, 0), 664 * MB);
    }

    #[tokio::test]
    async fn background_work_runs_off_the_runtime_on_one_thread() {
        let (seeded, drawn) = run_background(|| {
            fastrand::seed(7);
            let first = fastrand::u64(..);
            fastrand::seed(7);
            (first, fastrand::u64(..))
        })
        .await
        .unwrap();
        assert_eq!(seeded, drawn);
        let name = run_background(|| std::thread::current().name().map(str::to_owned))
            .await
            .unwrap();
        #[cfg(feature = "parallel")]
        assert!(name.is_some_and(|name| name.starts_with("nm-import-")));
        #[cfg(not(feature = "parallel"))]
        let _ = name;
    }

    #[test]
    fn imports_hold_depth_while_running_and_settling() {
        // Other tests may run imports concurrently; only check monotone
        // facts about this one.
        let activity = ImportActivity::begin();
        assert!(active_imports() >= 1);
        assert!(depth_held_for_imports());
        drop(activity);
        assert!(
            depth_held_for_imports(),
            "the settle window follows the end"
        );
    }
}
