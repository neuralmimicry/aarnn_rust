// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The whole loop (telemetry, selection, evolution, simulated board,
//! commands applied to a synthetic network) is a pure function of the
//! seed: the decision log, the replay source, must not depend on anything
//! else.

use aarnn_fpaa_orchestrator::board::{SimulatedBoard, SimulatedBoardConfig};
use aarnn_fpaa_orchestrator::orchestrator::OrchestratorConfig;
use aarnn_fpaa_orchestrator::simulate::{SimulationConfig, SimulationReport, run_simulation};

fn run(seed: u64, seconds: f64) -> (SimulationReport, Vec<String>) {
    let cfg = SimulationConfig {
        layers: 4,
        seconds,
        seed,
        plan_every_ticks: 10,
        orchestrator: OrchestratorConfig {
            seed,
            ..Default::default()
        },
    };
    let board = SimulatedBoard::new(SimulatedBoardConfig {
        seed,
        ..Default::default()
    });
    let mut lines = Vec::new();
    let report = run_simulation(&cfg, Box::new(board), |d| {
        lines.push(serde_json::to_string(d).unwrap());
    });
    (report, lines)
}

#[test]
fn same_seed_same_decisions() {
    let (a, la) = run(7, 30.0);
    let (b, lb) = run(7, 30.0);
    assert_eq!(a.digest, b.digest);
    assert_eq!(la, lb);
    assert!(a.decisions > 20, "{}", a.decisions);
    assert!(
        a.layers.iter().all(|l| l.orchestrator.is_some()),
        "every layer assessed"
    );
    let (c, _) = run(8, 30.0);
    assert_ne!(a.digest, c.digest);
}

#[test]
fn every_command_is_logically_timed() {
    let (_, lines) = run(3, 20.0);
    for line in lines {
        let d: serde_json::Value = serde_json::from_str(&line).unwrap();
        if let Some(cmd) = d.get("command") {
            let tick = d["tick"].as_u64().unwrap();
            let eff = cmd["effective_tick"].as_u64().unwrap();
            assert!(eff > tick, "{line}");
            if cmd["command"] == "set_layer_rhythm" {
                assert!(cmd["staleness_ticks"].as_u64().unwrap() >= 1);
                if cmd["source"]["substrate"] == "fpaa" {
                    assert_eq!(cmd["freq_hz"], cmd["source"]["measured_hz"]);
                }
            }
        }
    }
}
