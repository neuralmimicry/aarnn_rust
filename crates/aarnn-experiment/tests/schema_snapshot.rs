// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The published experiment JSON Schema is a contract with forms, models
//! and clients. Changing it must be deliberate: regenerate the snapshot
//! with `UPDATE_SNAPSHOTS=1 cargo test -p aarnn-experiment --test schema_snapshot`
//! and review the diff.

use std::path::PathBuf;

#[test]
fn experiment_schema_matches_snapshot() {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/snapshots/experiment-schema.json");
    let current =
        serde_json::to_string_pretty(aarnn_experiment::schema::experiment_schema()).unwrap() + "\n";
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &current).unwrap();
        return;
    }
    let stored = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        stored == current,
        "the experiment schema changed; review it and run with UPDATE_SNAPSHOTS=1 to accept"
    );
}
