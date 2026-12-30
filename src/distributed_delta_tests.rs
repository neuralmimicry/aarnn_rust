// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Incremental owner backups (D7) through the orchestrator's backup path:
//! the first backup of a line is full (its base), later ones are deltas of
//! it, a full restore is always the base and one delta, retention never
//! leaves a delta without its base, and a new base replaces the old line
//! once it is old enough.

use super::central_backup_tests::{
    backup_owner, deliver_load, orchestrator_with_backups, register_network, temp_root,
};
use super::*;
use crate::central_backup::{BackupEntry, DeltaPolicy};

/// The layers of `net` the placement gave `node_id`.
async fn owned_layers(orchestrator: &DistributedNode, node_id: &str) -> Vec<u32> {
    let layers = orchestrator.state.read().await.network_registry["net"].distribution[node_id]
        .layers
        .clone();
    assert!(!layers.is_empty(), "{node_id} owns layers of net");
    layers
}

async fn set_delta_policy(orchestrator: &DistributedNode, policy: Option<DeltaPolicy>) {
    orchestrator
        .state
        .write()
        .await
        .owner_backups
        .as_mut()
        .expect("store")
        .config
        .delta = policy;
}

async fn step_owner(owner: &DistributedNode, steps: usize) {
    let state = owner.state.read().await;
    let mut network = state.networks["net"].write().await;
    for _ in 0..steps {
        let _ = network.runner.step(None);
    }
}

async fn catalog_of(orchestrator: &DistributedNode) -> crate::central_backup::BackupCatalog {
    orchestrator
        .state
        .read()
        .await
        .owner_backups
        .as_ref()
        .expect("store")
        .catalogs["net"]
        .clone()
}

/// Network `net` on its owner node-a, with incremental backups on and one
/// (full) backup taken.
async fn incremental_network(
    root: &std::path::Path,
) -> (DistributedNode, DistributedNode, Vec<u32>, BackupEntry) {
    let orchestrator = orchestrator_with_backups(root).await;
    set_delta_policy(
        &orchestrator,
        Some(DeltaPolicy::with_interval(Duration::from_secs(900))),
    )
    .await;
    let (_, payload) = fresh_single_neuron_snapshot(1, NeuronModel::Aarnn, Learning::Aarnn)
        .expect("fresh snapshot");
    register_network(&orchestrator, "net", &payload, 1, &["node-a"], &[]).await;
    orchestrator.rebalance_networks().await;
    let owner = DistributedNode::new("node-a".to_owned(), false);
    deliver_load(&orchestrator, &owner, "node-a", "net").await;
    let layers = owned_layers(&orchestrator, "node-a").await;
    let base = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert!(base.delta.is_none(), "the first backup of a line is full");
    (orchestrator, owner, layers, base)
}

/// Later backups of the line are deltas of its base, each smaller than the
/// snapshot, verified as the owner's export it composes; the store keeps
/// the base however many generations pass, the catalog on disk lists them
/// apart, and the composed restore point loads as the owner's runner.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn later_backups_are_deltas_that_restore_the_owners_exact_state() {
    let root = temp_root("delta-backups");
    let (orchestrator, owner, layers, base) = incremental_network(&root).await;
    let directory = crate::central_backup::network_dir(&root, "net");
    let mut deltas = Vec::new();
    for _ in 0..4 {
        step_owner(&owner, 5).await;
        let entry = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
        let delta = entry.delta.clone().expect("stored as a delta");
        assert_eq!(delta.base_seq, base.seq);
        assert_eq!(delta.base_file, base.file);
        assert!(entry.file.ends_with(crate::backup_delta::DELTA_EXTENSION));
        let file = directory.join(&entry.file);
        assert_eq!(
            std::fs::metadata(&file).expect("delta").len(),
            delta.file_bytes
        );
        assert!(
            delta.file_bytes < entry.bytes,
            "{} bytes stored for {}",
            delta.file_bytes,
            entry.bytes
        );
        crate::central_backup::verify_entry(&root, "net", &entry)
            .expect("the delta composes the owner's export");
        deltas.push(entry);
    }
    let catalog = catalog_of(&orchestrator).await;
    assert!(
        catalog.entries.iter().any(|entry| entry.seq == base.seq),
        "the base is kept past the generations"
    );
    assert!(directory.join(&base.file).exists());
    let latest = catalog
        .restore_point_for(&layers)
        .expect("a restore point")
        .clone();
    assert_eq!(Some(latest.seq), deltas.last().map(|entry| entry.seq));
    let on_disk = crate::central_backup::load_catalog(&root, "net")
        .expect("readable")
        .expect("written");
    assert_eq!(on_disk.entries, catalog.entries);
    let text = std::fs::read_to_string(crate::central_backup::catalog_path(&root, "net"))
        .expect("catalog file");
    let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert!(
        value["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .all(|entry| entry.get("delta").is_none()),
        "an older release reads full backups only"
    );

    // The full restore: the base and the restore point's delta, held as
    // one composed file and loaded as the owner's runner.
    let held = crate::central_backup::held_snapshot_path(&root, "net", &latest).expect("held");
    let composed = std::fs::read_to_string(&held).expect("composed");
    let mut restored = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    restored.import_network_json(&composed).expect("loads");
    let live = {
        let state = owner.state.read().await;
        let live = state.networks["net"].read().await;
        assert_eq!(restored.t, live.runner.t);
        live.runner.snapshot()
    };
    assert_eq!(restored.t as u64, latest.step);
    let restored = restored.snapshot();
    assert_eq!(
        serde_json::to_value(&restored.w_hh_rec).unwrap(),
        serde_json::to_value(&live.w_hh_rec).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&restored.runtime_state).unwrap(),
        serde_json::to_value(&live.runtime_state).unwrap()
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A base older than the rebase interval makes the next backup full: the
/// new line's deltas are of it, and the old base and its deltas go once no
/// kept delta needs them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_base_is_replaced_and_its_line_removed_once_unneeded() {
    let root = temp_root("delta-rebase");
    let (orchestrator, owner, layers, base) = incremental_network(&root).await;
    let directory = crate::central_backup::network_dir(&root, "net");
    step_owner(&owner, 5).await;
    let old_delta = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert!(old_delta.delta.is_some());

    let mut policy = DeltaPolicy::with_interval(Duration::from_secs(900));
    policy.rebase_after = Duration::ZERO;
    set_delta_policy(&orchestrator, Some(policy)).await;
    step_owner(&owner, 5).await;
    let rebased = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert!(rebased.delta.is_none(), "a new base");
    assert!(rebased.file.ends_with(".snapshot.json"));
    // The old line is still a full restore (a generation) until the new
    // line has a delta of its own.
    assert!(directory.join(&base.file).exists());
    assert!(directory.join(&old_delta.file).exists());

    set_delta_policy(
        &orchestrator,
        Some(DeltaPolicy::with_interval(Duration::from_secs(900))),
    )
    .await;
    step_owner(&owner, 5).await;
    let next = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert_eq!(
        next.delta.as_ref().map(|delta| delta.base_seq),
        Some(rebased.seq)
    );
    eventually_gone(&directory.join(&old_delta.file)).await;
    eventually_gone(&directory.join(&base.file)).await;
    let kept = catalog_of(&orchestrator)
        .await
        .entries
        .iter()
        .map(|entry| entry.seq)
        .collect::<Vec<_>>();
    assert_eq!(kept, vec![rebased.seq, next.seq]);
    crate::central_backup::verify_entry(&root, "net", &next).expect("composes");
    let _ = std::fs::remove_dir_all(root);
}

/// A base whose file is gone (or not its recorded size) is never written
/// against: the backup is written full instead, and becomes the new base.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_backup_over_a_missing_base_is_written_full() {
    let root = temp_root("delta-missing-base");
    let (orchestrator, owner, layers, base) = incremental_network(&root).await;
    let directory = crate::central_backup::network_dir(&root, "net");
    std::fs::rename(
        directory.join(&base.file),
        directory.join(format!("{}.moved", base.file)),
    )
    .expect("move the base away");
    step_owner(&owner, 5).await;
    let entry = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert!(entry.delta.is_none(), "written full");
    crate::central_backup::verify_entry(&root, "net", &entry).expect("sound");
    step_owner(&owner, 5).await;
    let next = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
    assert_eq!(
        next.delta.as_ref().map(|delta| delta.base_seq),
        Some(entry.seq)
    );
    let _ = std::fs::remove_dir_all(root);
}

/// With incremental backups off every backup is full, as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn with_deltas_off_every_backup_is_full() {
    let root = temp_root("delta-off");
    let (orchestrator, owner, layers, _) = incremental_network(&root).await;
    set_delta_policy(&orchestrator, None).await;
    for _ in 0..2 {
        step_owner(&owner, 5).await;
        let entry = backup_owner(&orchestrator, &owner, "net", "node-a", &layers).await;
        assert!(entry.delta.is_none());
    }
    let _ = std::fs::remove_dir_all(root);
}

/// Files removed after the catalog is written go on a blocking thread.
async fn eventually_gone(path: &std::path::Path) {
    for _ in 0..200 {
        if !path.exists() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{} was not removed", path.display());
}
