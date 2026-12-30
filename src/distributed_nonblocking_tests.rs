//! Non-blocking acceptance tests of a node's simulation and control plane
//! (audit F01). They drive the real step loop (`run_simulation_on`), real
//! gRPC servers on loopback and the real load path, on a runtime with only
//! two async workers and more stepping networks than workers.
//!
//! Run with `--nocapture` to see the measured latencies; the ignored
//! `legacy_*` test measures the old placement (steps on the runtime's
//! workers) for comparison.

use super::*;
use crate::sim_executor::SimExecutor;
use proto::distributed_neuromorphic_client::DistributedNeuromorphicClient;
use proto::distributed_neuromorphic_server::DistributedNeuromorphicServer;
use std::time::{Duration, Instant};

type Client = DistributedNeuromorphicClient<tonic::transport::Channel>;

async fn serve(
    node: DistributedNode,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    use tokio_stream::wrappers::TcpListenerStream;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind node");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(DistributedNeuromorphicServer::new(node))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                let _ = stop_rx.await;
            })
            .await
            .expect("serve node");
    });
    (address, stop_tx, server)
}

async fn connect(address: &str) -> Client {
    DistributedNeuromorphicClient::connect(address.to_owned())
        .await
        .expect("connect")
}

fn small_network(id: &str, playing: bool) -> ManagedNetwork {
    let config = NetworkConfig {
        num_sensory_neurons: 4,
        num_hidden_layers: 2,
        num_hidden_per_layer_initial: 8,
        num_output_neurons: 2,
        ..NetworkConfig::default()
    };
    let runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        config.clone(),
        NeuronModel::Lif,
        Learning::Stdp,
    );
    let mut network = ManagedNetwork::new(
        id.to_owned(),
        runner,
        config,
        NeuronModel::Lif,
        Learning::Stdp,
        LIFParams::default(),
        STDPParams::default(),
    );
    network.playing = playing;
    network
}

/// Steps taken so far by each network (waits for a step in progress).
async fn steps_of(node: &DistributedNode, ids: &[String]) -> Vec<u64> {
    let networks = {
        let state = node.state.read().await;
        ids.iter()
            .map(|id| state.networks.get(id).cloned().expect("hosted"))
            .collect::<Vec<_>>()
    };
    let mut steps = Vec::with_capacity(networks.len());
    for network in networks {
        steps.push(network.read().await.runner.t as u64);
    }
    steps
}

/// Nearest-rank percentile.
fn percentile(samples: &[Duration], quantile: f64) -> Duration {
    if samples.is_empty() {
        return Duration::ZERO;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let rank = ((quantile * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

#[derive(Debug, Default)]
struct ControlPlane {
    window: Duration,
    /// How late the heartbeat loop's 100 ms timer fired.
    heartbeat_late: Vec<Duration>,
    /// Worker resource snapshot taken for each heartbeat.
    heartbeat_resources: Vec<Duration>,
    /// Heartbeat RPC round trip to the orchestrator.
    heartbeat_rpc: Vec<Duration>,
    /// `GetSystemStatus` round trip to the worker.
    status_rpc: Vec<Duration>,
    /// A spike batch sent on `StreamSpikes` until it is staged in the
    /// target network's mailbox.
    spike_receive: Vec<Duration>,
    /// `GetNetworkSnapshot` round trip of a network nothing else holds.
    snapshot_rpc: Vec<Duration>,
    /// Steps each slowed network took in the window.
    steps: Vec<u64>,
}

impl ControlPlane {
    fn report(&self, label: &str) -> String {
        let row = |name: &str, samples: &[Duration]| {
            format!(
                "  {name:<22} n={:<4} p50={:>8.1} ms p99={:>8.1} ms max={:>8.1} ms\n",
                samples.len(),
                ms(percentile(samples, 0.50)),
                ms(percentile(samples, 0.99)),
                ms(percentile(samples, 1.0)),
            )
        };
        let mut out = format!(
            "[nonblocking] {label}: window {:.1} s, steps per slowed network {:?}\n",
            self.window.as_secs_f64(),
            self.steps
        );
        out.push_str(&row("heartbeat lateness", &self.heartbeat_late));
        out.push_str(&row("heartbeat resources", &self.heartbeat_resources));
        out.push_str(&row("heartbeat rpc", &self.heartbeat_rpc));
        out.push_str(&row("status rpc", &self.status_rpc));
        out.push_str(&row("spike receive", &self.spike_receive));
        out.push_str(&row("snapshot rpc", &self.snapshot_rpc));
        out
    }
}

/// Runs `slowed` networks whose every step holds its thread for `hold` (as
/// a long CPU-bound step does) on a worker node, and measures for `window`
/// what the node's control plane does meanwhile: the heartbeat loop (timer,
/// resource snapshot, RPC to a real orchestrator), a status RPC, spike
/// receive on `StreamSpikes`, and a snapshot RPC.
async fn measure_control_plane(
    executor: SimExecutor,
    tag: &str,
    slowed: usize,
    hold: Duration,
    window: Duration,
) -> ControlPlane {
    let worker_id = format!("{tag}-worker");
    let worker = DistributedNode::new(worker_id.clone(), false);
    let slow_ids = (0..slowed)
        .map(|index| format!("{tag}-slow-{index}"))
        .collect::<Vec<_>>();
    let probe_id = format!("{tag}-probe");
    {
        let mut state = worker.state.write().await;
        for id in &slow_ids {
            test_hooks::set_step_hold(id, Some(hold));
            state.insert_managed_network(id.clone(), small_network(id, true));
        }
        // Stopped: a batch sent to it stays staged in its mailbox, where the
        // spike probe sees it arrive.
        state.insert_managed_network(probe_id.clone(), small_network(&probe_id, false));
    }
    let probe_mailbox = worker
        .state
        .read()
        .await
        .sensory_ingress_mailboxes
        .get(&probe_id)
        .cloned()
        .expect("probe mailbox");
    let (worker_address, worker_stop, worker_server) = serve(worker.clone()).await;
    let orchestrator = DistributedNode::new(format!("{tag}-orchestrator"), true);
    let (orchestrator_address, orchestrator_stop, orchestrator_server) =
        serve(orchestrator.clone()).await;

    // Every connection is made before any network steps.
    let mut heartbeat_client = connect(&orchestrator_address).await;
    heartbeat_client
        .join(JoinRequest {
            node_id: worker_id.clone(),
            address: worker_address.clone(),
            resources: Some(worker.get_resources().await),
            ..Default::default()
        })
        .await
        .expect("join");
    let mut status_client = connect(&worker_address).await;
    let mut snapshot_client = connect(&worker_address).await;
    let mut spike_client = connect(&worker_address).await;
    let (spike_tx, spike_rx) = mpsc::channel::<SpikeBatch>(16);
    let spike_responses = spike_client
        .stream_spikes(tokio_stream::wrappers::ReceiverStream::new(spike_rx))
        .await
        .expect("spike stream");

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let supervisor = {
        let worker = worker.clone();
        tokio::spawn(async move { worker.run_simulation_on(shutdown_rx, executor).await })
    };
    // Every loop is inside its first long steps.
    tokio::time::sleep(hold * 2 + Duration::from_millis(100)).await;
    let steps_before = steps_of(&worker, &slow_ids).await;
    let started = Instant::now();
    let deadline = started + window;

    // The probes are runtime tasks, as the node's heartbeat loop, its gRPC
    // handlers and its spike receive are.
    let heartbeat = {
        let worker = worker.clone();
        let worker_id = worker_id.clone();
        tokio::spawn(async move {
            let period = Duration::from_millis(100);
            let (mut late, mut resources_taken, mut rpc) = (Vec::new(), Vec::new(), Vec::new());
            while Instant::now() < deadline {
                let asked = Instant::now();
                tokio::time::sleep(period).await;
                late.push(asked.elapsed().saturating_sub(period));
                let taken = Instant::now();
                let resources = worker.get_resources().await;
                let network_resources = worker.get_network_resources().await;
                resources_taken.push(taken.elapsed());
                let sent = Instant::now();
                heartbeat_client
                    .heartbeat(HeartbeatRequest {
                        node_id: worker_id.clone(),
                        resources: Some(resources),
                        network_resources,
                        ..Default::default()
                    })
                    .await
                    .expect("heartbeat answered");
                rpc.push(sent.elapsed());
            }
            (late, resources_taken, rpc)
        })
    };
    let status = tokio::spawn(async move {
        let mut taken = Vec::new();
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let sent = Instant::now();
            status_client
                .get_system_status(StatusRequest {})
                .await
                .expect("status answered");
            taken.push(sent.elapsed());
        }
        taken
    });
    let spikes = {
        let probe_id = probe_id.clone();
        tokio::spawn(async move {
            let _responses = spike_responses;
            let mut taken = Vec::new();
            let mut step = 0i64;
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(50)).await;
                step += 1;
                let sent = Instant::now();
                spike_tx
                    .send(SpikeBatch {
                        network_id: probe_id.clone(),
                        layer_index: 0,
                        step_index: step,
                        spike_indices: vec![1, 3],
                        ..Default::default()
                    })
                    .await
                    .expect("send spike batch");
                loop {
                    let staged = lock_external_sensory_ingress(&probe_mailbox)
                        .remote_layers
                        .batches
                        .get(&(false, 0))
                        .map(|(_, batch)| batch.step_index);
                    if staged == Some(step) {
                        break;
                    }
                    assert!(
                        sent.elapsed() < Duration::from_secs(30),
                        "spike batch {step} never arrived"
                    );
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                taken.push(sent.elapsed());
            }
            taken
        })
    };
    let snapshots = {
        let probe_id = probe_id.clone();
        tokio::spawn(async move {
            let mut taken = Vec::new();
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let sent = Instant::now();
                snapshot_client
                    .get_network_snapshot(NetworkSnapshotRequest {
                        network_id: probe_id.clone(),
                        compact_json: true,
                        ..Default::default()
                    })
                    .await
                    .expect("snapshot answered");
                taken.push(sent.elapsed());
            }
            taken
        })
    };

    let (heartbeat_late, heartbeat_resources, heartbeat_rpc) =
        heartbeat.await.expect("heartbeat probe");
    let status_rpc = status.await.expect("status probe");
    let spike_receive = spikes.await.expect("spike probe");
    let snapshot_rpc = snapshots.await.expect("snapshot probe");
    let steps_after = steps_of(&worker, &slow_ids).await;
    let measured = started.elapsed();

    let _ = shutdown_tx.send(true);
    supervisor.await.expect("supervisor");
    for id in &slow_ids {
        test_hooks::set_step_hold(id, None);
    }
    let _ = worker_stop.send(());
    let _ = orchestrator_stop.send(());
    let _ = worker_server.await;
    let _ = orchestrator_server.await;

    ControlPlane {
        window: measured,
        heartbeat_late,
        heartbeat_resources,
        heartbeat_rpc,
        status_rpc,
        spike_receive,
        snapshot_rpc,
        steps: steps_after
            .iter()
            .zip(&steps_before)
            .map(|(after, before)| after - before)
            .collect(),
    }
}

/// F01: four networks whose every step holds its thread for 250 ms on a
/// node with two async workers. The heartbeat loop, gRPC handlers and spike
/// receive keep answering within bounds, and every network keeps stepping.
///
/// Up to three attempts, like the other timing comparisons here: with only
/// a few dozen samples per series, p99 is close to the single slowest
/// sample, so one scheduler stall on a loaded CI runner (the whole lib
/// suite runs beside it) can cross a bound. A real regression (a step that
/// holds a runtime worker) puts every series near the 250 ms hold on every
/// attempt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_steps_never_starve_heartbeats_rpcs_or_spike_receive() {
    passes_within(3, slow_steps_control_plane).await;
}

async fn slow_steps_control_plane(attempt: usize) -> anyhow::Result<()> {
    let hold = Duration::from_millis(250);
    let window = Duration::from_secs(3);
    let tag = format!("nb-threads-{attempt}");
    let measured = measure_control_plane(SimExecutor::Threads, &tag, 4, hold, window).await;
    eprintln!("{}", measured.report("steps on threads of their own"));

    // Well under the 250 ms a step holds its thread (the waits it caused on
    // the runtime), with room for a loaded test machine.
    let bound = Duration::from_millis(100);
    for (name, samples, limit) in [
        ("heartbeat lateness", &measured.heartbeat_late, bound),
        ("heartbeat rpc", &measured.heartbeat_rpc, bound),
        ("status rpc", &measured.status_rpc, bound),
        ("spike receive", &measured.spike_receive, bound),
        (
            "snapshot rpc",
            &measured.snapshot_rpc,
            Duration::from_millis(400),
        ),
    ] {
        anyhow::ensure!(!samples.is_empty(), "no {name} samples");
        let p99 = percentile(samples, 0.99);
        anyhow::ensure!(
            p99 < limit,
            "{name} p99 {:.1} ms is over its {:.0} ms bound\n{}",
            ms(p99),
            ms(limit),
            measured.report("steps on threads of their own")
        );
    }
    // Each network steps back to back: about window / hold steps each.
    let expected = (window.as_secs_f64() / hold.as_secs_f64()) as u64;
    for steps in &measured.steps {
        anyhow::ensure!(
            *steps * 10 >= expected * 6,
            "a slowed network took {steps} steps, expected about {expected}"
        );
    }
    Ok(())
}

/// The same measurement with the steps on the runtime's workers (the
/// placement before this change): the control plane waits behind steps.
/// Ignored by default (it demonstrates the failure; it does not guard
/// anything); run it with `--ignored --nocapture` for the before figures.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "demonstrates the starvation the default executor removes"]
async fn legacy_runtime_steps_starve_the_control_plane() {
    let hold = Duration::from_millis(250);
    let window = Duration::from_secs(3);
    let legacy = measure_control_plane(SimExecutor::Tokio, "nb-legacy", 4, hold, window).await;
    eprintln!(
        "{}",
        legacy.report("steps on the runtime's workers (legacy)")
    );
    let threads = measure_control_plane(SimExecutor::Threads, "nb-compare", 4, hold, window).await;
    eprintln!("{}", threads.report("steps on threads of their own"));
    assert!(
        percentile(&legacy.heartbeat_late, 0.99) > Duration::from_millis(100),
        "the legacy placement no longer starves: the measurement lost its sensitivity"
    );
}

/// A network checkpoint large enough that decoding and importing it takes a
/// while (a few seconds in a debug build).
fn large_checkpoint_json() -> String {
    let cfg = NetworkConfig {
        num_sensory_neurons: 64,
        num_hidden_layers: 4,
        num_hidden_per_layer_initial: 128,
        num_output_neurons: 32,
        ..NetworkConfig::default()
    };
    Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        cfg,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
    .export_network_json()
    .expect("large checkpoint")
}

/// Keeps the timing comparisons from running side by side: each one's load
/// would skew the other's phases.
static TIMING_COMPARISONS: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Runs a timing comparison (one phase measured after another) up to
/// `attempts` times, each from scratch, and passes on the first that meets
/// its bounds. A loaded test machine can slow one phase and not the other;
/// a real regression misses the bounds on every attempt.
async fn passes_within<F, Fut>(attempts: usize, mut attempt: F)
where
    F: FnMut(usize) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    let _alone = TIMING_COMPARISONS.lock().await;
    let mut misses = Vec::new();
    for index in 1..=attempts {
        match attempt(index).await {
            Ok(()) => return,
            Err(miss) => {
                eprintln!("[timing] attempt {index} of {attempts} missed its bounds: {miss}");
                misses.push(format!("attempt {index}: {miss}"));
            }
        }
    }
    panic!("every attempt missed its bounds:\n{}", misses.join("\n"));
}

/// What the stepping networks did while some work ran ([`watch_steps`]).
#[derive(Debug)]
struct StepWindow {
    elapsed: Duration,
    /// Steps per second of each network.
    rates: Vec<f64>,
    /// Steps per second of the reference network meanwhile.
    reference_rate: f64,
    /// The longest time each network's step count stood still (shown, not
    /// judged: a loaded machine stalls every thread at times).
    longest_stall: Vec<Duration>,
    /// The longest each network stood still, in steps the reference took
    /// meanwhile (judged).
    stall_steps: Vec<f64>,
}

impl StepWindow {
    /// Each network's pace as a share of the reference's.
    fn relative_rates(&self) -> Vec<f64> {
        self.rates
            .iter()
            .map(|rate| rate / self.reference_rate.max(f64::EPSILON))
            .collect()
    }

    fn report(&self, label: &str) -> String {
        format!(
            "{label} ({:.2} s): steps/s {:?} (reference {:.1}), longest stall (ms) {:?}, in reference steps {:?}",
            self.elapsed.as_secs_f64(),
            self.rates
                .iter()
                .map(|rate| (rate * 10.0).round() / 10.0)
                .collect::<Vec<_>>(),
            self.reference_rate,
            self.longest_stall
                .iter()
                .map(|stall| ms(*stall).round())
                .collect::<Vec<_>>(),
            self.stall_steps
                .iter()
                .map(|steps| (steps * 10.0).round() / 10.0)
                .collect::<Vec<_>>()
        )
    }
}

/// A network stepping on a node of its own, as the tested networks step,
/// on a runtime of its own: it shares only the machine (and the process)
/// with the node under test, so it shows what the machine alone lets a
/// network do. On the test's runtime it would also stand still when work
/// on that node blocks the runtime, and so hide that.
///
/// A task beside it records when each of its steps completes, so its steps
/// between any two instants are known without sampling its lock (which
/// its steps hold most of the time); another runs the heartbeat loop's
/// timer, to show how late the machine alone makes it.
struct ReferenceNetwork {
    id: String,
    /// `(when seen, steps by then)`, in time order.
    seen: Arc<std::sync::Mutex<Vec<(Instant, u64)>>>,
    /// `(when, how late)` of its timer.
    lateness: Arc<std::sync::Mutex<Vec<(Instant, Duration)>>>,
    thread: std::thread::JoinHandle<()>,
}

impl ReferenceNetwork {
    async fn start(attempt: usize, hold: Duration, shutdown: watch::Receiver<bool>) -> Self {
        let node = DistributedNode::new(format!("nb-import-reference-{attempt}"), false);
        let id = format!("nb-import-{attempt}-reference");
        test_hooks::set_step_hold(&id, Some(hold));
        let network = {
            let mut state = node.state.write().await;
            state.insert_managed_network(id.clone(), small_network(&id, true));
            state.networks.get(&id).cloned().expect("reference hosted")
        };
        let seen = Arc::new(std::sync::Mutex::new(vec![(Instant::now(), 0)]));
        let recorded = Arc::clone(&seen);
        let lateness = Arc::new(std::sync::Mutex::new(Vec::new()));
        let timed = Arc::clone(&lateness);
        let thread = std::thread::Builder::new()
            .name("nb-reference".to_owned())
            .spawn(move || {
                let mut timing = shutdown.clone();
                let time_heartbeats = async move {
                    let period = Duration::from_millis(100);
                    while !*timing.borrow() {
                        let asked = Instant::now();
                        tokio::select! {
                            _ = timing.changed() => break,
                            _ = tokio::time::sleep(period) => {}
                        }
                        let late = asked.elapsed().saturating_sub(period);
                        timed
                            .lock()
                            .expect("reference lateness")
                            .push((Instant::now(), late));
                    }
                };
                let mut watching = shutdown.clone();
                let record_steps = async move {
                    let mut last = 0;
                    while !*watching.borrow() {
                        // Waits for a step in progress, then lets the next
                        // one take the lock.
                        let steps = network.read().await.runner.t as u64;
                        if steps != last {
                            last = steps;
                            recorded
                                .lock()
                                .expect("reference steps")
                                .push((Instant::now(), steps));
                        }
                        tokio::select! {
                            _ = watching.changed() => {}
                            _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                        }
                    }
                };
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("reference runtime")
                    .block_on(async move {
                        tokio::join!(
                            node.run_simulation_on(shutdown, SimExecutor::Threads),
                            record_steps,
                            time_heartbeats
                        )
                    });
            })
            .expect("reference thread");
        Self {
            id,
            seen,
            lateness,
            thread,
        }
    }

    /// Its steps by `at`, as last seen then.
    fn steps_at(&self, at: Instant) -> u64 {
        let seen = self.seen.lock().expect("reference steps");
        let index = seen.partition_point(|(when, _)| *when <= at);
        index.checked_sub(1).map_or(0, |index| seen[index].1)
    }

    /// How late its timer fired at most, from `from` on.
    fn latest_since(&self, from: Instant) -> Duration {
        self.lateness
            .lock()
            .expect("reference lateness")
            .iter()
            .filter(|(at, _)| *at >= from)
            .map(|(_, late)| *late)
            .max()
            .unwrap_or_default()
    }

    /// Waits for its loop to end (after the shutdown it was started with).
    async fn stopped(self) {
        let thread = self.thread;
        tokio::task::spawn_blocking(move || thread.join())
            .await
            .expect("join task")
            .expect("reference loop");
        test_hooks::set_step_hold(&self.id, None);
    }
}

/// Awaits `work` while sampling the networks' step counts every 5 ms,
/// beside the steps of the reference network.
///
/// A network held up by the work (a lock it holds, a thread it occupies)
/// stands still while the reference keeps stepping; one that only shares
/// the CPU with it keeps stepping beside the reference, both more slowly;
/// and when the machine stalls the whole process (a loaded test runner),
/// the reference stands still as well. So a stall is counted in reference
/// steps: for each stretch between two observed steps of a network, the
/// steps the reference took beyond those the network's own steps in it
/// took at its pace. About one step's worth for a network stepping freely,
/// however busy the machine or late the sampler; the reference's steps
/// while it stood still for one held up.
///
/// A network whose lock is taken is skipped for that sample, so the
/// sampler never waits on it.
async fn watch_steps<T>(
    worker: &DistributedNode,
    ids: &[String],
    reference: &ReferenceNetwork,
    work: tokio::task::JoinHandle<T>,
) -> (T, StepWindow) {
    let networks = {
        let state = worker.state.read().await;
        ids.iter()
            .map(|id| state.networks.get(id).cloned().expect("hosted"))
            .collect::<Vec<_>>()
    };
    tokio::pin!(work);
    let started = Instant::now();
    let first = steps_of(worker, ids).await;
    let mut last = first.clone();
    let mut changed_at = vec![started; ids.len()];
    let mut longest_stall = vec![Duration::ZERO; ids.len()];
    // Per network, `(reference steps, own steps)` between two of its
    // observed steps.
    let mut stretches = vec![Vec::new(); ids.len()];
    let reference_steps = |from: Instant, to: Instant| {
        reference
            .steps_at(to)
            .saturating_sub(reference.steps_at(from))
    };
    let mut tick = tokio::time::interval(Duration::from_millis(5));
    let out = loop {
        tokio::select! {
            out = &mut work => break out.expect("watched work"),
            _ = tick.tick() => {
                let now = Instant::now();
                for (index, network) in networks.iter().enumerate() {
                    let Ok(network) = network.try_read() else {
                        continue;
                    };
                    let count = network.runner.t as u64;
                    if count != last[index] {
                        longest_stall[index] = longest_stall[index].max(now - changed_at[index]);
                        stretches[index].push((
                            reference_steps(changed_at[index], now),
                            count.saturating_sub(last[index]),
                        ));
                        changed_at[index] = now;
                        last[index] = count;
                    }
                }
            }
        }
    };
    let counts = steps_of(worker, ids).await;
    let now = Instant::now();
    let elapsed = now - started;
    let reference_total = reference_steps(started, now);
    let mut stall_steps = Vec::with_capacity(ids.len());
    for index in 0..ids.len() {
        longest_stall[index] = longest_stall[index].max(now - changed_at[index]);
        // A stretch in which a network took k steps (the sampler sees only
        // some of them: they hold its lock) spent k - 1 of them stepping,
        // at its pace in the window in reference steps, and stood still
        // for the rest. Still standing at the end: all of it.
        let own_total = counts[index].saturating_sub(first[index]).max(1);
        let pace = reference_total as f64 / own_total as f64;
        let standing = reference_steps(changed_at[index], now) as f64;
        stall_steps.push(
            stretches[index]
                .iter()
                .map(|&(theirs, own)| {
                    (theirs as f64 - own.saturating_sub(1) as f64 * pace).max(0.0)
                })
                .fold(standing, f64::max),
        );
    }
    let rates = counts
        .iter()
        .zip(&first)
        .map(|(after, before)| (after - before) as f64 / elapsed.as_secs_f64())
        .collect();
    let reference_rate = reference_total as f64 / elapsed.as_secs_f64();
    (
        out,
        StepWindow {
            elapsed,
            rates,
            reference_rate,
            longest_stall,
            stall_steps,
        },
    )
}

/// The work of a `LoadNetwork` of `payload`, done outside the node: decode,
/// build and import on the import pool, as the load does them.
fn import_off_the_node(payload: String) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        crate::node_loads::run_background(move || {
            let snapshot =
                crate::runner::decode_snapshot_with_profile_backfill(&payload).expect("decode");
            let mut runner = Runner::new(
                LIFParams::default(),
                STDPParams::default(),
                snapshot.net.clone(),
                NeuronModel::Aarnn,
                Learning::Aarnn,
            );
            runner.import_snapshot(snapshot).expect("import");
        })
        .await
        .expect("import task");
    })
}

/// Loading a network never slows the ones already stepping (owner rule,
/// 15 Dec) and never delays the heartbeat loop: three networks step while a
/// large checkpoint goes through the real `LoadNetwork` path (decode and
/// import on the import pool, swap-in), then the new network starts
/// stepping beside them.
///
/// Each step also holds its thread for 15 ms, as a longer step does, so the
/// step rate shows waiting (a lock, a starved runtime) rather than the CPU
/// share the niced import pool takes on a busy test machine.
///
/// Each attempt measures, on the same stepping networks:
/// - the same import work done outside the node (decode, build, import on
///   the import pool): what the import's CPU use alone does to their rates;
/// - the `LoadNetwork`: no network may stand still for longer than a
///   bound, and none may step more than 10 % slower than in the slower of
///   the two windows without it (before it, and beside the import done
///   outside the node);
/// - the same import work while it holds one network's lock, as an import
///   inside the step lock or on a step's thread would: that network must
///   stand still for longer than the bound, so the bound would catch it.
///
/// On a shared machine with few cores (the CI runner) the import's CPU use
/// alone slowed the networks by 10 % at times, so the rates are judged
/// against that, and each comparison may run three times from scratch.
///
/// The loaded CI runner also stalled all the networks at once for over a
/// second at times, in any window, the one without work included (23 Dec),
/// as cool-run's thermal freezes of the test's slice do on the laptop:
/// such a stall in a control window raised the bound above the lock the
/// control holds (the measurement lost its sensitivity), and in the
/// `LoadNetwork` window it looked like the load holding the networks up.
/// So every window also watches a reference network stepping on a node and
/// a runtime of its own ([`ReferenceNetwork`]), which the load cannot hold
/// up but the machine stalls alike: stalls and paces are judged in its
/// steps ([`watch_steps`]), and the heartbeat timer's lateness beyond that
/// of the same timer beside it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_import_never_slows_the_networks_already_stepping() {
    let payload = large_checkpoint_json();
    passes_within(3, |attempt| {
        long_import_comparison(attempt, payload.clone())
    })
    .await;
}

async fn long_import_comparison(attempt: usize, payload: String) -> anyhow::Result<()> {
    use proto::network_command::CommandType;

    let payload_mb = payload.len() as f64 / 1e6;
    let worker = DistributedNode::new(format!("nb-import-worker-{attempt}"), false);
    let ids = (0..3)
        .map(|index| format!("nb-import-{attempt}-{index}"))
        .collect::<Vec<_>>();
    let large_id = format!("nb-import-{attempt}-large");
    {
        let mut state = worker.state.write().await;
        for id in &ids {
            test_hooks::set_step_hold(id, Some(Duration::from_millis(15)));
            state.insert_managed_network(id.clone(), small_network(id, true));
        }
    }
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let reference =
        ReferenceNetwork::start(attempt, Duration::from_millis(15), shutdown_rx.clone()).await;
    let supervisor = {
        let worker = worker.clone();
        tokio::spawn(async move {
            worker
                .run_simulation_on(shutdown_rx, SimExecutor::Threads)
                .await
        })
    };
    let lateness = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(Instant, Duration)>::new()));
    let heartbeat = {
        let worker = worker.clone();
        let lateness = std::sync::Arc::clone(&lateness);
        let mut shutdown = shutdown_tx.subscribe();
        tokio::spawn(async move {
            let period = Duration::from_millis(100);
            while !*shutdown.borrow() {
                let asked = Instant::now();
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = tokio::time::sleep(period) => {}
                }
                let late = asked.elapsed().saturating_sub(period);
                lateness
                    .lock()
                    .expect("lateness")
                    .push((Instant::now(), late));
                let _ = worker.get_resources().await;
                let _ = worker.get_network_resources().await;
            }
        })
    };
    tokio::time::sleep(Duration::from_millis(500)).await;

    let ((), baseline) = watch_steps(
        &worker,
        &ids,
        &reference,
        tokio::spawn(tokio::time::sleep(Duration::from_secs(2))),
    )
    .await;
    let ((), off_node) = watch_steps(
        &worker,
        &ids,
        &reference,
        import_off_the_node(payload.clone()),
    )
    .await;

    let import_started = Instant::now();
    let ((), load) = {
        let worker_for_load = worker.clone();
        let payload = payload.clone();
        let large_id = large_id.clone();
        watch_steps(
            &worker,
            &ids,
            &reference,
            tokio::spawn(async move {
                worker_for_load
                    .handle_command(NetworkCommand {
                        r#type: CommandType::LoadNetwork as i32,
                        network_id: large_id,
                        config_json: payload.into_bytes(),
                        neuron_model: "aarnn".to_owned(),
                        learning_rule: "aarnn".to_owned(),
                        ..Default::default()
                    })
                    .await;
            }),
        )
        .await
    };
    let import_lateness = lateness
        .lock()
        .expect("lateness")
        .iter()
        .filter(|(at, _)| *at >= import_started)
        .map(|(_, late)| *late)
        .collect::<Vec<_>>();
    let machine_late_during_import = reference.latest_since(import_started);
    assert!(
        worker.state.read().await.networks.contains_key(&large_id),
        "the large network was not loaded"
    );

    // The same import work holding the first network's lock throughout.
    let ((), in_lock) = {
        let held = worker
            .state
            .read()
            .await
            .networks
            .get(&ids[0])
            .cloned()
            .expect("hosted");
        let payload = payload.clone();
        watch_steps(
            &worker,
            &ids,
            &reference,
            tokio::spawn(async move {
                let _held = held.write().await;
                import_off_the_node(payload).await.expect("import");
            }),
        )
        .await
    };

    // The new network steps beside the others.
    worker
        .handle_command(NetworkCommand {
            r#type: CommandType::Start as i32,
            network_id: large_id.clone(),
            ..Default::default()
        })
        .await;
    let large = vec![large_id.clone()];
    let first_step_deadline = Instant::now() + Duration::from_secs(120);
    while steps_of(&worker, &large).await[0] == 0 {
        assert!(
            Instant::now() < first_step_deadline,
            "the loaded network never stepped"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (late_while_large_steps, machine_late_while_large_steps) = {
        let since = Instant::now();
        tokio::time::sleep(Duration::from_secs(1)).await;
        (
            lateness
                .lock()
                .expect("lateness")
                .iter()
                .filter(|(at, _)| *at >= since)
                .map(|(_, late)| *late)
                .collect::<Vec<_>>(),
            reference.latest_since(since),
        )
    };

    let _ = shutdown_tx.send(true);
    supervisor.await.expect("supervisor");
    reference.stopped().await;
    heartbeat.await.expect("heartbeat");
    for id in &ids {
        test_hooks::set_step_hold(id, None);
    }

    // In steps of the reference network: longer than any network falls
    // behind it while it steps freely (the import done outside the node
    // shows how far that gets), far shorter than the import. A stall the
    // machine causes stalls the reference too, so it does not count, and
    // the bound does not grow with it. The floor, 8 steps, was the former
    // 250 ms in the tested networks' unloaded steps (about 32/s).
    let stall_bound = 8.0f64.max(off_node.stall_steps.iter().copied().fold(0.0, f64::max) * 4.0);
    eprintln!(
        "[nonblocking] {:.1} MB checkpoint; stall bound {:.1} reference steps\n  {}\n  {}\n  {}\n  {}\n  heartbeat lateness during the load p99 {:.1} ms max {:.1} ms (n={}, reference timer max {:.1} ms); beside the large network p99 {:.1} ms (reference timer max {:.1} ms)",
        payload_mb,
        stall_bound,
        baseline.report("baseline"),
        off_node.report("import outside the node"),
        load.report("LoadNetwork"),
        in_lock.report("import holding network 0's lock (a regression)"),
        ms(percentile(&import_lateness, 0.99)),
        ms(percentile(&import_lateness, 1.0)),
        import_lateness.len(),
        ms(machine_late_during_import),
        ms(percentile(&late_while_large_steps, 0.99)),
        ms(machine_late_while_large_steps),
    );
    anyhow::ensure!(
        load.elapsed >= Duration::from_millis(500),
        "the import was too short ({:?}) to show anything",
        load.elapsed
    );
    // The bound would catch an import that holds a network up.
    anyhow::ensure!(
        in_lock.stall_steps[0] > stall_bound,
        "an import holding a network's lock stalled it only {:.1} reference steps (bound {:.1}): the measurement lost its sensitivity",
        in_lock.stall_steps[0],
        stall_bound
    );
    for (index, stall) in load.stall_steps.iter().enumerate() {
        anyhow::ensure!(
            *stall <= stall_bound,
            "network {index} stood still for {stall:.1} reference steps ({:.0} ms) during the LoadNetwork (bound {stall_bound:.1}): the load held it up",
            ms(load.longest_stall[index])
        );
    }
    // Paces as shares of the reference's in the same window: the machine's
    // own load, and the import's CPU use, move the reference as well.
    let (during, beside, before) = (
        load.relative_rates(),
        off_node.relative_rates(),
        baseline.relative_rates(),
    );
    for index in 0..ids.len() {
        // Against the slower of the two windows without the load.
        let slower = beside[index].min(before[index]);
        anyhow::ensure!(
            during[index] >= slower * 0.9,
            "network {index} stepped at {:.2} of the reference's pace during the LoadNetwork ({:.1}/s), {:.2} beside the same import outside the node, {:.2} before",
            during[index],
            load.rates[index],
            beside[index],
            before[index]
        );
        // Most of a step's time is its hold, so an import can halve a
        // network's pace only by holding it up.
        anyhow::ensure!(
            during[index] >= before[index] * 0.5,
            "network {index} stepped at {:.2} of the reference's pace during the LoadNetwork, {:.2} before it: the load held it up",
            during[index],
            before[index]
        );
    }
    anyhow::ensure!(!import_lateness.is_empty(), "no heartbeat during the load");
    // Beyond what the machine alone did to the same timer on the
    // reference's runtime meanwhile.
    anyhow::ensure!(
        percentile(&import_lateness, 0.99)
            < Duration::from_millis(100) + machine_late_during_import,
        "heartbeat timer up to {:.1} ms late during the import (the reference's {:.1} ms)",
        ms(percentile(&import_lateness, 0.99)),
        ms(machine_late_during_import)
    );
    anyhow::ensure!(
        percentile(&late_while_large_steps, 0.99)
            < Duration::from_millis(100) + machine_late_while_large_steps,
        "heartbeat timer up to {:.1} ms late beside the large network's steps (the reference's {:.1} ms)",
        ms(percentile(&late_while_large_steps, 0.99)),
        ms(machine_late_while_large_steps)
    );
    Ok(())
}

/// A runner rebuilt from `checkpoint` exactly as every copy in this test is.
fn runner_from_checkpoint(checkpoint: &str) -> Runner {
    let snapshot: crate::runner::Snapshot =
        serde_json::from_str(checkpoint).expect("checkpoint decodes");
    #[allow(unused_mut)]
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        snapshot.net.clone(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner
        .import_snapshot(snapshot)
        .expect("checkpoint imports");
    // Background morphology applies its result whenever the worker thread
    // finishes (wall-clock dependent whatever the executor), so the strict
    // comparison runs it in the step.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    runner.set_morpho_async(false);
    runner
}

/// One step of `net` with no input, taken as the node's worker takes it
/// (`run_network_worker`): through the durable outbox when
/// `replicated_durability` is built, through the superdense executor when
/// only `superdense_executor` is, else `Runner::step`. The executors own the
/// global fields (ambient drive, neuromodulator events) and apply them as
/// causal events, which `Runner::step` alone does not, so a reference built
/// on `Runner::step` drifts from the worker in those builds whatever runs
/// the loop.
fn worker_reference_step(net: &mut ManagedNetwork) {
    net.admit_staged_ingress();
    net.admit_shard_step().expect("shard step admitted");
    #[cfg(any(feature = "superdense_executor", feature = "replicated_durability"))]
    let previous_channel_state = capture_channel_state(net);
    net.apply_remote_layer_state();
    #[cfg(feature = "replicated_durability")]
    net.step_and_commit_durable_with_outbox(None, previous_channel_state, &[], None)
        .expect("durable step");
    #[cfg(all(
        not(feature = "replicated_durability"),
        feature = "superdense_executor"
    ))]
    {
        drop(previous_channel_state);
        net.step_with_superdense(None).expect("superdense step");
    }
    #[cfg(all(
        not(feature = "replicated_durability"),
        not(feature = "superdense_executor")
    ))]
    {
        if net.runner.neuromod_trace_label.is_none() {
            net.runner.neuromod_trace_label = Some(net.id.clone());
        }
        net.runner.step(None);
    }
}

/// The executor moves the step loop, never a step: the same network stepped
/// by the loop on threads of its own, by the loop on the runtime's workers
/// (the previous placement) and directly, one step at a time through the
/// worker's own step path ([`worker_reference_step`]), gives the same step
/// digests and the same complete state, bit for bit. Growth and AARNN
/// learning are on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_step_executor_never_changes_a_step() {
    const STEPS: usize = 60;
    let cfg = NetworkConfig {
        num_sensory_neurons: 6,
        num_hidden_layers: 3,
        num_hidden_per_layer_initial: 12,
        num_output_neurons: 3,
        growth_enabled: true,
        ..NetworkConfig::default()
    };
    let checkpoint = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        cfg,
        NeuronModel::Aarnn,
        Learning::Aarnn,
    )
    .export_network_json()
    .expect("checkpoint");
    // One id everywhere: nothing in a step may depend on which node or
    // executor runs it.
    let id = "nb-digest";
    let mut runs = Vec::new();
    for executor in [SimExecutor::Threads, SimExecutor::Tokio] {
        let node = DistributedNode::new(format!("nb-digest-{}", executor.label()), false);
        let runner = runner_from_checkpoint(&checkpoint);
        let config = runner.net.clone();
        let mut network = ManagedNetwork::new(
            id.to_owned(),
            runner,
            config,
            NeuronModel::Aarnn,
            Learning::Aarnn,
            LIFParams::default(),
            STDPParams::default(),
        );
        network.playing = true;
        node.state
            .write()
            .await
            .insert_managed_network(id.to_owned(), network);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let supervisor = {
            let node = node.clone();
            tokio::spawn(async move { node.run_simulation_on(shutdown_rx, executor).await })
        };
        let ids = vec![id.to_owned()];
        let deadline = Instant::now() + Duration::from_secs(120);
        while (steps_of(&node, &ids).await[0] as usize) < STEPS {
            assert!(Instant::now() < deadline, "{executor:?} loop stalled");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let _ = shutdown_tx.send(true);
        supervisor.await.expect("supervisor");
        let network = node.state.read().await.networks[id].clone();
        let network = network.read().await;
        runs.push((
            executor,
            network.runner.t,
            network.capacity.step_digests.clone(),
            network.runner.export_network_json().expect("final state"),
        ));
    }

    // The reference: the same checkpoint stepped directly, one step at a
    // time as the worker steps a network that has no input.
    let runner = runner_from_checkpoint(&checkpoint);
    let config = runner.net.clone();
    let mut direct = ManagedNetwork::new(
        id.to_owned(),
        runner,
        config,
        NeuronModel::Aarnn,
        Learning::Aarnn,
        LIFParams::default(),
        STDPParams::default(),
    );
    let last = runs.iter().map(|run| run.1).max().expect("runs");
    let mut digests = HashMap::new();
    let mut states = HashMap::new();
    while direct.runner.t < last {
        worker_reference_step(&mut direct);
        let t = direct.runner.t;
        digests.insert(t as u64, runner_step_digest(&direct.runner));
        if runs.iter().any(|run| run.1 == t) {
            states.insert(t, direct.runner.export_network_json().expect("state"));
        }
    }
    for (executor, t, run_digests, state) in &runs {
        assert!(*t >= STEPS);
        assert!(!run_digests.is_empty());
        for digest in run_digests {
            assert_eq!(
                Some(digest),
                digests.get(&digest.step),
                "{executor:?}: step {} differs from the direct run",
                digest.step
            );
        }
        assert!(
            states.get(t) == Some(state),
            "{executor:?}: the state after step {t} differs from the direct run"
        );
    }
}

// Per-peer spike output queues (audit F03): a dead or slow peer delays only
// its own queue, never a step, another network or another peer.

/// A peer that accepts TCP connections and never answers (a hung host).
async fn dead_peer() -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind dead peer");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    (address, task)
}

/// [`serve`] with small HTTP/2 receive windows, so a slow link fills the
/// sender's stream after a few kilobytes, as a congested one does.
async fn serve_with_small_windows(
    node: DistributedNode,
) -> (
    String,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    use tokio_stream::wrappers::TcpListenerStream;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind node");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .initial_stream_window_size(16 * 1024u32)
            .initial_connection_window_size(64 * 1024u32)
            .add_service(DistributedNeuromorphicServer::new(node))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                let _ = stop_rx.await;
            })
            .await
            .expect("serve node");
    });
    (address, stop_tx, server)
}

/// A TCP proxy to `target` that forwards what the client sends at most
/// `bytes_per_s` (a token bucket refilled per chunk) and the answers at full
/// speed: a saturated link to a slow host.
async fn throttled_proxy(target: &str, bytes_per_s: u64) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = target
        .trim_start_matches("http://")
        .parse::<std::net::SocketAddr>()
        .expect("target address");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind proxy");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let task = tokio::spawn(async move {
        while let Ok((inbound, _)) = listener.accept().await {
            tokio::spawn(async move {
                let Ok(outbound) = tokio::net::TcpStream::connect(target).await else {
                    return;
                };
                let (mut client_read, mut client_write) = inbound.into_split();
                let (mut server_read, mut server_write) = outbound.into_split();
                let upstream = async move {
                    let mut chunk = [0u8; 512];
                    loop {
                        let read = match client_read.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => read,
                        };
                        tokio::time::sleep(Duration::from_secs_f64(
                            read as f64 / bytes_per_s as f64,
                        ))
                        .await;
                        if server_write.write_all(&chunk[..read]).await.is_err() {
                            break;
                        }
                    }
                };
                let downstream = async move {
                    let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
                };
                tokio::join!(upstream, downstream);
            });
        }
    });
    (address, task)
}

/// Point every network's spike output at `peers` (node id, address), as a
/// heartbeat response does.
async fn set_spike_peers(
    worker: &DistributedNode,
    worker_id: &str,
    ids: &[String],
    peers: &[(String, String)],
) {
    let mut state = worker.state.write().await;
    for (peer, address) in peers {
        state.peers.insert(peer.clone(), address.clone());
    }
    for id in ids {
        let mut hosts = vec![worker_id.to_owned()];
        hosts.extend(peers.iter().map(|(peer, _)| peer.clone()));
        state.network_peers.insert(id.clone(), hosts);
    }
}

/// A playing network of the worker under test: it owns both its layers, so
/// it sends each step's batches, and each step holds its thread for `hold`.
fn sending_network(id: &str, hold: Duration) -> ManagedNetwork {
    test_hooks::set_step_hold(id, Some(hold));
    let mut network = small_network(id, true);
    network.assigned_layers = vec![0, 1];
    network
}

#[derive(Debug)]
struct PeerWindow {
    /// Steps per second of each network.
    rates: Vec<f64>,
    /// Steps between each network and the newest batch of it the healthy
    /// peer holds, sampled every 50 ms.
    healthy_lag: Vec<u64>,
}

impl PeerWindow {
    fn lag_p99(&self) -> u64 {
        let mut lags = self.healthy_lag.clone();
        lags.sort_unstable();
        lags.get(((lags.len() as f64 * 0.99).ceil() as usize).saturating_sub(1))
            .copied()
            .unwrap_or(0)
    }

    fn report(&self, label: &str) -> String {
        format!(
            "{label}: steps/s {:?}, healthy peer lag p99 {} steps (max {})",
            self.rates
                .iter()
                .map(|rate| (rate * 10.0).round() / 10.0)
                .collect::<Vec<_>>(),
            self.lag_p99(),
            self.healthy_lag.iter().max().copied().unwrap_or(0)
        )
    }
}

async fn measure_peer_window(
    worker: &DistributedNode,
    healthy: &DistributedNode,
    ids: &[String],
    window: Duration,
) -> PeerWindow {
    let mailboxes = {
        let state = healthy.state.read().await;
        ids.iter()
            .map(|id| {
                state
                    .sensory_ingress_mailboxes
                    .get(id)
                    .cloned()
                    .expect("healthy mailbox")
            })
            .collect::<Vec<_>>()
    };
    let before = steps_of(worker, ids).await;
    let started = Instant::now();
    let mut healthy_lag = Vec::new();
    while started.elapsed() < window {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = steps_of(worker, ids).await;
        for (mailbox, step) in mailboxes.iter().zip(now) {
            let received = lock_external_sensory_ingress(mailbox)
                .remote_layers
                .batches
                .get(&(false, 0))
                .map_or(0, |(_, batch)| batch.step_index.max(0) as u64);
            healthy_lag.push(step.saturating_sub(received));
        }
    }
    let after = steps_of(worker, ids).await;
    let elapsed = started.elapsed().as_secs_f64();
    PeerWindow {
        rates: before
            .iter()
            .zip(after)
            .map(|(before, after)| (after - before) as f64 / elapsed)
            .collect(),
        healthy_lag,
    }
}

/// What one peer's queue did between two readings of the worker's counts.
fn peer_delta(
    before: &HashMap<String, SpikePeerOut>,
    after: &HashMap<String, SpikePeerOut>,
    peer: &str,
) -> SpikePeerOut {
    let before = before.get(peer).copied().unwrap_or_default();
    let after = after.get(peer).copied().unwrap_or_default();
    SpikePeerOut {
        queued: after.queued - before.queued,
        sent: after.sent - before.sent,
        superseded: after.superseded - before.superseded,
        refused: after.refused - before.refused,
        failed: after.failed - before.failed,
    }
}

/// Whether the healthy peer's queue kept up beside a failing peer: it lost
/// at most 5 % of its batches, or at most 15 points more than it lost
/// alone. On a loaded machine the in-process peer can fall behind for want
/// of CPU, alone as much as beside the other; a queue held up behind the
/// failing peer loses nearly all of them.
fn healthy_queue_kept_up(beside: &SpikePeerOut, alone: &SpikePeerOut) -> bool {
    let lost = |out: &SpikePeerOut| out.superseded as f64 / out.queued.max(1) as f64;
    lost(beside) <= 0.05 || lost(beside) <= lost(alone) + 0.15
}

/// How far behind the healthy peer may fall beside a failing peer: 5 steps,
/// or twice its lag alone on a machine loaded enough to slow it alone.
fn healthy_lag_bound(alone: &PeerWindow) -> u64 {
    (2 * alone.lag_p99()).max(5)
}

#[test]
fn a_peer_queue_keeps_the_newest_batch_of_each_layer() {
    let batch = |layer: u32, step: i64| SpikeBatch {
        network_id: "queue-brain".to_owned(),
        layer_index: layer,
        step_index: step,
        ..SpikeBatch::default()
    };
    let mut staged = StagedRemoteLayers::default();
    assert_eq!(staged.stage_counted(batch(0, 5)), StageOutcome::Staged);
    assert_eq!(staged.stage_counted(batch(1, 5)), StageOutcome::Staged);
    assert_eq!(staged.stage_counted(batch(0, 6)), StageOutcome::Superseded);
    assert_eq!(staged.stage_counted(batch(0, 4)), StageOutcome::Stale);
    assert_eq!(staged.len(), 2);
    let sent = staged.take_in_arrival_order();
    assert_eq!(
        sent.iter()
            .map(|batch| (batch.layer_index, batch.step_index))
            .collect::<Vec<_>>(),
        vec![(1, 5), (0, 6)]
    );
    assert_eq!(staged.len(), 0);
}

/// Queueing an output for a dead peer returns at once, and the batches a
/// newer step replaces before the peer takes them are counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn queueing_for_a_dead_peer_returns_at_once() {
    let (dead_address, dead_task) = dead_peer().await;
    let node = DistributedNode::new("pq-unit-worker".to_owned(), false);
    let id = "pq-unit-brain".to_owned();
    set_spike_peers(
        &node,
        "pq-unit-worker",
        std::slice::from_ref(&id),
        &[("pq-unit-dead".to_owned(), dead_address)],
    )
    .await;
    let mut route = SpikeRouteState::default();
    let mut slowest = Duration::ZERO;
    for step in 1..=100i64 {
        let output = WorkerSpikeOutput {
            batches: vec![
                SpikeBatch {
                    network_id: id.clone(),
                    layer_index: 0,
                    step_index: step,
                    ..SpikeBatch::default()
                },
                SpikeBatch {
                    network_id: id.clone(),
                    layer_index: 1,
                    step_index: step,
                    ..SpikeBatch::default()
                },
            ],
            reads: None,
        };
        let started = Instant::now();
        node.send_worker_spike_output(&id, output, &mut route).await;
        slowest = slowest.max(started.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let peer = node
        .spike_out
        .peer_counts()
        .get("pq-unit-dead")
        .copied()
        .expect("dead peer counted");
    eprintln!("[peer-queues] dead peer, 100 outputs: slowest output {slowest:?}, {peer:?}");
    assert!(
        slowest < Duration::from_millis(20),
        "an output waited {slowest:?} for a dead peer"
    );
    assert_eq!(peer.queued, 200);
    assert!(peer.superseded > 0, "{peer:?}");
    assert!(node.spike_output_queued_now() <= 2);
    dead_task.abort();
}

fn two_layer_output(id: &str, step: i64) -> WorkerSpikeOutput {
    WorkerSpikeOutput {
        batches: (0..2)
            .map(|layer| SpikeBatch {
                network_id: id.to_owned(),
                layer_index: layer,
                step_index: step,
                spike_indices: vec![1, 2, 3],
                ..SpikeBatch::default()
            })
            .collect(),
        reads: None,
    }
}

/// A stopping node sends what its peer queues hold before it exits: its
/// output tasks only queue. A dead peer bounds the wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stopping_node_sends_what_its_peer_queues_hold() {
    let (peer_address, peer_stop, peer_server) =
        serve(DistributedNode::new("pq-flush-peer".to_owned(), false)).await;
    let node = DistributedNode::new("pq-flush-worker".to_owned(), false);
    let id = "pq-flush-brain".to_owned();
    set_spike_peers(
        &node,
        "pq-flush-worker",
        std::slice::from_ref(&id),
        &[("pq-flush-peer".to_owned(), peer_address)],
    )
    .await;
    let mut route = SpikeRouteState::default();
    node.send_worker_spike_output(&id, two_layer_output(&id, 1), &mut route)
        .await;
    let (queued, peers) = node
        .flush_spike_output_queues(None, Duration::from_secs(5))
        .await;
    assert_eq!((queued, peers), (0, 0));
    let peer = node.spike_out.peer_counts()["pq-flush-peer"];
    assert_eq!((peer.queued, peer.sent, peer.failed), (2, 2, 0), "{peer:?}");
    let _ = peer_stop.send(());
    peer_server.abort();

    // A dead peer: the flush gives up at its budget.
    let (dead_address, dead_task) = dead_peer().await;
    let dead = DistributedNode::new("pq-flush-dead-worker".to_owned(), false);
    set_spike_peers(
        &dead,
        "pq-flush-dead-worker",
        std::slice::from_ref(&id),
        &[("pq-flush-dead".to_owned(), dead_address)],
    )
    .await;
    let mut route = SpikeRouteState::default();
    // The first send holds the drain task; the second output waits queued.
    dead.send_worker_spike_output(&id, two_layer_output(&id, 1), &mut route)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    dead.send_worker_spike_output(&id, two_layer_output(&id, 2), &mut route)
        .await;
    let started = Instant::now();
    let budget = Duration::from_millis(50);
    let (_, peers) = dead.flush_spike_output_queues(None, budget).await;
    let waited = started.elapsed();
    assert_eq!(peers, 1);
    assert!(
        waited >= budget && waited < budget + Duration::from_millis(500),
        "the flush waited {waited:?} for a dead peer"
    );
    dead_task.abort();
}

/// Retiring a network waits for that network's queued batches only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retired_network_flushes_only_its_own_batches() {
    let node = DistributedNode::new("pq-retire-worker".to_owned(), false);
    {
        let mut queues = node.spike_output_queues.lock().unwrap();
        let target = queues.entry("pq-retire-peer".to_owned()).or_default();
        target.draining = true;
        for (network, step) in [("kept", 3), ("retired", 4)] {
            target
                .networks
                .entry(network.to_owned())
                .or_default()
                .stage(SpikeBatch {
                    network_id: network.to_owned(),
                    step_index: step,
                    ..SpikeBatch::default()
                });
        }
    }
    // Nothing drains this queue: the retired network's batch stays, and
    // the flush returns at its budget with it counted.
    let (queued, _) = node
        .flush_spike_output_queues(Some("retired"), Duration::from_millis(20))
        .await;
    assert_eq!(queued, 1);
    node.spike_output_queues
        .lock()
        .unwrap()
        .get_mut("pq-retire-peer")
        .unwrap()
        .networks
        .get_mut("retired")
        .unwrap()
        .take_in_arrival_order();
    // Another network's batch does not hold the retired one's flush.
    let started = Instant::now();
    let (queued, _) = node
        .flush_spike_output_queues(Some("retired"), Duration::from_secs(5))
        .await;
    assert_eq!(queued, 0);
    assert!(started.elapsed() < Duration::from_secs(1));
}

/// The orchestrator's relays that fail are counted apart from the node's
/// own output, and per-peer counts of idle peers are pruned.
#[tokio::test]
async fn relay_failures_are_counted_apart_and_idle_peers_pruned() {
    let node = DistributedNode::new("pq-count-worker".to_owned(), false);
    let unused = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = format!("http://{}", unused.local_addr().expect("address"));
    drop(unused);
    node.send_spike_batches_on(
        RelayLane::Source,
        "pq-count-brain",
        &two_layer_output("pq-count-brain", 1).batches,
        vec![("pq-count-relay-target".to_owned(), address.clone())],
    )
    .await;
    assert_eq!(node.spike_out.relay_failed_total(), 2);
    assert_eq!(node.spike_out.failed_total(), 0);
    assert!(
        !node
            .spike_out
            .peer_counts()
            .contains_key("pq-count-relay-target")
    );
    node.send_spike_batches_to(
        "pq-count-brain",
        &two_layer_output("pq-count-brain", 2).batches,
        vec![("pq-count-peer".to_owned(), address)],
    )
    .await;
    assert_eq!(node.spike_out.failed_total(), 2);
    assert_eq!(node.spike_out.peer_counts()["pq-count-peer"].failed, 2);

    assert_eq!(node.spike_out.prune_idle_peers(Duration::from_secs(60)), 0);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        node.spike_out.prune_idle_peers(Duration::from_millis(10)),
        1
    );
    assert!(node.spike_out.peer_counts().is_empty());
    // The node totals are kept.
    assert_eq!(node.spike_out.failed_total(), 2);
}

/// Audit F03 acceptance: three networks stepping on a worker that sends to
/// a healthy peer and to a dead one (accepts TCP, never answers). The
/// networks keep their step rate and the healthy peer keeps up; the
/// awaited delivery (`NM_SPIKE_OUT_QUEUE=0`, the behaviour before the
/// queues) is measured for comparison.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_peer_never_slows_the_networks_or_a_healthy_peer() {
    passes_within(3, dead_peer_comparison).await;
}

async fn dead_peer_comparison(attempt: usize) -> anyhow::Result<()> {
    // Steps long enough that their rate shows waiting, not CPU share.
    const HOLD: Duration = Duration::from_millis(25);
    let tag = format!("pq-dead-{attempt}");
    let worker_id = format!("{tag}-worker");
    let healthy_id = format!("{tag}-healthy");
    let worker = DistributedNode::new(worker_id.clone(), false);
    let healthy = DistributedNode::new(healthy_id.clone(), false);
    let ids = (0..3)
        .map(|index| format!("{tag}-net-{index}"))
        .collect::<Vec<_>>();
    {
        let mut state = worker.state.write().await;
        for id in &ids {
            state.insert_managed_network(id.clone(), sending_network(id, HOLD));
        }
        let mut state = healthy.state.write().await;
        for id in &ids {
            state.insert_managed_network(id.clone(), small_network(id, false));
        }
    }
    let (healthy_address, healthy_stop, healthy_server) = serve(healthy.clone()).await;
    let (dead_address, dead_task) = dead_peer().await;
    let healthy_peer = (healthy_id.clone(), healthy_address);
    let dead_id = format!("{tag}-dead");
    set_spike_peers(
        &worker,
        &worker_id,
        &ids,
        std::slice::from_ref(&healthy_peer),
    )
    .await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let supervisor = {
        let worker = worker.clone();
        tokio::spawn(async move {
            worker
                .run_simulation_on(shutdown_rx, SimExecutor::Threads)
                .await
        })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before_alone = worker.spike_out.peer_counts();
    let baseline = measure_peer_window(&worker, &healthy, &ids, Duration::from_secs(2)).await;
    let after_alone = worker.spike_out.peer_counts();

    set_spike_peers(
        &worker,
        &worker_id,
        &ids,
        &[healthy_peer.clone(), (dead_id.clone(), dead_address)],
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before_dead = worker.spike_out.peer_counts();
    let queued = measure_peer_window(&worker, &healthy, &ids, Duration::from_secs(3)).await;
    let after_dead = worker.spike_out.peer_counts();

    worker
        .spike_out
        .awaited
        .store(true, std::sync::atomic::Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let awaited = measure_peer_window(&worker, &healthy, &ids, Duration::from_secs(3)).await;
    worker
        .spike_out
        .awaited
        .store(false, std::sync::atomic::Ordering::Relaxed);

    shutdown_tx.send(true).expect("shutdown");
    tokio::time::timeout(Duration::from_secs(30), supervisor)
        .await
        .expect("the supervisor stops")
        .expect("supervisor");
    for id in &ids {
        test_hooks::set_step_hold(id, None);
    }
    // The worker still holds its spike stream to the peer, so a graceful
    // server shutdown would wait for it: stop the server outright.
    let _ = healthy_stop.send(());
    healthy_server.abort();
    dead_task.abort();

    let dead = peer_delta(&before_dead, &after_dead, &dead_id);
    let healthy_out = peer_delta(&before_dead, &after_dead, &healthy_id);
    let healthy_alone = peer_delta(&before_alone, &after_alone, &healthy_id);
    eprintln!(
        "[peer-queues] step hold {HOLD:?}\n  {}\n  {}\n  {}\n  dead peer queue: {dead:?}\n  healthy peer queue: {healthy_out:?} (alone: {healthy_alone:?})",
        baseline.report("healthy peer only"),
        queued.report("+ dead peer, queued"),
        awaited.report("+ dead peer, awaited (before)"),
    );
    for (index, (queued, baseline)) in queued.rates.iter().zip(&baseline.rates).enumerate() {
        anyhow::ensure!(
            *queued >= 0.9 * baseline,
            "network {index} stepped {queued:.1}/s beside a dead peer, {baseline:.1}/s without"
        );
    }
    assert!(dead.superseded + dead.failed > 0, "{dead:?}");
    anyhow::ensure!(
        healthy_queue_kept_up(&healthy_out, &healthy_alone),
        "the healthy peer's queue fell behind: {healthy_out:?} (alone: {healthy_alone:?})"
    );
    anyhow::ensure!(
        queued.lag_p99() <= healthy_lag_bound(&baseline),
        "the healthy peer fell {} steps behind ({} alone)",
        queued.lag_p99(),
        baseline.lag_p99()
    );
    Ok(())
}

/// Audit F03: a peer behind a throttled link (2 KB/s) saturates its own
/// queue, which drops the oldest batches; the healthy peer's queue and the
/// networks' step rate are unaffected.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_peer_saturates_only_its_own_queue() {
    passes_within(3, slow_peer_comparison).await;
}

async fn slow_peer_comparison(attempt: usize) -> anyhow::Result<()> {
    const HOLD: Duration = Duration::from_millis(10);
    let tag = format!("pq-slow-{attempt}");
    let worker_id = format!("{tag}-worker");
    let healthy_id = format!("{tag}-healthy");
    let slow_id = format!("{tag}-slow");
    let worker = DistributedNode::new(worker_id.clone(), false);
    let healthy = DistributedNode::new(healthy_id.clone(), false);
    let slow = DistributedNode::new(slow_id.clone(), false);
    let ids = (0..3)
        .map(|index| format!("{tag}-net-{index}"))
        .collect::<Vec<_>>();
    {
        let mut state = worker.state.write().await;
        for id in &ids {
            state.insert_managed_network(id.clone(), sending_network(id, HOLD));
        }
        for peer in [&healthy, &slow] {
            let mut state = peer.state.write().await;
            for id in &ids {
                state.insert_managed_network(id.clone(), small_network(id, false));
            }
        }
    }
    let (healthy_address, healthy_stop, healthy_server) = serve(healthy.clone()).await;
    let (slow_address, slow_stop, slow_server) = serve_with_small_windows(slow.clone()).await;
    let (proxy_address, proxy_task) = throttled_proxy(&slow_address, 2 * 1024).await;
    let healthy_peer = (healthy_id.clone(), healthy_address);
    set_spike_peers(
        &worker,
        &worker_id,
        &ids,
        std::slice::from_ref(&healthy_peer),
    )
    .await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let supervisor = {
        let worker = worker.clone();
        tokio::spawn(async move {
            worker
                .run_simulation_on(shutdown_rx, SimExecutor::Threads)
                .await
        })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before_alone = worker.spike_out.peer_counts();
    let baseline = measure_peer_window(&worker, &healthy, &ids, Duration::from_secs(2)).await;
    let after_alone = worker.spike_out.peer_counts();

    set_spike_peers(
        &worker,
        &worker_id,
        &ids,
        &[healthy_peer, (slow_id.clone(), proxy_address)],
    )
    .await;
    // The slow peer's stream and windows fill first.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = worker.spike_out.peer_counts();
    let with_slow = measure_peer_window(&worker, &healthy, &ids, Duration::from_secs(3)).await;
    let after = worker.spike_out.peer_counts();

    shutdown_tx.send(true).expect("shutdown");
    tokio::time::timeout(Duration::from_secs(30), supervisor)
        .await
        .expect("the supervisor stops")
        .expect("supervisor");
    for id in &ids {
        test_hooks::set_step_hold(id, None);
    }
    // The worker still holds its spike streams to the peers, so a graceful
    // server shutdown would wait for them: stop the servers outright.
    proxy_task.abort();
    for stop in [healthy_stop, slow_stop] {
        let _ = stop.send(());
    }
    healthy_server.abort();
    slow_server.abort();

    let slow_out = peer_delta(&before, &after, &slow_id);
    let healthy_out = peer_delta(&before, &after, &healthy_id);
    let healthy_alone = peer_delta(&before_alone, &after_alone, &healthy_id);
    eprintln!(
        "[peer-queues] step hold {HOLD:?}, slow link 2 KB/s\n  {}\n  {}\n  slow peer queue: {slow_out:?}\n  healthy peer queue: {healthy_out:?} (alone: {healthy_alone:?})",
        baseline.report("healthy peer only"),
        with_slow.report("+ slow peer"),
    );
    // A burst on a fresh connection can hand a slow link more than it
    // carries (into socket buffers), so how much is superseded varies; that
    // the slow peer's queue fell behind at all while the healthy one never
    // did is the point.
    anyhow::ensure!(
        slow_out.superseded > 0,
        "the slow peer's queue did not saturate: {slow_out:?}"
    );
    anyhow::ensure!(
        healthy_queue_kept_up(&healthy_out, &healthy_alone),
        "the healthy peer's queue fell behind: {healthy_out:?} (alone: {healthy_alone:?})"
    );
    for (index, (rate, baseline)) in with_slow.rates.iter().zip(&baseline.rates).enumerate() {
        anyhow::ensure!(
            *rate >= 0.85 * baseline,
            "network {index} stepped {rate:.1}/s beside a slow peer, {baseline:.1}/s without"
        );
    }
    anyhow::ensure!(
        with_slow.lag_p99() <= healthy_lag_bound(&baseline),
        "the healthy peer fell {} steps behind ({} alone)",
        with_slow.lag_p99(),
        baseline.lag_p99()
    );
    Ok(())
}

// The orchestrator's shared heartbeat view and eviction timer (audit F02).

/// An orchestrator with `nodes` workers (heard now) and `networks`
/// networks, each placed one layer per node on `per_network` consecutive
/// workers with a warm backup of each layer on the next one.
async fn orchestrator_with_cluster(
    tag: &str,
    nodes: usize,
    networks: usize,
    per_network: usize,
) -> (DistributedNode, Vec<String>) {
    let orchestrator = DistributedNode::new(format!("{tag}-orchestrator"), true);
    let node_ids = (0..nodes)
        .map(|index| format!("{tag}-w{index:03}"))
        .collect::<Vec<_>>();
    {
        let mut state = orchestrator.state.write().await;
        let now = Instant::now();
        for (index, node_id) in node_ids.iter().enumerate() {
            // Addresses as a joined worker's are held (advertised, and the
            // normalised connect form), so a heartbeat does not change them;
            // nothing listens there, so the orchestrator's connects are
            // refused at once.
            let address = format!("127.0.0.1:{}", 20_000 + index);
            state.nodes.insert(
                node_id.clone(),
                NodeStatus {
                    node_id: node_id.clone(),
                    address: address.clone(),
                    resources: Some(Resources::default()),
                    ..Default::default()
                },
            );
            state
                .peers
                .insert(node_id.clone(), format!("http://{address}"));
            state.last_heartbeat.insert(node_id.clone(), now);
        }
        for network in 0..networks {
            let network_id = format!("{tag}-net-{network:02}");
            let distribution = (0..per_network)
                .map(|layer| {
                    let owner = &node_ids[(network * per_network + layer) % nodes];
                    let backup = &node_ids[(network * per_network + layer + 1) % nodes];
                    (owner.clone(), backup.clone(), layer as u32)
                })
                .fold(
                    HashMap::<String, LayerRange>::new(),
                    |mut distribution, (owner, backup, layer)| {
                        distribution.entry(owner).or_default().layers.push(layer);
                        distribution
                            .entry(backup)
                            .or_default()
                            .backup_layers
                            .push(layer);
                        distribution
                    },
                );
            state.network_registry.insert(
                network_id.clone(),
                NetworkStatus {
                    network_id,
                    distribution,
                    num_layers: per_network as u32,
                    ..Default::default()
                },
            );
        }
    }
    (orchestrator, node_ids)
}

async fn heartbeat_with_view(
    orchestrator: &DistributedNode,
    node_id: &str,
    known_view_generation: u64,
) -> HeartbeatResponse {
    orchestrator
        .heartbeat(Request::new(HeartbeatRequest {
            node_id: node_id.to_owned(),
            resources: Some(Resources::default()),
            load_payload_fetch: true,
            known_view_generation,
            ..Default::default()
        }))
        .await
        .expect("heartbeat")
        .into_inner()
}

#[test]
fn the_view_generation_is_its_content_not_its_order_or_backup_age() {
    let route = |nodes: &[&str], age: u64| proto::NetworkPeerList {
        node_ids: nodes.iter().map(|node| (*node).to_owned()).collect(),
        layer_owners: HashMap::from([(0, "a".to_owned())]),
        backup_worst_age_ms: age,
        ..Default::default()
    };
    let peers = HashMap::from([
        ("a".to_owned(), "10.0.0.1:1".to_owned()),
        ("b".to_owned(), "10.0.0.2:1".to_owned()),
    ]);
    let one = heartbeat_view_generation(
        &peers,
        &HashMap::from([("net".to_owned(), route(&["a", "b"], 5))]),
    );
    // Host order and the backup age do not change it.
    assert_eq!(
        one,
        heartbeat_view_generation(
            &peers,
            &HashMap::from([("net".to_owned(), route(&["b", "a"], 9_000))]),
        )
    );
    assert_ne!(one, 0);
    // A host, an owner or an address does.
    assert_ne!(
        one,
        heartbeat_view_generation(
            &peers,
            &HashMap::from([("net".to_owned(), route(&["a"], 5))]),
        )
    );
    let mut moved = peers.clone();
    moved.insert("b".to_owned(), "10.0.0.3:1".to_owned());
    assert_ne!(
        one,
        heartbeat_view_generation(
            &moved,
            &HashMap::from([("net".to_owned(), route(&["a", "b"], 5))]),
        )
    );
}

/// A worker that holds the current view is told it is unchanged; a worker
/// that sends no generation (an older one) always gets the whole view; a
/// placement change reaches every worker at its next heartbeat; and the
/// worker's copy applies an unchanged response as the full view.
#[tokio::test]
async fn a_worker_holding_the_view_is_told_it_is_unchanged() {
    let (orchestrator, nodes) = orchestrator_with_cluster("hv-unchanged", 4, 2, 2).await;
    let full = heartbeat_with_view(&orchestrator, &nodes[0], 0).await;
    assert!(!full.view_unchanged);
    assert_ne!(full.view_generation, 0);
    assert_eq!(full.peers.len(), 4);
    assert_eq!(full.network_peers.len(), 2);

    let mut copy = HeartbeatViewCopy::default();
    let mut applied = full.clone();
    assert!(copy.resolve(&mut applied));
    assert_eq!(copy.known_generation(), full.view_generation);

    let unchanged = heartbeat_with_view(&orchestrator, &nodes[1], full.view_generation).await;
    assert!(unchanged.view_unchanged);
    assert_eq!(unchanged.view_generation, full.view_generation);
    assert!(unchanged.peers.is_empty() && unchanged.network_peers.is_empty());
    assert!(
        prost::Message::encoded_len(&unchanged) * 4 < prost::Message::encoded_len(&full),
        "unchanged {} bytes, full {} bytes",
        prost::Message::encoded_len(&unchanged),
        prost::Message::encoded_len(&full)
    );
    let mut completed = unchanged.clone();
    assert!(copy.resolve(&mut completed));
    assert_eq!(completed.peers, full.peers);
    assert_eq!(completed.network_peers, full.network_peers);

    // An older worker sends no generation: the whole view, every time.
    let legacy = heartbeat_with_view(&orchestrator, &nodes[2], 0).await;
    assert!(!legacy.view_unchanged);
    assert_eq!(legacy.network_peers, full.network_peers);

    // A placement pass moves a layer: the next heartbeat of every worker
    // carries the new view.
    {
        let mut state = orchestrator.state.write().await;
        let network = state
            .network_registry
            .values_mut()
            .next()
            .expect("a network");
        let (from, range) = network
            .distribution
            .iter()
            .find(|(_, range)| !range.layers.is_empty())
            .map(|(node, range)| (node.clone(), range.clone()))
            .expect("an owner");
        network.distribution.remove(&from);
        network
            .distribution
            .entry(nodes[3].clone())
            .or_default()
            .layers
            .extend(range.layers);
    }
    orchestrator.heartbeat_view.invalidate();
    let moved = heartbeat_with_view(&orchestrator, &nodes[1], full.view_generation).await;
    assert!(!moved.view_unchanged);
    assert_ne!(moved.view_generation, full.view_generation);
    assert_ne!(moved.network_peers, full.network_peers);

    // A change no invalidation announced reaches the workers within the
    // refresh period.
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert(nodes[3].clone(), "10.0.0.99:50051".to_owned());
    tokio::time::sleep(heartbeat_view_refresh() + Duration::from_millis(50)).await;
    let refreshed = heartbeat_with_view(&orchestrator, &nodes[1], moved.view_generation).await;
    assert!(!refreshed.view_unchanged);
    assert_eq!(refreshed.peers[&nodes[3]], "10.0.0.99:50051");

    // A response naming a view the copy does not hold is not applied, and
    // the next heartbeat asks for the whole view.
    let mut stray = HeartbeatResponse {
        view_unchanged: true,
        view_generation: 12345,
        ..Default::default()
    };
    assert!(!copy.resolve(&mut stray));
    assert_eq!(copy.known_generation(), 0);
}

/// With the timer running, a silent worker is evicted though no worker
/// heartbeats, and the eviction reaches the view; with the timer stopped, a
/// heartbeat judges again, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_eviction_timer_evicts_a_silent_worker_without_heartbeats() {
    let (orchestrator, nodes) = orchestrator_with_cluster("hv-evict", 3, 1, 2).await;
    let full = heartbeat_with_view(&orchestrator, &nodes[0], 0).await;
    assert!(full.peers.contains_key(&nodes[2]));
    let silent_since = Instant::now()
        .checked_sub(peer_evict_after() + Duration::from_secs(5))
        .expect("an instant before the eviction window");
    orchestrator
        .state
        .write()
        .await
        .last_heartbeat
        .insert(nodes[2].clone(), silent_since);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let timer = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move { orchestrator.run_eviction_judge(shutdown_rx).await })
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if !orchestrator
            .state
            .read()
            .await
            .nodes
            .contains_key(&nodes[2])
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the silent worker was not evicted"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    {
        let state = orchestrator.state.read().await;
        assert!(state.recently_evicted.contains_key(&nodes[2]));
        assert!(!state.peers.contains_key(&nodes[2]));
        assert!(
            state
                .network_registry
                .values()
                .all(|network| !network.distribution.contains_key(&nodes[2]))
        );
    }
    // The eviction reached the view.
    let after = heartbeat_with_view(&orchestrator, &nodes[0], full.view_generation).await;
    assert!(!after.view_unchanged);
    assert!(!after.peers.contains_key(&nodes[2]));

    shutdown_tx.send(true).expect("stop the timer");
    timer.await.expect("timer");
    assert!(
        !orchestrator
            .eviction_timer
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    // Timer stopped: the heartbeat judges again, as before.
    orchestrator
        .state
        .write()
        .await
        .last_heartbeat
        .insert(nodes[1].clone(), silent_since);
    heartbeat_with_view(&orchestrator, &nodes[0], 0).await;
    assert!(
        !orchestrator
            .state
            .read()
            .await
            .nodes
            .contains_key(&nodes[1])
    );
}

#[derive(Debug, Default)]
struct HeartbeatLoad {
    heartbeats: usize,
    /// Handler latency, lock wait included.
    latency: Vec<Duration>,
    /// How long a cluster-state read waited, sampled every 5 ms (what a
    /// spike-target lookup or a status RPC waits).
    read_wait: Vec<Duration>,
    /// Mean and longest write hold of the heartbeat's own lock site.
    write_hold_mean: Duration,
    /// Encoded response sizes.
    bytes: Vec<usize>,
    unchanged: usize,
}

impl HeartbeatLoad {
    fn report(&self, label: &str) -> String {
        let mut bytes = self.bytes.clone();
        bytes.sort_unstable();
        format!(
            "{label}: {} heartbeats ({} unchanged); handler p50 {:.2} ms p99 {:.2} ms max {:.2} ms; \
             write hold mean {:.3} ms; read wait p99 {:.2} ms max {:.2} ms; response bytes p50 {} max {}",
            self.heartbeats,
            self.unchanged,
            ms(percentile(&self.latency, 0.50)),
            ms(percentile(&self.latency, 0.99)),
            ms(percentile(&self.latency, 1.0)),
            ms(self.write_hold_mean),
            ms(percentile(&self.read_wait, 0.99)),
            ms(percentile(&self.read_wait, 1.0)),
            bytes.get(bytes.len() / 2).copied().unwrap_or(0),
            bytes.last().copied().unwrap_or(0),
        )
    }
}

/// Every node heartbeats every `period` for `window`, as new workers do
/// (keeping a view copy and sending its generation).
async fn drive_heartbeats(
    orchestrator: &DistributedNode,
    nodes: &[String],
    period: Duration,
    window: Duration,
) -> HeartbeatLoad {
    let write_sites = |sites: Vec<crate::cluster_lock::SiteHolds>| {
        sites
            .into_iter()
            .filter(|site| site.kind == crate::cluster_lock::LockKind::Write)
            .map(|site| {
                (
                    (site.site.file(), site.site.line()),
                    (site.count, site.total),
                )
            })
            .collect::<HashMap<_, _>>()
    };
    let sites_before = write_sites(crate::cluster_lock::sites());
    let deadline = Instant::now() + window;
    let probe = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move {
            let mut waits = Vec::new();
            while Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let asked = Instant::now();
                let state = orchestrator.state.read().await;
                waits.push(asked.elapsed());
                drop(state);
            }
            waits
        })
    };
    let mut tasks = Vec::new();
    for (index, node_id) in nodes.iter().enumerate() {
        let orchestrator = orchestrator.clone();
        let node_id = node_id.clone();
        // Spread over the period, as independent workers are.
        let offset = period.mul_f64(index as f64 / nodes.len() as f64);
        tasks.push(tokio::spawn(async move {
            tokio::time::sleep(offset).await;
            let mut copy = HeartbeatViewCopy::default();
            let mut latency = Vec::new();
            let mut bytes = Vec::new();
            let mut unchanged = 0;
            while Instant::now() < deadline {
                let sent = Instant::now();
                let mut response =
                    heartbeat_with_view(&orchestrator, &node_id, copy.known_generation()).await;
                latency.push(sent.elapsed());
                bytes.push(prost::Message::encoded_len(&response));
                if response.view_unchanged {
                    unchanged += 1;
                }
                assert!(copy.resolve(&mut response));
                tokio::time::sleep(period.saturating_sub(sent.elapsed())).await;
            }
            (latency, bytes, unchanged)
        }));
    }
    let mut load = HeartbeatLoad::default();
    for task in tasks {
        let (latency, bytes, unchanged) = task.await.expect("node");
        load.heartbeats += latency.len();
        load.latency.extend(latency);
        load.bytes.extend(bytes);
        load.unchanged += unchanged;
    }
    load.read_wait = probe.await.expect("probe");
    // The heartbeat's own write site: the one with the most new holds.
    let sites_after = write_sites(crate::cluster_lock::sites());
    if let Some((count, total)) = sites_after
        .iter()
        .map(|(site, (count, total))| {
            let (count_before, total_before) = sites_before.get(site).copied().unwrap_or_default();
            (count - count_before, total.saturating_sub(total_before))
        })
        .max_by_key(|(count, _)| *count)
        .filter(|(count, _)| *count > 0)
    {
        load.write_hold_mean = total / count as u32;
    }
    load
}

/// Audit F02 acceptance: 300 workers and 50 networks, every worker
/// heartbeating every second (five times the production rate). With the
/// shared view the heartbeat holds the write lock only for its own
/// bookkeeping, other readers barely wait, and a steady-state response is a
/// few bytes; the view built under the lock (`NM_HEARTBEAT_VIEW_CACHE=0`,
/// the behaviour before) is measured for comparison.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn heartbeats_of_300_nodes_hold_the_cluster_lock_briefly() {
    passes_within(3, heartbeat_view_comparison).await;
}

async fn heartbeat_view_comparison(attempt: usize) -> anyhow::Result<()> {
    const NODES: usize = 300;
    let period = Duration::from_secs(1);
    let window = Duration::from_secs(4);
    let (orchestrator, nodes) =
        orchestrator_with_cluster(&format!("hv-load-{attempt}"), NODES, 50, 6).await;

    orchestrator
        .heartbeat_view
        .legacy
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let legacy = drive_heartbeats(&orchestrator, &nodes, period, window).await;
    orchestrator
        .heartbeat_view
        .legacy
        .store(false, std::sync::atomic::Ordering::Relaxed);
    let shared = drive_heartbeats(&orchestrator, &nodes, period, window).await;
    eprintln!(
        "[heartbeat-view] {NODES} nodes, 50 networks x 6 hosts, heartbeat every {period:?}\n  {}\n  {}",
        legacy.report("view under the write lock (before)"),
        shared.report("shared view"),
    );
    anyhow::ensure!(
        shared.heartbeats >= NODES * 3,
        "{} heartbeats",
        shared.heartbeats
    );
    // Each worker gets the whole view once, then "unchanged".
    assert!(
        shared.unchanged >= shared.heartbeats - NODES,
        "{} of {} unchanged",
        shared.unchanged,
        shared.heartbeats
    );
    let mut bytes = shared.bytes.clone();
    bytes.sort_unstable();
    assert!(
        bytes[bytes.len() / 2] < 64,
        "steady-state response {} bytes",
        bytes[bytes.len() / 2]
    );
    // The heartbeat's write hold no longer carries the view. (Bounds with
    // room for a loaded test machine; the figures are printed above.)
    anyhow::ensure!(
        shared.write_hold_mean * 2 <= legacy.write_hold_mean,
        "write hold {:?} with the shared view, {:?} without",
        shared.write_hold_mean,
        legacy.write_hold_mean
    );
    // Other readers' wait and the heartbeat's own latency: within the
    // target on a quiet machine, or a quarter of the view-under-the-lock
    // figure on one so loaded that every phase is slow.
    let within = |shared: Duration, legacy: Duration, target: Duration| {
        shared < target || shared * 4 <= legacy
    };
    anyhow::ensure!(
        within(
            percentile(&shared.read_wait, 0.99),
            percentile(&legacy.read_wait, 0.99),
            Duration::from_millis(20)
        ),
        "read wait: {}",
        shared.report("shared view")
    );
    anyhow::ensure!(
        within(
            percentile(&shared.latency, 0.99),
            percentile(&legacy.latency, 0.99),
            Duration::from_millis(50)
        ),
        "latency: {}",
        shared.report("shared view")
    );
    Ok(())
}

/// Move one layer of the first network to `to`, as a placement pass would.
async fn move_a_layer(orchestrator: &DistributedNode, to: &str) {
    let mut state = orchestrator.state.write().await;
    let network = state
        .network_registry
        .values_mut()
        .next()
        .expect("a network");
    let (from, range) = network
        .distribution
        .iter()
        .find(|(node, range)| !range.layers.is_empty() && node.as_str() != to)
        .map(|(node, range)| (node.clone(), range.clone()))
        .expect("an owner");
    network.distribution.remove(&from);
    network
        .distribution
        .entry(to.to_owned())
        .or_default()
        .layers
        .extend(range.layers);
}

/// Review regression: after an invalidation, a heartbeat never gets the
/// view from before it, even while the rebuild waits for the state lock
/// behind a writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuild_waiting_for_the_lock_never_hands_out_the_old_view() {
    let (orchestrator, nodes) = orchestrator_with_cluster("hv-race", 4, 2, 2).await;
    let old = orchestrator.current_heartbeat_view().await;
    move_a_layer(&orchestrator, &nodes[3]).await;
    orchestrator.heartbeat_view.invalidate();

    let writer = orchestrator.state.write().await;
    let rebuilding = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move { orchestrator.current_heartbeat_view().await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    let meanwhile = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move { orchestrator.current_heartbeat_view().await })
    };
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !meanwhile.is_finished(),
        "a heartbeat was handed a view while the rebuild after an invalidation waited"
    );
    drop(writer);
    let rebuilt = rebuilding.await.expect("rebuild");
    let meanwhile = meanwhile.await.expect("second heartbeat");
    assert_ne!(rebuilt.generation, old.generation);
    assert_eq!(meanwhile.generation, rebuilt.generation);
}

/// A change to the orchestrator's own sensory ingress (playing, assigned
/// layers) rebuilds the view: its readiness is in the routes.
#[tokio::test]
async fn a_local_ingress_readiness_change_rebuilds_the_view() {
    let (orchestrator, _) = orchestrator_with_cluster("hv-ingress", 2, 1, 2).await;
    let view = orchestrator.current_heartbeat_view().await;
    let mut network = small_network("hv-ingress-net", false);
    let playing = lock_external_sensory_ingress(&network.external_sensory_ingress).playing;
    network.playing = !playing;
    lock_external_sensory_ingress(&network.external_sensory_ingress)
        .sync_network_metadata(&network);
    assert!(
        orchestrator
            .heartbeat_view
            .usable(
                heartbeat_view_refresh(),
                orchestrator.heartbeat_view.stamp()
            )
            .is_none()
    );
    let rebuilt = orchestrator.current_heartbeat_view().await;
    assert!(!Arc::ptr_eq(&view, &rebuilt));
}

/// Review regression: an orchestrator that did not run for 90 s (a VM
/// pause, SIGSTOP) wakes with every worker's last heartbeat 90 s old. The
/// eviction timer's overdue tick journals that stall before judging, so the
/// live workers are kept; judged without it, they would all be evicted.
#[tokio::test(start_paused = true)]
async fn a_stalled_orchestrator_does_not_evict_live_workers() {
    let stall = Duration::from_secs(90);
    let (orchestrator, nodes) = orchestrator_with_cluster("hv-stall", 3, 1, 2).await;
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let timer = {
        let orchestrator = orchestrator.clone();
        tokio::spawn(async move { orchestrator.run_eviction_judge(shutdown_rx).await })
    };
    for _ in 0..100 {
        if orchestrator
            .eviction_timer
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        orchestrator
            .eviction_timer
            .load(std::sync::atomic::Ordering::Relaxed)
    );

    // The stall: no heartbeat was taken for 90 s (the workers' heartbeats
    // wait in their sockets), and the timer's tick comes 89 s late.
    let last_heard = std::time::Instant::now()
        .checked_sub(stall + Duration::from_secs(2))
        .expect("an instant before the stall");
    let silenced = |orchestrator: &DistributedNode| {
        let orchestrator = orchestrator.clone();
        let nodes = nodes.clone();
        async move {
            let mut state = orchestrator.state.write().await;
            for node in &nodes {
                state.last_heartbeat.insert(node.clone(), last_heard);
            }
        }
    };
    silenced(&orchestrator).await;
    tokio::time::advance(stall).await;
    let now = std::time::Instant::now();
    for _ in 0..100 {
        if !orchestrator
            .state
            .stalls()
            .overlap(last_heard, now + Duration::from_secs(1))
            .0
            .is_zero()
        {
            break;
        }
        tokio::task::yield_now().await;
    }
    // The next tick judges, with the stall journaled.
    tokio::time::advance(eviction_judge_interval()).await;
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    {
        let state = orchestrator.state.read().await;
        for node in &nodes {
            assert!(
                state.nodes.contains_key(node),
                "{node} was evicted for the orchestrator's own stall"
            );
        }
        assert!(state.recently_evicted.is_empty());
        // Judged after the stall, and excused for it.
        assert_eq!(state.eviction_discounts.len(), nodes.len());
    }
    shutdown_tx.send(true).expect("stop the timer");
    timer.await.expect("timer");

    // The same silence with no stall journaled evicts every worker.
    let (control, _) = orchestrator_with_cluster("hv-stall", 3, 1, 2).await;
    silenced(&control).await;
    control.judge_silent_workers_now().await;
    assert!(control.state.read().await.nodes.is_empty());
}

/// `NM_HEARTBEAT_VIEW_CACHE=0` restores the behaviour before the view
/// cache in full: no eviction timer, and heartbeats judge evictions.
#[tokio::test]
async fn the_view_cache_rollback_judges_evictions_in_heartbeats() {
    let (orchestrator, nodes) = orchestrator_with_cluster("hv-legacy", 3, 1, 2).await;
    orchestrator
        .heartbeat_view
        .legacy
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let (_shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::time::timeout(
        Duration::from_secs(1),
        orchestrator.run_eviction_judge(shutdown_rx),
    )
    .await
    .expect("no eviction timer runs in the rollback");
    assert!(
        !orchestrator
            .eviction_timer
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    let silent_since = Instant::now()
        .checked_sub(peer_evict_after() + Duration::from_secs(5))
        .expect("an instant before the eviction window");
    orchestrator
        .state
        .write()
        .await
        .last_heartbeat
        .insert(nodes[2].clone(), silent_since);
    let response = heartbeat_with_view(&orchestrator, &nodes[0], 0).await;
    assert_eq!(response.view_generation, 0);
    assert!(!response.view_unchanged);
    assert!(
        !orchestrator
            .state
            .read()
            .await
            .nodes
            .contains_key(&nodes[2])
    );
}
