//! A running summary of an orchestrator's decisions, for node logs.
//!
//! The orchestrator keeps every decision in a bounded buffer
//! (`RuntimeConfig::decision_buffer`) until something drains it. A node
//! drains it into a [`DecisionSummary`] and reports one line per interval:
//! what each layer is driven by now (an FPAA CAB, software or nothing), the
//! kernels in force, how many decisions of each kind were made since the
//! last report, and the runtime counters. Without this, what the
//! orchestrator chose, and whether hardware was in use, could not be seen
//! outside a test.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::catalogue::KernelId;
use crate::orchestrator::{Command, Decision, DecisionEvent, RhythmSource};
use crate::runtime::RuntimeStats;
use crate::telemetry::Health;

/// Layer `u32::MAX` in a [`Decision`] is the board, not a layer.
const BOARD_LAYER: u32 = u32::MAX;

/// The most layers listed one by one in a report (counts cover all).
pub const MAX_LISTED_LAYERS: usize = 16;

/// What one layer is driven by, from the decisions seen so far.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LayerSummary {
    pub layer: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kernel: Option<KernelId>,
    /// Where the layer's rhythm comes from: `fpaa`, `software`, or `none`
    /// (no rhythm commanded).
    pub source: &'static str,
    /// The rhythm in force: for an FPAA, the measured frequency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hz: Option<f64>,
    /// The last judged window's primary fitness and health.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fitness: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<Health>,
}

/// One report: built by [`DecisionSummary::report`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SummaryReport {
    /// Layers by rhythm source.
    pub fpaa_layers: usize,
    pub software_layers: usize,
    pub undriven_layers: usize,
    /// Layers per kernel in force.
    pub kernels: BTreeMap<KernelId, usize>,
    /// Decisions per kind since the previous report.
    pub events: BTreeMap<&'static str, u64>,
    /// Up to [`MAX_LISTED_LAYERS`] layers, lowest index first.
    pub layers: Vec<LayerSummary>,
    pub stats: RuntimeStats,
}

/// Decisions folded into per-layer state and per-interval counts.
#[derive(Debug, Clone, Default)]
pub struct DecisionSummary {
    layers: BTreeMap<u32, LayerSummary>,
    events: BTreeMap<&'static str, u64>,
}

impl DecisionSummary {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold decisions in, oldest first.
    pub fn absorb<'a>(&mut self, decisions: impl IntoIterator<Item = &'a Decision>) {
        for d in decisions {
            *self.events.entry(d.event.name()).or_default() += 1;
            if d.layer == BOARD_LAYER {
                continue;
            }
            if d.event == DecisionEvent::Retire {
                self.layers.remove(&d.layer);
                continue;
            }
            let layer = self.layers.entry(d.layer).or_insert_with(|| LayerSummary {
                layer: d.layer,
                source: "none",
                ..LayerSummary::default()
            });
            if let Some(kernel) = d.kernel {
                layer.kernel = Some(kernel);
            }
            if let Some(fitness) = d.fitness {
                layer.fitness = Some(fitness.primary);
                layer.health = Some(fitness.health);
            }
            match &d.command {
                Some(Command::SetLayerRhythm {
                    freq_hz, source, ..
                }) => {
                    layer.source = match source {
                        RhythmSource::Fpaa { .. } => "fpaa",
                        RhythmSource::Software => "software",
                    };
                    layer.hz = Some(*freq_hz);
                }
                Some(Command::ClearLayerRhythm { .. }) => {
                    layer.source = "none";
                    layer.hz = None;
                }
                None => {}
            }
        }
    }

    /// The report for the interval just ended; the event counts restart.
    pub fn report(&mut self, stats: RuntimeStats) -> SummaryReport {
        let count = |source: &str| self.layers.values().filter(|l| l.source == source).count();
        let mut kernels = BTreeMap::new();
        for kernel in self.layers.values().filter_map(|l| l.kernel) {
            *kernels.entry(kernel).or_default() += 1;
        }
        SummaryReport {
            fpaa_layers: count("fpaa"),
            software_layers: count("software"),
            undriven_layers: count("none"),
            kernels,
            events: std::mem::take(&mut self.events),
            layers: self
                .layers
                .values()
                .take(MAX_LISTED_LAYERS)
                .cloned()
                .collect(),
            stats,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evolution::Fitness;

    fn decision(layer: u32, event: DecisionEvent) -> Decision {
        Decision {
            tick: 0,
            layer,
            event,
            demand: None,
            context: None,
            stats: None,
            selection: None,
            kernel: None,
            params: None,
            fitness: None,
            command: None,
            reason: String::new(),
        }
    }

    fn set(layer: u32, freq_hz: f64, source: RhythmSource) -> Command {
        Command::SetLayerRhythm {
            layer,
            effective_tick: 1,
            amplitude: 0.5,
            freq_hz,
            phase_rad: 0.0,
            staleness_ticks: 0,
            source,
        }
    }

    #[test]
    fn layers_follow_their_latest_command_and_counts_restart_per_report() {
        let fpaa = RhythmSource::Fpaa {
            chip: 0,
            cab: 1,
            requested_hz: 8.0,
            measured_hz: 8.02,
            uncertainty_hz: 0.02,
        };
        let mut select0 = decision(0, DecisionEvent::Select);
        select0.kernel = Some(KernelId::FpaaRhythm);
        select0.command = Some(set(0, 8.02, fpaa));
        let mut select1 = decision(1, DecisionEvent::Select);
        select1.kernel = Some(KernelId::SoftwareRhythm);
        select1.command = Some(set(1, 40.0, RhythmSource::Software));
        let mut judged = decision(0, DecisionEvent::Accept);
        judged.kernel = Some(KernelId::FpaaRhythm);
        judged.fitness = Some(Fitness {
            health: Health::Healthy,
            primary: 0.31,
            cost: 0.2,
        });
        let board = decision(BOARD_LAYER, DecisionEvent::Board);

        let mut summary = DecisionSummary::new();
        summary.absorb(&[select0, select1, judged, board]);
        let report = summary.report(RuntimeStats::default());
        assert_eq!(
            (
                report.fpaa_layers,
                report.software_layers,
                report.undriven_layers
            ),
            (1, 1, 0)
        );
        assert_eq!(report.kernels[&KernelId::FpaaRhythm], 1);
        assert_eq!(report.kernels[&KernelId::SoftwareRhythm], 1);
        assert_eq!(report.events["select"], 2);
        assert_eq!(report.events["accept"], 1);
        assert_eq!(report.events["board"], 1);
        assert_eq!(report.layers.len(), 2, "the board is not a layer");
        assert_eq!(report.layers[0].hz, Some(8.02));
        assert_eq!(report.layers[0].fitness, Some(0.31));

        // A fallback moves layer 0 to software; a retire removes layer 1.
        let mut fallback = decision(0, DecisionEvent::Fallback);
        fallback.kernel = Some(KernelId::SoftwareRhythm);
        fallback.command = Some(set(0, 8.0, RhythmSource::Software));
        summary.absorb(&[fallback, decision(1, DecisionEvent::Retire)]);
        let report = summary.report(RuntimeStats::default());
        assert_eq!(
            (
                report.fpaa_layers,
                report.software_layers,
                report.undriven_layers
            ),
            (0, 1, 0)
        );
        assert_eq!(
            report.events.get("select"),
            None,
            "counts restart per report"
        );
        assert_eq!(report.events["fallback"], 1);
        assert_eq!(report.events["retire"], 1);
        assert_eq!(report.layers[0].kernel, Some(KernelId::SoftwareRhythm));
    }

    #[test]
    fn a_cleared_layer_is_undriven() {
        let mut select = decision(2, DecisionEvent::Select);
        select.kernel = Some(KernelId::NoDrive);
        select.command = Some(Command::ClearLayerRhythm {
            layer: 2,
            effective_tick: 1,
        });
        let mut summary = DecisionSummary::new();
        summary.absorb(&[select]);
        let report = summary.report(RuntimeStats::default());
        assert_eq!(report.undriven_layers, 1);
        assert_eq!(report.layers[0].hz, None);
        let line = serde_json::to_string(&report).unwrap();
        assert!(line.contains(r#""source":"none""#), "{line}");
        assert!(line.contains(r#""no_drive":1"#), "{line}");
    }
}
