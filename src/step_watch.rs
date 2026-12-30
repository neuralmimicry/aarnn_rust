//! Per-network step watchdog on a worker node.
//!
//! Each simulation worker records the wall time between two completed steps
//! of its network, the step's computation time and the network's AARNN
//! depth. Every window (`NM_STEP_WATCH_SECS`, default 60 s) the node rolls
//! the windows, logs one `[step-watch]` line per network and keeps the
//! summary for the heartbeat, which carries the p99 and longest gap to the
//! orchestrator's metrics endpoint. A network stalled or made shallower by
//! another network's load shows here first.
//!
//! Gaps are only measured between steps taken while the network steps: a
//! pause (stopped network, warm copy, resource hold) ends the run of steps,
//! so it is not reported as a stall. The time spent paused and the time
//! held for resources (the memory pacer, which an import on the node can
//! cause) are reported on their own instead. A step still running when a
//! window closes counts as a gap of the time it has taken so far, so a
//! network stuck mid-step never reports a quiet window.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// A watch is plain counters: a worker that panicked while holding a lock
/// leaves nothing half-done that the next window cannot overwrite, so a
/// poisoned lock is used as it is rather than silencing the watch.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// At most this many gaps are kept per window (about 30 minutes at 60 Hz);
/// later gaps only update the maximum and the step count.
const MAX_GAPS_PER_WINDOW: usize = 1 << 17;

/// One network's watch, owned by its simulation worker.
pub struct NetworkStepWatch {
    window: Mutex<WatchWindow>,
    last: Mutex<StepWatchSummary>,
}

/// Why a network does not step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    /// On purpose: stopped by a command, a held warm copy, run by another
    /// executor.
    Paused,
    /// By the resource pacer: held, or stopped until memory recovers.
    Held,
}

#[derive(Default)]
struct WatchWindow {
    started: Option<Instant>,
    last_step: Option<Instant>,
    /// Not stepping since, and why.
    idle_since: Option<(Instant, Idle)>,
    paused: Duration,
    held: Duration,
    gaps_ms: Vec<f32>,
    gap_max_ms: f32,
    steps: u64,
    compute_ms_sum: f64,
    depth: u32,
    desired_depth: u32,
    min_depth: Option<u32>,
    depth_freezes: u64,
    spikes: u64,
    input_events: u64,
    /// After the last step; carried over a quiet window.
    modulators: Option<ModulatorSample>,
}

/// Global modulator levels after a step (1.0 at the default baseline).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ModulatorSample {
    pub dopamine: f64,
    pub serotonin: f64,
    pub noradrenaline: f64,
}

/// One window of a network's steps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepWatchSummary {
    pub window_secs: f32,
    pub steps: u64,
    pub gap_p50_ms: f32,
    pub gap_p99_ms: f32,
    pub gap_max_ms: f32,
    pub compute_mean_ms: f32,
    /// Depth at the last step, the lowest depth of the window and the
    /// configured depth.
    pub depth: u32,
    pub min_depth: u32,
    pub desired_depth: u32,
    /// Depth decisions the worker held back in this window because another
    /// network was loading on this node (see `crate::node_loads`).
    pub depth_freezes: u64,
    /// Time of the window the network did not step on purpose, and time it
    /// was held by the resource pacer.
    pub paused_secs: f32,
    pub held_secs: f32,
    /// Spikes and external input events per second of the whole window,
    /// including time spent paused, held or stalled: a brain that stops or
    /// loses its input reads near zero.
    pub spikes_per_sec: f64,
    pub input_events_per_sec: f64,
    /// Modulator levels after the last step. `None`: no step yet.
    pub modulators: Option<ModulatorSample>,
}

impl WatchWindow {
    /// Count the idle time up to `now` and end it.
    fn end_idle(&mut self, now: Instant) -> Option<Idle> {
        let (since, why) = self.idle_since.take()?;
        let idle = now.saturating_duration_since(since);
        match why {
            Idle::Paused => self.paused += idle,
            Idle::Held => self.held += idle,
        }
        Some(why)
    }
}

impl NetworkStepWatch {
    fn new() -> Self {
        Self {
            window: Mutex::new(WatchWindow::default()),
            last: Mutex::new(StepWatchSummary::default()),
        }
    }

    /// A step completed at `now`.
    pub fn record_step(&self, now: Instant, compute_ms: f32, depth: u32, desired_depth: u32) {
        let mut window = lock(&self.window);
        window.started.get_or_insert(now);
        window.end_idle(now);
        if let Some(previous) = window.last_step {
            let gap = now.saturating_duration_since(previous).as_secs_f32() * 1e3;
            window.gap_max_ms = window.gap_max_ms.max(gap);
            if window.gaps_ms.len() < MAX_GAPS_PER_WINDOW {
                window.gaps_ms.push(gap);
            }
        }
        window.last_step = Some(now);
        window.steps += 1;
        window.compute_ms_sum += f64::from(compute_ms);
        window.depth = depth;
        window.desired_depth = desired_depth;
        window.min_depth = Some(window.min_depth.map_or(depth, |low| low.min(depth)));
    }

    /// What the step just recorded did: spikes of the layers this worker
    /// owns, active channels of its external input and the modulator levels.
    pub fn note_activity(&self, spikes: u64, input_events: u64, modulators: ModulatorSample) {
        let mut window = lock(&self.window);
        window.spikes += spikes;
        window.input_events += input_events;
        window.modulators = Some(modulators);
    }

    /// The network does not step now (`why`): the next step starts a new
    /// run instead of a long gap, and the time until then is counted as
    /// paused or held.
    pub fn idle(&self, why: Idle) {
        self.idle_at(Instant::now(), why);
    }

    fn idle_at(&self, now: Instant, why: Idle) {
        let mut window = lock(&self.window);
        window.started.get_or_insert(now);
        window.last_step = None;
        if window.idle_since.is_some_and(|(_, current)| current == why) {
            return;
        }
        window.end_idle(now);
        window.idle_since = Some((now, why));
    }

    /// A depth decision was held back while another network loaded.
    pub fn note_depth_freeze(&self) {
        lock(&self.window).depth_freezes += 1;
    }

    /// Close the current window: summarise it, keep the summary for
    /// [`Self::last`] and start the next window. The run of steps carries
    /// on, so a stall that spans two windows is still measured.
    pub fn roll(&self, now: Instant) -> StepWatchSummary {
        let summary = {
            let mut window = lock(&self.window);
            let idle = window.end_idle(now);
            let mut gaps = std::mem::take(&mut window.gaps_ms);
            // A step still running (or stuck) counts with the time it has
            // taken so far; the whole gap is counted again in the window
            // where the step ends.
            let mut gap_max_ms = window.gap_max_ms;
            if let Some(last_step) = window.last_step {
                let open = now.saturating_duration_since(last_step).as_secs_f32() * 1e3;
                gap_max_ms = gap_max_ms.max(open);
                gaps.push(open);
            }
            let window_secs = window.started.map_or(0.0, |started| {
                now.saturating_duration_since(started).as_secs_f32()
            });
            let per_sec = |count: u64| {
                if window_secs > 0.0 {
                    count as f64 / f64::from(window_secs)
                } else {
                    0.0
                }
            };
            let summary = StepWatchSummary {
                window_secs,
                steps: window.steps,
                gap_p50_ms: percentile(&mut gaps, 0.50),
                gap_p99_ms: percentile(&mut gaps, 0.99),
                gap_max_ms,
                compute_mean_ms: if window.steps == 0 {
                    0.0
                } else {
                    (window.compute_ms_sum / window.steps as f64) as f32
                },
                depth: window.depth,
                min_depth: window.min_depth.unwrap_or(window.depth),
                desired_depth: window.desired_depth,
                depth_freezes: window.depth_freezes,
                paused_secs: window.paused.as_secs_f32(),
                held_secs: window.held.as_secs_f32(),
                spikes_per_sec: per_sec(window.spikes),
                input_events_per_sec: per_sec(window.input_events),
                modulators: window.modulators,
            };
            let last_step = window.last_step;
            let modulators = window.modulators;
            let (depth, desired_depth) = (window.depth, window.desired_depth);
            *window = WatchWindow {
                started: Some(now),
                last_step,
                idle_since: idle.map(|why| (now, why)),
                gaps_ms: Vec::with_capacity(gaps.capacity().min(4096)),
                depth,
                desired_depth,
                modulators,
                ..WatchWindow::default()
            };
            summary
        };
        *lock(&self.last) = summary.clone();
        summary
    }

    /// The last closed window.
    pub fn last(&self) -> StepWatchSummary {
        lock(&self.last).clone()
    }
}

/// Nearest-rank percentile; sorts `values`. Zero when empty.
fn percentile(values: &mut [f32], quantile: f64) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_unstable_by(f32::total_cmp);
    let rank = ((quantile * values.len() as f64).ceil() as usize).clamp(1, values.len());
    values[rank - 1]
}

fn registry() -> &'static Mutex<HashMap<String, Arc<NetworkStepWatch>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<NetworkStepWatch>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A fresh watch for a network's (new) simulation worker; replaces the
/// watch of a previous worker of the same network.
pub fn register(network_id: &str) -> Arc<NetworkStepWatch> {
    let watch = Arc::new(NetworkStepWatch::new());
    lock(registry()).insert(network_id.to_owned(), Arc::clone(&watch));
    watch
}

/// The worker stopped. A newer worker's watch is kept.
pub fn retire(network_id: &str, watch: &Arc<NetworkStepWatch>) {
    let mut registry = lock(registry());
    if registry
        .get(network_id)
        .is_some_and(|current| Arc::ptr_eq(current, watch))
    {
        registry.remove(network_id);
    }
}

/// The last closed window of a network, if it has a worker.
pub fn last_summary(network_id: &str) -> Option<StepWatchSummary> {
    let watch = lock(registry()).get(network_id).cloned()?;
    Some(watch.last())
}

/// Close every network's window, sorted by network id.
pub fn roll_all(now: Instant) -> Vec<(String, StepWatchSummary)> {
    let watches = lock(registry())
        .iter()
        .map(|(id, watch)| (id.clone(), Arc::clone(watch)))
        .collect::<Vec<_>>();
    let mut out = watches
        .into_iter()
        .map(|(id, watch)| (id, watch.roll(now)))
        .collect::<Vec<_>>();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// `NM_STEP_WATCH_SECS`: window length (default 60 s, at least 1 s).
pub fn window() -> Duration {
    let secs = std::env::var("NM_STEP_WATCH_SECS")
        .ok()
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 1.0)
        .unwrap_or(60.0);
    Duration::from_secs_f64(secs)
}

/// `NM_STEP_WATCH_LOG=0` keeps the windows (heartbeat export) but logs
/// nothing.
fn logging_enabled() -> bool {
    !std::env::var("NM_STEP_WATCH_LOG").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// The log line of one window; `loads_active`: loads in progress on the
/// node when the window closed.
pub fn log_line(
    node_id: &str,
    network_id: &str,
    summary: &StepWatchSummary,
    loads_active: usize,
) -> String {
    format!(
        "[step-watch] node={} network={} window_s={:.1} steps={} gap_p50_ms={:.1} \
         gap_p99_ms={:.1} gap_max_ms={:.1} compute_mean_ms={:.1} depth={} min_depth={} \
         desired_depth={} depth_freezes={} paused_s={:.1} held_s={:.1} loads_active={}",
        node_id,
        network_id,
        summary.window_secs,
        summary.steps,
        summary.gap_p50_ms,
        summary.gap_p99_ms,
        summary.gap_max_ms,
        summary.compute_mean_ms,
        summary.depth,
        summary.min_depth,
        summary.desired_depth,
        summary.depth_freezes,
        summary.paused_secs,
        summary.held_secs,
        loads_active
    )
}

/// Roll and log every window until shutdown (worker nodes).
pub fn spawn_roller(node_id: String, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let every = window();
    let log = logging_enabled();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        ticker.tick().await;
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let loads_active = crate::node_loads::active_imports();
                    for (network_id, summary) in roll_all(Instant::now()) {
                        if log {
                            nm_log!(
                                "{}",
                                log_line(&node_id, &network_id, &summary, loads_active)
                            );
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_use_nearest_rank() {
        let mut values = (1..=100).map(|v| v as f32).collect::<Vec<_>>();
        assert_eq!(percentile(&mut values, 0.50), 50.0);
        assert_eq!(percentile(&mut values, 0.99), 99.0);
        let mut one = vec![7.0];
        assert_eq!(percentile(&mut one, 0.99), 7.0);
        assert_eq!(percentile(&mut [], 0.99), 0.0);
    }

    #[test]
    fn a_window_reports_gaps_compute_and_depth() {
        let watch = NetworkStepWatch::new();
        let t0 = Instant::now();
        watch.record_step(t0, 2.0, 3, 3);
        watch.record_step(t0 + Duration::from_millis(10), 4.0, 3, 3);
        watch.record_step(t0 + Duration::from_millis(20), 6.0, 2, 3);
        watch.record_step(t0 + Duration::from_millis(520), 8.0, 3, 3);
        watch.note_depth_freeze();
        let summary = watch.roll(t0 + Duration::from_secs(1));
        assert_eq!(summary.steps, 4);
        assert!((summary.gap_p50_ms - 10.0).abs() < 1.0);
        assert!((summary.gap_p99_ms - 500.0).abs() < 1.0);
        assert!((summary.gap_max_ms - 500.0).abs() < 1.0);
        assert!((summary.compute_mean_ms - 5.0).abs() < 1e-6);
        assert_eq!((summary.depth, summary.min_depth), (3, 2));
        assert_eq!(summary.desired_depth, 3);
        assert_eq!(summary.depth_freezes, 1);
        assert_eq!(watch.last(), summary);
    }

    #[test]
    fn a_quiet_brain_shows_in_the_next_window() {
        let watch = NetworkStepWatch::new();
        let t0 = Instant::now();
        let levels = ModulatorSample {
            dopamine: 1.0,
            serotonin: 1.15,
            noradrenaline: 1.02,
        };
        assert_eq!(watch.roll(t0).modulators, None);
        for step in 1..=10 {
            watch.record_step(t0 + Duration::from_millis(100 * step), 1.0, 1, 1);
            watch.note_activity(30, 4, levels);
        }
        let active = watch.roll(t0 + Duration::from_secs(2));
        assert!((active.spikes_per_sec - 150.0).abs() < 1e-3);
        assert!((active.input_events_per_sec - 20.0).abs() < 1e-3);
        assert_eq!(active.modulators, Some(levels));
        // No step in the next window: no activity, the levels stay known.
        let quiet = watch.roll(t0 + Duration::from_secs(4));
        assert_eq!(
            (quiet.spikes_per_sec, quiet.input_events_per_sec),
            (0.0, 0.0)
        );
        assert_eq!(quiet.modulators, Some(levels));
    }

    #[test]
    fn a_pause_is_not_a_gap_but_a_stall_across_windows_is() {
        let watch = NetworkStepWatch::new();
        let t0 = Instant::now();
        watch.record_step(t0, 1.0, 1, 1);
        watch.idle_at(t0 + Duration::from_secs(1), Idle::Paused);
        watch.record_step(t0 + Duration::from_secs(5), 1.0, 1, 1);
        let first = watch.roll(t0 + Duration::from_secs(5));
        assert_eq!(first.steps, 2);
        assert_eq!(first.gap_max_ms, 0.0);
        assert!((first.paused_secs - 4.0).abs() < 1e-3);
        // The run carries over the window boundary.
        watch.record_step(t0 + Duration::from_secs(8), 1.0, 1, 1);
        let second = watch.roll(t0 + Duration::from_secs(8));
        assert_eq!(second.steps, 1);
        assert!((second.gap_max_ms - 3000.0).abs() < 1.0);
        assert_eq!(second.paused_secs, 0.0);
        // An empty window keeps the depth it last saw.
        watch.idle_at(t0 + Duration::from_secs(8), Idle::Paused);
        let third = watch.roll(t0 + Duration::from_secs(10));
        assert_eq!((third.steps, third.depth, third.gap_p99_ms), (0, 1, 0.0));
        assert!((third.paused_secs - 2.0).abs() < 1e-3);
    }

    #[test]
    fn a_stalled_step_shows_in_the_window_it_stalls() {
        let watch = NetworkStepWatch::new();
        let t0 = Instant::now();
        watch.record_step(t0, 1.0, 3, 3);
        watch.record_step(t0 + Duration::from_millis(10), 1.0, 3, 3);
        // No step for the rest of this window and all of the next.
        let first = watch.roll(t0 + Duration::from_secs(5));
        assert!((first.gap_max_ms - 4990.0).abs() < 1.0);
        let second = watch.roll(t0 + Duration::from_secs(10));
        assert_eq!(second.steps, 0);
        assert!(
            (second.gap_p99_ms - 9990.0).abs() < 1.0 && (second.gap_max_ms - 9990.0).abs() < 1.0,
            "a network stuck mid-step must not look quiet: {second:?}"
        );
    }

    #[test]
    fn resource_holds_and_pauses_are_counted_apart() {
        let watch = NetworkStepWatch::new();
        let t0 = Instant::now();
        watch.record_step(t0, 1.0, 3, 3);
        watch.idle_at(t0 + Duration::from_secs(1), Idle::Held);
        // Repeated calls while held change nothing.
        watch.idle_at(t0 + Duration::from_secs(2), Idle::Held);
        watch.idle_at(t0 + Duration::from_secs(4), Idle::Paused);
        watch.record_step(t0 + Duration::from_secs(5), 1.0, 3, 3);
        watch.idle_at(t0 + Duration::from_secs(6), Idle::Held);
        let first = watch.roll(t0 + Duration::from_secs(7));
        assert!((first.held_secs - 4.0).abs() < 1e-3, "{first:?}");
        assert!((first.paused_secs - 1.0).abs() < 1e-3, "{first:?}");
        assert_eq!(first.gap_max_ms, 0.0, "idle time is no gap");
        // Still held: the next window counts on from its start.
        let second = watch.roll(t0 + Duration::from_secs(9));
        assert!((second.held_secs - 2.0).abs() < 1e-3, "{second:?}");
    }

    #[test]
    fn a_retired_worker_keeps_a_newer_watch() {
        let id = "step-watch-test-retire";
        let old = register(id);
        let new = register(id);
        retire(id, &old);
        assert!(last_summary(id).is_some());
        retire(id, &new);
        assert!(last_summary(id).is_none());
    }

    #[test]
    fn a_watch_keeps_counting_after_a_panic_poisoned_it() {
        let watch = Arc::new(NetworkStepWatch::new());
        let poisoner = Arc::clone(&watch);
        let _ = std::thread::spawn(move || {
            let _window = poisoner.window.lock().unwrap();
            panic!("test: a worker panics while it holds the watch");
        })
        .join();
        assert!(watch.window.is_poisoned());
        let t0 = Instant::now();
        watch.record_step(t0, 1.0, 3, 3);
        watch.record_step(t0 + Duration::from_millis(10), 1.0, 3, 3);
        assert_eq!(watch.roll(t0 + Duration::from_millis(20)).steps, 2);
        assert_eq!(watch.last().steps, 2);
    }
}
