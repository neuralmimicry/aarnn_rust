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
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn slow_steps_never_starve_heartbeats_rpcs_or_spike_receive() {
    let hold = Duration::from_millis(250);
    let window = Duration::from_secs(3);
    let measured = measure_control_plane(SimExecutor::Threads, "nb-threads", 4, hold, window).await;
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
        assert!(!samples.is_empty(), "no {name} samples");
        let p99 = percentile(samples, 0.99);
        assert!(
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
        assert!(
            *steps * 10 >= expected * 6,
            "a slowed network took {steps} steps, expected about {expected}"
        );
    }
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

/// Loading a network never slows the ones already stepping (owner rule,
/// 15 Dec) and never delays the heartbeat loop: three networks step while a
/// large checkpoint goes through the real `LoadNetwork` path (decode and
/// import on the import pool, swap-in), then the new network starts
/// stepping beside them.
///
/// Each step also holds its thread for 15 ms, as a longer step does, so the
/// step rate shows waiting (a lock, a starved runtime) rather than the CPU
/// share the niced import pool takes on a busy test machine.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_import_never_slows_the_networks_already_stepping() {
    use proto::network_command::CommandType;

    let payload = large_checkpoint_json();
    let payload_mb = payload.len() as f64 / 1e6;
    let worker = DistributedNode::new("nb-import-worker".to_owned(), false);
    let ids = (0..3)
        .map(|index| format!("nb-import-{index}"))
        .collect::<Vec<_>>();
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

    let baseline_window = Duration::from_secs(2);
    let before = steps_of(&worker, &ids).await;
    let baseline_started = Instant::now();
    tokio::time::sleep(baseline_window).await;
    let after = steps_of(&worker, &ids).await;
    let baseline_elapsed = baseline_started.elapsed().as_secs_f64();
    let baseline_rates = after
        .iter()
        .zip(&before)
        .map(|(after, before)| (after - before) as f64 / baseline_elapsed)
        .collect::<Vec<_>>();

    let import_started = Instant::now();
    let before = steps_of(&worker, &ids).await;
    let load = {
        let worker = worker.clone();
        tokio::spawn(async move {
            worker
                .handle_command(NetworkCommand {
                    r#type: CommandType::LoadNetwork as i32,
                    network_id: "nb-import-large".to_owned(),
                    config_json: payload.into_bytes(),
                    neuron_model: "aarnn".to_owned(),
                    learning_rule: "aarnn".to_owned(),
                    ..Default::default()
                })
                .await
        })
    };
    load.await.expect("load task");
    let import_elapsed = import_started.elapsed();
    let after = steps_of(&worker, &ids).await;
    let import_rates = after
        .iter()
        .zip(&before)
        .map(|(after, before)| (after - before) as f64 / import_elapsed.as_secs_f64())
        .collect::<Vec<_>>();
    let import_lateness = lateness
        .lock()
        .expect("lateness")
        .iter()
        .filter(|(at, _)| *at >= import_started)
        .map(|(_, late)| *late)
        .collect::<Vec<_>>();
    assert!(
        worker
            .state
            .read()
            .await
            .networks
            .contains_key("nb-import-large"),
        "the large network was not loaded"
    );

    // The new network steps beside the others.
    worker
        .handle_command(NetworkCommand {
            r#type: CommandType::Start as i32,
            network_id: "nb-import-large".to_owned(),
            ..Default::default()
        })
        .await;
    let large = vec!["nb-import-large".to_owned()];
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

    eprintln!(
        "[nonblocking] import of a {:.1} MB checkpoint took {:.2} s; step rates (steps/s) before {:?}, during {:?}; heartbeat lateness during import p99 {:.1} ms max {:.1} ms (n={}); beside the large network p99 {:.1} ms",
        payload_mb,
        import_elapsed.as_secs_f64(),
        baseline_rates
            .iter()
            .map(|r| (r * 10.0).round() / 10.0)
            .collect::<Vec<_>>(),
        import_rates
            .iter()
            .map(|r| (r * 10.0).round() / 10.0)
            .collect::<Vec<_>>(),
        ms(percentile(&import_lateness, 0.99)),
        ms(percentile(&import_lateness, 1.0)),
        import_lateness.len(),
        ms(percentile(&late_while_large_steps, 0.99)),
    );
    assert!(
        import_elapsed >= Duration::from_millis(500),
        "the import was too short ({import_elapsed:?}) to show anything"
    );
    for (during, baseline) in import_rates.iter().zip(&baseline_rates) {
        assert!(
            *during >= baseline * 0.9,
            "a network slowed from {baseline:.1} to {during:.1} steps/s during the import"
        );
    }
    assert!(!import_lateness.is_empty());
    assert!(
        percentile(&import_lateness, 0.99) < Duration::from_millis(100),
        "heartbeat timer up to {:.1} ms late during the import",
        ms(percentile(&import_lateness, 0.99))
    );
    assert!(
        percentile(&late_while_large_steps, 0.99) < Duration::from_millis(100),
        "heartbeat timer up to {:.1} ms late beside the large network's steps",
        ms(percentile(&late_while_large_steps, 0.99))
    );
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
