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
    /// The longest time each network's step count stood still.
    longest_stall: Vec<Duration>,
}

impl StepWindow {
    fn report(&self, label: &str) -> String {
        format!(
            "{label} ({:.2} s): steps/s {:?}, longest stall (ms) {:?}",
            self.elapsed.as_secs_f64(),
            self.rates
                .iter()
                .map(|rate| (rate * 10.0).round() / 10.0)
                .collect::<Vec<_>>(),
            self.longest_stall
                .iter()
                .map(|stall| ms(*stall).round())
                .collect::<Vec<_>>()
        )
    }
}

/// Awaits `work` while sampling the networks' step counts every 5 ms. A
/// network held up by the work (a lock it holds, a thread it occupies)
/// stands still for as long as that part of the work lasts; one that only
/// shares the CPU with it keeps stepping, more slowly. A network whose lock
/// is taken is skipped for that sample, so the sampler never waits on it.
async fn watch_steps<T>(
    worker: &DistributedNode,
    ids: &[String],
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
    for (index, at) in changed_at.iter().enumerate() {
        longest_stall[index] = longest_stall[index].max(now - *at);
    }
    let rates = counts
        .iter()
        .zip(&first)
        .map(|(after, before)| (after - before) as f64 / elapsed.as_secs_f64())
        .collect();
    (
        out,
        StepWindow {
            elapsed,
            rates,
            longest_stall,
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
        tokio::spawn(tokio::time::sleep(Duration::from_secs(2))),
    )
    .await;
    let ((), off_node) = watch_steps(&worker, &ids, import_off_the_node(payload.clone())).await;

    let import_started = Instant::now();
    let ((), load) = {
        let worker_for_load = worker.clone();
        let payload = payload.clone();
        let large_id = large_id.clone();
        watch_steps(
            &worker,
            &ids,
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
    let late_while_large_steps = {
        let since = Instant::now();
        tokio::time::sleep(Duration::from_secs(1)).await;
        lateness
            .lock()
            .expect("lateness")
            .iter()
            .filter(|(at, _)| *at >= since)
            .map(|(_, late)| *late)
            .collect::<Vec<_>>()
    };

    let _ = shutdown_tx.send(true);
    supervisor.await.expect("supervisor");
    heartbeat.await.expect("heartbeat");
    for id in &ids {
        test_hooks::set_step_hold(id, None);
    }

    // Longer than any step on a loaded machine (the import done outside
    // the node shows how long those get), far shorter than the import.
    let stall_bound = Duration::from_millis(250).max(
        off_node
            .longest_stall
            .iter()
            .max()
            .copied()
            .unwrap_or_default()
            * 4,
    );
    eprintln!(
        "[nonblocking] {:.1} MB checkpoint; stall bound {:.0} ms\n  {}\n  {}\n  {}\n  {}\n  heartbeat lateness during the load p99 {:.1} ms max {:.1} ms (n={}); beside the large network p99 {:.1} ms",
        payload_mb,
        ms(stall_bound),
        baseline.report("baseline"),
        off_node.report("import outside the node"),
        load.report("LoadNetwork"),
        in_lock.report("import holding network 0's lock (a regression)"),
        ms(percentile(&import_lateness, 0.99)),
        ms(percentile(&import_lateness, 1.0)),
        import_lateness.len(),
        ms(percentile(&late_while_large_steps, 0.99)),
    );
    anyhow::ensure!(
        load.elapsed >= Duration::from_millis(500),
        "the import was too short ({:?}) to show anything",
        load.elapsed
    );
    // The bound would catch an import that holds a network up.
    anyhow::ensure!(
        in_lock.longest_stall[0] > stall_bound,
        "an import holding a network's lock stalled it only {:.0} ms (bound {:.0} ms): the measurement lost its sensitivity",
        ms(in_lock.longest_stall[0]),
        ms(stall_bound)
    );
    for (index, stall) in load.longest_stall.iter().enumerate() {
        anyhow::ensure!(
            *stall <= stall_bound,
            "network {index} stood still for {:.0} ms during the LoadNetwork (bound {:.0} ms): the load held it up",
            ms(*stall),
            ms(stall_bound)
        );
    }
    for (index, (during, beside)) in load.rates.iter().zip(&off_node.rates).enumerate() {
        // Against the slower of the two windows without the load: the
        // machine's own load moves both.
        let reference = beside.min(baseline.rates[index]);
        anyhow::ensure!(
            *during >= reference * 0.9,
            "network {index} stepped {during:.1}/s during the LoadNetwork, {beside:.1}/s beside the same import outside the node, {:.1}/s before",
            baseline.rates[index]
        );
        // The import pool's share of the CPU (half the threads, niced)
        // cannot take most of a step's time, which is mostly its hold.
        anyhow::ensure!(
            *during >= baseline.rates[index] * 0.5,
            "network {index} stepped {during:.1}/s during the LoadNetwork, {:.1}/s before it: the import took the CPU from the steps",
            baseline.rates[index]
        );
    }
    anyhow::ensure!(!import_lateness.is_empty(), "no heartbeat during the load");
    anyhow::ensure!(
        percentile(&import_lateness, 0.99) < Duration::from_millis(100),
        "heartbeat timer up to {:.1} ms late during the import",
        ms(percentile(&import_lateness, 0.99))
    );
    anyhow::ensure!(
        percentile(&late_while_large_steps, 0.99) < Duration::from_millis(100),
        "heartbeat timer up to {:.1} ms late beside the large network's steps",
        ms(percentile(&late_while_large_steps, 0.99))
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
