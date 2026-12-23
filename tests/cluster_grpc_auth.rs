// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AARNN_RUST-G03: the `DistributedNeuromorphic` listener refuses control
//! RPCs that carry no cluster credential.
//!
//! Each test serves a real orchestrator node through
//! `cluster_auth::ClusterAuthService`, the wrapper `start_distributed` uses,
//! and calls it over loopback gRPC.

use aarnn_rust::cluster_auth::{ClusterAuthPolicy, ClusterAuthService};
use aarnn_rust::distributed::DistributedNode;
use aarnn_rust::distributed::proto::distributed_neuromorphic_client::DistributedNeuromorphicClient;
use aarnn_rust::distributed::proto::distributed_neuromorphic_server::DistributedNeuromorphicServer;
use aarnn_rust::distributed::proto::{
    ConfigUpdate, ControlUpdate, GaEvaluationRequest, JoinRequest, NetworkUpdateRequest,
    StatusRequest, control_update, network_update_request,
};
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Channel;
use tonic::{Code, Request};

struct Served {
    client: DistributedNeuromorphicClient<Channel>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl Drop for Served {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

/// Serves an orchestrator node, wrapped in `ClusterAuthService` when a
/// policy is given (as `start_distributed` does) or bare as on main.
async fn serve_orchestrator_with(policy: Option<ClusterAuthPolicy>) -> Served {
    let node = DistributedNode::new("orchestrator-auth-test".to_owned(), true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind orchestrator listener");
    let addr = listener.local_addr().expect("listener address");
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = DistributedNeuromorphicServer::new(node);
    let mut builder = tonic::transport::Server::builder();
    let router = match policy {
        Some(policy) => builder.add_service(ClusterAuthService::new(server, Arc::new(policy))),
        None => builder.add_service(server),
    };
    tokio::spawn(async move {
        router
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                let _ = shutdown_rx.await;
            })
            .await
            .expect("serve orchestrator");
    });
    let client = DistributedNeuromorphicClient::connect(format!("http://{addr}"))
        .await
        .expect("connect to orchestrator");
    Served {
        client,
        shutdown: Some(shutdown_tx),
    }
}

async fn serve_orchestrator(policy: ClusterAuthPolicy) -> Served {
    serve_orchestrator_with(Some(policy)).await
}

fn with_bearer<T>(message: T, token: Option<&str>) -> Request<T> {
    let mut request = Request::new(message);
    if let Some(token) = token {
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
    }
    request
}

fn load_network(network_id: &str) -> NetworkUpdateRequest {
    NetworkUpdateRequest {
        network_id: network_id.to_owned(),
        update: Some(network_update_request::Update::Config(ConfigUpdate {
            config_json: b"{}".to_vec(),
            neuron_model: String::new(),
            learning_rule: String::new(),
        })),
    }
}

fn start_network(network_id: &str) -> NetworkUpdateRequest {
    NetworkUpdateRequest {
        network_id: network_id.to_owned(),
        update: Some(network_update_request::Update::Control(ControlUpdate {
            action: control_update::Action::Start as i32,
            reason: String::new(),
        })),
    }
}

fn join(node_id: &str) -> JoinRequest {
    JoinRequest {
        node_id: node_id.to_owned(),
        address: "127.0.0.1:9".to_owned(),
        ..JoinRequest::default()
    }
}

fn ga_run() -> GaEvaluationRequest {
    GaEvaluationRequest {
        config_json: "{}".to_owned(),
        sim_time_ms: 1.0,
        seed: 7,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shared_bearer_refuses_unauthenticated_control_rpcs() {
    let mut served = serve_orchestrator(ClusterAuthPolicy::from_parts(
        false,
        Some("cluster-token"),
        false,
    ))
    .await;
    let client = &mut served.client;
    for token in [None, Some("wrong-token")] {
        let refused = [
            client
                .update_network(with_bearer(load_network("n1"), token))
                .await
                .map(drop),
            client
                .update_network(with_bearer(start_network("n1"), token))
                .await
                .map(drop),
            client
                .join(with_bearer(join("rogue"), token))
                .await
                .map(drop),
            client
                .run_ga_evaluation(with_bearer(ga_run(), token))
                .await
                .map(drop),
            client
                .get_system_status(with_bearer(StatusRequest {}, token))
                .await
                .map(drop),
        ];
        for (index, result) in refused.into_iter().enumerate() {
            let status = result.expect_err("unauthenticated call must be refused");
            assert_eq!(
                status.code(),
                Code::Unauthenticated,
                "call {index} with {token:?}: {status}"
            );
        }
    }

    // The same orchestrator serves callers that hold the bearer.
    client
        .get_system_status(with_bearer(StatusRequest {}, Some("cluster-token")))
        .await
        .expect("status with the cluster bearer");
    let joined = client
        .join(with_bearer(join("worker-1"), Some("cluster-token")))
        .await;
    assert!(
        joined
            .as_ref()
            .err()
            .is_none_or(|status| status.code() != Code::Unauthenticated),
        "an authenticated join must reach the handler: {joined:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn default_policy_serves_same_host_callers() {
    // No credential configured: loopback callers (single-host development
    // and the bundled run scripts) are still served. Remote callers are
    // refused; `cluster_auth` unit tests cover that decision.
    let mut served = serve_orchestrator(ClusterAuthPolicy::from_parts(false, None, false)).await;
    served
        .client
        .get_system_status(Request::new(StatusRequest {}))
        .await
        .expect("loopback status");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bare_service_accepted_unauthenticated_control_rpcs() {
    // The listener as served before AARNN_RUST-G03: no wrapper. An
    // unauthenticated caller reaches the UpdateNetwork and Join handlers.
    // The tests above refuse the same calls through `ClusterAuthService`.
    let mut served = serve_orchestrator_with(None).await;
    for result in [
        served
            .client
            .update_network(Request::new(start_network("n1")))
            .await
            .map(drop),
        served
            .client
            .join(Request::new(join("rogue")))
            .await
            .map(drop),
    ] {
        assert!(
            result
                .as_ref()
                .err()
                .is_none_or(|status| status.code() != Code::Unauthenticated),
            "the bare service has no authentication: {result:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rollout_mode_serves_callers_without_the_bearer() {
    // Phase 1 of a rolling upgrade: NM_ORCHESTRATOR_BEARER_TOKEN and
    // NM_INSECURE_TRUSTED_NETWORK=1 together. Processes that predate the
    // bearer keep working (they send none) while upgraded ones attach it;
    // removing the flag (phase 2) enforces it, as the first test shows.
    let mut served = serve_orchestrator(ClusterAuthPolicy::from_parts(
        false,
        Some("cluster-token"),
        true,
    ))
    .await;
    for token in [None, Some("wrong-token"), Some("cluster-token")] {
        served
            .client
            .get_system_status(with_bearer(StatusRequest {}, token))
            .await
            .unwrap_or_else(|status| panic!("status with {token:?}: {status}"));
        let joined = served
            .client
            .join(with_bearer(join("worker-1"), token))
            .await;
        assert!(
            joined
                .as_ref()
                .err()
                .is_none_or(|status| status.code() != Code::Unauthenticated),
            "rollout mode must not refuse a join with {token:?}: {joined:?}"
        );
    }
}
