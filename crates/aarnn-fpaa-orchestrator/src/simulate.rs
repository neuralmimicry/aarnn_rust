// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The full loop on the synthetic network, synchronously and
//! deterministically (same seed, same decisions), with a report.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board::FpaaBoard;
use crate::orchestrator::{
    Command, Decision, DecisionEvent, LayerSummary, Orchestrator, OrchestratorConfig, RhythmSource,
    decision_digest,
};
use crate::synthetic::{LayerInfo, SyntheticConfig, SyntheticNetwork};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SimulationConfig {
    pub layers: usize,
    pub seconds: f64,
    pub seed: u64,
    pub plan_every_ticks: u64,
    pub orchestrator: OrchestratorConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerReport {
    pub network: LayerInfo,
    pub orchestrator: Option<LayerSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrajectoryPoint {
    pub t_s: f64,
    pub mean_primary: f64,
    pub windows: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SimulationReport {
    pub seed: u64,
    pub seconds: f64,
    pub evolve: bool,
    pub board: String,
    pub layers: Vec<LayerReport>,
    pub decisions: usize,
    pub digest: String,
    pub accepted: usize,
    pub rejected: usize,
    pub fallbacks: usize,
    pub commands_fpaa: usize,
    pub commands_software: usize,
    pub commands_clear: usize,
    /// Share of evaluation windows per kernel.
    pub window_share: BTreeMap<String, f64>,
    /// Mean primary fitness of evaluation windows per time bin.
    pub trajectory: Vec<TrajectoryPoint>,
    /// Mean primary fitness of windows in the first and last third.
    pub early_mean_primary: f64,
    pub late_mean_primary: f64,
    /// Circuit provenance records made (simulated substrate).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub circuits: Vec<crate::circuit::CircuitRecord>,
}

/// Run the loop for `cfg.seconds` of logical time. `decisions` receives
/// every decision as it is made (for a JSON-lines log).
pub fn run_simulation(
    cfg: &SimulationConfig,
    board: Box<dyn FpaaBoard>,
    mut decisions: impl FnMut(&Decision),
) -> SimulationReport {
    let net_cfg = SyntheticConfig {
        layers: cfg.layers,
        seed: cfg.seed,
        dt_ms: 1.0,
    };
    let mut net = SyntheticNetwork::new(&net_cfg);
    let mut orch = Orchestrator::new(cfg.orchestrator.clone(), board);
    let ticks = (cfg.seconds * 1000.0 / net_cfg.dt_ms).round() as u64;
    let mut all: Vec<Decision> = Vec::new();
    let mut commands: Vec<Command> = Vec::new();
    let mut circuits = Vec::new();
    for _ in 0..ticks {
        let frame = net.step();
        orch.observe(&frame);
        if frame.tick.is_multiple_of(cfg.plan_every_ticks.max(1)) {
            let cmds = orch.plan(frame.tick);
            commands.extend(cmds.iter().cloned());
            net.apply(cmds);
            for d in orch.take_decisions() {
                decisions(&d);
                all.push(d);
            }
            circuits.extend(orch.drain_circuits());
        }
    }
    let summaries = orch.summaries();
    let layers = net
        .info()
        .into_iter()
        .map(|info| LayerReport {
            orchestrator: summaries.iter().find(|s| s.layer == info.layer).cloned(),
            network: info,
        })
        .collect();
    let windows: Vec<&Decision> = all
        .iter()
        .filter(|d| d.event == DecisionEvent::Evaluate)
        .collect();
    let mut share: BTreeMap<String, f64> = BTreeMap::new();
    for d in &windows {
        if let Some(k) = d.kernel {
            *share.entry(k.id().to_string()).or_default() += 1.0;
        }
    }
    let total = windows.len().max(1) as f64;
    share.values_mut().for_each(|v| *v /= total);
    let bin_s = (cfg.seconds / 12.0).max(5.0);
    let mut bins: BTreeMap<u64, (f64, usize)> = BTreeMap::new();
    for d in &windows {
        if let Some(f) = d.fitness {
            let b = ((d.tick as f64 / 1000.0) / bin_s).floor() as u64;
            let e = bins.entry(b).or_default();
            e.0 += f.primary;
            e.1 += 1;
        }
    }
    let trajectory = bins
        .into_iter()
        .map(|(b, (s, n))| TrajectoryPoint {
            t_s: (b as f64 + 0.5) * bin_s,
            mean_primary: s / n as f64,
            windows: n,
        })
        .collect();
    let third = cfg.seconds * 1000.0 / 3.0;
    let mean_in = |lo: f64, hi: f64| {
        let v: Vec<f64> = windows
            .iter()
            .filter(|d| (d.tick as f64) >= lo && (d.tick as f64) < hi)
            .filter_map(|d| d.fitness.map(|f| f.primary))
            .collect();
        if v.is_empty() {
            f64::NAN
        } else {
            v.iter().sum::<f64>() / v.len() as f64
        }
    };
    let count = |e: DecisionEvent| all.iter().filter(|d| d.event == e).count();
    SimulationReport {
        seed: cfg.seed,
        seconds: cfg.seconds,
        evolve: cfg.orchestrator.evolve,
        board: orch.board_description(),
        layers,
        decisions: all.len(),
        digest: decision_digest(&all),
        accepted: count(DecisionEvent::Accept),
        rejected: count(DecisionEvent::Reject),
        fallbacks: count(DecisionEvent::Fallback),
        commands_fpaa: commands
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::SetLayerRhythm {
                        source: RhythmSource::Fpaa { .. },
                        ..
                    }
                )
            })
            .count(),
        commands_software: commands
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    Command::SetLayerRhythm {
                        source: RhythmSource::Software,
                        ..
                    }
                )
            })
            .count(),
        commands_clear: commands
            .iter()
            .filter(|c| matches!(c, Command::ClearLayerRhythm { .. }))
            .count(),
        window_share: share,
        trajectory,
        early_mean_primary: mean_in(0.0, third),
        late_mean_primary: mean_in(2.0 * third, 3.0 * third + 1.0),
        circuits,
    }
}
