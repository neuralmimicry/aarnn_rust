// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Heartbeat silence that a known stall explains: the orchestrator's
//! eviction stall discount.
//!
//! A worker that sends no heartbeat for `NM_ORCHESTRATOR_PEER_EVICT_SECS`
//! (default 60 s) is evicted and its networks are placed again. Two kinds of
//! silence say nothing about the worker's health:
//!
//! - **(a) the orchestrator could not take heartbeats.** The following spans,
//!   each 1 s or longer, go into the cluster lock's [`StallJournal`]:
//!   - a hold of the cluster lock (every heartbeat takes it for writing);
//!   - a heartbeat that waited that long for the lock;
//!   - a timer on the orchestrator's async runtime that woke that much late:
//!     a scheduler stall, or the process was paused ([`run_tick_monitor`]).
//! - **(b) the worker said it was busy loading.** Its last heartbeat reported
//!   loads running (`Resources.loads_running`): a fetch, decode or import
//!   that can delay its next heartbeats.
//!
//! [`EvictionDiscount::verdict`] takes off the silence the part of it that
//! the journal's stalls cover, plus `NM_ORCHESTRATOR_EVICT_LOAD_GRACE_SECS`
//! (default 60 s) after a heartbeat that reported loads running. The two
//! together are capped at `NM_ORCHESTRATOR_EVICT_STALL_MAX_SECS` (default
//! 120 s). Whatever the stalls and loads, a worker silent for longer than the
//! eviction window plus that cap is evicted: 180 s with the defaults.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Stalls shorter than this are not journaled. Heartbeats come every 5 s and
/// eviction takes a minute: a shorter stall can neither cause an eviction nor
/// noticeably delay one.
pub const STALL_MIN: Duration = Duration::from_secs(1);

/// The journal keeps at most this many spans, the newest.
const JOURNAL_CAPACITY: usize = 512;
/// A span that ended this long ago can no longer overlap the silence of a
/// worker that is still to be judged, whatever the windows are set to.
const JOURNAL_KEEP: Duration = Duration::from_secs(3600);

/// `NM_ORCHESTRATOR_EVICT_LOAD_GRACE_SECS`: extra silence excused after a
/// heartbeat that reported loads running (0: none).
pub const LOAD_GRACE_ENV: &str = "NM_ORCHESTRATOR_EVICT_LOAD_GRACE_SECS";
const LOAD_GRACE_DEFAULT: Duration = Duration::from_secs(60);
/// `NM_ORCHESTRATOR_EVICT_STALL_MAX_SECS`: the most silence the stalls and
/// loads together may excuse (0: no discount at all).
pub const STALL_MAX_ENV: &str = "NM_ORCHESTRATOR_EVICT_STALL_MAX_SECS";
const STALL_MAX_DEFAULT: Duration = Duration::from_secs(120);

/// Why the orchestrator could not take heartbeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallCause {
    /// The cluster lock was held this long.
    LockHold,
    /// A heartbeat waited this long for the cluster lock.
    LockWait,
    /// A timer on the async runtime woke this much late.
    Scheduler,
}

impl StallCause {
    pub fn label(self) -> &'static str {
        match self {
            Self::LockHold => "cluster-lock hold",
            Self::LockWait => "cluster-lock wait",
            Self::Scheduler => "runtime stall",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct StallSpan {
    start: Instant,
    end: Instant,
    cause: StallCause,
}

/// Spans during which the orchestrator could not take heartbeats.
#[derive(Debug, Default)]
pub struct StallJournal {
    spans: Mutex<VecDeque<StallSpan>>,
}

impl StallJournal {
    /// Records `start..end` if it lasted at least [`STALL_MIN`].
    pub fn record(&self, start: Instant, end: Instant, cause: StallCause) {
        if end.saturating_duration_since(start) < STALL_MIN {
            return;
        }
        let mut spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
        spans.retain(|span| end.saturating_duration_since(span.end) < JOURNAL_KEEP);
        while spans.len() >= JOURNAL_CAPACITY {
            spans.pop_front();
        }
        spans.push_back(StallSpan { start, end, cause });
    }

    /// How much of `since..until` the journaled stalls cover (overlapping
    /// spans counted once), and the cause that covers most of it.
    pub fn overlap(&self, since: Instant, until: Instant) -> (Duration, Option<StallCause>) {
        if until <= since {
            return (Duration::ZERO, None);
        }
        let mut clipped = {
            let spans = self.spans.lock().unwrap_or_else(|e| e.into_inner());
            spans
                .iter()
                .filter_map(|span| {
                    let start = span.start.max(since);
                    let end = span.end.min(until);
                    (end > start).then_some((start, end, span.cause))
                })
                .collect::<Vec<_>>()
        };
        clipped.sort_by_key(|(start, _, _)| *start);
        let mut covered = Duration::ZERO;
        let mut reach: Option<Instant> = None;
        let mut by_cause = [Duration::ZERO; 3];
        for (start, end, cause) in clipped {
            let from = reach.map_or(start, |reach| reach.max(start));
            if end > from {
                covered += end - from;
                by_cause[cause as usize] += end - from;
            }
            reach = Some(reach.map_or(end, |reach| reach.max(end)));
        }
        let main = [
            StallCause::LockHold,
            StallCause::LockWait,
            StallCause::Scheduler,
        ]
        .into_iter()
        .filter(|cause| !by_cause[*cause as usize].is_zero())
        .max_by_key(|cause| by_cause[*cause as usize]);
        (covered, main)
    }

    /// A hold of the cluster lock acquired at `acquired` ends now. Called
    /// while the lock is still held, so whoever waited for it finds the hold
    /// journaled. Returns how long it was held.
    pub(crate) fn note_hold(&self, acquired: Instant) -> Duration {
        let now = Instant::now();
        let held = now.saturating_duration_since(acquired);
        if held >= STALL_MIN {
            self.record(acquired, now, StallCause::LockHold);
        }
        held
    }
}

/// How often [`run_tick_monitor`] wakes.
const TICK: Duration = Duration::from_millis(250);

/// Journals the spans during which the async runtime woke a timer late by
/// [`STALL_MIN`] or more: its workers were all busy or blocked, or the
/// process was not running. Heartbeat RPCs are served on the same runtime,
/// so none could be taken meanwhile. Runs until `shutdown` turns true.
pub async fn run_tick_monitor(
    journal: &StallJournal,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        let due = Instant::now() + TICK;
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    return;
                }
                continue;
            }
            _ = tokio::time::sleep(TICK) => {}
        }
        let woke = Instant::now();
        let late = woke.saturating_duration_since(due);
        if late >= STALL_MIN {
            journal.record(due, woke, StallCause::Scheduler);
            crate::nm_err!(
                "[warn] Orchestrator runtime stalled: a {} ms timer woke {:.1} s late; heartbeat silence over that span is not held against any worker ({})",
                TICK.as_millis(),
                late.as_secs_f64(),
                STALL_MAX_ENV
            );
        }
    }
}

/// How much heartbeat silence known stalls and running loads may excuse.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvictionDiscount {
    /// Excused after a heartbeat that reported loads running.
    pub load_grace: Duration,
    /// The most the stalls and the load grace together may excuse.
    pub max: Duration,
}

impl Default for EvictionDiscount {
    fn default() -> Self {
        Self {
            load_grace: LOAD_GRACE_DEFAULT,
            max: STALL_MAX_DEFAULT,
        }
    }
}

/// What a worker's silence means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Within the eviction window.
    Alive,
    /// Past the window, but the stalls and loads excuse it: kept.
    Kept {
        /// The silence excused (`stalled + load`, at most the cap).
        discount: Duration,
        /// Of it, the orchestrator's own stalls.
        stalled: Duration,
        /// Of it, the load grace.
        load: Duration,
    },
    /// Evicted.
    Evict {
        /// The silence excused, all of it spent.
        discount: Duration,
        /// The stalls and loads would excuse more, but the cap is reached:
        /// the hard bound evicted it.
        bounded: bool,
    },
}

fn parse_secs(value: Option<&str>, default: Duration) -> Duration {
    value
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map_or(default, Duration::from_secs)
}

impl EvictionDiscount {
    pub fn from_env() -> Self {
        Self::parse(
            std::env::var(LOAD_GRACE_ENV).ok().as_deref(),
            std::env::var(STALL_MAX_ENV).ok().as_deref(),
        )
    }

    fn parse(load_grace: Option<&str>, max: Option<&str>) -> Self {
        Self {
            load_grace: parse_secs(load_grace, LOAD_GRACE_DEFAULT),
            max: parse_secs(max, STALL_MAX_DEFAULT),
        }
    }

    /// The silence after which a worker is evicted whatever the stalls and
    /// loads: the eviction window plus the cap.
    pub fn hard_bound(&self, evict_after: Duration) -> Duration {
        evict_after.saturating_add(self.max)
    }

    /// Judges a worker silent for `silence`, of which the orchestrator's own
    /// stalls cover `stalled`; `loading`: its last heartbeat reported loads
    /// running.
    pub fn verdict(
        &self,
        silence: Duration,
        evict_after: Duration,
        stalled: Duration,
        loading: bool,
    ) -> Verdict {
        if silence <= evict_after {
            return Verdict::Alive;
        }
        let load = if loading {
            self.load_grace
        } else {
            Duration::ZERO
        };
        let excusable = stalled.saturating_add(load);
        let discount = excusable.min(self.max);
        if silence <= evict_after.saturating_add(discount) {
            return Verdict::Kept {
                discount,
                stalled: stalled.min(discount),
                load: discount.saturating_sub(stalled.min(discount)),
            };
        }
        Verdict::Evict {
            discount,
            bounded: excusable > self.max && silence <= evict_after.saturating_add(excusable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn the_discount_comes_from_the_environment() {
        assert_eq!(
            EvictionDiscount::parse(None, None),
            EvictionDiscount::default()
        );
        assert_eq!(
            EvictionDiscount::parse(Some(" 30 "), Some("90")),
            EvictionDiscount {
                load_grace: secs(30),
                max: secs(90),
            }
        );
        assert_eq!(
            EvictionDiscount::parse(Some("soon"), Some("0")),
            EvictionDiscount {
                load_grace: secs(60),
                max: Duration::ZERO,
            }
        );
        assert_eq!(EvictionDiscount::default().hard_bound(secs(60)), secs(180));
    }

    #[test]
    fn overlapping_stalls_count_once_and_only_inside_the_silence() {
        let journal = StallJournal::default();
        let t0 = Instant::now();
        let at = |s: u64| t0 + secs(s);
        // Too short to journal.
        journal.record(
            at(1),
            at(1) + Duration::from_millis(900),
            StallCause::LockHold,
        );
        journal.record(at(10), at(30), StallCause::LockHold);
        journal.record(at(20), at(40), StallCause::LockWait);
        journal.record(at(50), at(55), StallCause::Scheduler);
        assert_eq!(
            journal.overlap(at(0), at(100)),
            (secs(35), Some(StallCause::LockHold))
        );
        // Clipped to the silence.
        assert_eq!(journal.overlap(at(25), at(52)).0, secs(17));
        assert_eq!(journal.overlap(at(41), at(49)), (Duration::ZERO, None));
        assert_eq!(journal.overlap(at(60), at(50)).0, Duration::ZERO);
    }

    #[test]
    fn the_journal_keeps_the_newest_spans() {
        let journal = StallJournal::default();
        let t0 = Instant::now();
        for index in 0..(JOURNAL_CAPACITY as u64 + 10) {
            let start = t0 + secs(index * 2);
            journal.record(start, start + secs(1), StallCause::Scheduler);
        }
        let spans = journal.spans.lock().unwrap();
        assert_eq!(spans.len(), JOURNAL_CAPACITY);
        assert_eq!(spans.front().unwrap().start, t0 + secs(20));
    }

    #[test]
    fn a_worker_is_kept_only_while_a_known_stall_or_its_loads_explain_its_silence() {
        let policy = EvictionDiscount::default();
        let window = secs(60);
        assert_eq!(
            policy.verdict(secs(59), window, secs(0), false),
            Verdict::Alive
        );
        // No stall, no load: evicted after the window, as before.
        assert_eq!(
            policy.verdict(secs(61), window, secs(0), false),
            Verdict::Evict {
                discount: Duration::ZERO,
                bounded: false,
            }
        );
        // (a) The orchestrator held its lock for 40 s of the silence.
        assert_eq!(
            policy.verdict(secs(95), window, secs(40), false),
            Verdict::Kept {
                discount: secs(40),
                stalled: secs(40),
                load: Duration::ZERO,
            }
        );
        // ... but not for more than the stall covers.
        assert_eq!(
            policy.verdict(secs(101), window, secs(40), false),
            Verdict::Evict {
                discount: secs(40),
                bounded: false,
            }
        );
        // (b) Its last heartbeat said loads were running.
        assert_eq!(
            policy.verdict(secs(110), window, secs(0), true),
            Verdict::Kept {
                discount: secs(60),
                stalled: Duration::ZERO,
                load: secs(60),
            }
        );
        assert!(matches!(
            policy.verdict(secs(121), window, secs(0), true),
            Verdict::Evict { .. }
        ));
        // Both, within the cap.
        assert_eq!(
            policy.verdict(secs(170), window, secs(50), true),
            Verdict::Kept {
                discount: secs(110),
                stalled: secs(50),
                load: secs(60),
            }
        );
    }

    #[test]
    fn a_dead_worker_is_evicted_at_the_hard_bound_whatever_the_stalls() {
        let policy = EvictionDiscount::default();
        let window = secs(60);
        let bound = policy.hard_bound(window);
        // A stall covering the whole silence, and loads running: still
        // evicted once the silence passes the bound.
        assert!(matches!(
            policy.verdict(bound, window, bound, true),
            Verdict::Kept { .. }
        ));
        assert_eq!(
            policy.verdict(bound + secs(1), window, bound + secs(1), true),
            Verdict::Evict {
                discount: secs(120),
                bounded: true,
            }
        );
        // An hour of stalls changes nothing.
        assert!(matches!(
            policy.verdict(bound + secs(1), window, secs(3600), true),
            Verdict::Evict { bounded: true, .. }
        ));
        // No discount at all when the cap is 0.
        let off = EvictionDiscount {
            load_grace: secs(60),
            max: Duration::ZERO,
        };
        assert!(matches!(
            off.verdict(secs(61), window, secs(61), true),
            Verdict::Evict { .. }
        ));
    }

    #[test]
    fn a_hold_is_journaled_from_its_acquisition() {
        let journal = StallJournal::default();
        let acquired = Instant::now() - Duration::from_millis(1500);
        let held = journal.note_hold(acquired);
        assert!(held >= Duration::from_millis(1500));
        let (covered, cause) = journal.overlap(acquired, Instant::now());
        assert!(covered >= Duration::from_millis(1500), "{covered:?}");
        assert_eq!(cause, Some(StallCause::LockHold));
        // A short hold is not.
        let short = StallJournal::default();
        short.note_hold(Instant::now());
        assert!(short.spans.lock().unwrap().is_empty());
    }

    /// A runtime whose only worker is blocked cannot take a heartbeat: the
    /// tick monitor journals the span once the runtime runs again.
    #[test]
    fn a_blocked_runtime_is_journaled_as_a_stall() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let journal = std::sync::Arc::new(StallJournal::default());
        let (stop, shutdown) = tokio::sync::watch::channel(false);
        let started = Instant::now();
        runtime.block_on(async {
            let monitor = {
                let journal = std::sync::Arc::clone(&journal);
                tokio::spawn(async move { run_tick_monitor(&journal, shutdown).await })
            };
            // Let the monitor arm its first timer, then block the only
            // worker thread, as a long synchronous section would.
            tokio::time::sleep(Duration::from_millis(50)).await;
            std::thread::sleep(Duration::from_millis(1600));
            tokio::time::sleep(Duration::from_millis(300)).await;
            stop.send(true).expect("monitor listening");
            monitor.await.expect("monitor ends");
        });
        let (covered, cause) = journal.overlap(started, Instant::now());
        assert!(covered >= STALL_MIN, "{covered:?}");
        assert_eq!(cause, Some(StallCause::Scheduler));
    }
}
