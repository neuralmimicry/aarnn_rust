// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Extraction configuration: dataset identity, selection, edge threshold,
//! sign rules and declared dynamics. The expanded configuration is written
//! into the extract report, and its selection parameters into the sparse
//! file's assumption version, so every derived file names its rules.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExtractConfig {
    pub schema_version: u32,
    pub name: String,
    pub dataset: DatasetConfig,
    pub selection: Selection,
    pub edges: Edges,
    pub signs: Signs,
    pub dynamics: Dynamics,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DatasetConfig {
    pub name: String,
    pub version: String,
    pub specimen: String,
    pub coverage: String,
    /// Licence and required citation (the sparse `dataset` block has no
    /// separate citation field, so both are carried here).
    pub licence: String,
    /// Path prefix recorded for each source file (the archive location, not
    /// the local copy used for conversion).
    pub source_prefix: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MotorMode {
    /// Motor neurons are the network's output neurons. Inputs cannot reach
    /// an output directly (the native format has no sensory->output slot),
    /// so direct descending/sensory->motor synapses are dropped and counted.
    Output,
    /// Motor neurons are hidden cells that keep every modelled input
    /// (premotor, direct descending, direct sensory); each drives one output
    /// readout through a declared explicit relay weight.
    HiddenWithReadout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    /// Keep only neurons whose `proofread` is TRUE.
    pub proofread_only: bool,
    /// `body_part_effector` values of the output motor neurons, and the
    /// `body_part_sensory` legs of sensory inputs.
    pub legs: Vec<String>,
    /// `side` values kept for motor neurons and sensory inputs.
    pub sides: Vec<String>,
    pub motor_super_class: String,
    pub motor_mode: MotorMode,
    /// Explicit native weight of the motor-neuron -> readout relay.
    #[serde(default = "readout_weight")]
    pub readout_weight: f64,
    pub hidden: HiddenSelection,
    pub inputs: InputSelection,
}

fn readout_weight() -> f64 {
    20.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HiddenSelection {
    /// Premotor: neurons of these super classes with at least one edge of
    /// `premotor_min_synapses` synapses onto a selected motor neuron.
    pub premotor_super_classes: Vec<String>,
    pub premotor_min_synapses: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InputSelection {
    /// Descending neurons (`super_class`) with at least one edge of
    /// `descending_min_synapses` onto a selected hidden or motor cell.
    pub descending_super_class: String,
    pub descending_min_synapses: u32,
    /// Sensory inputs: these super classes and `cell_function` values, on
    /// the selected legs (`body_part_sensory` contains a selected leg) and
    /// sides, with an edge of `sensory_min_synapses` onto the circuit.
    pub sensory_super_classes: Vec<String>,
    pub sensory_functions: Vec<String>,
    pub sensory_min_synapses: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Edges {
    /// Edges below this synapse count are excluded (and counted).
    pub min_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignRule {
    Excitatory,
    Inhibitory,
    /// The neuron is excluded from the extract (and counted).
    Exclude,
}

impl SignRule {
    pub fn sign(self) -> Option<i8> {
        match self {
            SignRule::Excitatory => Some(1),
            SignRule::Inhibitory => Some(-1),
            SignRule::Exclude => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SignRule::Excitatory => "exc",
            SignRule::Inhibitory => "inh",
            SignRule::Exclude => "excl",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NtSource {
    /// `neurotransmitter_predicted` only.
    Predicted,
    /// `neurotransmitter_verified` when it names exactly one fast transmitter
    /// (acetylcholine, GABA, glutamate, glycine), else the prediction.
    VerifiedThenPredicted,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Signs {
    /// Label of the sign rule set (part of the assumption version).
    pub rule_set: String,
    pub nt_source: NtSource,
    pub acetylcholine: SignRule,
    pub gaba: SignRule,
    /// Glutamate is inhibitory in the fly CNS mostly through GluCl
    /// (an assumption; switchable for an ensemble).
    pub glutamate: SignRule,
    pub glycine: SignRule,
    /// Every other transmitter (dopamine, serotonin, octopamine, tyramine,
    /// histamine) and unknown predictions.
    pub other: SignRule,
    /// Predictions below this score count as unknown (`other`).
    pub min_nt_score: f64,
    /// Central output synapses of motor neurons (hidden-with-readout mode):
    /// `exclude` drops them; motor NT predictions are unreliable.
    pub motor_outputs: SignRule,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Dynamics {
    /// Base label; the converter appends the sign, threshold and scale
    /// parameters, so two ensembles never share an assumption version.
    pub assumption_base: String,
    /// weight = count x sign x scale (native AARNN current units).
    pub scale: f64,
    /// Bio parameters applied to every declared cell type.
    pub default_bio: BTreeMap<String, Value>,
    /// Per cell type overrides, keyed by the extract's dynamics type.
    #[serde(default)]
    pub type_bio: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default)]
    pub net_overrides: BTreeMap<String, Value>,
}

impl ExtractConfig {
    pub fn parse(text: &str) -> Result<ExtractConfig> {
        let c: ExtractConfig = toml::from_str(text)?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            bail!("schema_version {} (expected 1)", self.schema_version);
        }
        let s = &self.selection;
        if s.legs.is_empty() || s.sides.is_empty() {
            bail!("selection.legs and selection.sides must not be empty");
        }
        let m = self.edges.min_count;
        if m == 0 {
            bail!("edges.min_count must be >= 1");
        }
        for (k, v) in [
            (
                "hidden.premotor_min_synapses",
                s.hidden.premotor_min_synapses,
            ),
            (
                "inputs.descending_min_synapses",
                s.inputs.descending_min_synapses,
            ),
            ("inputs.sensory_min_synapses", s.inputs.sensory_min_synapses),
        ] {
            if v < m {
                bail!("selection.{k} = {v} is below edges.min_count = {m}");
            }
        }
        if !(self.dynamics.scale.is_finite() && self.dynamics.scale > 0.0) {
            bail!("dynamics.scale must be finite and > 0");
        }
        if !(s.readout_weight.is_finite() && s.readout_weight > 0.0) {
            bail!("selection.readout_weight must be finite and > 0");
        }
        if !(0.0..=1.0).contains(&self.signs.min_nt_score) {
            bail!("signs.min_nt_score must be in [0, 1]");
        }
        if self.signs.acetylcholine == SignRule::Exclude && self.signs.gaba == SignRule::Exclude {
            bail!("signs: excluding both acetylcholine and GABA leaves no circuit");
        }
        Ok(())
    }

    /// The assumption version recorded in the sparse file: the base label
    /// plus every parameter that changes the compiled weights.
    pub fn assumption_version(&self) -> String {
        let g = &self.signs;
        format!(
            "{}/{}:ach-{},gaba-{},glu-{},gly-{},other-{},nt-{},score-{}/min-{}/scale-{}/{}",
            self.dynamics.assumption_base,
            g.rule_set,
            g.acetylcholine.label(),
            g.gaba.label(),
            g.glutamate.label(),
            g.glycine.label(),
            g.other.label(),
            match g.nt_source {
                NtSource::Predicted => "pred",
                NtSource::VerifiedThenPredicted => "ver",
            },
            g.min_nt_score,
            self.edges.min_count,
            self.dynamics.scale,
            match self.selection.motor_mode {
                MotorMode::Output => "mn-out".to_string(),
                MotorMode::HiddenWithReadout =>
                    format!("mn-readout-{}", self.selection.readout_weight),
            }
        )
    }
}
