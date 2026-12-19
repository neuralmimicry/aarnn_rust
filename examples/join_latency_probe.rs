// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Offline probe: how long does a worker's `Join` take on an orchestrator
//! that holds a large startup snapshot?
//!
//! Registers the snapshot the way the orchestrator's startup does (network
//! status plus the held checkpoint), then joins `--workers` workers one after
//! another. Each joining worker reports a locally preloaded copy of the
//! network with no applied load (`load_fingerprint` 0), as a restarted
//! worker does. Prints every join's latency against the worker's default
//! 8 s RPC timeout (`NM_ORCHESTRATOR_RPC_TIMEOUT_MS`), then the time of one
//! periodic placement pass and how many LoadNetwork commands are queued.
//!
//! Usage:
//!   cargo run --release --no-default-features --features parallel,growth3d,morpho \
//!     --example join_latency_probe -- --snapshot latest.snapshot.json --workers 6

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use aarnn_rust::distributed::proto::distributed_neuromorphic_server::DistributedNeuromorphic;
use aarnn_rust::distributed::proto::{JoinRequest, NetworkResources, NetworkStatus, Resources};
use aarnn_rust::distributed::{DistributedNode, HeldNetworkPayload};

const NETWORK_ID: &str = "neuralmimicry-shared-snn";

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut snapshot = None;
    let mut workers = 6usize;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--snapshot" => snapshot = it.next(),
            "--workers" => workers = it.next().and_then(|v| v.parse().ok()).unwrap_or(6),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let Some(path) = snapshot else {
        eprintln!("--snapshot is required");
        std::process::exit(2);
    };
    let metadata =
        aarnn_rust::runner::decode_snapshot_metadata_from_path(std::path::Path::new(&path))
            .expect("snapshot metadata");
    let snapshot_json = std::fs::read_to_string(&path).expect("read snapshot");
    let cfg = metadata.net;
    println!(
        "snapshot {} MB, {} hidden layers",
        snapshot_json.len() / (1024 * 1024),
        cfg.num_hidden_layers
    );
    // The fixed per-pass cost: every placement pass decodes the held
    // checkpoint's metadata while it holds the orchestrator state lock.
    let t = Instant::now();
    let _ = aarnn_rust::runner::decode_snapshot_metadata_with_profile_backfill(&snapshot_json);
    println!(
        "metadata decode of the held snapshot: {:.2}s",
        t.elapsed().as_secs_f64()
    );

    // Prepared before the state lock is taken, as the orchestrator does: a
    // large checkpoint takes seconds to parse.
    let held = Arc::new(HeldNetworkPayload::prepare(snapshot_json));
    let node = DistributedNode::new("orchestrator".to_string(), true);
    {
        let mut state = node.state.write().await;
        state.network_registry.insert(
            NETWORK_ID.to_string(),
            NetworkStatus {
                network_id: NETWORK_ID.to_string(),
                current_dt: 1.0,
                num_layers: (cfg.num_hidden_layers + 1) as u32,
                desired_aarnn_depth: cfg.aarnn_layer_depth as u32,
                config_json: serde_json::to_string(&cfg).expect("config json"),
                neuron_model: "aarnn".to_string(),
                learning_rule: "aarnn".to_string(),
                playing: true,
                ..Default::default()
            },
        );
        state
            .network_snapshots
            .insert_held(NETWORK_ID.to_string(), held);
    }

    let resources = Resources {
        cpu_usage: 10.0,
        total_ram: 64 << 30,
        available_ram: 32 << 30,
        capacity_score: 1.0,
        desired_dt: 1.0,
        ..Default::default()
    };
    for i in 0..workers {
        let node_id = format!("native-w{i}");
        let request = JoinRequest {
            node_id: node_id.clone(),
            address: format!("127.0.0.1:{}", 60000 + i),
            resources: Some(resources.clone()),
            network_resources: HashMap::from([(
                NETWORK_ID.to_string(),
                NetworkResources {
                    num_neurons: 215,
                    layer_neuron_counts: HashMap::from([(0, 70), (1, 70), (2, 75)]),
                    avg_step_time_ms: 2.0,
                    load_fingerprint: 0,
                    ..Default::default()
                },
            )]),
            stable_executors: Vec::new(),
            stable_executor_capabilities: Vec::new(),
        };
        let t = Instant::now();
        let result = node.join(tonic::Request::new(request)).await;
        let elapsed = t.elapsed();
        println!(
            "join {node_id}: {:.2}s ({}) {}",
            elapsed.as_secs_f64(),
            if elapsed > Duration::from_secs(8) {
                "exceeds the worker's 8 s RPC timeout"
            } else {
                "within the 8 s RPC timeout"
            },
            if result.is_ok() { "ok" } else { "error" }
        );
    }
    let t = Instant::now();
    node.rebalance_networks().await;
    println!("periodic placement pass: {:.2}s", t.elapsed().as_secs_f64());
    let state = node.state.read().await;
    let queued = state
        .pending_commands
        .values()
        .flatten()
        .filter(|c| c.network_id == NETWORK_ID && !c.config_json.is_empty())
        .count();
    println!("queued LoadNetwork commands for {NETWORK_ID}: {queued}");
}
