// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use aarnn_rust::config::NetworkConfig;
use aarnn_rust::engine::NeuronCapExceeded;
use aarnn_rust::morphology_contract::DisplayMode;
use aarnn_rust::runtime::{
    MAX_PENDING_SENSORY_FRAMES, RuntimeConfig, RuntimeManager, WorkspaceLimits,
};
use aarnn_rust::runtime_api::{
    WorkspaceControlAction, WorkspaceCreateRequest, WorkspaceDetailResponse, WorkspaceImportRequest,
};
use std::path::PathBuf;
use tokio::time::{Duration, Instant};

fn temp_runtime_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("aarnn-runtime-test-{:08x}", fastrand::u32(..)));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn wait_for_workspace_step(
    runtime: &RuntimeManager,
    user_id: &str,
    workspace_id: &str,
    min_step: u64,
) -> WorkspaceDetailResponse {
    // CI runs this readiness check after the full library suite.  Keep the
    // assertion bounded, but allow a loaded runner time to schedule the
    // runtime worker before treating a healthy startup as a failure.
    // The x64 verification runner can be heavily loaded after the full test
    // suite has built and exercised the morphology paths.  Workspace startup
    // is still bounded, but the readiness assertion must not turn scheduler
    // contention into a false persistence failure.
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let detail = runtime
            .workspace_detail(user_id, workspace_id)
            .await
            .unwrap();
        if detail.status.step > min_step {
            return detail;
        }
        if Instant::now() >= deadline {
            panic!(
                "workspace '{workspace_id}' did not advance beyond step {min_step}; current step {}",
                detail.status.step
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_manager_persists_and_resumes_workspace_state() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 5,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        autosave_steps: 1,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 5,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();

    let mut network = NetworkConfig::default();
    network.num_sensory_neurons = 3;
    network.num_hidden_layers = 2;
    network.num_hidden_per_layer_initial = 4;
    network.num_output_neurons = 2;
    // This fixture exercises the matrix-backed topology contract. Morphology
    // mode owns its topology through a separate feature-gated representation
    // and intentionally clears these compatibility matrices at startup.
    network.growth_enabled = false;
    network.use_morphology = false;

    let detail = runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("alpha".to_string()),
                name: Some("Alpha".to_string()),
                config_json: Some(serde_json::to_string(&network).unwrap()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(detail.summary.workspace_id, "alpha");

    let topology = runtime
        .workspace_topology("alice", "alpha", 64, 128)
        .await
        .unwrap();
    assert_eq!(topology.workspace_id, "alpha");
    assert_eq!(topology.topology.schema_version, 1);
    assert!(!topology.topology.layers.is_empty());
    assert!(!topology.topology.edges.is_empty());
    assert!(topology.topology.edges.len() <= 128);

    runtime
        .control_workspace("alice", "alpha", WorkspaceControlAction::Start)
        .await
        .unwrap();
    let stepped = wait_for_workspace_step(&runtime, "alice", "alpha", 0).await;
    assert!(stepped.status.step > 0);
    runtime
        .control_workspace("alice", "alpha", WorkspaceControlAction::Save)
        .await
        .unwrap();
    runtime.shutdown().await;
    drop(runtime);

    let resumed = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 5,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        autosave_steps: 1,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 5,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();
    let detail = resumed.workspace_detail("alice", "alpha").await.unwrap();
    assert!(detail.status.step > 0);
    resumed.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_saves_running_workspaces_despite_the_autosave_floor() {
    let root = temp_runtime_dir();
    let config = |root: &std::path::Path| RuntimeConfig {
        root_dir: root.to_path_buf(),
        tick_interval_ms: 5,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        // A floor far longer than the test: background autosaves never run.
        autosave_steps: 1,
        autosave_min_interval_ms: 3_600_000,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 5,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    };
    let runtime = RuntimeManager::new(config(&root)).await.unwrap();
    let mut network = NetworkConfig::default();
    network.num_sensory_neurons = 3;
    network.num_hidden_layers = 1;
    network.num_hidden_per_layer_initial = 4;
    network.num_output_neurons = 2;
    network.growth_enabled = false;
    network.use_morphology = false;
    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("beta".to_string()),
                config_json: Some(serde_json::to_string(&network).unwrap()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    runtime
        .control_workspace("alice", "beta", WorkspaceControlAction::Start)
        .await
        .unwrap();
    let stepped = wait_for_workspace_step(&runtime, "alice", "beta", 3).await;
    assert!(stepped.status.step > 3);
    // No explicit Save: only the shutdown flush can persist these steps.
    runtime.shutdown().await;
    drop(runtime);

    let resumed = RuntimeManager::new(config(&root)).await.unwrap();
    let detail = resumed.workspace_detail("alice", "beta").await.unwrap();
    assert!(
        detail.status.step > 3,
        "shutdown flush lost progress: resumed at step {}",
        detail.status.step
    );
    resumed.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn workspace_display_projection_is_bounded_and_keeps_saved_snapshot_unchanged() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 10,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: 1,
        resume_existing_workspaces: false,
        autosave_steps: 10,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 10,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();
    let mut network = NetworkConfig::default();
    network.num_sensory_neurons = 3;
    network.num_hidden_layers = 2;
    network.num_hidden_per_layer_initial = 4;
    network.num_output_neurons = 2;
    network.growth_enabled = false;
    network.use_morphology = false;
    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("alpha".to_owned()),
                config_json: Some(serde_json::to_string(&network).unwrap()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();

    let snapshot_path = root.join("users/alice/workspaces/alpha/latest.snapshot.json");
    let saved_before = std::fs::read(&snapshot_path).unwrap();
    let projection = runtime
        .workspace_display_projection(
            "alice",
            "alpha",
            None,
            Some(DisplayMode::Anatomical),
            usize::MAX,
            usize::MAX,
            None,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(projection.snapshot_bytes, saved_before.len() as u64);
    assert_eq!(projection.display_snapshots.len(), 1);
    let anatomical = projection.display_snapshots.get("anatomical").unwrap();
    assert_eq!(anatomical.mode, DisplayMode::Anatomical);
    assert!(anatomical.nodes.len() <= 4096);
    assert!(anatomical.edges.len() <= 8192);
    let metadata: serde_json::Value = serde_json::from_str(&projection.snapshot_json).unwrap();
    assert!(metadata.get("net").is_some());
    assert!(metadata.get("t").is_some());
    assert!(metadata.get("t_ms").is_some());
    assert!(metadata.get("w_in").is_none());
    assert_eq!(std::fs::read(&snapshot_path).unwrap(), saved_before);

    let unchanged = runtime
        .workspace_display_projection(
            "alice",
            "alpha",
            Some(u64::MAX),
            Some(DisplayMode::Anatomical),
            512,
            4096,
            None,
        )
        .await
        .unwrap();
    assert!(unchanged.is_none());
    assert!(
        runtime
            .workspace_display_projection(
                "bob",
                "alpha",
                None,
                Some(DisplayMode::Anatomical),
                512,
                4096,
                None,
            )
            .await
            .is_err()
    );

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn runtime_manager_isolates_users_by_workspace_root() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 10,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        autosave_steps: 10,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 10,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();

    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("shared".to_string()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    runtime
        .create_workspace(
            "bob",
            WorkspaceCreateRequest {
                workspace_id: Some("shared".to_string()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();

    let alice = runtime.list_workspaces("alice").await.unwrap();
    let bob = runtime.list_workspaces("bob").await.unwrap();
    assert_eq!(alice.len(), 1);
    assert_eq!(bob.len(), 1);
    assert_eq!(alice[0].workspace_id, "shared");
    assert_eq!(bob[0].workspace_id, "shared");

    let alice_status = runtime.runtime_status("alice").await.unwrap();
    assert_eq!(alice_status.total_users, 1);
    assert_eq!(alice_status.total_workspaces, 1);
    assert_eq!(alice_status.running_workspaces, 0);

    let bob_status = runtime.runtime_status("bob").await.unwrap();
    assert_eq!(bob_status.total_users, 1);
    assert_eq!(bob_status.total_workspaces, 1);
    assert_eq!(bob_status.running_workspaces, 0);

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn runtime_manager_lists_requested_workspace_owners_in_order() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 10,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        autosave_steps: 10,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 10,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();

    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("alpha".to_string()),
                name: Some("Alice Alpha".to_string()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    runtime
        .create_workspace(
            "system",
            WorkspaceCreateRequest {
                workspace_id: Some("alpha".to_string()),
                name: Some("System Alpha".to_string()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();

    let combined = runtime
        .list_workspaces_for_users(["alice", "system"])
        .await
        .unwrap();
    assert_eq!(combined.len(), 2);
    assert_eq!(combined[0].owner_id, "alice");
    assert_eq!(combined[0].workspace_id, "alpha");
    assert_eq!(combined[1].owner_id, "system");
    assert_eq!(combined[1].workspace_id, "alpha");

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn runtime_manager_enforces_loaded_workspace_cap_on_create_and_restart() {
    let root = temp_runtime_dir();
    let initial = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        max_loaded_workspaces: 2,
        continuum: None,
        ..RuntimeConfig::default()
    })
    .await
    .unwrap();
    for workspace_id in ["alpha", "beta"] {
        initial
            .create_workspace(
                "alice",
                WorkspaceCreateRequest {
                    workspace_id: Some(workspace_id.to_string()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
    }
    let error = initial
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("gamma".to_string()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .expect_err("workspace creation must stop at the resident-engine cap");
    assert!(error.to_string().contains("memory limit reached"));
    initial.shutdown().await;
    drop(initial);

    let restarted = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        max_loaded_workspaces: 1,
        continuum: None,
        ..RuntimeConfig::default()
    })
    .await
    .unwrap();
    assert_eq!(restarted.list_workspaces("alice").await.unwrap().len(), 1);
    restarted.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

fn hosted_runtime_config(root: &std::path::Path) -> RuntimeConfig {
    RuntimeConfig {
        root_dir: root.to_path_buf(),
        tick_interval_ms: 10,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: false,
        autosave_steps: 10,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 10,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    }
}

fn small_io_config(sensory: usize, hidden: usize, outputs: usize) -> String {
    let config = NetworkConfig {
        num_sensory_neurons: sensory,
        num_hidden_layers: 1,
        num_hidden_per_layer_initial: hidden,
        num_output_neurons: outputs,
        ..NetworkConfig::default()
    };
    serde_json::to_string(&config).unwrap()
}

#[tokio::test]
async fn hosted_neuron_cap_refuses_oversized_brains_and_rolls_back_imports() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();

    let refused = runtime
        .create_workspace_with_limits(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("too-big".to_string()),
                config_json: Some(small_io_config(4, 32, 2)),
                ..WorkspaceCreateRequest::default()
            },
            WorkspaceLimits {
                max_total_neurons: 8,
            },
        )
        .await
        .unwrap_err();
    let exceeded = refused
        .downcast_ref::<NeuronCapExceeded>()
        .expect("a neuron cap error");
    assert_eq!(exceeded.cap, 8);
    assert!(exceeded.total > 8);
    assert!(runtime.list_workspaces("alice").await.unwrap().is_empty());

    // A huge config is refused from its declared size, before allocation.
    let huge = runtime
        .create_workspace_with_limits(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("huge".to_string()),
                config_json: Some(small_io_config(4, 50_000_000, 2)),
                ..WorkspaceCreateRequest::default()
            },
            WorkspaceLimits {
                max_total_neurons: 64,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        huge.downcast_ref::<NeuronCapExceeded>()
            .map(|err| err.total),
        Some(50_000_006)
    );

    let created = runtime
        .create_workspace_with_limits(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("brain".to_string()),
                config_json: Some(small_io_config(4, 4, 2)),
                ..WorkspaceCreateRequest::default()
            },
            WorkspaceLimits {
                max_total_neurons: 64,
            },
        )
        .await
        .unwrap();
    let initial_total = created.summary.total_neurons;
    assert!(initial_total > 0 && initial_total <= 64);

    let import_error = runtime
        .import_workspace_json_with_limits(
            "alice",
            "brain",
            WorkspaceImportRequest {
                payload_json: small_io_config(4, 200, 2),
                kind: None,
                replace_baseline: None,
                auto_start: None,
                neuron_model: None,
                learning_rule: None,
            },
            WorkspaceLimits {
                max_total_neurons: 64,
            },
        )
        .await
        .unwrap_err();
    assert!(import_error.downcast_ref::<NeuronCapExceeded>().is_some());
    let detail = runtime.workspace_detail("alice", "brain").await.unwrap();
    assert_eq!(detail.summary.total_neurons, initial_total);

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn aer_frames_queue_in_order_and_apply_on_the_next_step() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();
    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("robot".to_string()),
                config_json: Some(small_io_config(4, 4, 2)),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        runtime
            .workspace_sensory_len("alice", "robot")
            .await
            .unwrap(),
        4
    );
    assert!(
        runtime
            .queue_workspace_sensory("alice", "robot", vec![1, 0])
            .await
            .is_err(),
        "a frame must address every sensory neuron"
    );
    let queued = runtime
        .queue_workspace_sensory("alice", "robot", vec![1, 0, 1, 0])
        .await
        .unwrap();
    assert_eq!(queued.accepted_spikes, 2);
    assert_eq!(queued.queued_frames, 1);
    runtime
        .queue_workspace_sensory("alice", "robot", vec![0, 1, 0, 0])
        .await
        .unwrap();

    // Frame contents reaching the engine are checked in the runtime unit
    // tests; here the public API must drain the queue one frame per step.
    runtime
        .control_workspace("alice", "robot", WorkspaceControlAction::Step)
        .await
        .unwrap();
    let output = runtime
        .workspace_aer_output("alice", "robot", None)
        .await
        .unwrap();
    assert_eq!(output.pending_input_frames, 1);
    assert_eq!(output.num_output_neurons, 2);

    runtime
        .control_workspace("alice", "robot", WorkspaceControlAction::Step)
        .await
        .unwrap();
    let drained = runtime
        .workspace_aer_output("alice", "robot", None)
        .await
        .unwrap();
    assert_eq!(drained.pending_input_frames, 0);
    let later = runtime
        .workspace_aer_output("alice", "robot", Some(u64::MAX - 1))
        .await
        .unwrap();
    assert!(later.output_history.is_empty());

    for _ in 0..MAX_PENDING_SENSORY_FRAMES {
        runtime
            .queue_workspace_sensory("alice", "robot", vec![0, 0, 0, 1])
            .await
            .unwrap();
    }
    assert!(
        runtime
            .queue_workspace_sensory("alice", "robot", vec![0, 0, 0, 1])
            .await
            .is_err(),
        "a full input queue must push back"
    );

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn peripheral_grants_persist_and_count_distinct_devices_per_owner() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();
    for workspace_id in ["left", "right"] {
        runtime
            .create_workspace(
                "alice",
                WorkspaceCreateRequest {
                    workspace_id: Some(workspace_id.to_string()),
                    config_json: Some(small_io_config(2, 2, 1)),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
    }
    runtime
        .grant_workspace_principal("alice", "left", "svc_robot")
        .await
        .unwrap();
    runtime
        .grant_workspace_principal("alice", "right", "svc_robot")
        .await
        .unwrap();
    let grants = runtime
        .grant_workspace_principal("alice", "left", "svc_arm")
        .await
        .unwrap();
    assert_eq!(grants.principals, vec!["svc_arm", "svc_robot"]);
    assert!(
        runtime
            .grant_workspace_principal("alice", "left", "bad principal/../x")
            .await
            .is_err()
    );
    assert_eq!(
        runtime.owner_peripheral_principals("alice").await.unwrap(),
        vec!["svc_arm", "svc_robot"]
    );
    assert!(
        runtime
            .workspace_grants_principal("alice", "right", "SVC_ROBOT")
            .await
    );
    assert!(
        !runtime
            .workspace_grants_principal("alice", "right", "svc_arm")
            .await
    );
    assert!(
        !runtime
            .workspace_grants_principal("bob", "left", "svc_robot")
            .await
    );
    runtime
        .revoke_workspace_principal("alice", "left", "svc_arm")
        .await
        .unwrap();
    runtime.shutdown().await;

    let restarted = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();
    assert_eq!(
        restarted
            .owner_peripheral_principals("alice")
            .await
            .unwrap(),
        vec!["svc_robot"]
    );
    restarted.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn deleting_a_workspace_removes_it_without_leaving_it_loadable() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();
    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("gone".to_string()),
                config_json: Some(small_io_config(2, 2, 1)),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    runtime.delete_workspace("alice", "gone").await.unwrap();
    assert!(runtime.list_workspaces("alice").await.unwrap().is_empty());
    assert!(!root.join("users/alice/workspaces/gone").exists());
    let trash_left = std::fs::read_dir(root.join("trash"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(trash_left, 0, "a local filesystem leaves nothing in trash");
    runtime.shutdown().await;

    let restarted = RuntimeManager::new(hosted_runtime_config(&root))
        .await
        .unwrap();
    assert!(restarted.list_workspaces("alice").await.unwrap().is_empty());
    restarted.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn network_ownership_requires_a_unique_owner() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        initial_reconcile_delay_ms: 60_000,
        continuum: None,
        resume_existing_workspaces: false,
        ..RuntimeConfig::default()
    })
    .await
    .unwrap();
    for (owner, workspace_id) in [("alice", "alpha"), ("alice", "shared"), ("bob", "shared")] {
        runtime
            .create_workspace(
                owner,
                WorkspaceCreateRequest {
                    workspace_id: Some(workspace_id.to_string()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
    }

    assert!(
        runtime
            .network_owned_exclusively_by("alice", "alpha")
            .await
            .unwrap()
    );
    // Owner IDs are normalised the same way the workspace store keys them.
    assert!(
        runtime
            .network_owned_exclusively_by(" Alice ", "alpha")
            .await
            .unwrap()
    );
    for (owner, network_id) in [
        ("bob", "alpha"),
        ("alice", "shared"),
        ("bob", "shared"),
        ("alice", "missing"),
        ("alice", "ALPHA"),
        ("alice", ""),
    ] {
        assert!(
            !runtime
                .network_owned_exclusively_by(owner, network_id)
                .await
                .unwrap(),
            "{owner} must not own network '{network_id}'"
        );
    }

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}

/// A manual save must not be starved by a workspace that steps and autosaves
/// on every tick: the scheduler re-takes the lease each tick, so a save that
/// only polled the lease could time out (seen on a slow-disk CI runner).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_saves_succeed_while_the_workspace_steps_every_tick() {
    let root = temp_runtime_dir();
    let runtime = RuntimeManager::new(RuntimeConfig {
        root_dir: root.clone(),
        tick_interval_ms: 1,
        initial_reconcile_delay_ms: 0,
        local_worker_limit: 1,
        max_loaded_workspaces: usize::MAX,
        resume_existing_workspaces: true,
        autosave_steps: 1,
        autosave_min_interval_ms: 0,
        manifest_persist_interval_ms: 0,
        continuum: None,
        reconcile_interval_ms: 5,
        autoscaler_interval_ms: 50,
        orchestrator_addr: None,
    })
    .await
    .unwrap();
    let mut network = NetworkConfig::default();
    network.num_sensory_neurons = 3;
    network.num_hidden_layers = 2;
    network.num_hidden_per_layer_initial = 4;
    network.num_output_neurons = 2;
    network.growth_enabled = false;
    network.use_morphology = false;
    runtime
        .create_workspace(
            "alice",
            WorkspaceCreateRequest {
                workspace_id: Some("busy".to_string()),
                name: Some("Busy".to_string()),
                config_json: Some(serde_json::to_string(&network).unwrap()),
                ..WorkspaceCreateRequest::default()
            },
        )
        .await
        .unwrap();
    runtime
        .control_workspace("alice", "busy", WorkspaceControlAction::Start)
        .await
        .unwrap();

    let mut last_step = wait_for_workspace_step(&runtime, "alice", "busy", 0)
        .await
        .status
        .step;
    for round in 0..20 {
        let saved = runtime
            .control_workspace("alice", "busy", WorkspaceControlAction::Save)
            .await
            .unwrap_or_else(|err| panic!("save {round} failed: {err:#}"));
        assert!(saved.summary.running, "save {round} stopped the workspace");
        // Stepping resumes after each save.
        last_step = wait_for_workspace_step(&runtime, "alice", "busy", last_step)
            .await
            .status
            .step;
    }

    runtime.shutdown().await;
    let _ = std::fs::remove_dir_all(root);
}
