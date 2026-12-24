// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Typed results: spikes, traces, rates, behaviour, statistics and
//! provenance.

use crate::network::NeuronAddress;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Spike times of each recorded neuron.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SpikeData {
    pub neurons: Vec<NeuronAddress>,
    /// Per neuron, spike times (ms from the experiment start).
    pub times_ms: Vec<Vec<f32>>,
}

impl SpikeData {
    pub fn total(&self) -> usize {
        self.times_ms.iter().map(Vec::len).sum()
    }
}

/// Sampled traces of each recorded neuron.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TraceData {
    pub unit: String,
    pub dt_ms: f64,
    pub neurons: Vec<NeuronAddress>,
    pub values: Vec<Vec<f32>>,
}

/// Neuromodulator levels over time.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct NeuromodulatorTrace {
    pub dt_ms: f64,
    pub dopamine: Vec<f32>,
    pub acetylcholine: Vec<f32>,
    pub serotonin: Vec<f32>,
    pub noradrenaline: Vec<f32>,
}

/// Population firing rate in bins.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RateSeries {
    pub bin_ms: f64,
    pub neurons: u32,
    pub rate_hz: Vec<f32>,
}

/// How a run was produced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunStats {
    pub executor: String,
    pub node: String,
    pub node_class: String,
    pub development_steps: u64,
    pub steps: u64,
    pub sim_ms: f64,
    pub wall_seconds: f64,
    pub cpu_seconds: f64,
    pub estimated_cpu_seconds: f64,
    /// Engine state digest at the end of the run, when the engine has one.
    pub engine_digest: Option<String>,
}

/// Everything one run produced.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunArtefacts {
    pub index: u32,
    pub coordinates: BTreeMap<String, Value>,
    pub run_digest: String,
    pub spikes: BTreeMap<String, SpikeData>,
    pub traces: BTreeMap<String, TraceData>,
    pub neuromodulators: BTreeMap<String, NeuromodulatorTrace>,
    pub rates: BTreeMap<String, RateSeries>,
    /// Behavioural measures of embodied runs.
    pub behaviour: BTreeMap<String, f64>,
    pub stats: RunStats,
    pub warnings: Vec<String>,
    /// SHA-256 of the recordings (reruns with one seed must match).
    pub result_digest: String,
}

impl RunArtefacts {
    /// Computes `result_digest` over the recorded data (not timings).
    pub fn seal(&mut self) {
        let value = serde_json::json!({
            "run": self.run_digest,
            "spikes": self.spikes,
            "traces": self.traces,
            "neuromodulators": self.neuromodulators,
            "rates": self.rates,
            "behaviour": self.behaviour,
        });
        self.result_digest = crate::campaign::digest_value(&value);
    }

    /// A copy without the raw recordings (metadata, behaviour, stats).
    pub fn without_data(&self) -> RunArtefacts {
        RunArtefacts {
            index: self.index,
            coordinates: self.coordinates.clone(),
            run_digest: self.run_digest.clone(),
            spikes: BTreeMap::new(),
            traces: BTreeMap::new(),
            neuromodulators: BTreeMap::new(),
            rates: BTreeMap::new(),
            behaviour: self.behaviour.clone(),
            stats: self.stats.clone(),
            warnings: self.warnings.clone(),
            result_digest: self.result_digest.clone(),
        }
    }

    /// A copy whose every recorded series holds at most `max` values (a
    /// preview: only the kept values are copied). The flag tells whether
    /// anything was cut.
    pub fn truncated_copy(&self, max: usize) -> (RunArtefacts, bool) {
        let mut cut = false;
        let mut take = |values: &Vec<f32>| {
            cut |= values.len() > max;
            values[..values.len().min(max)].to_vec()
        };
        let spikes = self
            .spikes
            .iter()
            .map(|(name, s)| {
                (
                    name.clone(),
                    SpikeData {
                        neurons: s.neurons.clone(),
                        times_ms: s.times_ms.iter().map(&mut take).collect(),
                    },
                )
            })
            .collect();
        let traces = self
            .traces
            .iter()
            .map(|(name, t)| {
                (
                    name.clone(),
                    TraceData {
                        unit: t.unit.clone(),
                        dt_ms: t.dt_ms,
                        neurons: t.neurons.clone(),
                        values: t.values.iter().map(&mut take).collect(),
                    },
                )
            })
            .collect();
        let neuromodulators = self
            .neuromodulators
            .iter()
            .map(|(name, n)| {
                (
                    name.clone(),
                    NeuromodulatorTrace {
                        dt_ms: n.dt_ms,
                        dopamine: take(&n.dopamine),
                        acetylcholine: take(&n.acetylcholine),
                        serotonin: take(&n.serotonin),
                        noradrenaline: take(&n.noradrenaline),
                    },
                )
            })
            .collect();
        let rates = self
            .rates
            .iter()
            .map(|(name, r)| {
                (
                    name.clone(),
                    RateSeries {
                        bin_ms: r.bin_ms,
                        neurons: r.neurons,
                        rate_hz: take(&r.rate_hz),
                    },
                )
            })
            .collect();
        let copy = RunArtefacts {
            spikes,
            traces,
            neuromodulators,
            rates,
            ..self.without_data()
        };
        (copy, cut)
    }

    /// Approximate size in bytes.
    pub fn size_bytes(&self) -> usize {
        let spikes: usize = self
            .spikes
            .values()
            .map(|s| s.total() * 4 + s.neurons.len() * 8)
            .sum();
        let traces: usize = self
            .traces
            .values()
            .map(|t| t.values.iter().map(Vec::len).sum::<usize>() * 4)
            .sum();
        let modulators: usize = self
            .neuromodulators
            .values()
            .map(|n| {
                (n.dopamine.len()
                    + n.acetylcholine.len()
                    + n.serotonin.len()
                    + n.noradrenaline.len())
                    * 4
            })
            .sum();
        let rates: usize = self.rates.values().map(|r| r.rate_hz.len() * 4).sum();
        spikes + traces + modulators + rates + 512
    }
}

/// Provenance of a campaign.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub experiment_id: String,
    pub spec_digest: String,
    pub network_id: String,
    pub network_digest: Option<String>,
    pub estimate_digest: String,
    pub cost_model_version: String,
    pub executor: String,
    pub crate_version: String,
    pub submitted_at: String,
    pub finished_at: Option<String>,
}
