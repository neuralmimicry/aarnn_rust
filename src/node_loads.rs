// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! How a worker node loads networks without disturbing the ones it runs.
//!
//! - [`LoadBudget`]: loads are admitted by fit against a memory budget, not
//!   first come first served. A load that fits beside the running ones
//!   starts at once; a small load never waits; a load larger than the whole
//!   budget runs alone on a node that runs no network, and is refused
//!   ([`LoadRefused`]) on a node that runs networks: started there, it would
//!   take them into the OOM killer with it. On 20 Dec 2026 a worker started
//!   a fly's load (22 GB estimated peak) beside the shared brain, with no
//!   room left under its cgroup limit, because no other load was running;
//!   the kernel killed the whole worker, the shared brain's live layer with
//!   it.
//! - [`run_command_lanes`]: the commands of each network still run in
//!   order, one lane per network, but one network's load no longer holds
//!   up another's commands (the node used to run every command of every
//!   network through one serial worker).
//! - [`run_background`]: the decode, the runner build and the import run off
//!   the async runtime on a rayon pool of their own, one per load, whose
//!   threads run at a lower CPU priority (`NM_IMPORT_NICE`) and come from
//!   one node-wide share ([`ImportThreadShare`]). The stepping networks'
//!   parallel work keeps its own pool, and one load never runs nested inside
//!   another load's parallel section (which would mix their thread-local
//!   random generators and so the anatomy they build).
//! - [`ImportActivity`]: while a decode or an import runs, and for a settle
//!   window after it, the depth controllers of the networks on this node do
//!   not lower their depth. An import makes every co-hosted step slower for
//!   a while; that must never lower a network's biological depth.

use std::collections::{BTreeMap, HashMap};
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
/// decode and the runner built from it); never less than
/// [`crate::runner::worker_load_peak_floor`] of the payload, which an
/// older orchestrator's declared peak may be below.
pub fn estimate_load_bytes(payload_bytes: u64, declared_peak_bytes: u64) -> u64 {
    let floor = crate::runner::worker_load_peak_floor(payload_bytes);
    if declared_peak_bytes > 0 {
        declared_peak_bytes.max(floor)
    } else {
        payload_bytes
            .saturating_mul(6)
            .max(floor)
            .saturating_add(64 << 20)
    }
}

/// Admits building `Runner::new(net)` (a Reset, a preload's fallback) into
/// the node's load budget now ([`LoadBudget::try_acquire_now`]), by
/// [`crate::runner::estimate_configured_runner_bytes`]. Hold the permit
/// until the build has replaced the runner it rebuilds. Refused: why, with
/// the sizes.
pub fn admit_configured_build(
    what: &str,
    net: &crate::config::NetworkConfig,
    neuron_model: crate::sim::NeuronModel,
) -> Result<LoadPermit, String> {
    let bytes = crate::runner::estimate_configured_runner_bytes(net, neuron_model);
    LoadBudget::node().try_acquire_now(bytes).map_err(|refused| {
        format!(
            "{what} refused: building its configured network ({} hidden layers of {} cells) needs about {} MB, and this node can allocate only {} MB beside what it runs and loads now",
            net.num_hidden_layers,
            net.num_hidden_per_layer_initial,
            refused.bytes >> 20,
            refused.available >> 20
        )
    })
}

/// A load the budget refused: its estimated peak is more than the node can
/// still allocate for loads beside the networks it runs, with no other load
/// running. Waiting would not help while those networks run, and starting
/// it would risk them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadRefused {
    /// The load's estimated peak.
    pub bytes: u64,
    /// What loads could still take when it was refused.
    pub available: u64,
    /// Networks the node ran.
    pub networks_running: usize,
}

/// What [`BudgetState::admits`] decides for a waiting load.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Start,
    Wait,
    /// Refused: what loads could still take.
    Refuse(u64),
}

/// A load may take this share of the headroom left above the memory
/// pacer's Warn band.
const HEADROOM_SHARE_PERCENT: u64 = 80;

/// What a load may still allocate now without bringing the node into the
/// memory pacer's Warn band ([`crate::monitor::memory_warn_band_bytes`]),
/// where every running network sheds growth and is delayed: 80 % of the
/// headroom above that band. `None` when the headroom is unknown.
fn usable_headroom_now() -> Option<u64> {
    let sample = crate::monitor::resource_sample();
    Some(usable_share_of_headroom(
        sample.headroom_bytes?,
        sample.limit_bytes,
    ))
}

/// What loads may take of a node's memory `headroom` under `limit`: 80 % of
/// the headroom above the memory pacer's Warn band. The orchestrator judges
/// a node's room for a large network by the same rule from its heartbeat.
pub fn usable_share_of_headroom(headroom: u64, limit: Option<u64>) -> u64 {
    let warn_band = crate::monitor::memory_warn_band_bytes(limit);
    usable_share(headroom.saturating_sub(warn_band))
}

/// The part of `bytes` of headroom that loads may use: an allocation of
/// `bytes` lowers [`usable_share_of_headroom`] by this much.
pub fn usable_share(bytes: u64) -> u64 {
    bytes / 100 * HEADROOM_SHARE_PERCENT
}

/// `NM_NODE_LOAD_BUDGET_MB`, else [`usable_headroom_now`], sampled while no
/// load runs: the most the loads running at once may take together. Zero
/// (no headroom known): one load beyond the small ones at a time.
fn idle_capacity_now() -> u64 {
    if let Some(mb) = std::env::var("NM_NODE_LOAD_BUDGET_MB")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
    {
        return mb.saturating_mul(1 << 20);
    }
    usable_headroom_now().unwrap_or(0)
}

/// What a load is for, in the order a node's budget serves the loads
/// waiting for it (M0d): owner restores of a protected network, other
/// owner restores, then warm copies. Within a class, loads keep their place
/// in line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LoadClass {
    /// An owner load of a protected network (`NM_PLACEMENT_PROTECTED_NETWORKS`,
    /// [`crate::node_sharing`]).
    ProtectedOwner,
    /// An owner load of any other network.
    #[default]
    Owner,
    /// A warm (backup-only) copy.
    WarmCopy,
}

/// A waiting load's place in line: when it first asked (kept across a
/// retry of the same load), then its ticket.
type Place = (Instant, u64);

/// A retried load keeps the place it first had for this long at most.
const SENIORITY_KEPT: Duration = Duration::from_secs(3600);

#[derive(Default)]
struct BudgetState {
    /// [`idle_capacity_now`] as of the last time no load ran.
    idle_capacity: u64,
    in_use: u64,
    running: usize,
    next_ticket: u64,
    /// Loads waiting, oldest first: place -> bytes.
    waiting: BTreeMap<Place, u64>,
    /// Network -> (load fingerprint, first asked) of loads not yet done, so
    /// a load retried after a failed fetch keeps its place.
    seniority: HashMap<String, (u64, Instant)>,
    /// The class of each waiting load not of the default class
    /// ([`LoadClass::Owner`]).
    classes: HashMap<Place, LoadClass>,
    /// Owner loads (of a protected network or not) running.
    owners_running: usize,
}

impl BudgetState {
    fn class_of(&self, place: &Place) -> LoadClass {
        self.classes.get(place).copied().unwrap_or_default()
    }

    /// Where a waiting load stands in line: its class first, then its place.
    fn rank(&self, place: Place) -> (LoadClass, Place) {
        (self.class_of(&place), place)
    }

    /// The waiting load served next when nothing else loads.
    fn front(&self) -> Option<Place> {
        self.waiting
            .keys()
            .copied()
            .min_by_key(|place| self.rank(*place))
    }

    /// Whether the load at `place` may start now. `usable_now` is what may
    /// still be allocated without reaching the Warn band, as of now. It
    /// already counts the runners finished loads left resident, which the
    /// idle sample does not, and what the running loads have allocated so
    /// far. The running loads' full estimated peaks are counted against it
    /// as well, since they may not have allocated them yet: a load still
    /// fetching has allocated nothing. What they have allocated is counted
    /// twice until they end, which errs toward waiting. `networks_running`:
    /// the networks the node runs now.
    fn admits(
        &self,
        place: Place,
        bytes: u64,
        usable_now: Option<u64>,
        now: Instant,
        networks_running: usize,
    ) -> Admission {
        // A warm copy starts only when no owner load is waiting or running
        // (M0d): an owner restore is a network coming back, a warm copy
        // only redundancy.
        if self.class_of(&place) == LoadClass::WarmCopy
            && (self.owners_running > 0
                || self
                    .waiting
                    .keys()
                    .any(|other| self.class_of(other) != LoadClass::WarmCopy))
        {
            return Admission::Wait;
        }
        let capacity =
            usable_now.map_or(self.idle_capacity, |usable| self.idle_capacity.min(usable));
        if self.running == 0 {
            // Nothing else is loading: the first waiting load of the highest
            // class is judged, and only it, so loads behind it cannot keep
            // overtaking it.
            if self.front() != Some(place) {
                return Admission::Wait;
            }
            // An oversize load starts only on a node that runs no network
            // (or whose memory is not known): beside running networks it
            // would take them into the OOM killer with it.
            let known = usable_now.is_some() || self.idle_capacity > 0;
            if networks_running > 0 && known && bytes > capacity {
                return Admission::Refuse(capacity);
            }
            return Admission::Start;
        }
        if self.in_use.saturating_add(bytes) > capacity {
            return Admission::Wait;
        }
        // A starved load ahead of it in line that cannot fit beside the
        // running ones holds it back until it has started.
        let rank = self.rank(place);
        if self.waiting.iter().any(|(other, other_bytes)| {
            self.rank(*other) < rank
                && now.saturating_duration_since(other.0) >= STARVATION_AFTER
                && self.in_use.saturating_add(*other_bytes) > capacity
        }) {
            Admission::Wait
        } else {
            Admission::Start
        }
    }
}

/// Memory budget for the loads of one node.
pub struct LoadBudget {
    state: Mutex<BudgetState>,
    changed: tokio::sync::Notify,
    idle_capacity: Box<dyn Fn() -> u64 + Send + Sync>,
    usable_now: Box<dyn Fn() -> Option<u64> + Send + Sync>,
}

/// An admitted load; gives its bytes back when dropped.
pub struct LoadPermit {
    budget: Option<Arc<LoadBudget>>,
    bytes: u64,
    waited: Duration,
    /// The load's network, when it keeps its place across retries.
    seniority: Option<String>,
    loaded: bool,
    /// An owner load (counted in `owners_running` while it runs).
    owner: bool,
}

impl LoadPermit {
    /// How long the load waited for the budget.
    pub fn waited(&self) -> Duration {
        self.waited
    }

    /// The load was applied: a later load of the network starts a new place
    /// in line.
    pub fn loaded(&mut self) {
        self.loaded = true;
    }
}

impl Drop for LoadPermit {
    fn drop(&mut self) {
        if let Some(budget) = self.budget.take() {
            {
                let mut state = budget.state.lock().unwrap_or_else(|e| e.into_inner());
                state.in_use = state.in_use.saturating_sub(self.bytes);
                state.running = state.running.saturating_sub(1);
                if self.owner {
                    state.owners_running = state.owners_running.saturating_sub(1);
                }
                if self.loaded
                    && let Some(network_id) = self.seniority.take()
                {
                    state.seniority.remove(&network_id);
                }
            }
            budget.changed.notify_waiters();
        }
    }
}

impl LoadBudget {
    fn with_memory(
        idle_capacity: impl Fn() -> u64 + Send + Sync + 'static,
        usable_now: impl Fn() -> Option<u64> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(BudgetState::default()),
            changed: tokio::sync::Notify::new(),
            idle_capacity: Box::new(idle_capacity),
            usable_now: Box::new(usable_now),
        })
    }

    #[cfg(test)]
    pub(crate) fn with_capacity(capacity: impl Fn() -> u64 + Send + Sync + 'static) -> Arc<Self> {
        Self::with_memory(capacity, || None)
    }

    /// The node's budget.
    pub fn node() -> Arc<Self> {
        static BUDGET: OnceLock<Arc<LoadBudget>> = OnceLock::new();
        BUDGET
            .get_or_init(|| Self::with_memory(idle_capacity_now, usable_headroom_now))
            .clone()
    }

    /// Waits until a load of `bytes` (its estimated peak) fits.
    #[cfg(test)]
    pub async fn acquire(self: &Arc<Self>, bytes: u64) -> LoadPermit {
        self.acquire_for(None, bytes).await
    }

    /// Waits until a load of `bytes` fits. `load`: the network and the load
    /// fingerprint; the same load asked again (a retry after a failed
    /// fetch) keeps the place in line it first had, so the starvation rule
    /// still protects it. For a node that runs no network: an oversize load
    /// is never refused, it runs alone.
    #[cfg(test)]
    pub async fn acquire_for(
        self: &Arc<Self>,
        load: Option<(&str, u64)>,
        bytes: u64,
    ) -> LoadPermit {
        match self.acquire_beside(load, bytes, || async { 0 }).await {
            Ok(permit) => permit,
            Err(_) => unreachable!("a node that runs no network refuses no load"),
        }
    }

    /// Waits until a load of `bytes` and `class` fits; never refused, as
    /// for a node that runs no network. For a node-local load: a warm
    /// copy's refresh from a backup.
    pub async fn acquire_as(self: &Arc<Self>, class: LoadClass, bytes: u64) -> LoadPermit {
        match self
            .acquire_classed(None, class, bytes, || async { 0 })
            .await
        {
            Ok(permit) => permit,
            Err(_) => unreachable!("a node that runs no network refuses no load"),
        }
    }

    /// [`Self::acquire_classed`] for an owner load.
    #[cfg(test)]
    pub async fn acquire_beside<F, Fut>(
        self: &Arc<Self>,
        load: Option<(&str, u64)>,
        bytes: u64,
        networks_running: F,
    ) -> Result<LoadPermit, LoadRefused>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = usize>,
    {
        self.acquire_classed(load, LoadClass::Owner, bytes, networks_running)
            .await
    }

    /// Waits until a load of `bytes` (its estimated peak) and `class` fits,
    /// on a node that runs networks. `load`: the network and the load
    /// fingerprint, so a retried load keeps its first place in line.
    /// `networks_running` tells how many networks the node runs now, asked
    /// whenever the load is judged. A load that does not fit in what the
    /// node can still allocate, with no other load running, is refused while
    /// the node runs a network: it would risk them (the network it reloads
    /// included, whose running copy stays alive through the build).
    ///
    /// Waiting loads are served by class, then in line ([`LoadClass`]), and
    /// a warm copy waits while an owner load waits or runs. A load already
    /// running is never paused or stopped for another.
    pub async fn acquire_classed<F, Fut>(
        self: &Arc<Self>,
        load: Option<(&str, u64)>,
        class: LoadClass,
        bytes: u64,
        mut networks_running: F,
    ) -> Result<LoadPermit, LoadRefused>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = usize>,
    {
        let started = Instant::now();
        if bytes <= SMALL_LOAD_BYTES {
            return Ok(LoadPermit {
                budget: None,
                bytes: 0,
                waited: Duration::ZERO,
                seniority: None,
                loaded: false,
                owner: false,
            });
        }
        let owner = class != LoadClass::WarmCopy;
        let place = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            state
                .seniority
                .retain(|_, (_, since)| started.saturating_duration_since(*since) < SENIORITY_KEPT);
            let since = match load {
                Some((network_id, fingerprint)) => {
                    let entry = state
                        .seniority
                        .entry(network_id.to_owned())
                        .or_insert((fingerprint, started));
                    if entry.0 != fingerprint {
                        // A different load of the network replaces the old.
                        *entry = (fingerprint, started);
                    }
                    entry.1
                }
                None => started,
            };
            let place = (since, state.next_ticket);
            state.next_ticket += 1;
            state.waiting.insert(place, bytes);
            if class != LoadClass::default() {
                state.classes.insert(place, class);
            }
            place
        };
        // Removes the place if this future is dropped while it waits.
        struct Waiting<'a>(&'a LoadBudget, Place, bool);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                if !self.2 {
                    let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.waiting.remove(&self.1);
                    state.classes.remove(&self.1);
                    drop(state);
                    self.0.changed.notify_waiters();
                }
            }
        }
        let mut waiting = Waiting(self, place, false);
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let networks = networks_running().await;
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.running == 0 {
                    // The budget follows the node's headroom between loads.
                    state.idle_capacity = (self.idle_capacity)();
                }
                let usable_now = (self.usable_now)();
                match state.admits(place, bytes, usable_now, Instant::now(), networks) {
                    Admission::Start => {
                        state.waiting.remove(&place);
                        state.classes.remove(&place);
                        state.in_use = state.in_use.saturating_add(bytes);
                        state.running += 1;
                        if owner {
                            state.owners_running += 1;
                        }
                        waiting.2 = true;
                        drop(state);
                        // The others look again: one may now fit beside this.
                        self.changed.notify_waiters();
                        return Ok(LoadPermit {
                            budget: Some(Arc::clone(self)),
                            bytes,
                            waited: started.elapsed(),
                            seniority: load.map(|(network_id, _)| network_id.to_owned()),
                            loaded: false,
                            owner,
                        });
                    }
                    Admission::Refuse(available) => {
                        state.waiting.remove(&place);
                        state.classes.remove(&place);
                        waiting.2 = true;
                        drop(state);
                        // The loads behind it look again.
                        self.changed.notify_waiters();
                        return Err(LoadRefused {
                            bytes,
                            available,
                            networks_running: networks,
                        });
                    }
                    Admission::Wait => {}
                }
            }
            // Re-check now and then: the starvation rule depends on time.
            tokio::select! {
                _ = &mut notified => {}
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    }

    /// Takes `bytes` now if they fit beside the loads running, without
    /// waiting: for a build that runs under a network's lock (a Reset), which
    /// must not wait for loads. Unlike [`Self::acquire_beside`], an oversize
    /// build is refused even on a node that runs no network: it is a
    /// fallback or a control action, never the node's only way to run.
    ///
    /// It never overtakes the loads that come first in line: the room of a
    /// starved load (waiting [`STARVATION_AFTER`]), and with no load running
    /// that of the oldest waiting one (the next to start), is kept for them.
    /// That room is kept even for a waiting load that will itself be
    /// refused (larger than the node can give it) until it is judged, at
    /// its next look (when a load ends, or within 5 s): a Reset in that
    /// window is refused, and can be sent again. Accepted: judging the
    /// waiter's own admission here would duplicate `acquire_beside`'s rules
    /// under this lock.
    pub fn try_acquire_now(self: &Arc<Self>, bytes: u64) -> Result<LoadPermit, LoadRefused> {
        // Not a load in line (M0d's owner count is of those): it runs at
        // once or is refused.
        let permit = |budget: Option<Arc<LoadBudget>>, bytes: u64| LoadPermit {
            budget,
            bytes,
            waited: Duration::ZERO,
            seniority: None,
            loaded: false,
            owner: false,
        };
        if bytes <= SMALL_LOAD_BYTES {
            return Ok(permit(None, 0));
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.running == 0 {
            state.idle_capacity = (self.idle_capacity)();
        }
        let usable_now = (self.usable_now)();
        let capacity = usable_now.map_or(state.idle_capacity, |usable| {
            state.idle_capacity.min(usable)
        });
        let known = usable_now.is_some() || state.idle_capacity > 0;
        let now = Instant::now();
        let oldest = state.waiting.keys().next().copied();
        let reserved = state
            .waiting
            .iter()
            .filter(|(place, _)| {
                now.saturating_duration_since(place.0) >= STARVATION_AFTER
                    || (state.running == 0 && Some(**place) == oldest)
            })
            .fold(0u64, |sum, (_, waiting)| sum.saturating_add(*waiting));
        let committed = state.in_use.saturating_add(reserved);
        if known && committed.saturating_add(bytes) > capacity {
            return Err(LoadRefused {
                bytes,
                available: capacity.saturating_sub(committed),
                networks_running: 0,
            });
        }
        state.in_use = state.in_use.saturating_add(bytes);
        state.running += 1;
        drop(state);
        Ok(permit(Some(Arc::clone(self)), bytes))
    }

    /// (bytes in use, loads running, loads waiting).
    pub fn usage(&self) -> (u64, usize, usize) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (state.in_use, state.running, state.waiting.len())
    }
}

/// Loads in progress on this node, for its heartbeat: the large loads its
/// budget admitted (fetch, decode and import) or the imports of any size,
/// whichever are more, and the estimated peak bytes the admitted loads hold.
/// A heartbeat that reports loads running lets the orchestrator excuse a
/// short silence after it (`crate::node_liveness`).
pub fn loads_running() -> (u32, u64) {
    let (bytes, admitted, _) = LoadBudget::node().usage();
    let running = admitted.max(active_imports());
    (u32::try_from(running).unwrap_or(u32::MAX), bytes)
}

static ACTIVE_IMPORTS: AtomicUsize = AtomicUsize::new(0);
/// Imports begun on this node so far: a step during which one began was
/// slowed by it, even if the import has ended and settled by the time the
/// step ends.
static IMPORTS_BEGUN: AtomicU64 = AtomicU64::new(0);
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

/// A decode or an import in progress on this node (not the fetch of its
/// payload, which costs the co-hosted networks little): begun inside the
/// background work itself.
pub struct ImportActivity(());

impl ImportActivity {
    pub fn begin() -> Self {
        let _ = epoch();
        ACTIVE_IMPORTS.fetch_add(1, Ordering::SeqCst);
        IMPORTS_BEGUN.fetch_add(1, Ordering::SeqCst);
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

/// Imports begun on this node so far. A simulation worker compares it from
/// one step to the next: an import that began and ended within one long
/// step still slowed that step.
pub fn imports_begun() -> u64 {
    IMPORTS_BEGUN.load(Ordering::SeqCst)
}

/// Whether depth reductions are held now: an import is in progress, or one
/// ended less than the settle window ago.
pub fn depth_held_for_imports() -> bool {
    hold_applies(
        active_imports(),
        LAST_IMPORT_END_MS.load(Ordering::SeqCst),
        epoch().elapsed().as_millis() as u64,
        settle_window().as_millis() as u64,
    )
}

/// The hold rule: imports running, or the last one ended (`ended_ms`, zero:
/// never) at most `settle_ms` before `now_ms`.
fn hold_applies(active: usize, ended_ms: u64, now_ms: u64, settle_ms: u64) -> bool {
    active > 0 || (ended_ms > 0 && now_ms <= ended_ms.saturating_add(settle_ms))
}

/// Count one depth decision held back for a load.
pub fn note_depth_freeze() -> u64 {
    DEPTH_FREEZES.fetch_add(1, Ordering::Relaxed) + 1
}

fn env_threads(name: &str) -> Option<usize> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|threads| *threads > 0)
}

/// `NM_IMPORT_THREADS_TOTAL`: the import threads all of the node's loads
/// share (default half the shared pool, at least one).
fn import_threads_total() -> usize {
    let total = env_threads("NM_IMPORT_THREADS_TOTAL");
    #[cfg(feature = "parallel")]
    let total = total.unwrap_or_else(|| (rayon::current_num_threads() / 2).max(1));
    #[cfg(not(feature = "parallel"))]
    let total = total.unwrap_or(1);
    total
}

/// `NM_IMPORT_THREADS`: the threads one load asks for (default the node's
/// whole share, [`import_threads_total`]). It gets what is left of the
/// share, at least one.
fn import_threads() -> usize {
    static THREADS: OnceLock<usize> = OnceLock::new();
    *THREADS.get_or_init(|| {
        let share = ImportThreadShare::node();
        let threads = env_threads("NM_IMPORT_THREADS").unwrap_or(share.total);
        nm_log!(
            "[info] Network imports run on up to {} thread(s) each, {} shared across the node's loads (at least one per load), at nice {}",
            threads,
            share.total,
            import_nice()
        );
        threads
    })
}

/// The import threads of one node. Each load takes its threads from this
/// share when it starts: what it asks for, at most what is left, and at
/// least one. So the node's imports together hold at most `total` threads,
/// plus one for each load that starts while the share is taken: a load
/// never waits for another load's threads (a small load would otherwise
/// queue behind a large import again), and on a node with N cores ten loads
/// at once hold N/2 + 9 threads, not ten pools of N/2.
///
/// Warm-copy imports (M0d):
/// - While an owner import runs, a warm-copy import that starts gets at most
///   a quarter of the share.
/// - An owner import counts the threads warm-copy imports hold up to that
///   quarter: a warm import that started first, alone, with the whole share
///   leaves an owner restore three quarters of it, not one thread, and the
///   threads held stay under 1.75 times the share until it ends.
/// - The threads of an import already running never change.
pub struct ImportThreadShare {
    total: usize,
    held: Mutex<HeldThreads>,
}

#[derive(Default)]
struct HeldThreads {
    /// Threads every import holds, and those owner imports hold.
    all: usize,
    owners: usize,
    /// Owner imports running.
    owner_imports: usize,
}

/// Threads taken from an [`ImportThreadShare`]; given back when dropped.
struct ImportThreads<'a> {
    share: &'a ImportThreadShare,
    threads: usize,
    owner: bool,
}

impl Drop for ImportThreads<'_> {
    fn drop(&mut self) {
        let mut held = self.share.held.lock().unwrap_or_else(|e| e.into_inner());
        held.all = held.all.saturating_sub(self.threads);
        if self.owner {
            held.owners = held.owners.saturating_sub(self.threads);
            held.owner_imports = held.owner_imports.saturating_sub(1);
        }
    }
}

impl ImportThreadShare {
    pub fn new(total: usize) -> Self {
        Self {
            total: total.max(1),
            held: Mutex::new(HeldThreads::default()),
        }
    }

    /// The node's share ([`import_threads_total`]).
    pub fn node() -> &'static Self {
        static SHARE: OnceLock<ImportThreadShare> = OnceLock::new();
        SHARE.get_or_init(|| Self::new(import_threads_total()))
    }

    /// Threads the node's loads hold now.
    #[cfg(test)]
    fn held(&self) -> usize {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).all
    }

    fn take(&self, want: usize, class: LoadClass) -> ImportThreads<'_> {
        let owner = class != LoadClass::WarmCopy;
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let quarter = (self.total / 4).max(1);
        let threads = if owner {
            let warm = held.all.saturating_sub(held.owners);
            want.min(
                self.total
                    .saturating_sub(held.owners)
                    .saturating_sub(warm.min(quarter)),
            )
        } else {
            let cap = match held.owner_imports {
                0 => self.total,
                _ => quarter,
            };
            want.min(cap).min(self.total.saturating_sub(held.all))
        }
        .max(1);
        held.all += threads;
        if owner {
            held.owners += threads;
            held.owner_imports += 1;
        }
        ImportThreads {
            share: self,
            threads,
            owner,
        }
    }

    /// Runs `work` on a pool of its own ([`run_on_own_pool`]) with the
    /// threads it gets from this share (`want` at most, at least one), and
    /// blocks until it returns.
    pub fn run<R: Send>(&self, want: usize, work: impl FnOnce() -> R + Send) -> R {
        self.run_as(LoadClass::Owner, want, work)
    }

    /// [`Self::run`] for an import of `class`.
    pub fn run_as<R: Send>(
        &self,
        class: LoadClass,
        want: usize,
        work: impl FnOnce() -> R + Send,
    ) -> R {
        let threads = self.take(want, class);
        run_on_own_pool(threads.threads, work)
    }
}

/// `NM_IMPORT_NICE` (0-19, default 10): CPU priority of the import threads.
/// At 19 an import on a saturated node crawled, which stretched the load
/// and the depth hold that comes with it.
pub fn import_nice() -> i32 {
    static NICE: OnceLock<i32> = OnceLock::new();
    *NICE.get_or_init(|| {
        std::env::var("NM_IMPORT_NICE")
            .ok()
            .and_then(|value| value.trim().parse::<i32>().ok())
            .map_or(10, |nice| nice.clamp(0, 19))
    })
}

/// Lowers the calling thread's CPU priority to [`import_nice`]; the thread
/// must not be reused for other work afterwards (an unprivileged process
/// cannot raise it back).
pub fn lower_this_thread_priority() {
    #[cfg(target_os = "linux")]
    // SAFETY: plain syscalls on the calling thread's own id; no memory is
    // shared with the kernel.
    unsafe {
        let tid = libc::syscall(libc::SYS_gettid) as libc::id_t;
        let _ = libc::setpriority(libc::PRIO_PROCESS, tid, import_nice());
    }
}

/// Runs `work` on a rayon pool of `threads` lower-priority threads built for
/// it alone, and blocks until it returns. Any parallel section inside it
/// uses that pool, never the threads the stepping networks compute on.
///
/// The pool is never shared: a thread blocked in one of `work`'s parallel
/// sections only ever picks up `work`'s own jobs. On a shared pool it could
/// run another load's whole closure nested on the same thread, and that
/// load reseeds the thread-local `fastrand` generator the first load's
/// import draws its anatomy (delays, routes) from.
pub fn run_on_own_pool<R: Send>(threads: usize, work: impl FnOnce() -> R + Send) -> R {
    #[cfg(feature = "parallel")]
    match rayon::ThreadPoolBuilder::new()
        .num_threads(threads.max(1))
        .thread_name(|index| format!("nm-import-{index}"))
        .start_handler(|_| lower_this_thread_priority())
        .build()
    {
        Ok(pool) => return pool.install(work),
        Err(error) => nm_err!(
            "[warn] Network import runs without its own pool (cannot build one: {})",
            error
        ),
    }
    #[cfg(not(feature = "parallel"))]
    let _ = threads;
    work()
}

/// Runs `work` on a pool of its own with threads from the node's import
/// share ([`ImportThreadShare::run`]) at `NM_IMPORT_NICE`, and blocks until it
/// returns: [`run_background`] for a caller already off the async runtime
/// (a prepared workspace import, through `Runner::import_snapshot_with`).
pub fn run_import<R: Send>(work: impl FnOnce() -> R + Send) -> R {
    ImportThreadShare::node().run(import_threads(), work)
}

/// Runs `work` off the async runtime on a pool of its own, with threads
/// from the node's import share ([`ImportThreadShare::run`]) at
/// `NM_IMPORT_NICE`. The whole closure runs on one thread, so a
/// thread-local generator it seeds (the import seeds `fastrand`) is the one
/// it then draws from.
pub async fn run_background<R: Send + 'static>(
    work: impl FnOnce() -> R + Send + 'static,
) -> Result<R, tokio::task::JoinError> {
    run_background_as(LoadClass::Owner, work).await
}

/// [`run_background`] for the import of a load of `class`
/// ([`ImportThreadShare::run_as`]).
pub async fn run_background_as<R: Send + 'static>(
    class: LoadClass,
    work: impl FnOnce() -> R + Send + 'static,
) -> Result<R, tokio::task::JoinError> {
    tokio::task::spawn_blocking(move || {
        ImportThreadShare::node().run_as(class, import_threads(), work)
    })
    .await
}

/// Tells the node's command loop that a network's load finished, however
/// its task ends: a load that panics still frees the network for its next
/// load (the loop drops loads of a network it thinks is still loading).
pub struct LoadCompletion(Option<(String, tokio::sync::mpsc::UnboundedSender<String>)>);

impl LoadCompletion {
    pub fn new(network_id: String, done: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        Self(Some((network_id, done)))
    }
}

impl Drop for LoadCompletion {
    fn drop(&mut self) {
        if let Some((network_id, done)) = self.0.take() {
            let _ = done.send(network_id);
        }
    }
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

    /// Second review of the stack, finding 9: a build admitted now (a
    /// Reset, a preload's fallback) must not take the room a load that has
    /// waited its turn is about to start in.
    #[test]
    fn a_build_taken_now_does_not_overtake_the_loads_first_in_line() {
        let budget = LoadBudget::with_capacity(|| 4000 * MB);
        let starved = (
            Instant::now() - STARVATION_AFTER - Duration::from_secs(1),
            1,
        );
        budget
            .state
            .lock()
            .unwrap()
            .waiting
            .insert(starved, 3000 * MB);
        let refused = budget
            .try_acquire_now(1500 * MB)
            .err()
            .expect("the starved load's 3000 MB is kept for it");
        assert_eq!(refused.available, 1000 * MB);
        let fits = budget.try_acquire_now(1000 * MB).expect("fits beside it");
        assert_eq!(budget.usage(), (1000 * MB, 1, 1));
        drop(fits);

        // Nothing running: the oldest waiting load starts next, starved or
        // not, and its room is kept too.
        let mut state = budget.state.lock().unwrap();
        state.waiting.clear();
        state.waiting.insert((Instant::now(), 2), 3600 * MB);
        drop(state);
        assert_eq!(
            budget
                .try_acquire_now(600 * MB)
                .err()
                .expect("next in line")
                .available,
            400 * MB
        );
        budget.state.lock().unwrap().waiting.clear();
        drop(budget.try_acquire_now(600 * MB).expect("no one in line"));
        assert_eq!(budget.usage(), (0, 0, 0), "permits given back");
    }

    #[test]
    fn a_starved_load_holds_back_later_ones() {
        let now = Instant::now();
        let mut state = BudgetState {
            idle_capacity: 1000 * MB,
            in_use: 400 * MB,
            running: 1,
            next_ticket: 3,
            waiting: BTreeMap::from([
                ((now - STARVATION_AFTER, 1), 800 * MB),
                ((now, 2), 300 * MB),
            ]),
            ..BudgetState::default()
        };
        assert!(
            state.admits((now, 2), 300 * MB, None, now, 0) == Admission::Wait,
            "behind a starved load"
        );
        state.waiting = BTreeMap::from([((now, 1), 800 * MB), ((now, 2), 300 * MB)]);
        assert!(
            state.admits((now, 2), 300 * MB, None, now, 0) == Admission::Start,
            "not starved yet: fits, starts"
        );
    }

    #[test]
    fn with_nothing_running_only_the_oldest_waiting_load_starts() {
        let now = Instant::now();
        let state = BudgetState {
            idle_capacity: 1000 * MB,
            waiting: BTreeMap::from([((now, 1), 5000 * MB), ((now, 2), 300 * MB)]),
            ..BudgetState::default()
        };
        assert!(
            state.admits((now, 2), 300 * MB, None, now, 0) == Admission::Wait,
            "a younger load may not overtake the oversize one"
        );
        assert_eq!(
            state.admits((now, 1), 5000 * MB, None, now, 0),
            Admission::Start
        );
    }

    /// Review of PR-6: the oldest waiting load must start when the node goes
    /// idle even if a younger one is woken first. Waiters are woken in the
    /// order they began waiting, so the oversize load here is a retry: it
    /// keeps the place it first had but waits behind the younger load.
    /// Under the old rule (any load may start once nothing runs) the younger
    /// load, woken first, starts and the oversize one waits again.
    #[tokio::test]
    async fn an_oversize_load_is_not_overtaken_when_the_node_goes_idle() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let running = budget.acquire(600 * MB).await;
        // The oversize load asks first; its fetch fails and it gives up.
        let first_try = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire_for(Some(("fly", 7)), 5000 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        first_try.abort();
        assert!(matches!(first_try.await, Err(error) if error.is_cancelled()));
        assert_eq!(budget.usage(), (600 * MB, 1, 0));
        // A younger load starts waiting, then the retry of the oversize one.
        let younger = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire(500 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let oversize = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire_for(Some(("fly", 7)), 5000 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(budget.usage(), (600 * MB, 1, 2));
        // Both wake when the node goes idle, the younger first; only the
        // oldest may start.
        drop(running);
        let oversize = tokio::time::timeout(Duration::from_secs(1), oversize)
            .await
            .expect("the oldest load starts once nothing runs")
            .unwrap();
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(
            !younger.is_finished(),
            "the younger load does not fit beside the oversize one"
        );
        drop(oversize);
        let younger = tokio::time::timeout(Duration::from_secs(1), younger)
            .await
            .expect("starts after the oversize load")
            .unwrap();
        drop(younger);
    }

    #[test]
    fn a_load_takes_only_the_headroom_left_now() {
        let now = Instant::now();
        let state = BudgetState {
            idle_capacity: 10_000 * MB,
            in_use: 3000 * MB,
            running: 1,
            waiting: BTreeMap::from([((now, 1), 2500 * MB)]),
            ..BudgetState::default()
        };
        // The idle sample (10 GB) still has room, but runners that finished
        // loads left resident have taken the headroom: it waits until the
        // running load's 3 GB and its own 2.5 GB fit in what is left.
        assert!(state.admits((now, 1), 2500 * MB, Some(5000 * MB), now, 0) == Admission::Wait);
        assert_eq!(
            state.admits((now, 1), 2500 * MB, Some(5500 * MB), now, 0),
            Admission::Start
        );
        assert!(
            state.admits((now, 1), 7500 * MB, Some(1 << 50), now, 0) == Admission::Wait,
            "never beyond the idle sample"
        );
    }

    /// Review of PR-6: 10 GB usable above the Warn band; load A finished
    /// and left 3 GB resident, load B (4 GB) still fetches and has
    /// allocated nothing. A third load of 4 GB must wait: 3 + 4 + 4 GB would
    /// bring the node into Warn. The old rule compared the new load with
    /// what was free now (7 GB) and admitted it.
    #[tokio::test]
    async fn admission_counts_what_running_loads_have_yet_to_allocate() {
        let resident = Arc::new(AtomicU64::new(0));
        let usable_above_warn = 10_000 * MB;
        let budget = LoadBudget::with_memory(|| 10_000 * MB, {
            let resident = Arc::clone(&resident);
            move || Some(usable_above_warn - resident.load(Ordering::SeqCst))
        });
        let a = budget.acquire(3000 * MB).await;
        // A's runner is built and stays: its memory is no longer free.
        resident.store(3000 * MB, Ordering::SeqCst);
        drop(a);
        let b = budget.acquire(4000 * MB).await;
        let c = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire(4000 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !c.is_finished(),
            "B's 4 GB are not allocated yet but will be: C would push the node into Warn"
        );
        assert_eq!(budget.usage(), (4000 * MB, 1, 1));
        // B ends: nothing else runs, so C, the oldest waiting load, starts.
        drop(b);
        let c = tokio::time::timeout(Duration::from_secs(1), c)
            .await
            .expect("nothing else runs: it starts")
            .unwrap();
        drop(c);
        // Beside a load whose 4 GB are not allocated yet, a load starts
        // only if both peaks fit in the 7 GB free.
        let b = budget.acquire(4000 * MB).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), budget.acquire(3500 * MB))
                .await
                .is_err(),
            "4 + 3.5 GB do not fit in 7 GB"
        );
        let fits = tokio::time::timeout(Duration::from_millis(100), budget.acquire(2000 * MB))
            .await
            .expect("4 + 2 GB fit in 7 GB");
        drop((b, fits));
    }

    #[tokio::test]
    async fn a_retried_load_keeps_its_place_in_line() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let asked = Instant::now();
        let first = budget.acquire_for(Some(("fly", 7)), 600 * MB).await;
        // Its fetch failed: the permit goes without the load applied.
        drop(first);
        tokio::time::sleep(Duration::from_millis(20)).await;
        let other = budget.acquire(600 * MB).await;
        let retried = Instant::now();
        let retry = tokio::spawn({
            let budget = budget.clone();
            async move { budget.acquire_for(Some(("fly", 7)), 600 * MB).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let place = *budget
            .state
            .lock()
            .unwrap()
            .waiting
            .keys()
            .next()
            .expect("the retry waits");
        assert!(place.0 >= asked && place.0 < retried, "first asked: kept");
        drop(other);
        let mut retry = tokio::time::timeout(Duration::from_secs(1), retry)
            .await
            .expect("starts")
            .unwrap();
        retry.loaded();
        drop(retry);
        assert!(
            budget.state.lock().unwrap().seniority.is_empty(),
            "a load that was applied starts afresh next time"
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
        assert_eq!(estimate_load_bytes(100 * MB, 0), 864 * MB);
        // An older orchestrator's declared peak, below the floor (the
        // shared brain's 2,870 MB checkpoint declared 7,914 MB).
        assert_eq!(
            estimate_load_bytes(2870 * MB, 7914 * MB),
            2870 * MB * crate::runner::WORKER_LOAD_PEAK_PAYLOAD_MULTIPLE
        );
    }

    /// 20 Dec 2026: with no other load running, a fly's load (22 GB
    /// estimated peak) started beside the shared brain on a node with no
    /// room left, and the OOM killer took the whole worker. Beside running
    /// networks an oversize load is refused; a load that fits still starts,
    /// and a node that runs no network still runs an oversize load alone.
    #[tokio::test]
    async fn an_oversize_load_beside_running_networks_is_refused() {
        let usable = 14_000 * MB;
        let budget = LoadBudget::with_memory(move || usable, move || Some(usable));
        let fly = 22_119 * MB;
        let refused = tokio::time::timeout(
            Duration::from_secs(1),
            budget.acquire_beside(Some(("fly", 7)), fly, || async { 1 }),
        )
        .await
        .expect("judged at once, never left waiting");
        assert_eq!(
            refused.err(),
            Some(LoadRefused {
                bytes: fly,
                available: usable,
                networks_running: 1,
            })
        );
        assert_eq!(budget.usage(), (0, 0, 0), "it leaves no place in line");
        // A load that fits beside the brain starts.
        let fits = budget
            .acquire_beside(Some(("nao", 3)), 2_000 * MB, || async { 1 })
            .await
            .expect("it fits");
        assert_eq!(budget.usage(), (2_000 * MB, 1, 0));
        drop(fits);
        // On a node that runs nothing the oversize load runs alone.
        let alone = tokio::time::timeout(
            Duration::from_millis(100),
            budget.acquire_beside(Some(("fly", 7)), fly, || async { 0 }),
        )
        .await
        .expect("starts at once")
        .expect("an idle node takes it");
        assert_eq!(budget.usage(), (fly, 1, 0));
        drop(alone);
        // A small load is never refused.
        assert!(
            budget
                .acquire_beside(None, SMALL_LOAD_BYTES, || async { 3 })
                .await
                .is_ok()
        );
    }

    /// An oversize load waiting behind others is judged when they end, by
    /// the networks the node runs then: one that started meanwhile counts.
    #[tokio::test]
    async fn a_waiting_oversize_load_is_refused_once_a_network_runs_beside_it() {
        let usable = 10_000 * MB;
        let budget = LoadBudget::with_memory(move || usable, move || Some(usable));
        let running = Arc::new(AtomicUsize::new(0));
        let first = budget
            .acquire_beside(Some(("nao", 1)), 6_000 * MB, || async { 0 })
            .await
            .expect("fits");
        let oversize = tokio::spawn({
            let (budget, running) = (budget.clone(), Arc::clone(&running));
            async move {
                budget
                    .acquire_beside(Some(("fly", 7)), 22_000 * MB, move || {
                        let running = Arc::clone(&running);
                        async move { running.load(Ordering::SeqCst) }
                    })
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!oversize.is_finished(), "waits while a load runs");
        // The first load is applied: its network runs now.
        running.store(1, Ordering::SeqCst);
        drop(first);
        let verdict = tokio::time::timeout(Duration::from_secs(1), oversize)
            .await
            .expect("judged once the node is idle")
            .unwrap();
        assert!(
            matches!(
                verdict,
                Err(LoadRefused {
                    networks_running: 1,
                    ..
                })
            ),
            "refused beside the network that started meanwhile"
        );
        assert_eq!(budget.usage(), (0, 0, 0));
    }

    #[test]
    fn an_oversize_load_is_refused_only_beside_running_networks_with_known_memory() {
        let now = Instant::now();
        let state = BudgetState {
            idle_capacity: 1000 * MB,
            waiting: BTreeMap::from([((now, 1), 5000 * MB)]),
            ..BudgetState::default()
        };
        assert_eq!(
            state.admits((now, 1), 5000 * MB, Some(800 * MB), now, 2),
            Admission::Refuse(800 * MB)
        );
        assert_eq!(
            state.admits((now, 1), 5000 * MB, Some(800 * MB), now, 0),
            Admission::Start,
            "alone on an idle node"
        );
        assert_eq!(
            state.admits((now, 1), 700 * MB, Some(800 * MB), now, 2),
            Admission::Start,
            "it fits"
        );
        let unknown = BudgetState {
            idle_capacity: 0,
            ..state
        };
        assert_eq!(
            unknown.admits((now, 1), 5000 * MB, None, now, 2),
            Admission::Start,
            "no headroom known: as before"
        );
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

    /// Review of PR-6, finding 4: on one shared pool, load B ran nested on
    /// load A's thread while A waited in a parallel section, and A then drew
    /// from B's seed. Each load has its own pool now.
    #[test]
    fn a_load_never_runs_nested_in_another_loads_parallel_section() {
        let first_draw = |seed: u64| {
            fastrand::seed(seed);
            fastrand::u64(..)
        };
        let a = std::thread::spawn(|| {
            run_on_own_pool(2, || {
                fastrand::seed(1);
                let thread = std::thread::current().id();
                #[cfg(feature = "parallel")]
                rayon::join(
                    || std::thread::sleep(Duration::from_millis(100)),
                    || std::thread::sleep(Duration::from_millis(800)),
                );
                (thread, std::thread::current().id(), fastrand::u64(..))
            })
        });
        std::thread::sleep(Duration::from_millis(300));
        let b = std::thread::spawn(|| {
            run_on_own_pool(2, || {
                fastrand::seed(2);
                (std::thread::current().id(), fastrand::u64(..))
            })
        });
        let (b_thread, b_draw) = b.join().unwrap();
        let (a_thread, a_thread_after, a_draw) = a.join().unwrap();
        assert_eq!(a_thread, a_thread_after);
        assert_ne!(b_thread, a_thread, "load B ran on load A's thread");
        assert_eq!(a_draw, first_draw(1), "load A drew from another seed");
        assert_eq!(b_draw, first_draw(2));
    }

    /// Review of PR-6: loads that each built a pool of half the shared pool
    /// took most of the CPU together. Ten loads at once now share the
    /// node's import threads: the first takes what it asks for, the others
    /// one thread each, and none of them waits for another to finish.
    #[test]
    fn many_concurrent_loads_share_the_nodes_import_threads() {
        const LOADS: usize = 10;
        let share = Arc::new(ImportThreadShare::new(4));
        let arrived = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let loads = (0..LOADS)
            .map(|_| {
                let (share, arrived, peak) =
                    (Arc::clone(&share), Arc::clone(&arrived), Arc::clone(&peak));
                std::thread::spawn(move || {
                    share.clone().run(4, move || {
                        // Every load runs at once: none waits for another's
                        // threads.
                        arrived.fetch_add(1, Ordering::SeqCst);
                        let deadline = Instant::now() + Duration::from_secs(10);
                        while arrived.load(Ordering::SeqCst) < LOADS {
                            assert!(Instant::now() < deadline, "a load waited for threads");
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        peak.fetch_max(share.held(), Ordering::SeqCst);
                        let name = std::thread::current().name().map(str::to_owned);
                        #[cfg(feature = "parallel")]
                        let threads = rayon::current_num_threads();
                        #[cfg(not(feature = "parallel"))]
                        let threads = 1;
                        (threads, name)
                    })
                })
            })
            .collect::<Vec<_>>();
        let mut threads = Vec::new();
        for load in loads {
            let (count, name) = load.join().unwrap();
            #[cfg(feature = "parallel")]
            assert!(
                name.is_some_and(|name| name.starts_with("nm-import-")),
                "each load runs on a pool of its own"
            );
            #[cfg(not(feature = "parallel"))]
            let _ = name;
            threads.push(count);
        }
        threads.sort_unstable();
        #[cfg(feature = "parallel")]
        assert_eq!(threads, [1, 1, 1, 1, 1, 1, 1, 1, 1, 4]);
        // 4 + 9 threads, against 40 for ten pools of four.
        assert_eq!(peak.load(Ordering::SeqCst), 4 + LOADS - 1);
        assert_eq!(share.held(), 0, "every load gave its threads back");
        // Alone, a load gets what it asks for.
        #[cfg(feature = "parallel")]
        assert_eq!(share.run(4, rayon::current_num_threads), 4);
    }

    /// M0d (22 Dec 2026): after cpu-e's upgrade, its layer 0 owner restore
    /// ran 52 min beside a tenant warm-copy import, and BANC's owner load
    /// waited 3,050 s behind them. Owner restores go first: one queued after
    /// a warm copy starts before it, and the warm copy waits while it runs
    /// even where it would fit beside it.
    #[tokio::test]
    async fn an_owner_restore_queued_after_a_warm_copy_starts_first() {
        let budget = LoadBudget::with_capacity(|| 2000 * MB);
        let running = budget.acquire(1500 * MB).await;
        let warm = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_classed(
                        Some(("tenant", 1)),
                        LoadClass::WarmCopy,
                        600 * MB,
                        || async { 1 },
                    )
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let owner = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_classed(Some(("banc", 2)), LoadClass::Owner, 600 * MB, || async {
                        1
                    })
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert_eq!(budget.usage(), (1500 * MB, 1, 2));
        drop(running);
        let owner = tokio::time::timeout(Duration::from_secs(1), owner)
            .await
            .expect("the owner restore starts first")
            .unwrap()
            .expect("admitted");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !warm.is_finished(),
            "the warm copy waits while an owner restore runs, though it would fit"
        );
        drop(owner);
        let warm = tokio::time::timeout(Duration::from_secs(1), warm)
            .await
            .expect("then the warm copy starts")
            .unwrap()
            .expect("admitted");
        drop(warm);
    }

    #[tokio::test]
    async fn a_protected_owner_restore_goes_before_other_owner_restores() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let running = budget.acquire(800 * MB).await;
        let owner = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_classed(Some(("banc", 1)), LoadClass::Owner, 600 * MB, || async {
                        1
                    })
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        let protected = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_classed(
                        Some(("shared", 2)),
                        LoadClass::ProtectedOwner,
                        600 * MB,
                        || async { 1 },
                    )
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(running);
        let protected = tokio::time::timeout(Duration::from_secs(1), protected)
            .await
            .expect("the protected network's restore starts first")
            .unwrap()
            .expect("admitted");
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!owner.is_finished(), "does not fit beside it: waits");
        drop(protected);
        let owner = tokio::time::timeout(Duration::from_secs(1), owner)
            .await
            .expect("then the other owner restore")
            .unwrap()
            .expect("admitted");
        drop(owner);
    }

    /// Priority changes only the order of waiting loads and the threads a
    /// starting import gets: a warm import already running keeps its permit
    /// and its threads when an owner restore arrives.
    #[tokio::test]
    async fn a_running_warm_import_is_never_paused_or_aborted() {
        let budget = LoadBudget::with_capacity(|| 1000 * MB);
        let warm = budget
            .acquire_classed(
                Some(("tenant", 1)),
                LoadClass::WarmCopy,
                600 * MB,
                || async { 1 },
            )
            .await
            .expect("admitted alone");
        let owner = tokio::spawn({
            let budget = budget.clone();
            async move {
                budget
                    .acquire_classed(Some(("banc", 2)), LoadClass::Owner, 600 * MB, || async {
                        1
                    })
                    .await
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            budget.usage(),
            (600 * MB, 1, 1),
            "the warm load keeps its permit; the owner waits for room"
        );
        assert!(!owner.is_finished());
        // Its import keeps the threads it started with.
        let share = Arc::new(ImportThreadShare::new(8));
        let (started, release) = (
            Arc::new(std::sync::Barrier::new(2)),
            Arc::new(std::sync::Barrier::new(2)),
        );
        let warm_import = std::thread::spawn({
            let (share, started, release) = (
                Arc::clone(&share),
                Arc::clone(&started),
                Arc::clone(&release),
            );
            move || {
                share.run_as(LoadClass::WarmCopy, 8, move || {
                    started.wait();
                    release.wait();
                    #[cfg(feature = "parallel")]
                    return rayon::current_num_threads();
                    #[cfg(not(feature = "parallel"))]
                    8
                })
            }
        });
        started.wait();
        #[cfg(feature = "parallel")]
        assert_eq!(
            share.run_as(LoadClass::Owner, 8, rayon::current_num_threads),
            6,
            "an owner import beside it gets three quarters of the share, not the one thread left"
        );
        release.wait();
        assert_eq!(
            warm_import.join().unwrap(),
            8,
            "the warm import kept its threads"
        );
        assert_eq!(share.held(), 0);
        drop(warm);
        let owner = tokio::time::timeout(Duration::from_secs(1), owner)
            .await
            .expect("starts when the warm load ends")
            .unwrap()
            .expect("admitted");
        drop(owner);
    }

    /// While an owner restore imports, a warm-copy import starting beside it
    /// takes at most a quarter of the node's import threads, so the owner
    /// restore keeps most of the CPU and finishes first.
    #[test]
    fn a_warm_import_beside_an_owner_restore_gets_a_quarter_of_the_threads() {
        let share = Arc::new(ImportThreadShare::new(8));
        let (started, release) = (
            Arc::new(std::sync::Barrier::new(2)),
            Arc::new(std::sync::Barrier::new(2)),
        );
        let owner = std::thread::spawn({
            let (share, started, release) = (
                Arc::clone(&share),
                Arc::clone(&started),
                Arc::clone(&release),
            );
            move || {
                // It asks for half the share, as with NM_IMPORT_THREADS=4.
                share.run_as(LoadClass::ProtectedOwner, 4, move || {
                    started.wait();
                    release.wait();
                })
            }
        });
        started.wait();
        #[cfg(feature = "parallel")]
        assert_eq!(
            share.run_as(LoadClass::WarmCopy, 8, rayon::current_num_threads),
            2,
            "a quarter of the share while the owner restore runs, not the 4 left"
        );
        release.wait();
        owner.join().unwrap();
        #[cfg(feature = "parallel")]
        assert_eq!(
            share.run_as(LoadClass::WarmCopy, 8, rayon::current_num_threads),
            8,
            "alone, a warm import gets the whole share"
        );
        assert_eq!(share.held(), 0);
    }

    #[test]
    fn the_depth_hold_ends_after_the_settle_window() {
        assert!(hold_applies(1, 0, 5_000, 10_000), "an import runs");
        assert!(!hold_applies(0, 0, 5_000, 10_000), "none ever ran");
        assert!(hold_applies(0, 1_000, 11_000, 10_000), "settling");
        assert!(!hold_applies(0, 1_000, 11_001, 10_000), "settled: ended");
        // Other tests may run imports concurrently; only check monotone
        // facts about the global counter.
        let begun = imports_begun();
        let activity = ImportActivity::begin();
        assert!(imports_begun() > begun, "an import began");
        assert!(active_imports() >= 1);
        assert!(depth_held_for_imports());
        drop(activity);
        assert!(
            depth_held_for_imports(),
            "the settle window follows the end"
        );
    }

    #[tokio::test]
    async fn a_panicking_load_still_reports_that_it_finished() {
        let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel();
        let load = tokio::spawn(async move {
            let _done = LoadCompletion::new("fly".to_owned(), done_tx);
            panic!("test: a load panics");
        });
        assert!(load.await.is_err());
        assert_eq!(done_rx.recv().await.as_deref(), Some("fly"));
    }
}
