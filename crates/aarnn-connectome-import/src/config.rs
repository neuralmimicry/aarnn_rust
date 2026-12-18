// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Extraction configuration: dataset identity, the regional view, sign
//! rules and declared dynamics. The import is complete (every neuron and
//! every synapse of the release); the view only says which cells an
//! experiment stimulates, records and shows. The expanded configuration is
//! written into the extract report, and the parameters that change weights
//! into the sparse file's assumption version.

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
    pub view: View,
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

/// The regional view on the complete network. It selects nothing out: every
/// cell is imported, and the view names the cells an experiment records
/// (motor neurons, each with an output readout), shows (premotor) and
/// stimulates (descending and sensory, each through an electrode input).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct View {
    /// View only cells whose `proofread` is TRUE (the others stay in the
    /// network as context cells).
    pub proofread_only: bool,
    /// `body_part_effector` values of the recorded motor neurons, and the
    /// `body_part_sensory` legs of stimulated sensory neurons.
    pub legs: Vec<String>,
    /// `side` values of recorded motor neurons and stimulated sensory cells.
    pub sides: Vec<String>,
    pub motor_super_class: String,
    /// Explicit native weight of the motor-neuron -> readout relay (the
    /// neuromuscular junction stand-in; the readout is not a neuron).
    #[serde(default = "readout_weight")]
    pub readout_weight: f64,
    /// Explicit native weight of the electrode -> cell relay of every
    /// stimulated cell (an imposed current, not a synapse).
    #[serde(default = "readout_weight")]
    pub electrode_weight: f64,
    pub hidden: HiddenSelection,
    pub inputs: InputSelection,
}

fn readout_weight() -> f64 {
    20.0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HiddenSelection {
    /// Shown premotor cells: neurons of these super classes with at least
    /// one edge of `premotor_min_synapses` synapses onto a recorded motor
    /// neuron.
    pub premotor_super_classes: Vec<String>,
    pub premotor_min_synapses: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct InputSelection {
    /// Stimulated descending neurons (`super_class`) with at least one edge
    /// of `descending_min_synapses` onto a shown or recorded cell.
    pub descending_super_class: String,
    pub descending_min_synapses: u32,
    /// Stimulated sensory cells: these super classes and `cell_function`
    /// values, on the view's legs (`body_part_sensory` contains one) and
    /// sides, with an edge of `sensory_min_synapses` onto the view.
    pub sensory_super_classes: Vec<String>,
    pub sensory_functions: Vec<String>,
    pub sensory_min_synapses: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignRule {
    Excitatory,
    Inhibitory,
    /// Accepted only so that an old configuration gets a clear error: a
    /// complete import never excludes a neuron.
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
    /// histamine) and unknown predictions. These cells are imported like
    /// every other; this is the sign of their synapses.
    pub other: SignRule,
    /// Predictions below this score count as unknown (`other`).
    pub min_nt_score: f64,
    /// Central output synapses of every motor neuron (motor transmitter
    /// predictions are unreliable, so one declared sign is used).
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
        if self.schema_version != 2 {
            bail!(
                "schema_version {} (expected 2). Version 1 selected a circuit and dropped every \
                 other neuron, the weak edges and the excluded transmitters; version 2 imports \
                 the complete release and keeps the circuit as a view: rename [selection] to \
                 [view], drop motor_mode and [edges], and give signs.other and \
                 signs.motor_outputs a sign",
                self.schema_version
            );
        }
        let s = &self.view;
        if s.legs.is_empty() || s.sides.is_empty() {
            bail!("view.legs and view.sides must not be empty");
        }
        if !(self.dynamics.scale.is_finite() && self.dynamics.scale > 0.0) {
            bail!("dynamics.scale must be finite and > 0");
        }
        for (k, w) in [
            ("readout_weight", s.readout_weight),
            ("electrode_weight", s.electrode_weight),
        ] {
            if !(w.is_finite() && w > 0.0) {
                bail!("view.{k} must be finite and > 0");
            }
        }
        if !(0.0..=1.0).contains(&self.signs.min_nt_score) {
            bail!("signs.min_nt_score must be in [0, 1]");
        }
        let g = &self.signs;
        for (k, r) in [
            ("acetylcholine", g.acetylcholine),
            ("gaba", g.gaba),
            ("glutamate", g.glutamate),
            ("glycine", g.glycine),
            ("other", g.other),
            ("motor_outputs", g.motor_outputs),
        ] {
            if r == SignRule::Exclude {
                bail!(
                    "signs.{k} = \"exclude\" would drop every such neuron or synapse; the import \
                     keeps all of them, so give it a sign (excitatory or inhibitory)"
                );
            }
        }
        Ok(())
    }

    /// The assumption version recorded in the sparse file: the base label
    /// plus every parameter that changes the compiled weights.
    pub fn assumption_version(&self) -> String {
        let g = &self.signs;
        format!(
            "{}/{}:ach-{},gaba-{},glu-{},gly-{},other-{},mn-{},nt-{},score-{}/complete/scale-{}/relay-{}-{}",
            self.dynamics.assumption_base,
            g.rule_set,
            g.acetylcholine.label(),
            g.gaba.label(),
            g.glutamate.label(),
            g.glycine.label(),
            g.other.label(),
            g.motor_outputs.label(),
            match g.nt_source {
                NtSource::Predicted => "pred",
                NtSource::VerifiedThenPredicted => "ver",
            },
            g.min_nt_score,
            self.dynamics.scale,
            self.view.readout_weight,
            self.view.electrode_weight,
        )
    }
}
