// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The explorer workflow on the stable-sparse backend, through the real
//! binary and worker processes: import, baseline, GNAT analysis, lesion
//! experiment, optimisation and locked validation. Run optimised:
//! `cargo test --release -p aarnn-explorer --test stable_pipeline`.

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

fn explorer(repo: &Path, args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_aarnn-explorer"))
        .current_dir(repo)
        .env("AARNN_EXPLORER_NO_OS_LIMITS", "1")
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?} failed: {}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A relay circuit for the stable kernel only (no AARNN cell types): a
/// redundant go pathway, a steering relay, a dead-end branch and an
/// isolated cell. Integer dataset IDs exercise exact large-ID handling.
fn circuit() -> Value {
    let id = |k: u64| Value::from(720_575_940_600_000_000u64 + k);
    let names = [
        ("A", "sensory"),
        ("SL", "sensory"),
        ("G1a", "hidden"),
        ("G1b", "hidden"),
        ("G2a", "hidden"),
        ("G2b", "hidden"),
        ("TL", "hidden"),
        ("D1", "hidden"),
        ("D2", "hidden"),
        ("Z", "hidden"),
        ("O_go", "output"),
        ("OL", "output"),
    ];
    let index = |n: &str| names.iter().position(|(m, _)| *m == n).unwrap() as u64;
    let neurons: Vec<Value> = names
        .iter()
        .enumerate()
        .map(|(k, (n, role))| {
            json!({"id": id(k as u64), "role": role, "type": if *role == "sensory" { "" } else { "Relay" }, "region": n})
        })
        .collect();
    let e = |a: &str, b: &str, d: u32| json!({"pre": id(index(a)), "post": id(index(b)), "count": 4, "sign": 1, "delay_ticks": d});
    json!({
        "schema": "aarnn-explorer-sparse-v1",
        "dataset": {"name": "stable-relay-pipeline", "version": "1", "specimen": "synthetic",
                     "coverage": "complete (authored)", "licence": "MIT (project-authored)"},
        "units": {"weight": "synapse-count", "delay": "ticks"},
        "neurons": neurons,
        "edges": [
            e("A", "G1a", 0), e("A", "G1b", 0), e("G1a", "G2a", 1), e("G1b", "G2b", 1),
            e("G2a", "O_go", 0), e("G2b", "O_go", 0), e("SL", "TL", 0), e("TL", "OL", 0),
            e("A", "D1", 0), e("D1", "D2", 1),
        ],
        "dynamics": {
            "weight_conversion": "count-sign-scale", "scale": 1.0,
            "assumption_version": "stable-relay-pipeline-v1",
            "stable": {"model": "stable-integrate-fire-v1", "charge_quantum": 1.0, "default_threshold": 3.0},
        },
    })
}

/// Channels and outputs are named by their dataset IDs (A, SL, O_go, OL).
const SUITE: &str = r#"
schema_version = 1
name = "stable-relay-v1"

[splits]
development = [1, 2, 3]
locked_validation = [101, 102, 103, 104]

[[task]]
id = "go"
family = "discrimination"
duration_ms = 100
jitter_ms = 4
stimulus = [{ channel = "720575940600000000", start_ms = 30, end_ms = 32, value = 1.0, jitter = true }]
measure = [{ name = "go_spikes", output = "720575940600000010", start_ms = 20, end_ms = 80, stat = "spikes" }]
criterion = [{ measure = "go_spikes", op = ">=", value = 1.0 }]

[[task]]
id = "left"
family = "discrimination"
duration_ms = 100
stimulus = [{ channel = "720575940600000001", start_ms = 30, end_ms = 32, value = 1.0 }]
measure = [{ name = "left_spikes", output = "720575940600000011", start_ms = 20, end_ms = 80, stat = "spikes" }]
criterion = [{ measure = "left_spikes", op = ">=", value = 1.0 }]

[[task]]
id = "quiet"
family = "quiescence"
duration_ms = 100
measure = [
  { name = "go", output = "720575940600000010", stat = "spikes" },
  { name = "left", output = "720575940600000011", stat = "spikes" },
]
criterion = [
  { measure = "go", op = "<=", value = 0.0 },
  { measure = "left", op = "<=", value = 0.0 },
]
"#;

#[test]
fn explorer_workflow_runs_on_the_stable_sparse_backend() {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let doc = dir.path().join("circuit.json");
    std::fs::write(&doc, circuit().to_string()).unwrap();
    let suite = dir.path().join("suite.toml");
    std::fs::write(&suite, SUITE).unwrap();
    let config = dir.path().join("profile.toml");
    let base = std::fs::read_to_string(repo.join("configs/explorer/default.toml")).unwrap();
    let text = base
        .lines()
        .map(|l| {
            if l.starts_with("task_suite") {
                format!("task_suite = {:?}", suite.display().to_string())
            } else if l.starts_with("proposal_budget") {
                "proposal_budget = 40".into()
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&config, text).unwrap();
    let (p, c) = (
        project.to_str().unwrap().to_string(),
        config.to_str().unwrap().to_string(),
    );

    let imported = explorer(
        &repo,
        &[
            "import",
            "--project",
            &p,
            "--format",
            "sparse",
            "--input",
            doc.to_str().unwrap(),
            "--name",
            "relay",
            "--backend",
            "stable-sparse",
        ],
    );
    assert_eq!(imported["backend"], "stable-sparse");
    assert_eq!(imported["capability"], "declared-cold-start");

    let base = explorer(
        &repo,
        &[
            "baseline",
            "--project",
            &p,
            "--label",
            "base",
            "--config",
            &c,
        ],
    );
    assert_eq!(base["passed"], true, "{base}");

    let analysis = explorer(
        &repo,
        &["analyse", "--project", &p, "--run", "base", "--config", &c],
    );
    assert!(analysis["traces"].as_u64().unwrap() > 0, "{analysis}");

    let plan = dir.path().join("plan.json");
    std::fs::write(
        &plan,
        json!({
            "schema": "aarnn-explorer-plan-v1", "split": "development",
            "interventions": [
                {"id": "ablate-G1a", "selection": {"kind": "neurons", "ids": ["720575940600000002"]}, "action": {"kind": "neuron-ablation"}},
                {"id": "ablate-go-both", "selection": {"kind": "neurons", "ids": ["720575940600000002", "720575940600000003"]}, "action": {"kind": "neuron-ablation"}},
                {"id": "silence-TL", "selection": {"kind": "neurons", "ids": ["720575940600000006"]}, "action": {"kind": "silence", "start_ms": 0.0, "end_ms": 100.0}},
            ],
        })
        .to_string(),
    )
    .unwrap();
    let experiment = explorer(
        &repo,
        &[
            "experiment",
            "--project",
            &p,
            "--plan",
            plan.to_str().unwrap(),
            "--config",
            &c,
        ],
    );
    assert_eq!(experiment["sham_matches_intact"], true, "{experiment}");
    assert_eq!(experiment["source_unchanged"], true);
    let rows = experiment["rows"].as_array().unwrap();
    let row = |id: &str| {
        rows.iter()
            .find(|x| x["intervention"]["id"] == id)
            .unwrap_or_else(|| panic!("no row {id}: {experiment}"))
    };
    assert_eq!(row("ablate-G1a")["passed"], true);
    assert_eq!(row("ablate-go-both")["passed"], false);
    assert_eq!(row("ablate-go-both")["failed_tasks"], json!(["go"]));
    assert_eq!(row("silence-TL")["failed_tasks"], json!(["left"]));

    let optimised = explorer(&repo, &["optimise", "--project", &p, "--config", &c]);
    assert_eq!(optimised["result"], "candidate", "{optimised}");
    assert!(
        optimised["selected_cost"]["hidden"].as_u64().unwrap()
            < optimised["intact_cost"]["hidden"].as_u64().unwrap(),
        "{optimised}"
    );
    let validated = explorer(&repo, &["validate", "--project", &p, "--config", &c]);
    assert_eq!(
        validated["behavioural_preservation"], "passed",
        "{validated}"
    );
}
