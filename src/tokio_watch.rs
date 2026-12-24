//! Async runtime watch: is the control plane starving? (audit F01, F19)
//!
//! Heartbeats, gRPC handlers, spike receive and the per-network output tasks
//! all run on the process's tokio workers. When every worker is busy (a
//! network step on a worker, a blocking call in a handler) all of them wait,
//! and before this watch the only sign was a node evicted for silence.
//!
//! A probe task asks the runtime to wake it every `NM_TOKIO_WATCH_TICK_MS`
//! (default 50 ms) and records how late each wake-up is: a task woken late
//! waited for a free worker, and so did every heartbeat and handler at that
//! moment. The runtime's own counters are sampled with it: the share of
//! wall time each worker spent busy, live tasks and the global queue depth.
//!
//! Every window (`NM_STEP_WATCH_SECS`, as the step watch) the node logs one
//! `[tokio-watch]` line (`NM_TOKIO_WATCH_LOG=0` keeps it quiet); the
//! orchestrator's `/metrics` endpoint exports the same figures.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Upper bounds (ms) of the lateness histogram buckets; the last bucket is
/// everything above.
const BUCKET_BOUNDS_MS: [u64; 13] = [
    1, 2, 5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000,
];
const BUCKETS: usize = BUCKET_BOUNDS_MS.len() + 1;
/// Lateness samples kept per window for its percentiles.
const MAX_WINDOW_SAMPLES: usize = 16_384;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// One window of the runtime watch.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RuntimeWatchSummary {
    pub window_secs: f32,
    /// Probe wake-ups in the window.
    pub ticks: u64,
    pub lateness_p50_ms: f32,
    pub lateness_p99_ms: f32,
    pub lateness_max_ms: f32,
    pub workers: usize,
    /// Mean and largest share of the window the workers spent busy (0-1).
    pub busy_mean: f32,
    pub busy_max: f32,
    pub alive_tasks: usize,
    pub global_queue_depth: usize,
    /// Network step loops running on threads of their own
    /// (`crate::sim_executor`).
    pub step_threads: usize,
}

#[derive(Default)]
struct Window {
    started: Option<Instant>,
    samples: Vec<f32>,
    max_ms: f32,
    ticks: u64,
    busy: Vec<Duration>,
}

/// Lateness probe and runtime counters of one tokio runtime.
pub struct RuntimeWatch {
    runtime: tokio::runtime::Handle,
    buckets: [AtomicU64; BUCKETS],
    lateness_sum_us: AtomicU64,
    window: Mutex<Window>,
    last: Mutex<Option<RuntimeWatchSummary>>,
}

impl RuntimeWatch {
    /// Starts the lateness probe on `runtime`; it runs until the runtime
    /// shuts down.
    pub fn start(runtime: &tokio::runtime::Handle, tick: Duration) -> Arc<Self> {
        let tick = tick.max(Duration::from_millis(1));
        let watch = Arc::new(Self {
            runtime: runtime.clone(),
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            lateness_sum_us: AtomicU64::new(0),
            window: Mutex::new(Window {
                started: Some(Instant::now()),
                busy: worker_busy(runtime),
                ..Window::default()
            }),
            last: Mutex::new(None),
        });
        let probe = Arc::downgrade(&watch);
        runtime.spawn(async move {
            // A plain sleep per tick, not an interval: an interval catches up
            // after a stall with back-to-back ticks that would read as on time.
            loop {
                let asked = Instant::now();
                tokio::time::sleep(tick).await;
                let late = asked.elapsed().saturating_sub(tick);
                let Some(watch) = probe.upgrade() else {
                    break;
                };
                watch.record(late);
            }
        });
        watch
    }

    fn record(&self, late: Duration) {
        let ms = late.as_secs_f64() * 1e3;
        let bucket = BUCKET_BOUNDS_MS
            .iter()
            .position(|bound| ms <= *bound as f64)
            .unwrap_or(BUCKET_BOUNDS_MS.len());
        self.buckets[bucket].fetch_add(1, Ordering::Relaxed);
        self.lateness_sum_us.fetch_add(
            late.as_micros().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
        let mut window = lock(&self.window);
        window.ticks += 1;
        window.max_ms = window.max_ms.max(ms as f32);
        if window.samples.len() < MAX_WINDOW_SAMPLES {
            window.samples.push(ms as f32);
        }
    }

    /// Closes the current window and starts the next.
    pub fn roll(&self) -> RuntimeWatchSummary {
        let now = Instant::now();
        let busy_now = worker_busy(&self.runtime);
        let (elapsed, mut samples, max_ms, ticks, busy_before) = {
            let mut window = lock(&self.window);
            let started = window.started.replace(now).unwrap_or(now);
            (
                now.duration_since(started),
                std::mem::take(&mut window.samples),
                std::mem::take(&mut window.max_ms),
                std::mem::take(&mut window.ticks),
                std::mem::replace(&mut window.busy, busy_now.clone()),
            )
        };
        let (busy_mean, busy_max) = busy_shares(&busy_before, &busy_now, elapsed);
        let metrics = self.runtime.metrics();
        let summary = RuntimeWatchSummary {
            window_secs: elapsed.as_secs_f32(),
            ticks,
            lateness_p50_ms: percentile(&mut samples, 0.50),
            lateness_p99_ms: percentile(&mut samples, 0.99),
            lateness_max_ms: max_ms,
            workers: metrics.num_workers(),
            busy_mean,
            busy_max,
            alive_tasks: metrics.num_alive_tasks(),
            global_queue_depth: metrics.global_queue_depth(),
            step_threads: crate::sim_executor::live_step_threads(),
        };
        *lock(&self.last) = Some(summary.clone());
        summary
    }

    /// The last closed window, if any.
    pub fn last(&self) -> Option<RuntimeWatchSummary> {
        lock(&self.last).clone()
    }

    /// Prometheus text: the lateness histogram since start, the runtime's
    /// gauges now, the busy time per worker and the last window's busy share.
    pub fn prometheus_text(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# HELP aarnn_tokio_wake_lateness_seconds How late the runtime woke a timer task; a late wake-up means every async worker was busy."
        );
        let _ = writeln!(out, "# TYPE aarnn_tokio_wake_lateness_seconds histogram");
        let mut cumulative = 0u64;
        for (index, count) in self.buckets.iter().enumerate() {
            cumulative += count.load(Ordering::Relaxed);
            let le = BUCKET_BOUNDS_MS
                .get(index)
                .map_or_else(|| "+Inf".to_owned(), |ms| format!("{}", *ms as f64 / 1e3));
            let _ = writeln!(
                out,
                "aarnn_tokio_wake_lateness_seconds_bucket{{le=\"{le}\"}} {cumulative}"
            );
        }
        let _ = writeln!(
            out,
            "aarnn_tokio_wake_lateness_seconds_sum {}",
            self.lateness_sum_us.load(Ordering::Relaxed) as f64 / 1e6
        );
        let _ = writeln!(out, "aarnn_tokio_wake_lateness_seconds_count {cumulative}");

        let metrics = self.runtime.metrics();
        for (name, help, value) in [
            (
                "aarnn_tokio_workers",
                "Async runtime worker threads.",
                metrics.num_workers(),
            ),
            (
                "aarnn_tokio_alive_tasks",
                "Tasks alive on the async runtime.",
                metrics.num_alive_tasks(),
            ),
            (
                "aarnn_tokio_global_queue_depth",
                "Tasks waiting in the async runtime's global queue.",
                metrics.global_queue_depth(),
            ),
            (
                "aarnn_sim_step_threads",
                "Network step loops running on threads of their own, off the async runtime.",
                crate::sim_executor::live_step_threads(),
            ),
        ] {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} gauge");
            let _ = writeln!(out, "{name} {value}");
        }
        for (name, help, value) in [
            (
                "aarnn_sim_step_thread_spawn_failures_total",
                "Attempts to start a network step thread that the operating system refused.",
                crate::sim_executor::step_thread_spawn_failures(),
            ),
            (
                "aarnn_sim_networks_without_step_thread_total",
                "Networks failed because no step thread could be started after every retry.",
                crate::sim_executor::networks_without_step_thread(),
            ),
        ] {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} counter");
            let _ = writeln!(out, "{name} {value}");
        }
        let busy = worker_busy(&self.runtime);
        if !busy.is_empty() {
            let _ = writeln!(
                out,
                "# HELP aarnn_tokio_worker_busy_seconds_total Time each async runtime worker spent running tasks."
            );
            let _ = writeln!(out, "# TYPE aarnn_tokio_worker_busy_seconds_total counter");
            for (worker, busy) in busy.iter().enumerate() {
                let _ = writeln!(
                    out,
                    "aarnn_tokio_worker_busy_seconds_total{{worker=\"{worker}\"}} {}",
                    busy.as_secs_f64()
                );
            }
        }
        if let Some(last) = self.last() {
            let _ = writeln!(
                out,
                "# HELP aarnn_tokio_worker_busy_ratio Share of the last watch window the async workers spent busy."
            );
            let _ = writeln!(out, "# TYPE aarnn_tokio_worker_busy_ratio gauge");
            let _ = writeln!(
                out,
                "aarnn_tokio_worker_busy_ratio{{stat=\"mean\"}} {}",
                last.busy_mean
            );
            let _ = writeln!(
                out,
                "aarnn_tokio_worker_busy_ratio{{stat=\"max\"}} {}",
                last.busy_max
            );
        }
        out
    }
}

/// Total busy time of each worker so far (empty where the runtime keeps no
/// 64-bit counters).
fn worker_busy(runtime: &tokio::runtime::Handle) -> Vec<Duration> {
    #[cfg(target_has_atomic = "64")]
    {
        let metrics = runtime.metrics();
        (0..metrics.num_workers())
            .map(|worker| metrics.worker_total_busy_duration(worker))
            .collect()
    }
    #[cfg(not(target_has_atomic = "64"))]
    {
        let _ = runtime;
        Vec::new()
    }
}

/// Mean and largest busy share of the workers between two readings.
fn busy_shares(before: &[Duration], now: &[Duration], elapsed: Duration) -> (f32, f32) {
    let wall = elapsed.as_secs_f64();
    if wall <= 0.0 || now.is_empty() || before.len() != now.len() {
        return (0.0, 0.0);
    }
    let shares = before
        .iter()
        .zip(now)
        .map(|(before, now)| (now.saturating_sub(*before).as_secs_f64() / wall).clamp(0.0, 1.0))
        .collect::<Vec<_>>();
    let mean = shares.iter().sum::<f64>() / shares.len() as f64;
    let max = shares.iter().copied().fold(0.0, f64::max);
    (mean as f32, max as f32)
}

/// Nearest-rank percentile; 0 for no samples.
fn percentile(values: &mut [f32], quantile: f64) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_unstable_by(f32::total_cmp);
    let rank = ((quantile * values.len() as f64).ceil() as usize).clamp(1, values.len());
    values[rank - 1]
}

/// The log line of one window.
pub fn log_line(node_id: &str, summary: &RuntimeWatchSummary) -> String {
    format!(
        "[tokio-watch] node={} window_s={:.1} workers={} busy_mean={:.2} busy_max={:.2} \
         wake_late_p50_ms={:.1} wake_late_p99_ms={:.1} wake_late_max_ms={:.1} ticks={} \
         alive_tasks={} global_queue={} step_threads={}",
        node_id,
        summary.window_secs,
        summary.workers,
        summary.busy_mean,
        summary.busy_max,
        summary.lateness_p50_ms,
        summary.lateness_p99_ms,
        summary.lateness_max_ms,
        summary.ticks,
        summary.alive_tasks,
        summary.global_queue_depth,
        summary.step_threads
    )
}

/// `NM_TOKIO_WATCH_TICK_MS` (default 50, 1-10000).
fn tick_from_env() -> Duration {
    Duration::from_millis(
        std::env::var("NM_TOKIO_WATCH_TICK_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(50, |ms| ms.clamp(1, 10_000)),
    )
}

fn logging_enabled() -> bool {
    !std::env::var("NM_TOKIO_WATCH_LOG").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

static GLOBAL: OnceLock<Arc<RuntimeWatch>> = OnceLock::new();

/// The process's watch, once [`ensure_started`] has run.
pub fn global() -> Option<&'static Arc<RuntimeWatch>> {
    GLOBAL.get()
}

/// Starts the process's watch on the current runtime (once) and rolls and
/// logs it every step-watch window until `shutdown`.
pub fn ensure_started(node_id: &str, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let mut started = false;
    let watch = GLOBAL.get_or_init(|| {
        started = true;
        RuntimeWatch::start(&runtime, tick_from_env())
    });
    if !started {
        return;
    }
    let watch = Arc::clone(watch);
    let node_id = node_id.to_owned();
    let every = crate::step_watch::window();
    let log = logging_enabled();
    runtime.spawn(async move {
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
                    let summary = watch.roll();
                    if log {
                        crate::nm_log!("{}", log_line(&node_id, &summary));
                    }
                }
            }
        }
    });
}

/// Prometheus text of the process's watch (empty before it starts).
pub fn prometheus_text() -> String {
    global()
        .map(|watch| watch.prometheus_text())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn busy_shares_are_per_worker_fractions_of_the_window() {
        let before = [Duration::from_millis(100), Duration::from_millis(0)];
        let now = [Duration::from_millis(600), Duration::from_millis(1_000)];
        let (mean, max) = busy_shares(&before, &now, Duration::from_secs(1));
        assert!((mean - 0.75).abs() < 1e-6);
        assert!((max - 1.0).abs() < 1e-6);
        assert_eq!(busy_shares(&[], &[], Duration::from_secs(1)), (0.0, 0.0));
    }

    #[test]
    fn lateness_lands_in_its_bucket_and_window() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let watch = RuntimeWatch::start(runtime.handle(), Duration::from_secs(3600));
        watch.record(Duration::from_millis(3));
        watch.record(Duration::from_millis(300));
        let summary = watch.roll();
        assert_eq!(summary.ticks, 2);
        assert_eq!(summary.lateness_max_ms, 300.0);
        assert_eq!(summary.lateness_p50_ms, 3.0);
        assert_eq!(summary.workers, 1);
        let text = watch.prometheus_text();
        assert!(text.contains("aarnn_tokio_wake_lateness_seconds_bucket{le=\"0.005\"} 1"));
        assert!(text.contains("aarnn_tokio_wake_lateness_seconds_bucket{le=\"0.5\"} 2"));
        assert!(text.contains("aarnn_tokio_wake_lateness_seconds_count 2"));
        assert!(text.contains("aarnn_tokio_workers 1"));
        assert!(text.contains("aarnn_tokio_worker_busy_ratio{stat=\"mean\"}"));
        // The next window starts empty.
        assert_eq!(watch.roll().ticks, 0);
    }

    /// The probe sees a starved runtime: with its only worker held by a
    /// blocking task, wake-ups come late and the worker reads as busy.
    #[test]
    fn a_blocked_worker_shows_as_late_wakeups_and_busy_time() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("runtime");
        let watch = RuntimeWatch::start(runtime.handle(), Duration::from_millis(5));
        std::thread::sleep(Duration::from_millis(60));
        watch.roll();
        runtime.spawn(async {
            // A step on the worker.
            std::thread::sleep(Duration::from_millis(300));
        });
        std::thread::sleep(Duration::from_millis(450));
        let summary = watch.roll();
        assert!(
            summary.lateness_max_ms >= 150.0,
            "late by {} ms",
            summary.lateness_max_ms
        );
        #[cfg(target_has_atomic = "64")]
        assert!(summary.busy_max >= 0.4, "busy {}", summary.busy_max);
    }
}
