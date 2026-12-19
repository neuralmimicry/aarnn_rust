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
    /// Cells that are not neurons (glia, trachea, `not_a_neuron`): imported
    /// with every synapse as passive graded cells that never fire an action
    /// potential. Required (an empty list is allowed), so no configuration
    /// silently makes a non-neuron a spiking cell.
    pub passive: Vec<PassiveClass>,
}

/// A non-neuron class, imported as a passive graded (non-spiking) cell
/// type. AARNN has no glia model (astrocyte Ca2+ dynamics,
/// gliotransmission, K+ buffering, ensheathing roles); until it has one
/// these cells integrate their inputs and never fire: a declared gap, not
/// biology. Same treatment as the bio import's `Glia:passive`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PassiveClass {
    /// Dynamics type name, e.g. `Glia:passive`.
    pub name: String,
    /// `super_class` values of the class's cells.
    pub super_classes: Vec<String>,
    pub tonic_current: f64,
    pub tau_ms: f64,
    pub release_max_hz: f64,
    #[serde(default)]
    pub why: String,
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
    /// (acetylcholine, GABA, glutamate, glycine, histamine), or no fast one
    /// and exactly one `signs.modulatory` transmitter; else the prediction.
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
    /// Histamine: inhibitory in the fly, through the ort and HisCl1
    /// chloride channels (including R1-6 photoreceptors onto LMCs).
    pub histamine: SignRule,
    /// Transmitters recorded as modulatory, not as fast synapses: the
    /// monoamines (dopamine, serotonin, octopamine, tyramine) act through
    /// metabotropic receptors and partly by volume transmission. Their
    /// cells carry the transmitter tag, and their synapses are written as
    /// `class = "modulatory"` edges without a sign
    /// (docs/connectome-explorer/data-formats.md says what the runtime does
    /// with them).
    pub modulatory: Vec<String>,
    /// Unknown, missing, below-score and unlisted transmitters. These cells
    /// are imported like every other; this is the sign of their synapses,
    /// and it is marked provisional in the document, ledger and report.
    pub other: SignRule,
    /// Predictions below this score count as unknown (`other`).
    pub min_nt_score: f64,
    /// Smallest `neurotransmitter_score` at which a predicted
    /// `signs.modulatory` transmitter (a monoamine) is taken, for every
    /// cell. Monoamine predictions are unreliable at low scores: on the BANC
    /// cells with a verified transmitter they are right 16-40 % of the time
    /// over all scores, and 90-94 % at 0.8 or more (octopamine 48/51,
    /// serotonin 39/42, dopamine 214/239). Below it the cell's transmitter is
    /// unknown (`other`, provisional), since the prediction names no fast
    /// transmitter; the cell keeps its `nt_predicted` and score. A verified
    /// transmitter is taken whatever its score, and a fast-transmitter
    /// prediction is not affected.
    pub modulatory_min_score: f64,
    /// Motor neurons: their central synapses and their neuromuscular
    /// junctions, recorded separately.
    pub motor: MotorSigns,
}

/// Transmitter and signs of motor neurons. Insect skeletal motor neurons
/// are glutamatergic, and their transmitter predictions are unreliable: in
/// BANC v888 all 30 motor neurons with a verified transmitter are
/// glutamatergic, and 28 of them are predicted something else (22 GABA, up
/// to score 0.84). So a motor neuron's prediction is not used for a fast
/// sign. Its central synapses take, in order:
/// 1. its verified transmitter (`neurotransmitter_verified`), if any;
/// 2. a predicted monoamine (`signs.modulatory`) at least
///    `signs.modulatory_min_score` confident: an aminergic efferent (for example
///    octopaminergic abdominal efferents or serotonergic pharyngeal motor
///    neurons), modulatory like every other monoamine cell;
/// 3. otherwise `assumed_transmitter`'s rule, marked provisional.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MotorSigns {
    /// The fast transmitter assumed for a motor neuron with neither a
    /// verified transmitter nor a confident monoamine prediction.
    pub assumed_transmitter: String,
    /// Sign of the neuromuscular junction (the motor neuron -> readout
    /// relay). Insect skeletal NMJs are glutamatergic and excitatory
    /// (ionotropic glutamate receptors). An aminergic efferent has no fast
    /// junction (it releases its monoamine at the periphery): its `nmj_sign`
    /// is null and its readout relay is a positive spike recording.
    pub nmj: SignRule,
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

/// Keys only a schema-1 configuration has (the reduced circuit extract).
const SCHEMA1_KEYS: &[&str] = &["selection", "edges"];

fn schema_message(version: Option<i64>, v1_keys: &[&str]) -> String {
    let found = match version {
        Some(v) => format!("schema_version {v}"),
        None => "no schema_version".to_string(),
    };
    let keys = if v1_keys.is_empty() {
        String::new()
    } else {
        format!(" and schema-1 tables {v1_keys:?}")
    };
    format!(
        "{found}{keys} (expected schema_version 2). Version 1 selected a circuit and dropped \
         every other neuron, the weak edges and the excluded transmitters; version 2 imports \
         the complete release and keeps the circuit as a view. To migrate: rename [selection] \
         to [view] ([selection.hidden] and [selection.inputs] to [view.hidden] and \
         [view.inputs]), drop motor_mode and [edges], give signs.other a sign, replace \
         signs.motor_outputs with [signs.motor] (assumed_transmitter, nmj), add \
         signs.histamine, signs.modulatory and signs.modulatory_min_score, and declare the non-neuron classes \
         in [[passive]] (configs/connectome/banc_v888_leg_t1.toml is a version-2 example)"
    )
}

impl ExtractConfig {
    /// Parse and validate. A schema-1 configuration (by `schema_version`,
    /// or by a schema-1-only table such as `[selection]` or `[edges]`) is
    /// recognised before the strict parse, so it gets the migration message
    /// instead of an unknown-field error.
    pub fn parse(text: &str) -> Result<ExtractConfig> {
        let raw: toml::Table = toml::from_str(text)?;
        let version = raw.get("schema_version").and_then(|v| v.as_integer());
        let v1_keys: Vec<&str> = SCHEMA1_KEYS
            .iter()
            .copied()
            .filter(|k| raw.contains_key(*k))
            .collect();
        if version != Some(2) || !v1_keys.is_empty() {
            bail!("{}", schema_message(version, &v1_keys));
        }
        let c: ExtractConfig = toml::from_str(text)?;
        c.validate()?;
        Ok(c)
    }

    pub fn validate(&self) -> Result<()> {
        if self.schema_version != 2 {
            bail!("{}", schema_message(Some(self.schema_version as i64), &[]));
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
        if !(0.0..=1.0).contains(&self.signs.modulatory_min_score) {
            bail!("signs.modulatory_min_score must be in [0, 1]");
        }
        let g = &self.signs;
        for (k, r) in [
            ("acetylcholine", g.acetylcholine),
            ("gaba", g.gaba),
            ("glutamate", g.glutamate),
            ("glycine", g.glycine),
            ("histamine", g.histamine),
            ("other", g.other),
            ("motor.nmj", g.motor.nmj),
        ] {
            if r == SignRule::Exclude {
                bail!(
                    "signs.{k} = \"exclude\" would drop every such neuron or synapse; the import \
                     keeps all of them, so give it a sign (excitatory or inhibitory)"
                );
            }
        }
        for m in &g.modulatory {
            if m.trim().is_empty() || m.to_ascii_lowercase() != *m {
                bail!("signs.modulatory: {m:?} must be a lower-case transmitter name");
            }
            if crate::extract::FAST.contains(&m.as_str()) {
                bail!(
                    "signs.modulatory: {m} is a fast transmitter with its own sign rule \
                     (signs.{m})"
                );
            }
        }
        let m = &g.motor;
        if !crate::extract::FAST.contains(&m.assumed_transmitter.as_str()) {
            bail!(
                "signs.motor.assumed_transmitter = {:?}: it must be a fast transmitter with a \
                 sign rule ({})",
                m.assumed_transmitter,
                crate::extract::FAST.join(", ")
            );
        }
        let mut names = std::collections::BTreeSet::new();
        for p in &self.passive {
            if p.super_classes.is_empty() {
                bail!("passive class {} names no super class", p.name);
            }
            if !names.insert(p.name.as_str()) {
                bail!("passive class {} is declared twice", p.name);
            }
            for (k, x) in [("tau_ms", p.tau_ms), ("release_max_hz", p.release_max_hz)] {
                if !(x.is_finite() && x > 0.0) {
                    bail!("passive class {}: {k} must be finite and > 0", p.name);
                }
            }
            if !p.tonic_current.is_finite() {
                bail!("passive class {}: tonic_current must be finite", p.name);
            }
        }
        Ok(())
    }

    /// The assumption version recorded in the sparse file: the base label
    /// plus every parameter that changes the compiled weights.
    pub fn assumption_version(&self) -> String {
        let g = &self.signs;
        let mut modulatory: Vec<&str> = g.modulatory.iter().map(String::as_str).collect();
        modulatory.sort_unstable();
        let mut passive: Vec<&str> = self
            .passive
            .iter()
            .flat_map(|p| p.super_classes.iter().map(String::as_str))
            .collect();
        passive.sort_unstable();
        format!(
            "{}/{}:ach-{},gaba-{},glu-{},gly-{},his-{},other-{}(provisional),mod-{}-score{},mn-{}(provisional)-nmj-{},nt-{},score-{}/complete/scale-{}/relay-{}-{}/passive-{}",
            self.dynamics.assumption_base,
            g.rule_set,
            g.acetylcholine.label(),
            g.gaba.label(),
            g.glutamate.label(),
            g.glycine.label(),
            g.histamine.label(),
            g.other.label(),
            if modulatory.is_empty() {
                "none".to_string()
            } else {
                modulatory.join("+")
            },
            g.modulatory_min_score,
            g.motor.assumed_transmitter,
            g.motor.nmj.label(),
            match g.nt_source {
                NtSource::Predicted => "pred",
                NtSource::VerifiedThenPredicted => "ver",
            },
            g.min_nt_score,
            self.dynamics.scale,
            self.view.readout_weight,
            self.view.electrode_weight,
            if passive.is_empty() {
                "none".to_string()
            } else {
                passive.join("+")
            },
        )
    }
}
