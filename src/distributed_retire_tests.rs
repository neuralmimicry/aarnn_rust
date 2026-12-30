// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Retiring a network (`ControlUpdate.Action.RETIRE`): a confirmed central
//! backup first, then the tombstone, the unloads and the orchestrator
//! forgetting it; a restart or a worker report never brings it back, and a
//! new release of the same id starts fresh beside the archived generation.

use super::central_backup_tests::{
    backup_owner, deliver_load, orchestrator_with_backups, queued_load, register_network,
    temp_root, worker_join,
};
use super::*;
use crate::central_backup::{
    BackupEntry, CATALOG_FILE, OwnerBackupConfig, RETIRED_ARCHIVE_DIR, RETIRED_CATALOG_FILE,
    RETIRED_FILE, ReleaseIdentity, RetiredNetwork,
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

/// Network `net` placed on its owner cpu-c (which runs the load issued to
/// it), with one owner backup in the store, a warm copy on cpu-d and a stray
/// copy cpu-e reports. Returns the orchestrator, the owner and the backup.
async fn running_network(root: &Path) -> (DistributedNode, DistributedNode, BackupEntry) {
    let orchestrator = orchestrator_with_backups(root).await;
    with_bearer(&orchestrator);
    let (_, payload) = fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
        .expect("fresh snapshot");
    register_network(&orchestrator, "net", &payload, 1, &["cpu-c"], &[]).await;
    orchestrator.rebalance_networks().await;
    let owner = DistributedNode::new("cpu-c".to_owned(), false);
    deliver_load(&orchestrator, &owner, "cpu-c", "net").await;
    let layers = owned_layers(&orchestrator, "cpu-c").await;
    let entry = backup_owner(&orchestrator, &owner, "net", "cpu-c", &layers).await;
    {
        let mut state = orchestrator.state.write().await;
        state
            .network_registry
            .get_mut("net")
            .expect("registered")
            .distribution
            .insert(
                "cpu-d".to_owned(),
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
            .insert("cpu-e".to_owned(), NetworkResources::default());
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
    let shutdown = serve(&orchestrator, &owner, "cpu-c").await;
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
        vec!["cpu-c".to_owned(), "cpu-d".to_owned(), "cpu-e".to_owned()],
        "the owner, the warm copy and the node reporting a copy"
    );

    {
        let state = orchestrator.state.read().await;
        for node_id in ["cpu-c", "cpu-d", "cpu-e"] {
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
    // Nothing was deleted: every file is still there, beside the tombstone;
    // the catalog is renamed so a release that predates tombstones does not
    // restore it.
    let files_after = file_names(&crate::central_backup::network_dir(&root, "net"));
    for name in &files_before {
        let kept = if name == CATALOG_FILE {
            RETIRED_CATALOG_FILE
        } else {
            name
        };
        assert!(
            files_after.iter().any(|after| after == kept),
            "{name} is kept"
        );
    }
    assert!(!files_after.contains(&CATALOG_FILE.to_owned()));
    assert!(files_after.contains(&RETIRED_FILE.to_owned()));

    // The owner applies its unload as any release does.
    let unload = orchestrator.state.write().await.pending_commands["cpu-c"][0]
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
    unreachable(&orchestrator, "cpu-c").await;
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
    let mut join = worker_join("cpu-c", "net");
    join.network_resources
        .insert("other".to_owned(), NetworkResources::default());
    restarted.join(Request::new(join)).await.expect("joined");
    {
        let state = restarted.state.read().await;
        assert!(state.network_registry.contains_key("other"));
        assert!(!state.network_registry.contains_key("net"));
        assert!(!state.network_runtime_metrics.contains_key("net"));
        assert_eq!(queued_for(&state, "cpu-c", "net"), vec![unload_type()]);
    }
    // Every heartbeat that still reports it is refused again; the unload is
    // delivered and applied.
    let heartbeat = || HeartbeatRequest {
        node_id: "cpu-c".to_owned(),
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
        queued_for(&state, "cpu-c", "net").len() <= 1,
        "at most one unload is queued at a time"
    );
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

/// At a restart the tombstones are read before the status is first served
/// (the owner backups open later): meanwhile the retired network is listed
/// as retired and a worker reporting it does not register it again.
#[tokio::test]
async fn a_restarted_orchestrator_knows_its_retired_networks_before_its_store_opens() {
    let root = temp_root("retire-early");
    let (orchestrator, _owner, _) = running_network(&root).await;
    unreachable(&orchestrator, "cpu-c").await;
    orchestrator
        .retire_network("net", "early")
        .await
        .expect("retired");
    drop(orchestrator);

    let restarted = DistributedNode::new("orch".to_owned(), true);
    restarted.read_tombstones_early(root.clone()).await;
    let status = || async {
        restarted
            .get_system_status(Request::new(StatusRequest {}))
            .await
            .expect("status")
            .into_inner()
            .retired_networks
    };
    assert_eq!(status().await, vec!["net".to_owned()]);
    {
        let state = restarted.state.read().await;
        assert!(state.owner_backups.is_none(), "the store is not open yet");
        assert!(state.network_retired("net"));
        assert!(!state.auto_registers("net"));
    }
    let mut join = worker_join("cpu-c", "net");
    join.network_resources
        .insert("other".to_owned(), NetworkResources::default());
    restarted.join(Request::new(join)).await.expect("joined");
    {
        let state = restarted.state.read().await;
        assert!(!state.network_registry.contains_key("net"));
        assert_eq!(queued_for(&state, "cpu-c", "net"), vec![unload_type()]);
    }

    restarted
        .enable_owner_backups(OwnerBackupConfig::with_root(root.clone()))
        .await;
    assert_eq!(status().await, vec!["net".to_owned()]);
    let state = restarted.state.read().await;
    assert!(state.early_tombstones.is_empty(), "handed to the store");
    assert!(
        state
            .owner_backups
            .as_ref()
            .expect("store")
            .is_retired("net")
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
    register_network(&orchestrator, "net", &payload, 1, &["cpu-c"], &[]).await;
    orchestrator.rebalance_networks().await;
    let owner = DistributedNode::new("cpu-c".to_owned(), false);
    deliver_load(&orchestrator, &owner, "cpu-c", "net").await;
    unreachable(&orchestrator, "cpu-c").await;
    let unchanged = |state: &NodeState| {
        assert!(state.network_registry.contains_key("net"));
        assert!(!state.network_retired("net"));
        assert!(
            !queued_for(state, "cpu-c", "net").contains(&unload_type()),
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
    let layers = owned_layers(&orchestrator, "cpu-c").await;
    let entry = backup_owner(&orchestrator, &owner, "net", "cpu-c", &layers).await;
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
    unreachable(&orchestrator, "cpu-c").await;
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
        .join(Request::new(worker_join("cpu-f", "net")))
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
    unreachable(&orchestrator, "cpu-c").await;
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
            prepared_sha256: None,
        },
        // Another source, prepared as the retired generation's backup: the
        // prepared copy (what is loaded) decides.
        ReleaseIdentity {
            source_sha256: Some(NEW_SOURCE.to_owned()),
            prepared_sha256: Some(entry.sha256.clone()),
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

/// Mixed releases. No older binary runs here: this checks the wire facts
/// an older node or orchestrator relies on. Nodes are sent only
/// `UnloadNetwork` (wire value 1 in every release, which an older worker
/// applies as it always has); a control action an orchestrator does not
/// know (as RETIRE is to an older one) decodes as an unknown value that is
/// refused as an invalid argument, never read as another action; and an
/// older orchestrator's bare `success` carries no retirement.
#[tokio::test]
async fn nodes_get_only_unload_and_an_unknown_action_is_refused() {
    use prost::Message;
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

    // A worker applies the unload it is sent, as before RETIRE existed.
    let worker = DistributedNode::new("cpu-c".to_owned(), false);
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

/// Point the orchestrator's `node_id` at a listener that accepts TCP
/// (kernel backlog) but never speaks HTTP/2: an owner that hangs.
async fn silent(orchestrator: &DistributedNode, node_id: &str) -> tokio::net::TcpListener {
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = format!("http://{}", silent.local_addr().expect("address"));
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert(node_id.to_owned(), address);
    silent
}

/// Wait (bounded) until `done` holds.
async fn eventually(what: &str, mut done: impl AsyncFnMut() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while !done().await {
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The final backup streams from the owner with the cluster lock free and
/// only this network's backup gate held: other networks' heartbeats,
/// controls and backups go on. An owner that hangs holds it for the retire
/// bound only (`NM_RETIRE_BACKUP_TIMEOUT_SECS`), then the newest confirmed
/// backup is used.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_owner_holds_only_its_networks_gate_for_the_retire_bound() {
    let root = temp_root("retire-lock");
    let (mut orchestrator, _owner, entry) = running_network(&root).await;
    orchestrator.retire_backup_timeout = Duration::from_millis(1500);
    let _silent = silent(&orchestrator, "cpu-c").await;
    let retiring = orchestrator.clone();
    let started = std::time::Instant::now();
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
    assert!(
        orchestrator.network_backup_gate("net").try_lock().is_err(),
        "this network's backups wait for the retire"
    );
    assert!(
        orchestrator.network_backup_gate("other").try_lock().is_ok(),
        "another network's backups do not"
    );

    let retirement = task
        .await
        .expect("the retire task")
        .expect("retired from the newest confirmed backup")
        .retirement
        .expect("a retirement");
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(1400) && waited < Duration::from_secs(10),
        "the hung owner held the retire for its bound, not 1800 s: {waited:?}"
    );
    assert_eq!(
        retirement.backup_used,
        crate::central_backup::RETIRE_BACKUP_LATEST
    );
    assert_eq!(retirement.last_backup_seq, entry.seq);
    assert!(orchestrator.network_backup_gate("net").try_lock().is_ok());
    let _ = std::fs::remove_dir_all(root);
}

/// An owner that accepts every connection and never answers, counting them:
/// each export the orchestrator starts from it is one connection.
async fn counting_owner(
    orchestrator: &DistributedNode,
    node_id: &str,
) -> Arc<std::sync::atomic::AtomicUsize> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = format!("http://{}", listener.local_addr().expect("address"));
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&accepted);
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            held.push(socket);
        }
    });
    orchestrator
        .state
        .write()
        .await
        .peers
        .insert(node_id.to_owned(), address);
    accepted
}

/// Review S2: a node streams one owner backup at a time, whichever network
/// (or retire) it is for, so two export memory peaks never meet on one
/// worker; exports from different nodes run side by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exports_are_serialised_per_owner_node_and_parallel_across_nodes() {
    use std::sync::atomic::Ordering::SeqCst;
    let root = temp_root("export-slots");
    let orchestrator = orchestrator_with_backups(&root).await;
    {
        let mut state = orchestrator.state.write().await;
        for network_id in ["a", "b", "c"] {
            state.network_registry.insert(
                network_id.to_owned(),
                NetworkStatus {
                    network_id: network_id.to_owned(),
                    playing: true,
                    ..Default::default()
                },
            );
        }
    }
    let cpu_c = counting_owner(&orchestrator, "cpu-c").await;
    let cpu_f = counting_owner(&orchestrator, "cpu-f").await;
    let job = |network_id: &str, owner: &str| OwnerBackupJob {
        network_id: network_id.to_owned(),
        owner: owner.to_owned(),
        layers: vec![0],
        playing: true,
        neuron_model: String::new(),
        prune: false,
        for_retire: false,
        round: None,
    };
    // Each network's own gate is free: only the owner's slot can serialise.
    let export = |job: OwnerBackupJob, timeout: Duration| {
        let node = orchestrator.clone();
        tokio::spawn(async move { node.run_owner_backup_with(&job, timeout).await })
    };

    // One owner: b's export waits while a's streams from cpu-c.
    let a = export(job("a", "cpu-c"), Duration::from_secs(3));
    eventually("a's export to start", async || cpu_c.load(SeqCst) == 1).await;
    let gave_up = export(job("b", "cpu-c"), Duration::from_millis(300))
        .await
        .expect("task");
    assert_eq!(
        gave_up,
        OwnerBackupOutcome::default(),
        "past its bound b gave up without exporting"
    );
    assert_eq!(cpu_c.load(SeqCst), 1, "b never streamed beside a");
    let b = export(job("b", "cpu-c"), Duration::from_secs(6));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cpu_c.load(SeqCst), 1, "b waits for cpu-c's export slot");
    assert!(!a.await.expect("task").current, "cpu-c never answered a");
    eventually("b's export to start once a's ended", async || {
        cpu_c.load(SeqCst) == 2
    })
    .await;
    assert!(!b.await.expect("task").current);

    // Two owners: a (cpu-c) and c (cpu-f) stream side by side.
    let a = export(job("a", "cpu-c"), Duration::from_secs(3));
    let c = export(job("c", "cpu-f"), Duration::from_secs(3));
    eventually("both exports to start", async || {
        cpu_c.load(SeqCst) == 3 && cpu_f.load(SeqCst) == 1
    })
    .await;
    assert!(
        !a.is_finished() && !c.is_finished(),
        "both owners stream at once"
    );
    assert!(!a.await.expect("task").current);
    assert!(!c.await.expect("task").current);
    let _ = std::fs::remove_dir_all(root);
}

/// A client that gives up (a cancelled RPC drops its handler) never leaves
/// a retire half done: it runs to completion as its own task.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_retire_still_runs_to_completion() {
    let root = temp_root("retire-cancel");
    let (mut orchestrator, _owner, _) = running_network(&root).await;
    orchestrator.retire_backup_timeout = Duration::from_millis(800);
    let _silent = silent(&orchestrator, "cpu-c").await;
    let cancelled = tokio::time::timeout(
        Duration::from_millis(200),
        orchestrator.update_network(retire_request("net", "cancelled")),
    )
    .await;
    assert!(cancelled.is_err(), "the client gave up first");
    assert!(
        orchestrator
            .state
            .read()
            .await
            .network_registry
            .contains_key("net")
    );
    let directory = crate::central_backup::network_dir(&root, "net");
    eventually("the retire to finish", async || {
        let state = orchestrator.state.read().await;
        !state.network_registry.contains_key("net")
            && state.network_retired("net")
            && queued_for(&state, "cpu-c", "net") == vec![unload_type()]
            && directory.join(RETIRED_CATALOG_FILE).exists()
    })
    .await;
    let written = tombstone(&root, "net");
    assert_eq!(written.reason, "cancelled");
    assert_eq!(
        written.backup_used,
        crate::central_backup::RETIRE_BACKUP_LATEST
    );
    assert!(!directory.join(CATALOG_FILE).exists());
    let _ = std::fs::remove_dir_all(root);
}

/// The scheduled job of `net` on cpu-c, as `next_owner_backup` makes it.
async fn scheduled_job(orchestrator: &DistributedNode) -> OwnerBackupJob {
    OwnerBackupJob {
        network_id: "net".to_owned(),
        owner: "cpu-c".to_owned(),
        layers: owned_layers(orchestrator, "cpu-c").await,
        playing: true,
        neuron_model: String::new(),
        prune: true,
        for_retire: false,
        round: None,
    }
}

/// Every file under `directory` with its bytes.
fn contents(directory: &Path) -> BTreeMap<String, Vec<u8>> {
    file_names(directory)
        .into_iter()
        .map(|name| {
            let bytes = std::fs::read(directory.join(&name)).expect("read");
            (name, bytes)
        })
        .collect()
}

/// Review B1: a scheduled backup of a network being retired returns at once
/// (it never waits behind the retire), and one after the retire finds the
/// network retired and touches nothing: no fresh catalog (in memory or on
/// disk), no backup file written or removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scheduled_backup_during_or_after_a_retire_touches_nothing() {
    let root = temp_root("retire-queued");
    let (mut orchestrator, _owner, _) = running_network(&root).await;
    orchestrator.retire_backup_timeout = Duration::from_millis(800);
    let job = scheduled_job(&orchestrator).await;
    let _silent = silent(&orchestrator, "cpu-c").await;
    let retiring = orchestrator.clone();
    let retire = tokio::spawn(async move { retiring.retire_network("net", "queued").await });
    eventually("the retire to hold the gate", async || {
        orchestrator.network_backup_gate("net").try_lock().is_err()
    })
    .await;
    let started = std::time::Instant::now();
    assert_eq!(
        orchestrator.run_owner_backup(&job).await,
        None,
        "left to the retire"
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "never waits"
    );
    assert!(!retire.is_finished());
    retire.await.expect("task").expect("retired");
    let directory = crate::central_backup::network_dir(&root, "net");
    let retired = contents(&directory);

    assert_eq!(
        orchestrator.run_owner_backup(&job).await,
        Some(false),
        "nothing backed up of a retired network"
    );
    assert_eq!(
        contents(&directory),
        retired,
        "no file written, replaced or removed"
    );
    assert!(!directory.join(CATALOG_FILE).exists(), "no fresh catalog");
    let state = orchestrator.state.read().await;
    let store = state.owner_backups.as_ref().expect("store");
    assert!(!store.catalogs.contains_key("net"));
    drop(state);
    let _ = std::fs::remove_dir_all(root);
}

/// Make every scheduled backup of `network_id` due now.
fn due_now(schedule: &mut OwnerBackupSchedule, network_id: &str) {
    for ((network, _), due) in schedule.due.iter_mut() {
        if network == network_id {
            *due = std::time::Instant::now();
        }
    }
}

/// Whether `net` is marked as being retired.
async fn marked_retiring(orchestrator: &DistributedNode) -> bool {
    orchestrator
        .state
        .read()
        .await
        .owner_backups
        .as_ref()
        .expect("store")
        .retiring
        .contains_key("net")
}

/// A retire marks its network before anything else, before it waits for
/// a scheduled backup of it that is running: the scheduler passes the
/// network by at once (never waiting behind the retire) and goes on with
/// the other networks. A retire refused while it waited leaves its
/// network scheduled as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_scheduler_passes_a_network_being_retired_by() {
    let root = temp_root("retire-skip");
    let (mut orchestrator, owner, _) = running_network(&root).await;
    let (_, payload) = fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
        .expect("fresh snapshot");
    register_network(&orchestrator, "other", &payload, 1, &["cpu-f"], &[]).await;
    orchestrator.rebalance_networks().await;
    let other_owner = DistributedNode::new("cpu-f".to_owned(), false);
    for (node_id, worker) in [("cpu-c", &owner), ("cpu-f", &other_owner)] {
        for network_id in ["net", "other"] {
            let queued = queued_load(&*orchestrator.state.read().await, node_id, network_id);
            if queued.is_some() {
                deliver_load(&orchestrator, worker, node_id, network_id).await;
            }
        }
    }
    let mut schedule = OwnerBackupSchedule::default();
    let _ = orchestrator.next_owner_backup(&mut schedule).await;
    due_now(&mut schedule, "net");
    let job = orchestrator
        .next_owner_backup(&mut schedule)
        .await
        .expect("net is due");
    assert_eq!(job.network_id, "net");
    let _silent = (
        silent(&orchestrator, "cpu-c").await,
        silent(&orchestrator, "cpu-f").await,
    );

    // A scheduled backup of net is running (its gate held) and the retire
    // gives up waiting for it: refused, net is no longer marked.
    let running = orchestrator.network_backup_gate("net").lock_owned().await;
    orchestrator.retire_backup_timeout = Duration::from_millis(300);
    let refused = orchestrator
        .retire_network("net", "refused")
        .await
        .expect_err("the running backup outlasts the retire's bound");
    assert_eq!(refused.code(), tonic::Code::Unavailable);
    assert!(!marked_retiring(&orchestrator).await);
    drop(running);
    due_now(&mut schedule, "net");
    let again = orchestrator.next_owner_backup(&mut schedule).await;
    assert_eq!(
        again.map(|job| job.network_id).as_deref(),
        Some("net"),
        "scheduled again"
    );

    // The same, with a retire that outlasts the running backup.
    let running = orchestrator.network_backup_gate("net").lock_owned().await;
    orchestrator.retire_backup_timeout = Duration::from_millis(1500);
    let retiring = orchestrator.clone();
    let retire = tokio::spawn(async move { retiring.retire_network("net", "skip").await });
    eventually("the retire to mark net", async || {
        marked_retiring(&orchestrator).await
    })
    .await;
    due_now(&mut schedule, "net");
    due_now(&mut schedule, "other");
    let next = orchestrator.next_owner_backup(&mut schedule).await;
    assert_eq!(
        next.map(|job| job.network_id).as_deref(),
        Some("other"),
        "net is passed by, other goes on"
    );
    drop(running);
    eventually("the retire to hold net's gate", async || {
        orchestrator.network_backup_gate("net").try_lock().is_err()
    })
    .await;
    let started = std::time::Instant::now();
    assert_eq!(orchestrator.run_owner_backup(&job).await, None);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "never waits"
    );
    due_now(&mut schedule, "other");
    let next = orchestrator.next_owner_backup(&mut schedule).await;
    assert_eq!(next.map(|job| job.network_id).as_deref(), Some("other"));
    assert!(!retire.is_finished(), "the final backup still waits");
    retire.await.expect("task").expect("retired");
    assert!(
        !marked_retiring(&orchestrator).await,
        "retired, not retiring"
    );
    assert!(orchestrator.state.read().await.network_retired("net"));
    let _ = std::fs::remove_dir_all(root);
}

/// The status names every network the orchestrator holds owner backups of
/// (a web UI leaves them to the cluster before they register), never a
/// retired one, and says its startup networks are known.
#[tokio::test]
async fn the_status_names_backed_up_networks_but_not_retired_ones() {
    let root = temp_root("retire-status");
    let (orchestrator, _owner, _) = running_network(&root).await;
    let status = || async {
        orchestrator
            .get_system_status(Request::new(StatusRequest {}))
            .await
            .expect("status")
            .into_inner()
    };
    let before = status().await;
    assert_eq!(before.backed_up_networks, vec!["net".to_owned()]);
    assert_eq!(before.startup_networks_known, Some(true));
    unreachable(&orchestrator, "cpu-c").await;
    orchestrator
        .retire_network("net", "status")
        .await
        .expect("retired");
    let after = status().await;
    assert!(after.backed_up_networks.is_empty(), "{after:?}");
    assert_eq!(after.retired_networks, vec!["net".to_owned()]);
    // While it starts, it says its startup networks are not known yet.
    orchestrator.hold_placement_for_startup().await;
    assert_eq!(status().await.startup_networks_known, Some(false));
    let worker = DistributedNode::new("cpu-c".to_owned(), false);
    assert_eq!(
        worker
            .get_system_status(Request::new(StatusRequest {}))
            .await
            .expect("status")
            .into_inner()
            .startup_networks_known,
        None,
        "only an orchestrator says"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Backup roots whose retire panics right after its tombstone is written.
static PANIC_AFTER_TOMBSTONE: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

/// The retire's test hook: panic here when the test asked for it.
pub(super) fn panic_after_tombstone_if_asked(root: &Path) {
    let asked = PANIC_AFTER_TOMBSTONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|asked| asked == root);
    if asked {
        panic!("test: the retire panicked after its tombstone");
    }
}

/// A retire that panics after its tombstone is written leaves the network
/// retired: the tombstone's restore points stay pinned, so no backup prunes
/// them, and the network is never backed up again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retire_that_panics_after_its_tombstone_keeps_its_backups() {
    let root = temp_root("retire-panic-tombstone");
    let (orchestrator, owner, entry) = running_network(&root).await;
    let _serving = serve(&orchestrator, &owner, "cpu-c").await;
    let job = scheduled_job(&orchestrator).await;
    PANIC_AFTER_TOMBSTONE
        .lock()
        .expect("hooks")
        .push(root.clone());
    let failed = orchestrator
        .retire_network("net", "panics")
        .await
        .expect_err("the retire task panicked");
    assert_eq!(failed.code(), tonic::Code::Internal);
    let written = tombstone(&root, "net");
    eventually("the retiring mark to be cleared", async || {
        !marked_retiring(&orchestrator).await
    })
    .await;
    {
        let state = orchestrator.state.read().await;
        let store = state.owner_backups.as_ref().expect("store");
        assert!(store.is_retired("net"), "retired from its tombstone on");
        let pinned = store.referenced_seqs("net");
        for point in &written.restore_points {
            assert!(pinned.contains(&point.seq), "restore point {}", point.seq);
        }
    }
    // A scheduled backup with pruning: refused, nothing is pruned.
    let directory = crate::central_backup::network_dir(&root, "net");
    let before = contents(&directory);
    {
        let state = owner.state.read().await;
        let _ = state.networks["net"].write().await.runner.step(None);
    }
    assert!(job.prune);
    assert_eq!(orchestrator.run_owner_backup(&job).await, Some(false));
    for point in &written.restore_points {
        assert!(
            directory.join(&point.file).exists(),
            "{} pruned",
            point.file
        );
    }
    assert!(directory.join(&entry.file).exists());
    assert_eq!(contents(&directory), before, "nothing written or removed");
    let _ = std::fs::remove_dir_all(root);
}

/// A retire that ends without finishing (its task panics) never leaves its
/// network marked as being retired: the scheduler would skip it for good.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retire_that_panics_leaves_its_network_unmarked() {
    let root = temp_root("retire-panic");
    let (orchestrator, _owner, _) = running_network(&root).await;
    orchestrator
        .state
        .write()
        .await
        .owner_backups
        .as_mut()
        .expect("store")
        .retiring
        .insert("net".to_owned(), BTreeSet::new());
    let mark = RetiringMark {
        node: orchestrator.clone(),
        network_id: "net".to_owned(),
        armed: true,
    };
    let panicked = tokio::spawn(async move {
        let _mark = mark;
        panic!("the retire task panicked");
    })
    .await;
    assert!(panicked.is_err());
    eventually("the mark to be cleared", async || {
        !marked_retiring(&orchestrator).await
    })
    .await;
    let mut schedule = OwnerBackupSchedule::default();
    let _ = orchestrator.next_owner_backup(&mut schedule).await;
    due_now(&mut schedule, "net");
    let job = orchestrator.next_owner_backup(&mut schedule).await;
    assert_eq!(
        job.map(|job| job.network_id).as_deref(),
        Some("net"),
        "backed up again"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A reserved backup name already taken on disk (a file the catalog does
/// not list, as a half-done undo leaves) is kept, never replaced: the
/// backup takes the next free name instead of exporting in vain.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_name_taken_on_disk_is_kept_and_the_next_one_used() {
    let root = temp_root("retire-name-taken");
    let (orchestrator, owner, entry) = running_network(&root).await;
    let _serving = serve(&orchestrator, &owner, "cpu-c").await;
    {
        let state = owner.state.read().await;
        let _ = state.networks["net"].write().await.runner.step(None);
    }
    let job = scheduled_job(&orchestrator).await;
    let directory = crate::central_backup::network_dir(&root, "net");
    let taken = directory.join(crate::central_backup::backup_file_name(
        entry.seq + 1,
        &job.layers,
    ));
    std::fs::write(&taken, b"not a backup").expect("write");

    assert_eq!(orchestrator.run_owner_backup(&job).await, Some(true));
    assert_eq!(std::fs::read(&taken).expect("kept"), b"not a backup");
    let state = orchestrator.state.read().await;
    let latest = state.owner_backups.as_ref().expect("store").catalogs["net"]
        .restore_point_for(&job.layers)
        .expect("recorded")
        .clone();
    drop(state);
    assert_eq!(latest.seq, entry.seq + 2, "the next free name");
    crate::central_backup::verify_entry(&root, "net", &latest).expect("a sound backup");
    let _ = std::fs::remove_dir_all(root);
}

/// Review B1: an export already reserved when the network is retired is
/// neither recorded nor removed when it finishes; the catalog is not
/// written again.
#[tokio::test]
async fn an_export_finishing_after_a_retire_is_kept_and_not_recorded() {
    let root = temp_root("retire-late-export");
    let (orchestrator, owner, _) = running_network(&root).await;
    let job = scheduled_job(&orchestrator).await;
    let OwnerBackupStart::Export(mut reservation) = orchestrator.start_owner_backup(&job).await
    else {
        panic!("an export is due");
    };
    // Written even at the step of the last backup.
    reservation.previous = None;
    let late_file = reservation.path.clone();
    let stream = owner
        .stream_network_snapshot(Request::new(NetworkSnapshotRequest {
            network_id: "net".to_owned(),
            cut_epoch: 0,
            compact_json: true,
            pause_for_handoff: false,
        }))
        .await
        .expect("owner exports")
        .into_inner();
    let transfer = write_owner_backup(&reservation, stream).await;
    assert!(matches!(transfer, Ok(Some(_))), "{transfer:?}");
    unreachable(&orchestrator, "cpu-c").await;
    orchestrator
        .retire_network("net", "late export")
        .await
        .expect("retired");
    let directory = crate::central_backup::network_dir(&root, "net");
    let retired = contents(&directory);

    let outcome = orchestrator
        .finish_owner_backup(&job, reservation, transfer, std::time::Instant::now())
        .await;
    assert_eq!(outcome, OwnerBackupOutcome::default());
    assert!(late_file.exists(), "the export's file is kept");
    assert_eq!(contents(&directory), retired);
    assert!(!directory.join(CATALOG_FILE).exists());
    assert!(
        !orchestrator
            .state
            .read()
            .await
            .owner_backups
            .as_ref()
            .expect("store")
            .catalogs
            .contains_key("net")
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A tombstoned network that is registered again (as a release that
/// predates tombstones would do) is never backed up, and a retire finishes
/// from its tombstone: unloads and forgets it, takes no backup and leaves
/// the tombstone as it was.
#[tokio::test]
async fn a_retired_network_registered_again_retires_again_from_its_tombstone() {
    let root = temp_root("retire-again");
    let (orchestrator, _owner, _) = running_network(&root).await;
    let job = scheduled_job(&orchestrator).await;
    let status = orchestrator.state.read().await.network_registry["net"].clone();
    unreachable(&orchestrator, "cpu-c").await;
    orchestrator
        .retire_network("net", "first")
        .await
        .expect("retired");
    let directory = crate::central_backup::network_dir(&root, "net");
    let retired = contents(&directory);
    {
        let mut state = orchestrator.state.write().await;
        state.network_registry.insert("net".to_owned(), status);
        state.pending_commands.clear();
    }

    assert_eq!(orchestrator.run_owner_backup(&job).await, Some(false));
    assert_eq!(contents(&directory), retired, "no backup of it");
    let again = orchestrator
        .retire_network("net", "second")
        .await
        .expect("retired again")
        .retirement
        .expect("a retirement");
    assert!(again.already_retired);
    assert!(again.unloaded_nodes.contains(&"cpu-c".to_owned()));
    assert_eq!(
        tombstone(&root, "net").reason,
        "first",
        "the tombstone's own"
    );
    let state = orchestrator.state.read().await;
    assert!(!state.network_registry.contains_key("net"));
    assert_eq!(queued_for(&state, "cpu-c", "net"), vec![unload_type()]);
    drop(state);
    assert_eq!(contents(&directory), retired, "the tombstone is unchanged");
    let _ = std::fs::remove_dir_all(root);
}

/// Review S2: a paused network whose owner is still at the step of its
/// last confirmed backup is confirmed, never exported again (no file, no
/// memory peak on the owner): the backup used is final.
#[tokio::test]
async fn a_paused_network_at_its_last_backup_is_confirmed_not_exported() {
    let root = temp_root("retire-paused");
    let (orchestrator, _owner, entry) = running_network(&root).await;
    {
        let mut state = orchestrator.state.write().await;
        state
            .network_registry
            .get_mut("net")
            .expect("registered")
            .playing = false;
        // The owner's report, as it runs the load it was issued.
        let reported = state
            .network_runtime_metrics
            .get_mut("net")
            .and_then(|metrics| metrics.get_mut("cpu-c"))
            .expect("the owner reports net");
        reported.playing = false;
        reported.steps = entry.step;
    }
    // An export would fail at once: the owner is not reachable.
    unreachable(&orchestrator, "cpu-c").await;
    let directory = crate::central_backup::network_dir(&root, "net");
    let mut before = file_names(&directory);
    let retirement = orchestrator
        .retire_network("net", "paused")
        .await
        .expect("retired")
        .retirement
        .expect("a retirement");
    assert_eq!(
        retirement.backup_used,
        crate::central_backup::RETIRE_BACKUP_FINAL,
        "the paused owner's last backup is current"
    );
    assert_eq!(retirement.last_backup_seq, entry.seq);
    before.retain(|name| name != CATALOG_FILE);
    let mut expected = before;
    expected.extend([RETIRED_CATALOG_FILE.to_owned(), RETIRED_FILE.to_owned()]);
    expected.sort();
    assert_eq!(file_names(&directory), expected, "no new export");
    let _ = std::fs::remove_dir_all(root);

    // A paused network that stepped since its backup is exported (here it
    // fails, so the newest confirmed backup is used instead).
    let root = temp_root("retire-paused-moved");
    let (orchestrator, _owner, entry) = running_network(&root).await;
    {
        let mut state = orchestrator.state.write().await;
        state
            .network_registry
            .get_mut("net")
            .expect("registered")
            .playing = false;
        // The owner's report, as it runs the load it was issued.
        let reported = state
            .network_runtime_metrics
            .get_mut("net")
            .and_then(|metrics| metrics.get_mut("cpu-c"))
            .expect("the owner reports net");
        reported.playing = false;
        reported.steps = entry.step + 10;
    }
    unreachable(&orchestrator, "cpu-c").await;
    let retirement = orchestrator
        .retire_network("net", "paused, moved on")
        .await
        .expect("retired")
        .retirement
        .expect("a retirement");
    assert_eq!(
        retirement.backup_used,
        crate::central_backup::RETIRE_BACKUP_LATEST
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Review B1: a catalog not in memory is read from disk before a backup
/// starts; one that cannot be read refuses the backup and is left alone.
#[tokio::test]
async fn a_scheduled_backup_never_starts_a_fresh_catalog_over_one_on_disk() {
    let root = temp_root("retire-catalog-disk");
    let (orchestrator, _owner, entry) = running_network(&root).await;
    let job = scheduled_job(&orchestrator).await;
    let path = crate::central_backup::network_dir(&root, "net").join(CATALOG_FILE);
    let take_catalog = async || {
        orchestrator
            .state
            .write()
            .await
            .owner_backups
            .as_mut()
            .expect("store")
            .catalogs
            .remove("net")
            .expect("a catalog")
    };

    let in_memory = take_catalog().await;
    let OwnerBackupStart::Export(reservation) = orchestrator.start_owner_backup(&job).await else {
        panic!("an export is due");
    };
    assert!(reservation.seq > entry.seq, "the catalog on disk was read");
    {
        let state = orchestrator.state.read().await;
        let catalog = &state.owner_backups.as_ref().expect("store").catalogs["net"];
        assert!(catalog.entry(entry.seq).is_some());
        assert_eq!(catalog.entries.len(), in_memory.entries.len());
    }

    take_catalog().await;
    std::fs::write(&path, b"{ damaged").expect("damage the catalog");
    assert!(matches!(
        orchestrator.start_owner_backup(&job).await,
        OwnerBackupStart::Done(false)
    ));
    assert_eq!(std::fs::read(&path).expect("catalog"), b"{ damaged");
    assert!(
        !orchestrator
            .state
            .read()
            .await
            .owner_backups
            .as_ref()
            .expect("store")
            .catalogs
            .contains_key("net")
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The management API's retire (`OperationKind::Retire`, authorised by its
/// own Retire capability) takes the same path as the control RPC.
#[tokio::test]
async fn the_management_api_retires_through_the_same_path() {
    let root = temp_root("retire-management");
    let (orchestrator, _owner, entry) = running_network(&root).await;
    unreachable(&orchestrator, "cpu-c").await;
    orchestrator
        .execute_management_operation("net", crate::management::OperationKind::Retire)
        .await
        .expect("retired");
    let written = tombstone(&root, "net");
    assert_eq!(written.reason, "retired through the management API");
    assert_eq!(written.last_backup_seq, entry.seq);
    let state = orchestrator.state.read().await;
    assert!(!state.network_registry.contains_key("net"));
    assert!(state.network_retired("net"));
    assert_eq!(queued_for(&state, "cpu-c", "net"), vec![unload_type()]);
    drop(state);
    let status = orchestrator
        .get_system_status(Request::new(StatusRequest {}))
        .await
        .expect("status")
        .into_inner();
    assert_eq!(
        status.retired_networks,
        vec!["net".to_owned()],
        "published, so a web UI never steps or saves its copy"
    );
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
    unreachable(&orchestrator, "cpu-c").await;
    let unchanged = |state: &NodeState| {
        assert!(state.network_registry.contains_key("net"));
        assert!(!state.network_retired("net"));
        assert!(!queued_for(state, "cpu-c", "net").contains(&unload_type()));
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
