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

#[test]
fn improving_fpaa_circuits_are_recorded_with_netlists() {
    let (report, _) = run(3, 240.0);
    assert!(
        !report.circuits.is_empty(),
        "no circuit recorded in 240 s (FPAA windows: {:?})",
        report.window_share
    );
    let mut best: std::collections::BTreeMap<String, f64> = Default::default();
    for r in &report.circuits {
        // A simulated board is never reported as hardware.
        assert_eq!(
            r.substrate,
            aarnn_fpaa_orchestrator::circuit::Substrate::FpaaSimulated
        );
        assert!(r.evidence.fitness.health.ok());
        assert!(r.behaviour.error_vs_requested_pct.abs() <= r.behaviour.tolerance_pct);
        let bar = r
            .evidence
            .previous_best
            .or(r.evidence.baseline_reward)
            .unwrap();
        assert!(r.evidence.reward > bar + r.evidence.margin);
        // Each context's logged reward only goes up.
        if let Some(prev) = best.get(&r.aarnn.context) {
            assert!(r.evidence.reward > *prev);
        }
        best.insert(r.aarnn.context.clone(), r.evidence.reward);
        let spice = r
            .spice
            .as_ref()
            .expect("the simulated board reports the CAB clock");
        assert!(spice.netlist.contains(".tran"));
        let chip = r.behaviour.predicted_hz.unwrap();
        assert!((spice.ideal_hz / chip - 1.0).abs() < 1e-9);
        assert!(
            r.aarnn
                .portion
                .contains(&format!("hidden layer {}", r.aarnn.layer))
        );
        assert!(!r.fpaa.blocks.is_empty());
    }
}
