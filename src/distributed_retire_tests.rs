// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Retiring a network (`ControlUpdate.Action.RETIRE`): a confirmed central
//! backup first, then the tombstone, the unloads and the orchestrator
//! forgetting it; a restart or a worker report never brings it back, and a
//! new release of the same id starts fresh beside the archived generation.

use super::central_backup_tests::{
    backup_owner, deliver_load, orchestrator_with_backups, register_network, temp_root, worker_join,
};
use super::*;
use crate::central_backup::{
    BackupEntry, OwnerBackupConfig, RETIRED_ARCHIVE_DIR, RETIRED_FILE, ReleaseIdentity,
    RetiredNetwork,
};
use proto::distributed_neuromorphic_server::DistributedNeuromorphic;
use std::path::Path;

const OLD_SOURCE: &str = "770f3b162872295ec2bf92460225bf433ce7b9b7a16f1b9725998ce3b4c3ad3b";
const NEW_SOURCE: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// The control bearer the test orchestrators are configured with.
const BEARER: &str = "retire-test-bearer";

/// Configure `node`'s control bearer (as NM_ORCHESTRATOR_BEARER_TOKEN
/// does), whatever this process's environment holds.
fn with_bearer(node: &DistributedNode) {
    node.control_auth
        .set_credentials(crate::control_auth::ControlCredentials::new(
            [BEARER],
            false,
        ));
}

fn control_request(
    network_id: &str,
    action: proto::control_update::Action,
    reason: &str,
    authorization: Option<&str>,
) -> Request<NetworkUpdateRequest> {
    let mut request = Request::new(NetworkUpdateRequest {
        network_id: network_id.to_owned(),
        update: Some(proto::network_update_request::Update::Control(
            proto::ControlUpdate {
                action: action as i32,
                reason: reason.to_owned(),
            },
        )),
    });
    if let Some(authorization) = authorization {
        request
            .metadata_mut()
            .insert("authorization", authorization.parse().expect("metadata"));
    }
    request
}

/// A retire carrying the test bearer, as the CLI sends it.
fn retire_request(network_id: &str, reason: &str) -> Request<NetworkUpdateRequest> {
    control_request(
        network_id,
        proto::control_update::Action::Retire,
        reason,
        Some(&format!("Bearer {BEARER}")),
    )
}

fn unload_type() -> i32 {
    proto::network_command::CommandType::UnloadNetwork as i32
}

/// Network `net` placed on its owner qc02 (which runs the load issued to
/// it), with one owner backup in the store, a warm copy on qc03 and a stray
/// copy qc04 reports. Returns the orchestrator, the owner and the backup.
async fn running_network(root: &Path) -> (DistributedNode, DistributedNode, BackupEntry) {
    let orchestrator = orchestrator_with_backups(root).await;
    with_bearer(&orchestrator);
    let (_, payload) = fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
        .expect("fresh snapshot");
    register_network(&orchestrator, "net", &payload, 1, &["qc02"], &[]).await;
    orchestrator.rebalance_networks().await;
    let owner = DistributedNode::new("qc02".to_owned(), false);
    deliver_load(&orchestrator, &owner, "qc02", "net").await;
    let layers = owned_layers(&orchestrator, "qc02").await;
    let entry = backup_owner(&orchestrator, &owner, "net", "qc02", &layers).await;
    {
        let mut state = orchestrator.state.write().await;
        state
            .network_registry
            .get_mut("net")
            .expect("registered")
            .distribution
            .insert(
                "qc03".to_owned(),
                LayerRange {
                    layers: Vec::new(),
                    layer_neuron_counts: HashMap::new(),
                    backup_layers: layers.clone(),
                },
            );
        state
            .network_runtime_metrics
            .entry("net".to_owned())
            .or_default()
            .insert("qc04".to_owned(), NetworkResources::default());
    }
    (orchestrator, owner, entry)
}

/// The layers of `net` the placement gave `node_id` (a fresh network has
/// several execution layers, all on its one owner here).
async fn owned_layers(orchestrator: &DistributedNode, node_id: &str) -> Vec<u32> {
    let layers = orchestrator.state.read().await.network_registry["net"].distribution[node_id]
        .layers
        .clone();
    assert!(!layers.is_empty(), "{node_id} owns layers of net");
    layers
}

/// Point the orchestrator at a port nothing listens on for `node_id`: its
/// final backup fails at once.
async fn unreachable(orchestrator: &DistributedNode, node_id: &str) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    drop(listener);
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert(node_id.to_owned(), address);
}

/// Serve `node` over gRPC as every node does; the orchestrator reaches
/// `node_id` there.
async fn serve(
    orchestrator: &DistributedNode,
    node: &DistributedNode,
    node_id: &str,
) -> tokio::sync::oneshot::Sender<()> {
    use tokio_stream::wrappers::TcpListenerStream;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let (shutdown, stop) = tokio::sync::oneshot::channel::<()>();
    let served = node.clone();
    tokio::spawn(async move {
        let _ = tonic::transport::Server::builder()
            .add_service(distributed_grpc_service(served))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async move {
                let _ = stop.await;
            })
            .await;
    });
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert(node_id.to_owned(), address);
    shutdown
}

fn tombstone(root: &Path, network_id: &str) -> RetiredNetwork {
    let path = crate::central_backup::tombstone_path(root, network_id);
    serde_json::from_slice(&std::fs::read(&path).expect("tombstone written")).expect("tombstone")
}

fn file_names(directory: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(directory)
        .expect("directory")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn queued_for(state: &NodeState, node_id: &str, network_id: &str) -> Vec<i32> {
    state
        .pending_commands
        .get(node_id)
        .into_iter()
        .flatten()
        .filter(|pending| pending.network_id == network_id)
        .map(|pending| pending.r#type)
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retire_takes_a_final_backup_unloads_every_holder_and_writes_its_tombstone() {
    let root = temp_root("retire-final");
    let (orchestrator, owner, entry) = running_network(&root).await;
    let layers = entry.layers.clone();
    let shutdown = serve(&orchestrator, &owner, "qc02").await;
    let files_before = file_names(&crate::central_backup::network_dir(&root, "net"));

    let response = orchestrator
        .update_network(retire_request("net", "placeholder, not the connectome"))
        .await
        .expect("retired")
        .into_inner();
    let _ = shutdown.send(());
    assert!(response.success);
    let retirement = response.retirement.expect("a retirement");
    assert_eq!(
        retirement.backup_used,
        crate::central_backup::RETIRE_BACKUP_FINAL,
        "the owner was reached: its final backup confirmed the network ({})",
        response.detail
    );
    assert!(retirement.last_backup_seq >= entry.seq);
    assert!(!retirement.already_retired);
    assert_eq!(
        retirement.unloaded_nodes,
        vec!["qc02".to_owned(), "qc03".to_owned(), "qc04".to_owned()],
        "the owner, the warm copy and the node reporting a copy"
    );

    {
        let state = orchestrator.state.read().await;
        for node_id in ["qc02", "qc03", "qc04"] {
            assert_eq!(
                queued_for(&state, node_id, "net"),
                vec![unload_type()],
                "{node_id} is sent exactly one UnloadNetwork, nothing else"
            );
        }
        assert!(!state.network_registry.contains_key("net"));
        assert!(state.network_snapshots.held("net").is_none());
        assert!(!state.network_runtime_metrics.contains_key("net"));
        assert!(!state.network_expected_load_fingerprints.contains_key("net"));
        assert!(!state.primary_assigned_at.contains_key("net"));
        assert!(
            state
                .nodes
                .values()
                .all(|node| !node.network_resources.contains_key("net"))
        );
        let store = state.owner_backups.as_ref().expect("store");
        assert!(store.is_retired("net"));
        assert!(!store.catalogs.contains_key("net"));
        assert!(!store.load_sources.contains_key("net"));
        assert!(!store.desired.contains_key("net"));
        assert!(!state.auto_registers("net"));
    }

    let written = tombstone(&root, "net");
    assert_eq!(written.network_id, "net");
    assert!(written.retired_at_ms > 0);
    assert_eq!(written.reason, "placeholder, not the connectome");
    assert_eq!(
        written.backup_used,
        crate::central_backup::RETIRE_BACKUP_FINAL
    );
    assert_eq!(written.last_backup_seq, retirement.last_backup_seq);
    assert_eq!(written.last_backup_sha256, retirement.last_backup_sha256);
    assert_eq!(written.last_backup_sha256.len(), 64);
    assert_eq!(
        written.source_sha256, None,
        "registered from a worker's report: its source is unknown"
    );
    assert_eq!(written.restore_points.len(), 1);
    assert_eq!(written.restore_points[0].layers, layers);
    assert!(
        retirement
            .tombstone_path
            .ends_with(&format!("net/{RETIRED_FILE}"))
    );
    // Nothing was deleted: every file is still there, beside the tombstone.
    let files_after = file_names(&crate::central_backup::network_dir(&root, "net"));
    for name in &files_before {
        assert!(files_after.contains(name), "{name} is kept");
    }
    assert!(files_after.contains(&RETIRED_FILE.to_owned()));

    // The owner applies its unload as any release does.
    let unload = orchestrator.state.write().await.pending_commands["qc02"][0]
        .command()
        .clone();
    owner.handle_command(unload).await;
    assert!(!owner.state.read().await.networks.contains_key("net"));

    // A second retire answers from the tombstone and changes nothing.
    let again = orchestrator
        .update_network(retire_request("net", "again"))
        .await
        .expect("already retired")
        .into_inner()
        .retirement
        .expect("a retirement");
    assert!(again.already_retired);
    assert_eq!(
        tombstone(&root, "net").reason,
        "placeholder, not the connectome"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_retired_network_stays_retired_across_a_restart_and_worker_reports() {
    let root = temp_root("retire-restart");
    let (orchestrator, owner, entry) = running_network(&root).await;
    unreachable(&orchestrator, "qc02").await;
    let retirement = orchestrator
        .update_network(retire_request("net", ""))
        .await
        .expect("retired from its latest confirmed backup")
        .into_inner()
        .retirement
        .expect("a retirement");
    assert_eq!(
        retirement.backup_used,
        crate::central_backup::RETIRE_BACKUP_LATEST,
        "no final backup could be taken: the newest confirmed one was used"
    );
    assert_eq!(retirement.last_backup_seq, entry.seq);
    assert_eq!(retirement.last_backup_sha256, entry.sha256);
    assert_eq!(tombstone(&root, "net").reason, "retired by an operator");
    drop(orchestrator);

    // A restart neither loads its catalog nor restores it.
    let config = OwnerBackupConfig::with_root(root.clone());
    let (catalogs, _) = crate::central_backup::load_catalogs(&root);
    assert!(catalogs.iter().all(|catalog| catalog.network_id != "net"));
    assert!(crate::central_backup::startup_restore_path(&config, "net").is_err());
    let restarted = orchestrator_with_backups(&root).await;
    {
        let state = restarted.state.read().await;
        let store = state.owner_backups.as_ref().expect("store");
        assert!(store.is_retired("net"));
        assert!(!store.catalogs.contains_key("net"));
        assert!(state.placement_settle_nodes().is_empty());
    }

    // Its owner, which still runs it, rejoins reporting it beside another
    // network: the other registers, the retired one does not, and the
    // owner is told to unload it.
    let mut join = worker_join("qc02", "net");
    join.network_resources
        .insert("other".to_owned(), NetworkResources::default());
    restarted.join(Request::new(join)).await.expect("joined");
    {
        let state = restarted.state.read().await;
        assert!(state.network_registry.contains_key("other"));
        assert!(!state.network_registry.contains_key("net"));
        assert!(!state.network_runtime_metrics.contains_key("net"));
        assert_eq!(queued_for(&state, "qc02", "net"), vec![unload_type()]);
    }
    // Every heartbeat that still reports it is refused again; the unload is
    // delivered and applied.
    let heartbeat = || HeartbeatRequest {
        node_id: "qc02".to_owned(),
        resources: Some(Resources::default()),
        network_resources: HashMap::from([("net".to_owned(), NetworkResources::default())]),
        ..Default::default()
    };
    let delivered = restarted
        .heartbeat(Request::new(heartbeat()))
        .await
        .expect("heartbeat")
        .into_inner()
        .commands
        .into_iter()
        .filter(|command| command.network_id == "net")
        .collect::<Vec<_>>();
    assert_eq!(
        delivered
            .iter()
            .map(|command| command.r#type)
            .collect::<Vec<_>>(),
        vec![unload_type()]
    );
    for command in delivered {
        owner.handle_command(command).await;
    }
    assert!(!owner.state.read().await.networks.contains_key("net"));
    restarted
        .heartbeat(Request::new(heartbeat()))
        .await
        .expect("heartbeat");
    let state = restarted.state.read().await;
    assert!(!state.network_registry.contains_key("net"));
    assert!(!state.network_runtime_metrics.contains_key("net"));
    assert!(
        queued_for(&state, "qc02", "net").len() <= 1,
        "at most one unload is queued at a time"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_retire_without_a_confirmed_backup_is_refused_and_changes_nothing() {
    let root = temp_root("retire-refused");
    let orchestrator = orchestrator_with_backups(&root).await;
    with_bearer(&orchestrator);
    let (_, payload) = fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
        .expect("fresh snapshot");
    register_network(&orchestrator, "net", &payload, 1, &["qc02"], &[]).await;
    orchestrator.rebalance_networks().await;
    let owner = DistributedNode::new("qc02".to_owned(), false);
    deliver_load(&orchestrator, &owner, "qc02", "net").await;
    unreachable(&orchestrator, "qc02").await;
    let unchanged = |state: &NodeState| {
        assert!(state.network_registry.contains_key("net"));
        assert!(!state.network_retired("net"));
        assert!(
            !queued_for(state, "qc02", "net").contains(&unload_type()),
            "no node is sent an unload"
        );
        assert!(!crate::central_backup::tombstone_path(&root, "net").exists());
    };

    // No backup, and none can be taken.
    let refused = orchestrator
        .update_network(retire_request("net", ""))
        .await
        .expect_err("refused");
    assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
    assert!(
        refused.message().contains("no confirmed owner backup"),
        "{}",
        refused.message()
    );
    unchanged(&*orchestrator.state.read().await);

    // A backup whose file no longer matches its catalog entry confirms
    // nothing either.
    let layers = owned_layers(&orchestrator, "qc02").await;
    let entry = backup_owner(&orchestrator, &owner, "net", "qc02", &layers).await;
    let path = crate::central_backup::entry_path(&root, "net", &entry);
    let mut damaged = std::fs::read(&path).expect("backup file");
    damaged.extend_from_slice(b"  ");
    std::fs::write(&path, damaged).expect("damage the file");
    let refused = orchestrator
        .update_network(retire_request("net", ""))
        .await
        .expect_err("refused");
    assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
    assert!(
        refused.message().contains("not confirmed"),
        "{}",
        refused.message()
    );
    unchanged(&*orchestrator.state.read().await);

    // Without the owner backups there is nothing to confirm it with.
    let plain = DistributedNode::new("orch".to_owned(), true);
    with_bearer(&plain);
    plain.state.write().await.network_registry.insert(
        "net".to_owned(),
        NetworkStatus {
            network_id: "net".to_owned(),
            ..Default::default()
        },
    );
    let refused = plain
        .update_network(retire_request("net", ""))
        .await
        .expect_err("refused");
    assert_eq!(refused.code(), tonic::Code::FailedPrecondition);
    assert!(refused.message().contains("NM_OWNER_BACKUP_DIR"));
    assert!(
        plain
            .state
            .read()
            .await
            .network_registry
            .contains_key("net")
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_new_release_moves_the_retired_generation_aside_and_starts_fresh() {
    let root = temp_root("retire-release");
    let (orchestrator, _owner, _) = running_network(&root).await;
    // It was registered from a spec declaring its source.
    orchestrator.state.write().await.release_identities.insert(
        "net".to_owned(),
        ReleaseIdentity {
            source_sha256: Some(OLD_SOURCE.to_owned()),
            prepared_sha256: None,
        },
    );
    unreachable(&orchestrator, "qc02").await;
    orchestrator
        .update_network(retire_request("net", "placeholder"))
        .await
        .expect("retired");
    assert_eq!(
        tombstone(&root, "net").source_sha256.as_deref(),
        Some(OLD_SOURCE)
    );
    drop(orchestrator);
    let retired_files = file_names(&crate::central_backup::network_dir(&root, "net"));

    // The real release arrives under the same id, from another source.
    let restarted = orchestrator_with_backups(&root).await;
    let declared = ReleaseIdentity {
        source_sha256: Some(NEW_SOURCE.to_owned()),
        prepared_sha256: None,
    };
    let still_retired = restarted
        .resolve_retired_startup_networks(&BTreeMap::from([("net".to_owned(), declared.clone())]))
        .await;
    assert!(still_retired.is_empty(), "a new release is built");
    assert!(!crate::central_backup::network_dir(&root, "net").exists());
    let archive = root.join(RETIRED_ARCHIVE_DIR);
    let archived = file_names(&archive);
    assert_eq!(archived.len(), 1, "{archived:?}");
    assert!(archived[0].starts_with("net-") && archived[0].ends_with('Z'));
    assert_eq!(
        file_names(&archive.join(&archived[0])),
        retired_files,
        "the retired generation moved whole: nothing deleted"
    );

    // It starts fresh: no tombstone, no restore point, registrable.
    let config = OwnerBackupConfig::with_root(root.clone());
    assert_eq!(
        crate::central_backup::startup_restore_path(&config, "net").ok(),
        Some(None)
    );
    let (catalogs, _) = crate::central_backup::load_catalogs(&root);
    assert!(
        catalogs.is_empty(),
        "the archive is never read as a network"
    );
    {
        let state = restarted.state.read().await;
        assert!(!state.network_retired("net"));
        assert!(state.auto_registers("net"));
        assert_eq!(state.release_identities.get("net"), Some(&declared));
    }
    restarted
        .join(Request::new(worker_join("qc05", "net")))
        .await
        .expect("joined");
    assert!(
        restarted
            .state
            .read()
            .await
            .network_registry
            .contains_key("net")
    );
    // A later restart reads the archive as nothing at all.
    let (store, errors) = crate::central_backup::OwnerBackupStore::open(config);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(store.retired.is_empty() && store.catalogs.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_spec_for_the_retired_generation_stays_retired() {
    let root = temp_root("retire-same");
    let (orchestrator, _owner, entry) = running_network(&root).await;
    orchestrator.state.write().await.release_identities.insert(
        "net".to_owned(),
        ReleaseIdentity {
            source_sha256: Some(OLD_SOURCE.to_owned()),
            prepared_sha256: None,
        },
    );
    unreachable(&orchestrator, "qc02").await;
    orchestrator
        .update_network(retire_request("net", "placeholder"))
        .await
        .expect("retired");
    drop(orchestrator);
    let files = file_names(&crate::central_backup::network_dir(&root, "net"));

    let restarted = orchestrator_with_backups(&root).await;
    for declared in [
        // The same source.
        ReleaseIdentity {
            source_sha256: Some(OLD_SOURCE.to_owned()),
            prepared_sha256: Some(NEW_SOURCE.to_owned()),
        },
        // None declared: it cannot be told from the retired generation.
        ReleaseIdentity::default(),
        // The retired generation's own backup.
        ReleaseIdentity {
            source_sha256: None,
            prepared_sha256: Some(entry.sha256.clone()),
        },
    ] {
        let still_retired = restarted
            .resolve_retired_startup_networks(&BTreeMap::from([("net".to_owned(), declared)]))
            .await;
        assert_eq!(still_retired, BTreeSet::from(["net".to_owned()]));
        assert_eq!(
            file_names(&crate::central_backup::network_dir(&root, "net")),
            files,
            "its directory is left as it is"
        );
        assert!(restarted.state.read().await.network_retired("net"));
    }
    assert!(!root.join(RETIRED_ARCHIVE_DIR).exists());
    let _ = std::fs::remove_dir_all(root);
}

/// Mixed releases: nodes are sent only `UnloadNetwork` (wire value 1 in
/// every release; an older worker reads an unknown command type as STOP),
/// and an orchestrator that predates RETIRE refuses it rather than reading
/// it as another action.
#[tokio::test]
async fn older_nodes_and_orchestrators_never_misread_a_retire() {
    use proto::control_update::Action;
    use proto::network_command::CommandType;
    assert_eq!(unload_type(), 1, "UNLOAD_NETWORK keeps its wire value");
    assert_eq!(
        command_type_from_action(Action::Retire),
        CommandType::UnloadNetwork
    );
    assert_eq!(Action::Retire as i32, 5, "RETIRE is additive");

    // An older orchestrator decodes RETIRE as an unknown value (prost keeps
    // it) that `Action::try_from` refuses: an invalid control action. This
    // orchestrator treats a value it does not know the same way.
    let unknown = proto::ControlUpdate {
        action: 99,
        reason: String::new(),
    };
    let decoded =
        proto::ControlUpdate::decode(unknown.encode_to_vec().as_slice()).expect("decodes");
    assert_eq!(decoded.action, 99);
    assert!(Action::try_from(decoded.action).is_err());
    let orchestrator = DistributedNode::new("orch".to_owned(), true);
    orchestrator.state.write().await.network_registry.insert(
        "net".to_owned(),
        NetworkStatus {
            network_id: "net".to_owned(),
            playing: true,
            ..Default::default()
        },
    );
    let refused = orchestrator
        .update_network(Request::new(NetworkUpdateRequest {
            network_id: "net".to_owned(),
            update: Some(proto::network_update_request::Update::Control(unknown)),
        }))
        .await
        .expect_err("an unknown action is refused");
    assert_eq!(refused.code(), tonic::Code::InvalidArgument);
    assert!(
        orchestrator.state.read().await.network_registry["net"].playing,
        "nothing changed"
    );

    // An older orchestrator answers with `success` only: no retirement, so
    // the CLI reports that nothing was retired.
    let legacy = NetworkUpdateResponse {
        success: true,
        ..Default::default()
    };
    let decoded =
        NetworkUpdateResponse::decode(legacy.encode_to_vec().as_slice()).expect("decodes");
    assert!(decoded.retirement.is_none() && decoded.detail.is_empty());

    // The non-blocking UI path never retires.
    assert!(
        orchestrator
            .apply_network_control("net", Action::Retire)
            .is_err()
    );
    assert!(
        orchestrator
            .state
            .read()
            .await
            .network_registry
            .contains_key("net")
    );

    // A worker that predates RETIRE applies the unload it is sent.
    let worker = DistributedNode::new("qc02".to_owned(), false);
    worker
        .handle_command(NetworkCommand {
            r#type: CommandType::LoadNetwork as i32,
            network_id: "net".to_owned(),
            layers: vec![0],
            desired_aarnn_depth: 1,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            ..Default::default()
        })
        .await;
    assert!(worker.state.read().await.networks.contains_key("net"));
    worker.handle_command(unload_network_command("net")).await;
    assert!(!worker.state.read().await.networks.contains_key("net"));
}

/// The final backup streams from the owner with the cluster lock free:
/// every other network's heartbeats and controls go on meanwhile.
#[tokio::test]
async fn a_retire_never_holds_the_cluster_lock_while_its_final_backup_waits() {
    let root = temp_root("retire-lock");
    let (orchestrator, _owner, _) = running_network(&root).await;
    // Accepts TCP (kernel backlog) but never speaks HTTP/2.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = format!("http://{}", silent.local_addr().expect("address"));
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert("qc02".to_owned(), address);
    let retiring = orchestrator.clone();
    let task = tokio::spawn(async move { retiring.retire_network("net", "lock test").await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "the final backup is still waiting");
    for _ in 0..3 {
        let state = orchestrator
            .state
            .try_write()
            .expect("the cluster lock is free while the backup waits");
        assert!(
            state.network_registry.contains_key("net"),
            "not retired yet"
        );
        drop(state);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!crate::central_backup::tombstone_path(&root, "net").exists());
    task.abort();
    let _ = task.await;
    // Cancelled before the tombstone: nothing changed, and the backup gate
    // is free for the next retire or scheduled backup.
    assert!(
        orchestrator
            .state
            .read()
            .await
            .network_registry
            .contains_key("net")
    );
    assert!(orchestrator.owner_backup_gate.try_lock().is_ok());
    drop(silent);
    let _ = std::fs::remove_dir_all(root);
}

async fn is_playing(node: &DistributedNode) -> bool {
    node.state.read().await.network_registry["net"].playing
}

fn audit_count(node: &DistributedNode, action: &str, verdict: crate::control_auth::Verdict) -> u64 {
    node.control_auth
        .audit_counts()
        .into_iter()
        .find(|(audited, audited_verdict, _)| *audited == action && *audited_verdict == verdict)
        .map_or(0, |(_, _, count)| count.count)
}

/// The orchestrator's plain-HTTP port is reachable from the whole network:
/// a retire needs the control bearer, compared in constant time.
#[tokio::test]
async fn a_retire_needs_a_valid_control_bearer() {
    use crate::control_auth::Verdict;
    use proto::control_update::Action;
    let root = temp_root("retire-bearer");
    let (orchestrator, _owner, _) = running_network(&root).await;
    unreachable(&orchestrator, "qc02").await;
    let unchanged = |state: &NodeState| {
        assert!(state.network_registry.contains_key("net"));
        assert!(!state.network_retired("net"));
        assert!(!queued_for(state, "qc02", "net").contains(&unload_type()));
        assert!(!crate::central_backup::tombstone_path(&root, "net").exists());
    };
    for authorization in [
        None,
        Some("Bearer wrong-bearer"),
        Some(&*format!("Bearer {BEARER}-and-more")),
        Some(&*format!("Basic {BEARER}")),
    ] {
        let refused = orchestrator
            .update_network(control_request("net", Action::Retire, "", authorization))
            .await
            .expect_err("refused");
        assert_eq!(
            refused.code(),
            tonic::Code::Unauthenticated,
            "{authorization:?}"
        );
        assert!(refused.message().contains("nothing changed"));
        unchanged(&*orchestrator.state.read().await);
    }
    assert_eq!(audit_count(&orchestrator, "retire", Verdict::Missing), 1);
    assert_eq!(audit_count(&orchestrator, "retire", Verdict::Invalid), 3);

    // The right bearer retires it.
    let retirement = orchestrator
        .update_network(retire_request("net", "with the bearer"))
        .await
        .expect("retired")
        .into_inner()
        .retirement
        .expect("a retirement");
    assert!(!retirement.already_retired);
    assert!(orchestrator.state.read().await.network_retired("net"));
    assert_eq!(audit_count(&orchestrator, "retire", Verdict::Valid), 0);
    let _ = std::fs::remove_dir_all(root);
}

/// No bearer configured: a retire is refused whatever it carries (fail
/// closed), trusted-network mode (NM_INSECURE_TRUSTED_NETWORK) included.
#[tokio::test]
async fn without_a_configured_bearer_a_retire_is_refused_even_on_a_trusted_network() {
    use crate::control_auth::{ControlCredentials, Verdict};
    use proto::control_update::Action;
    let root = temp_root("retire-unconfigured");
    let (orchestrator, _owner, _) = running_network(&root).await;
    orchestrator
        .control_auth
        .set_credentials(ControlCredentials::new(Vec::<String>::new(), true));
    for authorization in [None, Some(&*format!("Bearer {BEARER}"))] {
        let refused = orchestrator
            .update_network(control_request("net", Action::Retire, "", authorization))
            .await
            .expect_err("refused");
        assert_eq!(refused.code(), tonic::Code::Unauthenticated);
        assert!(
            refused.message().contains("no control bearer configured"),
            "{}",
            refused.message()
        );
    }
    assert_eq!(
        audit_count(&orchestrator, "retire", Verdict::Unconfigured),
        2
    );
    let state = orchestrator.state.read().await;
    assert!(state.network_registry.contains_key("net") && !state.network_retired("net"));
    assert!(!crate::central_backup::tombstone_path(&root, "net").exists());
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

/// Audit mode: every other mutating update without a valid bearer is still
/// applied, counted by action and verdict, and shown in the status.
#[tokio::test]
async fn other_control_updates_without_a_bearer_are_audited_not_refused() {
    use crate::control_auth::Verdict;
    use proto::control_update::Action;
    let orchestrator = DistributedNode::new("orch".to_owned(), true);
    with_bearer(&orchestrator);
    orchestrator.state.write().await.network_registry.insert(
        "net".to_owned(),
        NetworkStatus {
            network_id: "net".to_owned(),
            playing: true,
            ..Default::default()
        },
    );

    orchestrator
        .update_network(control_request("net", Action::Stop, "", None))
        .await
        .expect("applied (audit only)");
    assert!(!is_playing(&orchestrator).await);
    orchestrator
        .update_network(control_request(
            "net",
            Action::Start,
            "",
            Some("Bearer wrong-bearer"),
        ))
        .await
        .expect("applied (audit only)");
    assert!(is_playing(&orchestrator).await);
    orchestrator
        .update_network(control_request(
            "net",
            Action::Stop,
            "",
            Some(&format!("Bearer {BEARER}")),
        ))
        .await
        .expect("applied");
    // The management API authorised its own call: not audited.
    orchestrator
        .execute_management_operation("net", crate::management::OperationKind::Start)
        .await
        .expect("applied");
    assert!(is_playing(&orchestrator).await);

    assert_eq!(audit_count(&orchestrator, "stop", Verdict::Missing), 1);
    assert_eq!(audit_count(&orchestrator, "start", Verdict::Invalid), 1);
    assert_eq!(orchestrator.control_auth.audit_counts().len(), 2);
    let status = orchestrator
        .get_system_status(Request::new(StatusRequest {}))
        .await
        .expect("status")
        .into_inner();
    assert!(status.control_bearer_configured);
    let mut audited = status
        .control_auth_audit
        .iter()
        .map(|entry| (entry.action.as_str(), entry.verdict.as_str(), entry.count))
        .collect::<Vec<_>>();
    audited.sort();
    assert_eq!(
        audited,
        vec![("start", "invalid", 1), ("stop", "missing", 1)]
    );
    assert_eq!(
        control_update_action(&NetworkUpdateRequest {
            network_id: "net".to_owned(),
            update: Some(proto::network_update_request::Update::Growth(
                Default::default()
            )),
        }),
        "growth"
    );
}
