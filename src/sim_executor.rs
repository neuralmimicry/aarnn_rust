//! Where a network's step loop runs (audit F01).
//!
//! A network step is CPU-bound and takes as long as the network needs: a few
//! milliseconds for a small network, seconds for a growth or morphology burst
//! on a large one. Run on an async runtime worker, it holds that worker for
//! the whole step (a per-network Rayon pool's `install` blocks it too). Nodes
//! run with as many runtime workers as cores, so once a node steps as many
//! networks as it has cores, its heartbeats, gRPC handlers and spike receive
//! wait behind steps: the orchestrator stops hearing from it, evicts it, and
//! its networks move to another node, which then starves in turn.
//!
//! With the default executor (`NM_SIM_EXECUTOR=threads`) each network's step
//! loop runs on an OS thread of its own (`nm-step-<id>`). The thread drives
//! the loop's async parts (lock waits, sleeps, queue sends, spawned helper
//! tasks) through the runtime's [`Handle`], so the runtime's workers never
//! run a step and stay free for the control plane however many networks a
//! node steps and however long their steps take.
//!
//! The loop itself is unchanged: the same future, the same per-network order
//! of steps, the same code inside a step, and each step still runs from start
//! to end on one thread (the runner seeds its thread-local generator from its
//! own state at the start of a step and reads it back at the end, so which
//! thread that is never changes a result).
//!
//! `NM_SIM_EXECUTOR=tokio` puts the loops back on the runtime's workers, as
//! before; it exists only as a rollback switch.

use std::future::Future;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// Where network step loops run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimExecutor {
    /// One OS thread per network (default).
    Threads,
    /// On the async runtime's workers (the previous placement; rollback).
    Tokio,
}

impl SimExecutor {
    /// `NM_SIM_EXECUTOR`: `threads` (default) or `tokio`. Anything else
    /// keeps the default and says so once.
    pub fn from_env() -> Self {
        let value = std::env::var("NM_SIM_EXECUTOR").unwrap_or_default();
        match Self::parse(&value) {
            Some(executor) => executor,
            None => {
                crate::nm_err!(
                    "[warn] NM_SIM_EXECUTOR={:?} is not 'threads' or 'tokio'; network steps run on threads of their own",
                    value
                );
                Self::Threads
            }
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "threads" | "thread" | "dedicated" => Some(Self::Threads),
            "tokio" | "runtime" | "async" => Some(Self::Tokio),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Threads => "threads",
            Self::Tokio => "tokio",
        }
    }
}

static STEP_THREADS: AtomicUsize = AtomicUsize::new(0);
static STEP_THREAD_SPAWN_FAILURES: AtomicU64 = AtomicU64::new(0);
static NETWORKS_WITHOUT_STEP_THREAD: AtomicU64 = AtomicU64::new(0);

/// Step loop threads alive in this process.
pub fn live_step_threads() -> usize {
    STEP_THREADS.load(Ordering::Relaxed)
}

/// Attempts to start a step thread that the operating system refused.
pub fn step_thread_spawn_failures() -> u64 {
    STEP_THREAD_SPAWN_FAILURES.load(Ordering::Relaxed)
}

/// Networks that never got a step thread after every retry (each failed as
/// a panicked worker).
pub fn networks_without_step_thread() -> u64 {
    NETWORKS_WITHOUT_STEP_THREAD.load(Ordering::Relaxed)
}

/// Attempts to start a network's step thread before the network fails.
const STEP_THREAD_SPAWN_ATTEMPTS: u32 = 6;
/// Wait after the first refused attempt; it doubles up to
/// [`STEP_THREAD_SPAWN_BACKOFF_MAX`] (about 1.5 s over all attempts).
const STEP_THREAD_SPAWN_BACKOFF: Duration = Duration::from_millis(50);
const STEP_THREAD_SPAWN_BACKOFF_MAX: Duration = Duration::from_millis(800);

/// Counts a step thread for as long as it runs, however it ends.
struct LiveStepThread;

impl LiveStepThread {
    fn enter() -> Self {
        STEP_THREADS.fetch_add(1, Ordering::Relaxed);
        Self
    }
}

impl Drop for LiveStepThread {
    fn drop(&mut self) {
        STEP_THREADS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// `NM_STEP_THREAD_STACK_MB` (default 8, 2-256): stack of a step thread.
/// A step used to run on a runtime worker (2 MiB stack); the default leaves
/// room to spare, and only the pages a step touches are ever committed.
/// Morphology evolution threads get it too: a pass used to run on a step
/// thread.
pub(crate) fn step_thread_stack_bytes() -> usize {
    std::env::var("NM_STEP_THREAD_STACK_MB")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .map_or(8, |mb| mb.clamp(2, 256))
        * 1024
        * 1024
}

/// Linux keeps 15 bytes of a thread name.
fn step_thread_name(network_id: &str) -> String {
    let short: String = network_id
        .chars()
        .filter(|c| c.is_ascii_graphic())
        .take(7)
        .collect();
    format!("nm-step-{short}")
}

/// Runs `step_loop` (a network's whole step loop) on `executor`. Must be
/// called from inside a multi-threaded tokio runtime. The returned handle
/// behaves as a `tokio::spawn` handle would:
/// - it finishes when the loop returns;
/// - a panic in the loop comes back as a panicked `JoinError` with the
///   loop's own payload;
/// - `abort()` (and runtime shutdown) cancels the loop at its next await
///   point, as it would a task: a step in progress runs to its end first,
///   since a step's compute does not yield. Unlike a task's, the handle
///   then resolves at once: a step the thread is computing at that moment
///   still finishes after it (whole, under the network's lock). The node
///   never aborts a worker; the supervisor stops one through its shutdown
///   watch or by retiring its network, and awaits the loop's own return.
///
/// If the operating system refuses the thread (`EAGAIN`: a thread or memory
/// limit), starting it is retried with a backoff for about 1.5 s. After
/// that the network fails as a panicked worker, which the supervisor
/// reports and unloads so that the orchestrator places it again; the
/// refusals are counted ([`step_thread_spawn_failures`],
/// [`networks_without_step_thread`]). The loop is never moved onto the
/// runtime's blocking pool: under the same limit that pool cannot grow
/// either, and a step loop would hold one of its threads for good, which
/// DNS lookups, file I/O and snapshot exports need.
pub fn spawn_network_loop<F>(
    executor: SimExecutor,
    network_id: &str,
    step_loop: F,
) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    match executor {
        SimExecutor::Tokio => tokio::spawn(step_loop),
        SimExecutor::Threads => spawn_on_own_thread(network_id, step_loop),
    }
}

type PendingLoop<F> =
    Arc<Mutex<Option<(F, tokio::sync::oneshot::Sender<std::thread::Result<()>>)>>>;

fn spawn_on_own_thread<F>(network_id: &str, step_loop: F) -> tokio::task::JoinHandle<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let runtime = tokio::runtime::Handle::current();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<std::thread::Result<()>>();
    // Dropped with the returned task (abort, runtime shutdown): the loop
    // then ends at its next await point.
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let cancellable = async move {
        tokio::select! {
            biased;
            _ = cancel_rx => {}
            () = step_loop => {}
        }
    };
    // Kept reachable from here so that a refused thread does not lose the
    // loop: the closure handed to the refused spawn is dropped.
    let pending: PendingLoop<_> = Arc::new(Mutex::new(Some((cancellable, done_tx))));
    let name = step_thread_name(network_id);
    let network_id = network_id.to_owned();
    let first = start_step_thread(&runtime, &name, &network_id, &pending);
    runtime.spawn(async move {
        let _cancel_on_drop = cancel_tx;
        let mut started = first;
        let mut attempt = 1;
        let mut backoff = STEP_THREAD_SPAWN_BACKOFF;
        while let Err(error) = started {
            STEP_THREAD_SPAWN_FAILURES.fetch_add(1, Ordering::Relaxed);
            if attempt >= STEP_THREAD_SPAWN_ATTEMPTS {
                drop(
                    pending
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take(),
                );
                NETWORKS_WITHOUT_STEP_THREAD.fetch_add(1, Ordering::Relaxed);
                crate::nm_err!(
                    "[error] Network {} cannot step: the operating system refused its step thread {} times ({}); it fails as a panicked worker so that it is placed again",
                    network_id,
                    attempt,
                    error
                );
                panic!(
                    "network {network_id}: no step thread after {attempt} attempts: {error}"
                );
            }
            crate::nm_err!(
                "[warn] Network {}: the operating system refused its step thread ({}); retrying in {} ms",
                network_id,
                error,
                backoff.as_millis()
            );
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(STEP_THREAD_SPAWN_BACKOFF_MAX);
            attempt += 1;
            started = start_step_thread(
                &tokio::runtime::Handle::current(),
                &name,
                &network_id,
                &pending,
            );
        }
        match done_rx.await {
            Ok(Ok(())) => {}
            // The same payload a tokio task's panic carries.
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            // The thread ended without reporting; only a process abort does
            // that, and nothing is left to report to.
            Err(_) => {}
        }
    })
}

/// Starts the thread that takes the loop out of `pending` and drives it.
fn start_step_thread<F>(
    runtime: &tokio::runtime::Handle,
    name: &str,
    network_id: &str,
    pending: &PendingLoop<F>,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    if refused_by_test_hook(network_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "Resource temporarily unavailable (test)",
        ));
    }
    let thread_pending = Arc::clone(pending);
    let thread_runtime = runtime.clone();
    std::thread::Builder::new()
        .name(name.to_owned())
        .stack_size(step_thread_stack_bytes())
        .spawn(move || {
            let taken = thread_pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some((step_loop, done_tx)) = taken {
                run_to_completion(&thread_runtime, step_loop, done_tx);
            }
        })
        .map(|_| ())
}

#[cfg(test)]
fn refused_by_test_hook(network_id: &str) -> bool {
    test_hooks::refuse_spawn(network_id)
}

#[cfg(not(test))]
fn refused_by_test_hook(_network_id: &str) -> bool {
    false
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use std::collections::HashMap;
    use std::sync::Mutex;

    static REFUSED: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);

    /// The next `times` attempts to start `network_id`'s step thread are
    /// refused as the operating system would refuse them.
    pub(crate) fn refuse_step_threads(network_id: &str, times: u32) {
        REFUSED
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .insert(network_id.to_owned(), times);
    }

    pub(super) fn refuse_spawn(network_id: &str) -> bool {
        let mut refused = REFUSED.lock().unwrap();
        match refused.as_mut().and_then(|map| map.get_mut(network_id)) {
            Some(left) if *left > 0 => {
                *left -= 1;
                true
            }
            _ => false,
        }
    }
}

/// Drives `step_loop` on the calling (non-runtime) thread and reports how it
/// ended.
fn run_to_completion<F>(
    runtime: &tokio::runtime::Handle,
    step_loop: F,
    done_tx: tokio::sync::oneshot::Sender<std::thread::Result<()>>,
) where
    F: Future<Output = ()>,
{
    let _live = LiveStepThread::enter();
    // A no-op unless NM_CORE_AFFINITY_ROTATE pins threads, in which case
    // this thread takes the next core as a runtime worker would have.
    let _ = crate::affinity::apply_rotating_current_thread("nm-step");
    let outcome =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| runtime.block_on(step_loop)));
    let _ = done_tx.send(outcome);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executor_names_parse_and_default_to_threads() {
        assert_eq!(SimExecutor::parse(""), Some(SimExecutor::Threads));
        assert_eq!(SimExecutor::parse(" Threads "), Some(SimExecutor::Threads));
        assert_eq!(SimExecutor::parse("tokio"), Some(SimExecutor::Tokio));
        assert_eq!(SimExecutor::parse("fibers"), None);
    }

    #[test]
    fn step_thread_names_fit_the_kernel_limit() {
        assert_eq!(step_thread_name("shared-snn"), "nm-step-shared-");
        assert!(step_thread_name("ünïcode network id").len() <= 15);
    }

    /// The loop runs on its own named thread, not on a runtime worker, and
    /// its async parts (timers, locks) still work there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_threads_loop_runs_off_the_runtime_workers() {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = spawn_network_loop(SimExecutor::Threads, "probe-net", async move {
            let lock = tokio::sync::RwLock::new(0u32);
            *lock.write().await += 1;
            tokio::time::sleep(Duration::from_millis(5)).await;
            // Helper tasks spawned by the loop land on the runtime.
            let spawned = tokio::spawn(async { std::thread::current().name().map(str::to_owned) })
                .await
                .expect("helper task");
            let name = std::thread::current().name().map(str::to_owned);
            let _ = tx.send((name, spawned, *lock.read().await));
        });
        let (name, spawned, value) = rx.await.expect("loop reported");
        handle.await.expect("loop finished");
        assert_eq!(name.as_deref(), Some("nm-step-probe-n"));
        assert_ne!(spawned, name);
        assert_eq!(value, 1);
    }

    /// A panic in a thread loop comes back as a panicked join, with its
    /// message, as it would from a runtime task.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_panicking_threads_loop_reports_a_panicked_join() {
        let handle = spawn_network_loop(SimExecutor::Threads, "panics", async {
            panic!("step exploded");
        });
        let error = handle.await.expect_err("panicked");
        assert!(error.is_panic());
        let payload = error.into_panic();
        let message = payload
            .downcast_ref::<&'static str>()
            .map(|s| (*s).to_owned())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        assert_eq!(message, "step exploded");
    }

    /// A refused thread is retried; the loop then runs on its own thread.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_refused_step_thread_is_retried() {
        test_hooks::refuse_step_threads("retried", 2);
        let failures = step_thread_spawn_failures();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = spawn_network_loop(SimExecutor::Threads, "retried", async move {
            let _ = tx.send(std::thread::current().name().map(str::to_owned));
        });
        let name = rx.await.expect("the loop ran");
        handle.await.expect("loop finished");
        assert_eq!(name.as_deref(), Some("nm-step-retried"));
        assert!(step_thread_spawn_failures() >= failures + 2);
    }

    /// A network whose thread is refused on every attempt fails as a
    /// panicked worker, visibly, and its loop never runs anywhere (not on
    /// the blocking pool either).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_network_without_a_step_thread_fails_as_a_panicked_worker() {
        test_hooks::refuse_step_threads("refused", STEP_THREAD_SPAWN_ATTEMPTS);
        let given_up = networks_without_step_thread();
        let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let loop_ran = Arc::clone(&ran);
        let started = std::time::Instant::now();
        let handle = spawn_network_loop(SimExecutor::Threads, "refused", async move {
            loop_ran.store(true, Ordering::Relaxed);
        });
        let error = tokio::time::timeout(Duration::from_secs(10), handle)
            .await
            .expect("the network fails within the retry budget")
            .expect_err("a panicked join");
        assert!(error.is_panic());
        let payload = error.into_panic();
        let message = payload
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(message.contains("no step thread"), "{message}");
        assert!(!ran.load(Ordering::Relaxed));
        assert!(networks_without_step_thread() > given_up);
        assert!(started.elapsed() >= Duration::from_millis(1000));
    }

    /// Aborting the handle ends the loop on its thread, as aborting a task
    /// would, at the loop's next await point.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aborting_the_handle_ends_the_loop_on_its_thread() {
        struct Ended(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let guard = Ended(Arc::clone(&ended));
        let handle = spawn_network_loop(SimExecutor::Threads, "aborted", async move {
            let _guard = guard;
            let _ = started_tx.send(());
            loop {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        });
        started_rx.await.expect("the loop started");
        handle.abort();
        assert!(handle.await.expect_err("aborted").is_cancelled());
        for _ in 0..200 {
            if ended.load(Ordering::Relaxed) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("the loop kept running on its thread after abort");
    }

    /// While thread loops block, a runtime task still runs, timers included.
    ///
    /// Each loop holds its thread in one blocking step that only a runtime
    /// task can end, so the task must run while every loop blocks. Run on
    /// the runtime's two workers instead, four such loops would hold both
    /// and the task could not run until the loops gave up. No wall-clock
    /// bound: a loaded machine delays the task but cannot fail the test.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_thread_loops_leave_the_runtime_responsive() {
        const LOOPS: usize = 4;
        let (blocking_tx, mut blocking_rx) = tokio::sync::mpsc::unbounded_channel();
        let released = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut releases = Vec::new();
        let mut loops = Vec::new();
        for index in 0..LOOPS {
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            releases.push(release_tx);
            let blocking_tx = blocking_tx.clone();
            let released = Arc::clone(&released);
            loops.push(spawn_network_loop(
                SimExecutor::Threads,
                &format!("busy-{index}"),
                async move {
                    let _ = blocking_tx.send(());
                    // A long blocking step: it holds the thread until the
                    // runtime task ends it (or gives up, so a regression
                    // fails instead of hanging).
                    if release_rx.recv_timeout(Duration::from_secs(30)).is_ok() {
                        released.fetch_add(1, Ordering::Relaxed);
                    }
                },
            ));
        }
        drop(blocking_tx);
        for _ in 0..LOOPS {
            blocking_rx.recv().await.expect("a loop started");
        }
        assert!(live_step_threads() >= LOOPS);
        let probe = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            for release in releases {
                let _ = release.send(());
            }
        });
        probe.await.expect("probe");
        for handle in loops {
            handle.await.expect("loop");
        }
        assert_eq!(
            released.load(Ordering::Relaxed),
            LOOPS,
            "a runtime task could not run while the step loops blocked their threads"
        );
    }
}
