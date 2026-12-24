// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Whole-body fly import (biomimetic Drosophila plan, milestone M4): a
//! connectome release -> a runner network snapshot holding EVERY neuron and
//! EVERY synapse of the release.
//!
//! Owner rule (18 Dec 2026): connectome imports keep all of their neurons,
//! whatever their type, and the network mimics the biology as closely as it
//! can; dropping neurons at import is wrong. There is no cell selection,
//! budget, subsampling, column reduction, synapse threshold or coarse-graining
//! gain. The import fails unless the written network holds every neuron and
//! every synapse of the source ([`crate::retention`]).
//!
//! Runner layout (`Runner::import_snapshot`), one hidden layer:
//! - hidden (`w_hh_rec[0]`, H x H): every neuron of the release, sensory
//!   afferents and motor neurons included, in release order, and every
//!   connectome synapse between them (count x scale x sign of the
//!   presynaptic transmitter, or the effect of a measured receptor);
//! - sensory nodes (`w_in`, H x S): the body's transducers. Each channel of
//!   the sensory contract drives its afferent neurons; every eye ommatidium
//!   has R7, R8 and R1-R6 channels; every sensory cell type the contract does
//!   not name gets its own channel (one per type and side), so every
//!   receptor type is an input. A sensory cell with no channel (a
//!   photoreceptor whose column has no ommatidium) is still a neuron;
//! - outputs (`w_out`, O x H): one effector unit per motor neuron whose
//!   effector the body has, driven by that motor neuron alone (the
//!   neuromuscular junction). Motor neurons without one stay neurons.
//!
//! Matrices are written as CSR when large ([`crate::csr`]): a complete fly
//! brain cannot be held densely.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::channels::{self, ChannelGroup};
use crate::csr::{Csr, MatrixFormat};
use crate::dataset::{self, Dataset, EdgeStore, Kind, Neuron};
use crate::fly_motor::{self, MnMap};
use crate::retention::Ledger;
use crate::vision::{self, VisionConfig};

pub const REPORT_SCHEMA: &str = "aarnn-fly-bio-import-report-v2";
pub const LABEL_SCHEMA: &str = "aarnn-fly-bio-labels-v1";
pub const CONFIG_SCHEMA_VERSION: u32 = 2;

// ------------------------------------------------------------------ config

/// Runner settings that inject current into hidden cells from outside the
/// connectome, all off for an imported fly. A field the snapshot does not
/// name is filled from the runner's Drosophila profile on load (profile
/// backfill), and that profile turns on:
/// - `theta_rhythm_enabled`: an 8 Hz square-wave current (drive 10, duty
///   0.24) into every hidden cell, the mammalian hippocampal theta rhythm;
/// - the fallback when theta is off, `aarnn_synaptic_energy_randomness`
///   0.1: a +10 current kick to each cell with probability 0.1 per ms, a
///   forced 100 Hz in every cell;
/// - `perceptual_loop_enabled`: one current into every hidden cell in
///   proportion to the mean sensory prediction error;
/// - `aarnn_ambient_energy_level`: random +10 kicks inside the skull
///   membrane (morphology networks).
///
/// With them the imported networks fired at ~140 Hz in every cell whatever
/// the synaptic scale, and at the same rate with every synapse at zero
/// (`fly_rate_probe`, 18 Dec 2026); without them the same networks rest at
/// 1-5 Hz on the encoder's spontaneous sensory floor and move with their
/// senses. The fly's spontaneous activity comes from its own cells: the
/// sensory neurons' spontaneous firing and the connectome's circuits.
/// Resonance (`aarnn_resonance_gain`, re-excitation from a cell's own recent
/// spikes) stays as the profile sets it: it adds no activity of its own.
pub fn no_artificial_drives() -> Value {
    json!({
        "theta_rhythm_enabled": false,
        "aarnn_synaptic_energy_randomness": 0.0,
        "perceptual_loop_enabled": false,
        "aarnn_ambient_energy_level": 0.0,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioConfig {
    pub schema_version: u32,
    pub name: String,
    pub dataset: DatasetInfo,
    pub io: BioIo,
    pub channels: BioChannels,
    pub signs: BTreeMap<String, f64>,
    pub transmitters: BioTransmitters,
    pub dynamics: BioDynamics,
    pub growth: BioGrowth,
    #[serde(default)]
    pub pathways: Vec<Pathway>,
    /// Eye channels onto the complete optic lobe (`vision.rs`).
    #[serde(default)]
    pub vision: Option<VisionConfig>,
    /// Non-spiking classes outside vision (glia): imported cells with all
    /// their synapses and a graded membrane, never an action potential.
    #[serde(default)]
    pub graded: Vec<vision::GradedClass>,
    /// Spiking cell types with measured membrane or release properties of
    /// their own (Kenyon cell threshold, receptor neuron depression).
    #[serde(default)]
    pub spiking: Vec<SpikingClass>,
    /// Connections whose measured receptor, not the transmitter alone,
    /// decides their effect. First match wins; the rest take `signs`.
    #[serde(default)]
    pub receptors: Vec<ReceptorRule>,
    /// Where and how the imported synapses learn (the `[plasticity]` table).
    /// Absent: no key is emitted and the network keeps the runner defaults.
    #[serde(default)]
    pub plasticity: Option<BioPlasticity>,
}

/// The runner's opt-in learning bound and dopamine-gated sites for an
/// imported network. With `bound.mode = "per_edge"` each synapse learns in a
/// window around its own imported efficacy (sign kept) instead of the
/// global |w| <= 1, and growth splits keep the shares they inherit; this
/// holds with `plasticity_enabled = false` too (no learning, no truncation).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioPlasticity {
    /// `aarnn_plasticity_bound`.
    pub bound: BioPlasticityBound,
    /// `aarnn_plasticity_sites_only`: only the sites learn (the generic
    /// spike-timing rule is off elsewhere).
    #[serde(default)]
    pub sites_only: bool,
    /// `aarnn_rate_homeostasis_gain`; absent keeps the runner default.
    #[serde(default)]
    pub rate_homeostasis_gain: Option<f64>,
    /// `aarnn_dopamine_gated_sites`, matched by connectome type prefix in
    /// the hidden-node labels when the network is loaded.
    #[serde(default)]
    pub sites: Vec<BioPlasticitySite>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioPlasticityBound {
    /// "per_edge"; anything else is the runner's global bound.
    pub mode: String,
    /// Window floor and ceiling as fractions of the imported magnitude.
    #[serde(default = "bound_lo_default")]
    pub lo: f64,
    #[serde(default = "bound_hi_default")]
    pub hi: f64,
    /// Soft-bound exponent (1 = multiplicative).
    #[serde(default = "bound_mu_default")]
    pub mu: f64,
}

fn bound_lo_default() -> f64 {
    0.2
}
fn bound_hi_default() -> f64 {
    1.8
}
fn bound_mu_default() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioPlasticitySite {
    pub name: String,
    pub pre_types: Vec<String>,
    pub post_types: Vec<String>,
    pub modulator_types: Vec<String>,
    /// Trace time constants and rate factor; 0 = the runner default.
    #[serde(default)]
    pub pre_tau_ms: f64,
    #[serde(default)]
    pub dopamine_tau_ms: f64,
    #[serde(default)]
    pub eta_scale: f64,
}

impl BioPlasticity {
    /// The network keys this table sets.
    pub fn network_keys(&self) -> serde_json::Map<String, Value> {
        let mut m = serde_json::Map::new();
        let b = &self.bound;
        m.insert(
            "aarnn_plasticity_bound".into(),
            json!({"mode": b.mode, "lo": b.lo, "hi": b.hi, "mu": b.mu}),
        );
        let sites: Vec<Value> = self
            .sites
            .iter()
            .map(|s| {
                json!({"name": s.name, "pre_types": s.pre_types, "post_types": s.post_types,
                       "modulator_types": s.modulator_types, "pre_tau_ms": s.pre_tau_ms,
                       "dopamine_tau_ms": s.dopamine_tau_ms, "eta_scale": s.eta_scale})
            })
            .collect();
        m.insert("aarnn_dopamine_gated_sites".into(), Value::Array(sites));
        m.insert(
            "aarnn_plasticity_sites_only".into(),
            Value::Bool(self.sites_only),
        );
        if let Some(g) = self.rate_homeostasis_gain {
            m.insert("aarnn_rate_homeostasis_gain".into(), json!(g));
        }
        m
    }
}

impl BioConfig {
    /// Every graded class, vision first, in config order.
    pub fn graded_classes(&self) -> impl Iterator<Item = &vision::GradedClass> {
        self.vision
            .iter()
            .flat_map(|v| v.graded.iter())
            .chain(self.graded.iter())
    }
}

/// Synapses between two cell classes that act through a known receptor:
/// every synapse is kept, with this effect in place of its transmitter's
/// sign. One transmitter can excite through one receptor and
/// inhibit through another, and the connectome shows only the transmitter.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReceptorRule {
    pub name: String,
    /// Transmitter of the presynaptic cells the rule holds for. Absent: the
    /// classes decide alone, for cells whose transmitter the release leaves
    /// unknown or predicts wrongly.
    #[serde(default)]
    pub transmitter: Option<String>,
    pub pre_prefixes: Vec<String>,
    pub post_prefixes: Vec<String>,
    /// Effect of one synapse in units of the network's weight per synapse,
    /// negative for inhibition.
    pub effect: f64,
    /// The measurement the effect comes from.
    pub why: String,
}

impl ReceptorRule {
    fn check(&self) -> Result<()> {
        let name = &self.name;
        if self.pre_prefixes.is_empty() || self.post_prefixes.is_empty() {
            bail!("receptor rule {name} needs pre_prefixes and post_prefixes");
        }
        if self.why.trim().is_empty() {
            bail!("receptor rule {name}: `why` must name the measurement");
        }
        // a zero effect would leave the synapse out of every matrix
        if !self.effect.is_finite() || self.effect == 0.0 {
            bail!("receptor rule {name}: effect must be finite and non-zero");
        }
        Ok(())
    }
}

/// The receptor rules resolved to the cells of a dataset.
struct Receptors<'a> {
    rules: &'a [ReceptorRule],
    /// Per cell, the rules it can be the presynaptic / postsynaptic side of.
    pre: Vec<Vec<usize>>,
    post: Vec<Vec<usize>>,
}

impl<'a> Receptors<'a> {
    fn new(cfg: &'a BioConfig, ds: &Dataset) -> Self {
        let side = |of: &dyn Fn(&'a ReceptorRule, &Neuron) -> bool| -> Vec<Vec<usize>> {
            ds.neurons
                .iter()
                .map(|n| {
                    (0..cfg.receptors.len())
                        .filter(|&k| of(&cfg.receptors[k], n))
                        .collect()
                })
                .collect()
        };
        let named = |n: &Neuron, prefixes: &[String]| {
            vision::class_matches(n, &cfg.io.type_fields, &[], &[], prefixes)
        };
        Self {
            rules: &cfg.receptors,
            pre: side(&|r, n| {
                r.transmitter
                    .as_deref()
                    .is_none_or(|t| n.nt.as_deref() == Some(t))
                    && named(n, &r.pre_prefixes)
            }),
            post: side(&|r, n| named(n, &r.post_prefixes)),
        }
    }

    /// The rule for a synapse from `pre` onto `post`, if one holds.
    fn rule(&self, pre: usize, post: usize) -> Option<usize> {
        self.pre[pre]
            .iter()
            .copied()
            .find(|k| self.post[post].contains(k))
    }

    /// Effect of one synapse from `pre` onto `post`; `sign` is the
    /// presynaptic transmitter's.
    fn effect(&self, pre: usize, post: usize, sign: f64) -> f64 {
        self.rule(pre, post).map_or(sign, |k| self.rules[k].effect)
    }
}

/// A named class of spiking cells whose intrinsic parameters differ from the
/// network default. The cells keep all their synapses; only their neuron
/// type changes. Unset fields keep the runner's defaults.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpikingClass {
    pub name: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub type_prefixes: Vec<String>,
    #[serde(default)]
    pub super_classes: Vec<String>,
    /// Izhikevich preset (`dynamics.izh_preset` when absent).
    #[serde(default)]
    pub izh_preset: Option<String>,
    /// Spike threshold above the preset's, as the depolarising current that
    /// cancels it (mV/ms). In the runner's RS kernel (`src/neuron_kernels.rs`,
    /// b = 0.2) the rest and the saddle (threshold) are the roots
    /// `-60 -+ 5 sqrt(x + 4)` mV of `0.04 v^2 + 4.8 v + 140 - x = 0`: -70 and
    /// -50 mV, 20 mV apart, at 0, and `10 sqrt(x + 4)` mV apart at `x`. The
    /// runner's adaptive offset never falls below it; spikes add to it as
    /// usual.
    #[serde(default)]
    pub threshold_offset: Option<f64>,
    /// Release of the cells' own output synapses: fraction of the available
    /// transmitter used per spike, its recovery and its facilitation time.
    #[serde(default)]
    pub stp_u: Option<f64>,
    #[serde(default)]
    pub stp_tau_rec_ms: Option<f64>,
    #[serde(default)]
    pub stp_tau_facil_ms: Option<f64>,
    /// Mean weight of a connection from a uniglomerular projection neuron onto
    /// the class's cells (synapses x weight per synapse x input gain, over the
    /// connected pairs), as `dynamics.unitary_orn_pn_weight` is for ORN -> PN.
    /// Every input of the class's cells is scaled by the one factor that gives
    /// it, so each cell keeps its input-resistance gain relative to the
    /// others. The connectomes count synapses differently (BANC and the male
    /// CNS differ about 3x per PN -> Kenyon cell connection after the ORN ->
    /// PN calibration), so a unit set from them alone differs between flies.
    #[serde(default)]
    pub unitary_pn_input: Option<f64>,
    /// Motor-unit size rank: only the `n` effector-unit MNs with the most
    /// input synapses (the connectome's size proxy; Lesser et al. 2024,
    /// doi:10.1038/s41586-024-07600-z) in each leg's pool of matching MNs
    /// with the same muscle take the class; the others fall through to the
    /// next class. For datasets that name a pool but not its motor-unit
    /// classes (the male CNS tibia flexors).
    #[serde(default)]
    pub largest_per_leg: Option<usize>,
    /// The measurement the values come from.
    pub why: String,
}

/// Room for spike-driven threshold adaptation above a class's own offset
/// (mV/ms), the width of the runner's default range (-2 to 5).
const THRESHOLD_ADAPTATION_RANGE: f64 = 7.0;

impl SpikingClass {
    fn matches(&self, n: &Neuron, type_fields: &[String]) -> bool {
        vision::class_matches(
            n,
            type_fields,
            &self.super_classes,
            &self.types,
            &self.type_prefixes,
        )
    }

    fn check(&self) -> Result<()> {
        let name = &self.name;
        if self.types.is_empty() && self.type_prefixes.is_empty() && self.super_classes.is_empty() {
            bail!("spiking class {name} names no type, prefix or super class");
        }
        if self.why.trim().is_empty() {
            bail!("spiking class {name}: `why` must name the measurement");
        }
        if self
            .threshold_offset
            .is_some_and(|x| !(x.is_finite() && x >= 0.0))
        {
            bail!("spiking class {name}: threshold_offset must be finite and >= 0");
        }
        if self
            .unitary_pn_input
            .is_some_and(|w| !(w.is_finite() && w > 0.0))
        {
            bail!("spiking class {name}: unitary_pn_input must be finite and positive");
        }
        if self.stp_u.is_some_and(|u| !(u > 0.0 && u <= 1.0)) {
            bail!("spiking class {name}: stp_u must be in (0, 1]");
        }
        if self.largest_per_leg == Some(0) {
            bail!("spiking class {name}: largest_per_leg must be at least 1");
        }
        for (k, v) in [
            ("stp_tau_rec_ms", self.stp_tau_rec_ms),
            ("stp_tau_facil_ms", self.stp_tau_facil_ms),
        ] {
            if v.is_some_and(|t| !(t.is_finite() && t > 0.0)) {
                bail!("spiking class {name}: {k} must be finite and positive");
            }
        }
        Ok(())
    }

    /// The runner's `bio_params` of the class.
    fn bio_params(&self, preset: &str) -> Value {
        let mut m = serde_json::Map::new();
        m.insert(
            "izh_preset".into(),
            json!(self.izh_preset.as_deref().unwrap_or(preset)),
        );
        m.insert("synaptic_gain".into(), json!(1.0));
        if let Some(x) = self.threshold_offset {
            m.insert("adaptive_threshold_min".into(), json!(x));
            m.insert(
                "adaptive_threshold_max".into(),
                json!(x + THRESHOLD_ADAPTATION_RANGE),
            );
        }
        for (k, v) in [
            ("stp_u", self.stp_u),
            ("stp_tau_rec_ms", self.stp_tau_rec_ms),
            ("stp_tau_facil_ms", self.stp_tau_facil_ms),
        ] {
            if let Some(x) = v {
                m.insert(k.into(), json!(x));
            }
        }
        Value::Object(m)
    }
}

/// What to do with edge rows naming a body outside the neuron table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FragmentPolicy {
    /// The import fails (every row must name two neurons).
    #[default]
    Error,
    /// The bodies are segmentation fragments, not cells: their synapses are
    /// accounted in the retention table and written losslessly to a sidecar
    /// beside the network (not loaded by the runner), not simulated.
    Account,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetInfo {
    pub name: String,
    pub version: String,
    pub specimen: String,
    pub licence: String,
    pub citation: String,
    pub source_prefix: String,
}

/// Inputs and outputs. These choose which neurons the body drives and reads;
/// they never choose which neurons exist.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioIo {
    /// `body_part_effector` values whose MNs drive an effector unit (the
    /// body has the effector).
    pub output_effectors: Vec<String>,
    /// Annotation fields a named type may match (the male CNS keeps the
    /// FlyWire/BANC names in `xref_type`).
    #[serde(default = "type_fields_default")]
    pub type_fields: Vec<String>,
    /// Give every sensory cell type the contract does not name its own
    /// channel (`dros_s_type_<type>_<side>`), so every receptor type is an
    /// input. Off: such cells are neurons without an input channel.
    #[serde(default = "yes")]
    pub type_channels: bool,
    /// One input node per afferent: every spiking channel with afferents
    /// becomes one node per transduction entry, labelled
    /// `<channel label>@<cell id>`, so the body gives each afferent its own
    /// spike train from its channel's rate (independent timing, as the
    /// sensilla of a population fire). Eye channels (graded photoreceptors
    /// and the R1-R6 reconstruction) and channels without an afferent stay
    /// one node each. The network then takes its input spikes as they come
    /// (`spike_io.input_strategy` threshold: no encoder floor). Off: one node
    /// per channel, whose single spike train every afferent of the channel
    /// shares.
    #[serde(default)]
    pub afferent_inputs: bool,
    /// Edge rows naming a body outside the neuron table.
    #[serde(default)]
    pub fragments: FragmentPolicy,
}

fn type_fields_default() -> Vec<String> {
    vec!["cell_type".into()]
}

fn yes() -> bool {
    true
}

/// The neuron has one of `types` in one of `fields` (comma-separated values
/// count one by one).
fn has_type(n: &Neuron, fields: &[String], types: &[String]) -> bool {
    fields.iter().any(|f| {
        n.field(f).is_some_and(|v| {
            v.split([',', ';'])
                .map(str::trim)
                .any(|t| types.iter().any(|w| w == t))
        })
    })
}

/// One clause: `field` equals one of `values` (or, with `contains`, the
/// comma-separated field contains one of them; with `prefix`, the field
/// starts with one of them).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clause {
    pub field: String,
    pub values: Vec<String>,
    #[serde(default)]
    pub contains: bool,
    #[serde(default)]
    pub prefix: bool,
}

impl Clause {
    fn matches(&self, n: &Neuron) -> bool {
        let Some(v) = n.field(&self.field) else {
            return false;
        };
        if self.prefix {
            self.values.iter().any(|w| v.starts_with(w.as_str()))
        } else if self.contains {
            v.split([',', ';'])
                .map(str::trim)
                .any(|p| self.values.iter().any(|w| w == p))
        } else {
            self.values.iter().any(|w| w == v)
        }
    }
}

/// Inputs follow the sensory channel contract (`channels::load`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioChannels {
    /// The body's sex: `female` skips the male-only channel groups.
    pub sex: String,
    /// Channel groups left out (prefix match on `group`), each with its
    /// reason in the report. Their afferents stay neurons (and take a type
    /// channel when `io.type_channels` is on).
    #[serde(default)]
    pub exclude_groups: Vec<String>,
    #[serde(default)]
    pub exclude_reason: String,
    /// Pools of these channel groups (prefix match on `group`) that have
    /// fewer afferents than fields (a field is one contract group) give
    /// each afferent one whole field instead of a share of every field: an
    /// afferent is one sensillum, and a sensillum sits in one field. Fields
    /// are taken in `field_priority` order, then in contract order; fields
    /// past the last afferent keep no afferent and are reported
    /// (`channel_fields_without_an_afferent`). Empty: the round-robin deal
    /// for every pool.
    #[serde(default)]
    pub one_field_pools: Vec<String>,
    /// Field order for `one_field_pools` (suffix match on `group`).
    #[serde(default)]
    pub field_priority: Vec<String>,
}

/// Which transmitter a cell takes, decided for the whole dataset before any
/// selection.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioTransmitters {
    /// Smallest score at which a body-level monoamine prediction is taken
    /// ([`Dataset::apply_monoamine_min_score`]). Below it the cell's
    /// transmitter is unknown (`signs.unknown`), so its type is not
    /// `Neuromodulatory:<nt>` and it is no volume-transmission source.
    pub monoamine_min_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioDynamics {
    /// Weight per synapse (runner current units).
    pub scale: f64,
    pub izh_preset: String,
    /// Feed the runner's morphology (axon/dendrite delays from positions).
    pub use_morphology: bool,
    /// Long-term plasticity of the imported synapses (D54). Under the
    /// runtime's global bound (|w| <= 1, `STDPParams`) a synapse above the
    /// bound can only be depressed, so plasticity ratchets every edge of more
    /// than 20 synapses (count x 0.05 > 1) down towards the bound and
    /// flattens the connectome: turn it on only with the `[plasticity]`
    /// table's per-edge bound, which keeps each synapse in a window around
    /// its own imported efficacy.
    pub plasticity_enabled: bool,
    /// Transduction: weight of a channel's entry onto each afferent it
    /// drives (sensor current into the receptor neuron's own membrane),
    /// shared when an afferent is driven by several channels.
    pub transduction_weight: f64,
    /// Neuromuscular junction: weight of a motor neuron onto its effector
    /// unit.
    pub nmj_weight: f64,
    /// Postsynaptic input resistance: scale every synapse onto a spiking
    /// central neuron by `n_ref / n_in`, its input synapse count against the
    /// median of the uniglomerular antennal-lobe projection neurons. A larger
    /// neuron has more synapses and a proportionally lower input resistance,
    /// so the depolarisation from a given fraction of its inputs is about the
    /// same across sizes (Kazama & Wilson 2008, doi:10.1016/j.neuron.2008.02.030;
    /// Tobin, Wilson & Lee 2017, doi:10.7554/eLife.24838). Without it a
    /// neuron's drive grows with its synapse count and the many small neurons
    /// cannot reach threshold. Sensory afferents (their CNS synapses sit on
    /// axon terminals, away from their spike initiation zone) and graded
    /// classes (their own calibrated membrane) keep 1.
    #[serde(default)]
    pub input_resistance_scaling: bool,
    /// Input synapse count below which a neuron is treated as this size (a
    /// floor on the gain's denominator, for barely connected cells).
    #[serde(default = "min_input_synapses_default")]
    pub input_resistance_min_synapses: u64,
    /// Super classes whose reconstructions are of unknown completeness (the
    /// unannotated bodies, mostly fragments of fewer than the floor's input
    /// synapses): a body is at least as large as its synapses show, but may
    /// be larger, so its gain is the smaller of its own and the median gain
    /// of the sized neurons (a typical neuron), never the floor's maximum.
    /// Large unannotated bodies (up to ~26,000 input synapses in BANC) keep
    /// their own small gain.
    #[serde(default)]
    pub input_resistance_unknown_size_super_classes: Vec<String>,
    /// Transduction is a receptor current in the afferent's own membrane,
    /// not a vesicular synapse: with this off the channel nodes get their own
    /// type (`Sensory:transduction`) without short-term depression, so an
    /// afferent's rate rises with its channel's rate. The runner's default
    /// depression (U 0.2, 800 ms recovery) inverted the dose-response (Or67d
    /// at 20/80/200 Hz: ORN_DA1 9.5/5.0/4.0 Hz against 10.0 at the 5 Hz floor).
    #[serde(default = "yes")]
    pub transduction_depression: bool,
    /// How a cell integrates its synapses (`aarnn_synaptic_integration`):
    /// `net`, one signed current, or `separate`, an excitatory and an
    /// inhibitory conductance with their own reversal potentials, so
    /// inhibition divides (shunts) instead of only subtracting. Absent: the
    /// runner's default.
    #[serde(default)]
    pub synaptic_integration: Option<String>,
    /// Calibrate the weight per synapse from the best measured unitary
    /// connection of the fly brain instead of `scale`: the mean ORN ->
    /// uniglomerular PN connection of the dataset (every receptor neuron x
    /// projection neuron pair of a glomerulus, input resistance included)
    /// gets this weight. A weight of 4.6 gives a 5.0 mV unitary EPSP from
    /// rest in an RS cell under `separate` integration, the size recorded in
    /// PNs (Kazama & Wilson 2008, doi:10.1016/j.neuron.2008.02.030; about 5
    /// mV for 23 synapses in Tobin, Wilson & Lee 2017,
    /// doi:10.7554/eLife.24838). Datasets detect different numbers of
    /// synapses on the same connection, so one weight per synapse cannot be
    /// right for two of them.
    #[serde(default)]
    pub unitary_orn_pn_weight: Option<f64>,
}

fn min_input_synapses_default() -> u64 {
    20
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioGrowth {
    pub enabled: bool,
    /// Extra neurons allowed above the imported count, as a fraction.
    pub headroom_fraction: f64,
    /// Newborn synapse scale (designed-circuit value 0.0025).
    pub newborn_scale: f64,
    pub new_edge_prob: f64,
}

/// A named pathway whose connectivity is reported: consecutive stages, each
/// a set of cell types (or clauses).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pathway {
    pub name: String,
    pub stages: Vec<Stage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    pub name: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub when: Vec<Clause>,
}

impl Stage {
    fn matches(&self, n: &Neuron, type_fields: &[String]) -> bool {
        let by_type = !self.types.is_empty() && has_type(n, type_fields, &self.types);
        let by_clause = !self.when.is_empty() && self.when.iter().all(|c| c.matches(n));
        by_type || by_clause
    }
}

impl BioConfig {
    pub fn parse(text: &str) -> Result<Self> {
        // The schema version first: a version-1 file is a cell selection
        // (budgets, subsampling, column reduction) and must say so plainly.
        let raw: toml::Value = toml::from_str(text).context("bio config")?;
        let version = raw
            .get("schema_version")
            .and_then(|v| v.as_integer())
            .unwrap_or(0);
        if version != CONFIG_SCHEMA_VERSION as i64 {
            bail!(
                "bio config schema_version {version}: version {CONFIG_SCHEMA_VERSION} expected. \
                 Version 1 selected a subset of the connectome (cell budgets, Kenyon cell \
                 subsampling, a column-reduced optic lobe, a synapse threshold); fly imports \
                 are complete since 18 Dec 2026 and keep every neuron and synapse"
            );
        }
        let c: BioConfig = toml::from_str(text).context("bio config")?;
        for (k, v) in [
            ("dynamics.scale", c.dynamics.scale),
            (
                "dynamics.transduction_weight",
                c.dynamics.transduction_weight,
            ),
            ("dynamics.nmj_weight", c.dynamics.nmj_weight),
        ] {
            if !(v.is_finite() && v > 0.0) {
                bail!("{k} must be finite and positive");
            }
        }
        if !(0.0..=1.0).contains(&c.transmitters.monoamine_min_score) {
            bail!("transmitters.monoamine_min_score must be in [0, 1]");
        }
        // A zero sign would write a synapse of weight zero, which no matrix
        // can hold: it would be dropped.
        for (k, v) in &c.signs {
            if !(v.is_finite() && *v != 0.0) {
                bail!("signs.{k} = {v}: every sign must be finite and non-zero");
            }
        }
        if !c.signs.contains_key("unknown") {
            bail!("signs.unknown is required (cells without a transmitter keep their synapses)");
        }
        if let Some(m) = c.dynamics.synaptic_integration.as_deref()
            && !matches!(m, "net" | "separate")
        {
            bail!("dynamics.synaptic_integration = {m:?}: \"net\" or \"separate\" expected");
        }
        if let Some(w) = c.dynamics.unitary_orn_pn_weight
            && !(w.is_finite() && w > 0.0)
        {
            bail!("dynamics.unitary_orn_pn_weight must be finite and positive");
        }
        for s in &c.spiking {
            s.check()?;
        }
        for r in &c.receptors {
            r.check()?;
            if let Some(t) = r.transmitter.as_deref()
                && !c.signs.contains_key(t)
            {
                bail!(
                    "receptor rule {}: transmitter {t:?} is not in [signs]",
                    r.name
                );
            }
        }
        let mut names = HashSet::new();
        for name in c
            .graded_classes()
            .map(|g| &g.name)
            .chain(c.spiking.iter().map(|s| &s.name))
        {
            if !names.insert(name) {
                bail!("cell class {name} is defined twice");
            }
        }
        for g in c.graded_classes() {
            if g.types.is_empty() && g.type_prefixes.is_empty() && g.super_classes.is_empty() {
                bail!(
                    "graded class {} names no type, prefix or super class",
                    g.name
                );
            }
        }
        Ok(c)
    }

    fn sign(&self, nt: Option<&str>) -> f64 {
        let key = nt.unwrap_or("unknown");
        self.signs
            .get(key)
            .or_else(|| self.signs.get("unknown"))
            .copied()
            .expect("signs.unknown checked in parse")
    }
}

// ------------------------------------------------------------------- layout

/// One sensory node of the network.
#[derive(Debug, Clone)]
pub struct Channel {
    pub label: String,
    /// Contract group, or None for a type channel.
    pub group: Option<usize>,
    /// Type channels: (super class, cell class, cell type or class token, side).
    pub auto: Option<[String; 4]>,
}

/// Where the body's inputs and outputs attach. Hidden index == dataset index:
/// every neuron of the release is a hidden cell.
pub struct Layout {
    pub channels: Vec<Channel>,
    pub groups: Vec<ChannelGroup>,
    /// Groups left out of this body and why.
    pub groups_skipped: BTreeMap<String, String>,
    /// `channels.one_field_pools`: fields (groups) of a pool with fewer
    /// afferents than fields that got no afferent, and why.
    pub fields_without_afferent: BTreeMap<String, String>,
    /// Transduction entries: (afferent, channel, share of the weight).
    pub feeds: Vec<(u32, u32, f64)>,
    /// Effector units: the MN each one reads, and its mapping.
    pub outputs: Vec<u32>,
    pub output_map: Vec<MnMap>,
    /// MNs without an effector unit, by reason (still neurons).
    pub mn_without_unit: BTreeMap<String, u64>,
    /// Sensory neurons without an input channel, by reason (still neurons).
    pub sensory_without_channel: BTreeMap<String, u64>,
    /// Afferents added to a contract pool by an afferent-binding table
    /// (`Sources::afferent_bindings`), by contract group named in the table.
    pub bound_by_table: BTreeMap<String, u64>,
    /// Afferents given their field by a field-assignment table
    /// (`Sources::field_assignments`), by field (contract group).
    pub field_assigned: BTreeMap<String, u64>,
    /// Channels of pools with field assignments that kept no afferent.
    pub unfed_after_field_assignment: Vec<String>,
    /// Topology type name for cells with their own neuron type (graded and
    /// spiking classes).
    pub type_override: HashMap<u32, String>,
    /// R1-R6 reconstruction entries: (channel, lamina cell, synapses).
    pub r16: Vec<(u32, u32, f64)>,
    pub vision: Option<vision::Plan>,
    /// Eye groups whose individual lattice has more ommatidia than the
    /// contract: the number of channels added in the contract's pattern.
    pub eye_labels_from_lattice: BTreeMap<String, usize>,
    /// `io.afferent_inputs`: channels split into per-afferent nodes, and
    /// the nodes they became.
    pub afferent_split: Option<[u64; 2]>,
    /// Spiking classes with `largest_per_leg`: the MNs that took each one
    /// (id, leg, muscle, input synapses).
    pub size_ranked: BTreeMap<String, Vec<Value>>,
}

pub struct Sources<'a> {
    pub kind: Kind,
    /// The sensory channel contract (M3).
    pub channels: &'a Path,
    /// BANC: meta; male CNS: annotations.
    pub meta: &'a Path,
    /// Male CNS transmitters.
    pub nts: Option<&'a Path>,
    pub edges: &'a Path,
    /// Optional BANC meta for cross-references (male CNS MN classes).
    pub xref_banc: Option<&'a Path>,
    /// Optional afferent-binding table (CSV with `cell_id` and `group`
    /// columns): sensory cells the contract's selectors leave out, bound by
    /// data to the pool of a contract group (`pool_members`).
    pub afferent_bindings: Option<&'a Path>,
    /// Optional field-assignment table (CSV with `cell_id` and `group`
    /// columns; other columns, such as the evidence, are ignored): the
    /// field (contract group) of a pool afferent from evidence, e.g. the
    /// direction (flexion / extension) of a FeCO claw or hook axon or the
    /// range limit of a hair-plate cell. The cell feeds only that field's
    /// channels (`assign_fields`); every other afferent keeps the pool's
    /// deal. Cells stay in their pool: the group must be one of the pool's.
    pub field_assignments: Option<&'a Path>,
}

/// Read a cell -> contract group table (an afferent-binding or a
/// field-assignment table): dataset index -> contract group. Every row must
/// name a cell of the dataset and a group of the contract.
fn read_afferent_bindings(
    path: &Path,
    ds: &Dataset,
    groups: &[ChannelGroup],
) -> Result<HashMap<u32, String>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut lines = text.lines();
    let head: Vec<&str> = lines
        .next()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .collect();
    let col = |name: &str| {
        head.iter()
            .position(|h| *h == name)
            .with_context(|| format!("{}: no {name:?} column", path.display()))
    };
    let (ci, gi) = (col("cell_id")?, col("group")?);
    let known: HashSet<&str> = groups.iter().map(|g| g.group.as_str()).collect();
    let mut out = HashMap::new();
    for (k, line) in lines.enumerate() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        let (Some(id), Some(group)) = (f.get(ci), f.get(gi)) else {
            bail!("{}: row {} is short", path.display(), k + 2);
        };
        if group.is_empty() {
            continue; // an unbound row of the review table
        }
        let id: u64 = id
            .parse()
            .with_context(|| format!("{}: row {}: cell id {id:?}", path.display(), k + 2))?;
        let &i = ds
            .index
            .get(&id)
            .with_context(|| format!("{}: cell {id} is not in the dataset", path.display()))?;
        if !known.contains(group) {
            bail!("{}: group {group:?} is not in the contract", path.display());
        }
        if out.insert(i, group.to_string()).is_some() {
            bail!("{}: cell {id} is bound twice", path.display());
        }
    }
    Ok(out)
}

/// A contract pool's afferents: the sensory cells its selector matches, then
/// the cells an afferent-binding table gives to one of its groups. Each part
/// is sorted by id and the table's cells come last, so the selector's own
/// cells keep the channels the round-robin deal gives them without a table.
fn pool_members(
    sensory: &[u32],
    taken: &HashSet<u32>,
    ds: &Dataset,
    matches: impl Fn(&Neuron) -> bool,
    bound: &HashSet<u32>,
) -> (Vec<u32>, usize) {
    let mut members: Vec<u32> = sensory
        .iter()
        .copied()
        .filter(|i| !taken.contains(i))
        .filter(|&i| matches(&ds.neurons[i as usize]))
        .collect();
    members.sort_by_key(|&i| ds.neurons[i as usize].id);
    let own: HashSet<u32> = members.iter().copied().collect();
    let mut extra: Vec<u32> = sensory
        .iter()
        .copied()
        .filter(|i| bound.contains(i) && !taken.contains(i) && !own.contains(i))
        .collect();
    extra.sort_by_key(|&i| ds.neurons[i as usize].id);
    let n = extra.len();
    members.extend(extra);
    (members, n)
}

/// The channels each of a pool's `n` afferents (sorted as `pool_members`
/// gives them) transduces, each with a 1/len share of the weight, and the
/// fields (contract groups) left without an afferent.
///   - `n` >= channels: one channel each, round-robin (afferents beyond the
///     channels repeat them);
///   - fewer afferents than channels: round-robin over the channels, so an
///     afferent shares several channels, possibly of different fields;
///   - `one_field` (`channels.one_field_pools`) with fewer afferents than
///     fields: afferent j takes every channel of the j-th field, the fields
///     ordered by the first `one_field` suffix their group ends with, then in
///     contract order; the fields past `n` keep no afferent.
fn deal_pool<'a>(
    n: usize,
    chans: &[u32],
    group_of: impl Fn(u32) -> Option<&'a str>,
    one_field: Option<&[String]>,
) -> (Vec<Vec<u32>>, Vec<String>) {
    let mut feeds: Vec<Vec<u32>> = vec![Vec::new(); n];
    if n == 0 || chans.is_empty() {
        return (feeds, Vec::new());
    }
    // fields in contract order, each with its channels
    let mut fields: Vec<(String, Vec<u32>)> = Vec::new();
    for &c in chans {
        let g = group_of(c).unwrap_or("").to_string();
        match fields.iter_mut().find(|(k, _)| *k == g) {
            Some(f) => f.1.push(c),
            None => fields.push((g, vec![c])),
        }
    }
    if let Some(priority) = one_field.filter(|_| n < fields.len()) {
        let rank = |g: &str| {
            priority
                .iter()
                .position(|s| g.ends_with(s.as_str()))
                .unwrap_or(priority.len())
        };
        // stable: equal ranks keep the contract order
        fields.sort_by_key(|(g, _)| rank(g.as_str()));
        for (j, f) in feeds.iter_mut().enumerate() {
            f.extend(fields[j].1.iter().copied());
        }
        return (feeds, fields[n..].iter().map(|(g, _)| g.clone()).collect());
    }
    if n >= chans.len() {
        for (j, f) in feeds.iter_mut().enumerate() {
            f.push(chans[j % chans.len()]);
        }
    } else {
        for (k, &c) in chans.iter().enumerate() {
            feeds[k % n].push(c);
        }
    }
    (feeds, Vec::new())
}

/// A field-assignment table (`Sources::field_assignments`) applied to one
/// pool's deal. `feeds[j]` is what `deal_pool` gave `members[j]`. Each
/// assigned afferent is re-dealt among the channels of its field only:
/// the field's assigned afferents, sorted by id, round-robin over the
/// field's channels in contract order (`deal_pool` without `one_field`),
/// so within the field the set points are tiled as the full deal tiles
/// them. Unassigned afferents keep their feeds. Returns the assigned count
/// per field; an assigned group that is not one of the pool's is an error.
///
/// Why (fly FeCO and hair plates): the full deal hands a pool's afferents
/// to its flexion / extension (or promotion / remotion) fields by id order,
/// unrelated to the cell, so a reflex's sign per leg is random. The table
/// carries the direction from evidence instead. For the FeCO claw and hook
/// it names each leg's two output-partner halves by the match of their
/// partner-hemilineage profile to the FANC T1L axons that Lee et al. 2025
/// (Nat Commun, doi:10.1038/s41467-025-59302-3) labelled by light
/// microscopy (github.com/sagrawal/Lee_2024 at commit
/// 4328b1d5549749f1014c4d73cccc0c5241d98ae4; that repository has no
/// licence, so it is read only as reference evidence to name the halves,
/// and none of its data is in this repository). A leg is named when the
/// match's bootstrap agreement is >= 0.95, a threshold stated before any
/// wiring or motor outcome was looked at, so it is not fitted to a reflex.
/// The 13B cross-check (13B is driven by extension-tuned claw axons:
/// Agrawal et al. 2020, doi:10.7554/eLife.60299; Chen et al. 2021,
/// doi:10.1016/j.cub.2021.09.035) is treated as uninformative: at
/// hemilineage level 13B-alpha cannot be singled out, and its hook
/// direction contradicts the FANC reference itself (hook_flx has more 13B
/// output than hook_ext). The claw 13B conflict (our flexion-matched halves
/// have more 13B, FANC the opposite) is unresolved. Hair plates: BANC
/// CoHP8 cells go to the promotion-limit field, CxHP8 being the coxal
/// anterior-limit detector (Pratt et al. 2026, Nat Commun,
/// doi:10.1038/s41467-026-69333-z). Set points within a field stay tiled
/// by id: the set-point map lies in the cell bodies, not the axons
/// (Mamiya et al. 2018, doi:10.1016/j.neuron.2018.09.009).
fn assign_fields<'a>(
    members: &[u32],
    id_of: impl Fn(u32) -> u64,
    chans: &[u32],
    group_of: impl Fn(u32) -> Option<&'a str>,
    fields: &HashMap<u32, String>,
    feeds: &mut [Vec<u32>],
) -> Result<BTreeMap<String, u64>> {
    let mut by_field: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (j, i) in members.iter().enumerate() {
        if let Some(g) = fields.get(i) {
            by_field.entry(g.as_str()).or_default().push(j);
        }
    }
    let mut out = BTreeMap::new();
    for (g, mut js) in by_field {
        let fchans: Vec<u32> = chans
            .iter()
            .copied()
            .filter(|&c| group_of(c) == Some(g))
            .collect();
        if fchans.is_empty() {
            bail!(
                "field assignment: cell {} is assigned to {g:?}, which is not a field of its pool",
                id_of(members[js[0]])
            );
        }
        js.sort_by_key(|&j| id_of(members[j]));
        let (dealt, _) = deal_pool(js.len(), &fchans, |_| Some(g), None);
        for (k, &j) in js.iter().enumerate() {
            feeds[j] = dealt[k].clone();
        }
        out.insert(g.to_string(), js.len() as u64);
    }
    Ok(out)
}

/// Cross-references from BANC for the male CNS: male CNS type -> (BANC
/// peripheral target, BANC cell type), and each MN type's laterality in
/// BANC, counted as (exit nerve on the soma's side, on the other side).
#[derive(Debug, Default)]
struct BancRef {
    xref: XrefMap,
    /// By MANC type (BANC `manc_cell_type`, male CNS `mancType`).
    lat_manc: HashMap<String, (u32, u32)>,
    /// By male CNS type (BANC `malecns_cell_type`).
    lat_male: HashMap<String, (u32, u32)>,
}

fn banc_xref(path: &Path) -> Result<BancRef> {
    let b = dataset::load_banc(path)?;
    let mut r = BancRef::default();
    for n in &b.neurons {
        if n.super_class != "motor" {
            continue;
        }
        let same = match (fly_motor::nerve_side(n.nerve.as_deref()), n.side.as_deref()) {
            (Some(nerve), Some(soma @ ("left" | "right"))) => Some(nerve == soma),
            _ => None,
        };
        let bump = |e: &mut (u32, u32)| {
            if same == Some(true) {
                e.0 += 1;
            } else if same == Some(false) {
                e.1 += 1;
            }
        };
        if same.is_some()
            && let Some(mt) = n
                .manc_type
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
        {
            bump(r.lat_manc.entry(mt.to_string()).or_default());
        }
        if let Some(x) = &n.xref_type {
            for t in x.split([',', ';']).map(str::trim).filter(|t| !t.is_empty()) {
                r.xref.entry(t.to_string()).or_insert(Xref {
                    target: n.peripheral_target.clone(),
                    cell_type: n.cell_type.clone(),
                    effector: n.body_part_effector.clone(),
                });
                if same.is_some() {
                    bump(r.lat_male.entry(t.to_string()).or_default());
                }
            }
        }
    }
    Ok(r)
}

/// Muscle side of an MN: the side of its exit nerve where the release names
/// one (BANC `nerve`), else the soma side corrected by the type's laterality
/// in BANC (male CNS, whose MNs carry no nerve side), else unresolved.
fn resolve_side(n: &Neuron, bref: &BancRef) -> fly_motor::MuscleSide {
    if let Some(s) = fly_motor::nerve_side(n.nerve.as_deref()) {
        return fly_motor::MuscleSide {
            side: Some(s),
            basis: format!("exit nerve {}", n.nerve.as_deref().unwrap_or("")),
        };
    }
    let keys = [
        (n.manc_type.as_deref(), &bref.lat_manc),
        (n.cell_type.as_deref(), &bref.lat_manc),
        (n.cell_type.as_deref(), &bref.lat_male),
    ];
    for (key, map) in keys {
        if let Some((k, &(same, opposite))) = key.and_then(|k| map.get_key_value(k)) {
            return fly_motor::side_from_laterality(n.side.as_deref(), same, opposite, k);
        }
    }
    let nerve = n.nerve.as_deref().unwrap_or("none");
    fly_motor::MuscleSide {
        side: None,
        basis: if bref.lat_manc.is_empty() {
            format!("unresolved: exit nerve {nerve} names no side")
        } else {
            format!("unresolved: exit nerve {nerve} names no side; no BANC type with a sided nerve")
        },
    }
}

/// Eye group -> (side, receptor) for `eye_{l|r}_{r16|r7|r8}`.
fn eye_group(g: &ChannelGroup) -> Option<(usize, &'static str)> {
    let rest = g.group.strip_prefix("eye_")?;
    let side = match rest.get(..2)? {
        "l_" => 0,
        "r_" => 1,
        _ => return None,
    };
    let rec = match rest.get(2..)? {
        "r16" => "r16",
        "r7" => "r7",
        "r8" => "r8",
        _ => return None,
    };
    Some((side, rec))
}

/// Eye channel label of ommatidium `id` (lattice order) of side `l`/`r`,
/// receptor `r16`/`r7`/`r8`: the contract's pattern
/// `dros_s_eye_{l|r}_{id}_{rec}`, the id zero-padded to three digits.
pub fn eye_label(side: &str, id: usize, rec: &str) -> String {
    format!("dros_s_eye_{side}_{id:03}_{rec}")
}

fn side_token(n: &Neuron) -> &'static str {
    match n.side.as_deref() {
        Some("left") => "l",
        Some("right") => "r",
        Some("center") => "c",
        _ => "u",
    }
}

/// Lower-case label token: letters, digits and `-`.
fn token(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    t.trim_matches('-').to_string()
}

/// Photoreceptors of the eye groups' selectors (R7, R8): cell -> receptor.
fn eye_receptors(
    ds: &Dataset,
    groups: &[ChannelGroup],
    sensory: &[u32],
) -> HashMap<u32, &'static str> {
    let mut receptor_of: HashMap<u32, &'static str> = HashMap::new();
    for g in groups {
        let Some((_, rec)) = eye_group(g) else {
            continue;
        };
        if rec == "r16" {
            continue;
        }
        let Some(selector) = g.selector(ds.kind) else {
            continue;
        };
        for &i in sensory {
            if selector.matches(&ds.neurons[i as usize]) {
                receptor_of.entry(i).or_insert(rec);
            }
        }
    }
    receptor_of
}

/// A release's neurons and edges.
pub fn load_release(src: &Sources) -> Result<(Dataset, EdgeStore)> {
    let mut ds = match src.kind {
        Kind::Banc => dataset::load_banc(src.meta)?,
        Kind::MaleCns => {
            dataset::load_malecns(src.meta, src.nts.context("the male CNS needs --nts")?)?
        }
    };
    let es = match src.kind {
        Kind::Banc => dataset::load_banc_edges(&mut ds, src.edges)?,
        Kind::MaleCns => dataset::load_malecns_edges(&mut ds, src.edges)?,
    };
    Ok((ds, es))
}

/// The eye's column plan alone (no network), with `lattice` in place of
/// the config's (the generic eye or a seed, to build an individual
/// lattice); the channel contract's eye groups select the photoreceptors.
pub fn vision_plan(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    contract: &Path,
    lattice: &str,
) -> Result<vision::Plan> {
    let mut vc = cfg
        .vision
        .clone()
        .context("the config has no [vision] section")?;
    vc.lattice = lattice.to_string();
    let groups = channels::load(contract)?;
    let sensory: Vec<u32> = (0..ds.neurons.len() as u32)
        .filter(|&i| ds.neurons[i as usize].super_class.starts_with("sensory"))
        .collect();
    let receptor_of = eye_receptors(ds, &groups, &sensory);
    let mut extras: Vec<u32> = receptor_of.keys().copied().collect();
    extras.sort_by_key(|&i| ds.neurons[i as usize].id);
    vision::plan(&vc, ds, es, &cfg.io.type_fields, &extras)
}

/// An effector-unit MN as `largest_per_pool` ranks it.
struct RankedMn {
    cell: u32,
    leg: String,
    muscle: String,
    input_synapses: u64,
    id: u64,
}

/// The `n` cells with the most input synapses in each (leg, muscle) pool,
/// ties broken by the smaller id (a pool smaller than `n` keeps all).
fn largest_per_pool(cells: &[RankedMn], n: usize) -> HashSet<u32> {
    let mut pools: BTreeMap<(&str, &str), Vec<&RankedMn>> = BTreeMap::new();
    for r in cells {
        pools
            .entry((r.leg.as_str(), r.muscle.as_str()))
            .or_default()
            .push(r);
    }
    let mut keep = HashSet::new();
    for pool in pools.values_mut() {
        pool.sort_by(|a, b| {
            b.input_synapses
                .cmp(&a.input_synapses)
                .then(a.id.cmp(&b.id))
        });
        keep.extend(pool.iter().take(n).map(|r| r.cell));
    }
    keep
}

fn layout(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    bref: &BancRef,
    groups: Vec<ChannelGroup>,
    bindings: &HashMap<u32, String>,
    fields: &HashMap<u32, String>,
) -> Result<Layout> {
    let xref = &bref.xref;
    let mut lay = Layout {
        channels: Vec::new(),
        groups,
        groups_skipped: BTreeMap::new(),
        fields_without_afferent: BTreeMap::new(),
        feeds: Vec::new(),
        outputs: Vec::new(),
        output_map: Vec::new(),
        mn_without_unit: BTreeMap::new(),
        sensory_without_channel: BTreeMap::new(),
        bound_by_table: BTreeMap::new(),
        field_assigned: BTreeMap::new(),
        unfed_after_field_assignment: Vec::new(),
        type_override: HashMap::new(),
        r16: Vec::new(),
        vision: None,
        eye_labels_from_lattice: BTreeMap::new(),
        afferent_split: None,
        size_ranked: BTreeMap::new(),
    };
    let bump = |m: &mut BTreeMap<String, u64>, k: String| *m.entry(k).or_default() += 1;

    // 1. Effector units: one per MN whose effector the body has. Every MN
    //    is a neuron whatever happens here. MNs whose BANC target and curated
    //    MANC type disagree are kept for the bilateral second pass (1b).
    let mut disputed: Vec<(
        usize,
        Neuron,
        fly_motor::MuscleSide,
        Option<String>,
        Option<String>,
    )> = Vec::new();
    for (i, n) in ds.neurons.iter().enumerate() {
        if n.super_class != "motor" {
            continue;
        }
        // The male CNS tags only VNC MNs with a body part; brain MNs
        // (proboscis, pharynx) take the effector of their BANC match.
        let x = xref
            .get(n.cell_type.as_deref().unwrap_or(""))
            .cloned()
            .unwrap_or_default();
        let eff = n
            .body_part_effector
            .clone()
            .or(x.effector.clone())
            .or_else(|| {
                // Brain MNs without a BANC match: proboscis classes by name,
                // cervical-nerve MNs are neck MNs.
                let t = n.cell_type.as_deref()?;
                if n.raw_super_class.as_deref() != Some("cb_motor") {
                    None
                } else if fly_motor::proboscis_class(t).is_some() {
                    Some("proboscis".into())
                } else if t.starts_with("CvN") {
                    Some("neck".into())
                } else {
                    None
                }
            })
            .unwrap_or_default();
        if !cfg.io.output_effectors.contains(&eff) {
            bump(
                &mut lay.mn_without_unit,
                format!("no body effector ({eff})"),
            );
            continue;
        }
        let mut nn = n.clone();
        nn.body_part_effector = Some(eff.clone());
        let side = resolve_side(n, bref);
        let m = fly_motor::map_mn(&nn, x.target.as_deref(), x.cell_type.as_deref(), &side);
        if m.effector == "none" {
            // PSI and other motor-class cells that synapse onto MN axons
            // rather than muscle, and MNs whose muscle the body lacks.
            bump(&mut lay.mn_without_unit, m.action.clone());
            continue;
        }
        if fly_motor::consensus_key(&m).is_some() {
            disputed.push((
                lay.output_map.len(),
                nn,
                side,
                x.target.clone(),
                x.cell_type.clone(),
            ));
        }
        lay.outputs.push(i as u32);
        lay.output_map.push(m);
    }
    // 1b. A disagreement found on both sides is systematic: those MNs take
    //     their MANC type's muscle (fly_motor::consensus_keys).
    let keys = fly_motor::consensus_keys(&lay.output_map);
    for (k, nn, side, xt, xty) in disputed {
        if fly_motor::consensus_key(&lay.output_map[k]).is_some_and(|key| keys.contains(&key)) {
            lay.output_map[k] = fly_motor::map_mn_rule(
                &nn,
                xt.as_deref(),
                xty.as_deref(),
                &side,
                fly_motor::MancRule::Consensus,
            );
        }
    }

    // 2. Graded (non-spiking) classes, then spiking classes with their own
    //    parameters, over the whole dataset. A class with `largest_per_leg`
    //    takes only the largest MNs of each leg's pool (motor-unit size rank).
    let mut ranked: Vec<Option<HashSet<u32>>> = vec![None; cfg.spiking.len()];
    if cfg.spiking.iter().any(|c| c.largest_per_leg.is_some()) {
        let mut in_syn = vec![0u64; ds.neurons.len()];
        for e in 0..es.len() {
            in_syn[es.post[e] as usize] += es.count[e] as u64;
        }
        for (ci, c) in cfg.spiking.iter().enumerate() {
            let Some(n_keep) = c.largest_per_leg else {
                continue;
            };
            let cells: Vec<RankedMn> = lay
                .outputs
                .iter()
                .zip(&lay.output_map)
                .filter(|(i, m)| {
                    !m.leg.is_empty() && c.matches(&ds.neurons[**i as usize], &cfg.io.type_fields)
                })
                .map(|(&i, m)| RankedMn {
                    cell: i,
                    leg: m.leg.clone(),
                    muscle: m.target.clone(),
                    input_synapses: in_syn[i as usize],
                    id: ds.neurons[i as usize].id,
                })
                .collect();
            let keep = largest_per_pool(&cells, n_keep);
            let taken: Vec<Value> = cells
                .iter()
                .filter(|r| keep.contains(&r.cell))
                .map(|r| {
                    json!({"id": r.id.to_string(), "leg": r.leg, "muscle": r.muscle,
                                "input_synapses": r.input_synapses})
                })
                .collect();
            eprintln!(
                "[bio] spiking class {}: the {} largest per leg pool, {} of {} matching MNs",
                c.name,
                n_keep,
                keep.len(),
                cells.len()
            );
            lay.size_ranked.insert(c.name.clone(), taken);
            ranked[ci] = Some(keep);
        }
    }
    for (i, n) in ds.neurons.iter().enumerate() {
        if let Some(g) = cfg
            .graded_classes()
            .find(|g| g.matches(n, &cfg.io.type_fields))
        {
            lay.type_override.insert(i as u32, g.name.clone());
        } else if let Some(c) = cfg.spiking.iter().enumerate().find_map(|(ci, c)| {
            let in_rank = ranked[ci].as_ref().is_none_or(|k| k.contains(&(i as u32)));
            (in_rank && c.matches(n, &cfg.io.type_fields)).then_some(c)
        }) {
            lay.type_override.insert(i as u32, c.name.clone());
        }
    }

    // 3. Contract channels. Groups with the same selector share one pool of
    //    afferents; a pool's neurons (sorted by id) are dealt round-robin to
    //    its channels, and a pool with fewer neurons than channels lets
    //    channels share a neuron (each with a share of the weight), except
    //    that a `channels.one_field_pools` pool with fewer neurons than
    //    fields gives each neuron one whole field (`deal_pool`). With
    //    [vision], the eye groups have a channel per ommatidium and each
    //    R7/R8 drives the channel of its column's ommatidium.
    let sensory: Vec<u32> = (0..ds.neurons.len() as u32)
        .filter(|&i| ds.neurons[i as usize].super_class.starts_with("sensory"))
        .collect();
    let receptor_of = eye_receptors(ds, &lay.groups, &sensory);
    if let Some(vc) = &cfg.vision {
        let mut extras: Vec<u32> = receptor_of.keys().copied().collect();
        extras.sort_by_key(|&i| ds.neurons[i as usize].id);
        let plan = vision::plan(vc, ds, es, &cfg.io.type_fields, &extras)?;
        eprintln!(
            "[bio] vision: {} + {} columns, {} + {} ommatidia, {} photoreceptors placed",
            plan.columns[0].len(),
            plan.columns[1].len(),
            plan.ommatidia[0],
            plan.ommatidia[1],
            plan.extra_column.len(),
        );
        lay.vision = Some(plan);
    }
    // (side, ommatidium, receptor) -> channel
    let mut eye_ch: HashMap<(usize, usize, &'static str), u32> = HashMap::new();
    let mut pools: Vec<(String, Vec<u32>)> = Vec::new(); // (selector key, channel ids)
    let mut pool_sel: Vec<channels::Selector> = Vec::new();
    for gi in 0..lay.groups.len() {
        let g = &lay.groups[gi];
        if let Some(p) = cfg
            .channels
            .exclude_groups
            .iter()
            .find(|p| g.group.starts_with(p.as_str()))
        {
            lay.groups_skipped.insert(
                g.group.clone(),
                format!("excluded ({p}*): {}", cfg.channels.exclude_reason),
            );
            continue;
        }
        if g.sex != "both" && g.sex != cfg.channels.sex {
            lay.groups_skipped
                .insert(g.group.clone(), format!("{} body only", g.sex));
            continue;
        }
        if let (Some(plan), Some((side, rec))) = (&lay.vision, eye_group(g)) {
            let n = plan.ommatidia[side];
            if g.labels.len() > n {
                bail!(
                    "eye group {}: {} contract labels for {} lattice ommatidia",
                    g.group,
                    g.labels.len(),
                    n
                );
            }
            // Labels are in lattice order (ommatidium id = position). An
            // individual's lattice has one ommatidium per cartridge column
            // of its own connectome, more than the contract's generic eye:
            // the extra ommatidia take the contract's label pattern.
            let sl = if side == 0 { "l" } else { "r" };
            for (omm, l) in g.labels.iter().enumerate() {
                if *l != eye_label(sl, omm, rec) {
                    bail!(
                        "eye group {}: label {l} is not {}",
                        g.group,
                        eye_label(sl, omm, rec)
                    );
                }
            }
            if n > g.labels.len() {
                lay.eye_labels_from_lattice
                    .insert(g.group.clone(), n - g.labels.len());
            }
            for omm in 0..n {
                eye_ch.insert((side, omm, rec), lay.channels.len() as u32);
                lay.channels.push(Channel {
                    label: eye_label(sl, omm, rec),
                    group: Some(gi),
                    auto: None,
                });
            }
            continue;
        }
        let first = lay.channels.len() as u32;
        for l in &g.labels {
            lay.channels.push(Channel {
                label: l.clone(),
                group: Some(gi),
                auto: None,
            });
        }
        let ids: Vec<u32> = (first..lay.channels.len() as u32).collect();
        let Some(selector) = g.selector(ds.kind) else {
            continue; // channels without afferents in this dataset (reported)
        };
        let key = selector.key();
        match pools.iter().position(|(k, _)| *k == key) {
            Some(p) => pools[p].1.extend(ids),
            None => {
                pools.push((key, ids));
                pool_sel.push(selector.clone());
            }
        }
    }
    if let Some(plan) = lay.vision.as_mut() {
        for (side, cols) in plan.columns.iter_mut().enumerate() {
            for c in cols.iter_mut() {
                let Some(omm) = c.omm else { continue };
                for rec in ["r16", "r7", "r8"] {
                    if let Some(&ch) = eye_ch.get(&(side, omm, rec)) {
                        c.channels.insert(rec, ch);
                    }
                }
            }
        }
    }
    let mut taken: HashSet<u32> = HashSet::new();
    if let Some(plan) = &lay.vision {
        let mut recs: Vec<(u32, &'static str)> =
            receptor_of.iter().map(|(&i, &r)| (i, r)).collect();
        recs.sort_by_key(|&(i, _)| ds.neurons[i as usize].id);
        for (i, rec) in recs {
            taken.insert(i);
            let why = match plan.extra_column.get(&i) {
                None => Some("photoreceptor without a medulla column"),
                Some(&(side, k)) => match plan.columns[side][k].omm {
                    None => Some("photoreceptor of a column without an ommatidium"),
                    Some(omm) => match eye_ch.get(&(side, omm, rec)) {
                        Some(&ch) => {
                            lay.feeds.push((i, ch, 1.0));
                            None
                        }
                        None => Some("photoreceptor: eye channel not in this body's contract"),
                    },
                },
            };
            if let Some(w) = why {
                bump(&mut lay.sensory_without_channel, w.into());
            }
        }
        // R1-R6 reconstruction onto each column's lamina cells.
        if let Some(vc) = &cfg.vision {
            for (side, cols) in plan.columns.iter().enumerate() {
                for c in cols {
                    let Some(omm) = c.omm else { continue };
                    let Some(&ch) = eye_ch.get(&(side, omm, "r16")) else {
                        continue;
                    };
                    for (ty, syn) in &vc.r16_template {
                        if let Some(&cell) = c.cells.get(ty) {
                            lay.r16.push((ch, cell, syn * vc.r16_terminals));
                        }
                    }
                }
            }
        }
    }
    let mut bound_used: HashSet<u32> = HashSet::new();
    let mut fields_used: HashSet<u32> = HashSet::new();
    for (p, (_, chans)) in pools.iter().enumerate() {
        let pool_groups: HashSet<String> = chans
            .iter()
            .filter_map(|&c| lay.channels[c as usize].group)
            .map(|g| lay.groups[g].group.clone())
            .collect();
        let bound: HashSet<u32> = bindings
            .iter()
            .filter(|(_, g)| pool_groups.contains(g.as_str()))
            .map(|(&i, _)| i)
            .collect();
        let (members, n_bound) =
            pool_members(&sensory, &taken, ds, |n| pool_sel[p].matches(n), &bound);
        for &i in &members[members.len() - n_bound..] {
            bound_used.insert(i);
            *lay.bound_by_table.entry(bindings[&i].clone()).or_default() += 1;
        }
        if members.is_empty() {
            continue;
        }
        let group_of = |c: u32| {
            lay.channels[c as usize]
                .group
                .map(|g| lay.groups[g].group.as_str())
        };
        let one_field = pool_groups.iter().any(|g| {
            cfg.channels
                .one_field_pools
                .iter()
                .any(|p| g.starts_with(p.as_str()))
        });
        let (mut feeds, unfed) = deal_pool(
            members.len(),
            chans,
            group_of,
            one_field.then_some(cfg.channels.field_priority.as_slice()),
        );
        if members.iter().any(|i| fields.contains_key(i)) {
            let n = assign_fields(
                &members,
                |i| ds.neurons[i as usize].id,
                chans,
                group_of,
                fields,
                &mut feeds,
            )?;
            for (g, k) in n {
                *lay.field_assigned.entry(g).or_default() += k;
            }
            for i in members.iter().filter(|i| fields.contains_key(i)) {
                fields_used.insert(*i);
            }
            let fed: HashSet<u32> = feeds.iter().flatten().copied().collect();
            for &c in chans.iter().filter(|c| !fed.contains(c)) {
                lay.unfed_after_field_assignment
                    .push(lay.channels[c as usize].label.clone());
            }
        }
        for f in unfed {
            lay.fields_without_afferent.insert(
                f,
                format!(
                    "{} afferent(s) for {} fields: one field per afferent (channels.one_field_pools)",
                    members.len(),
                    pool_groups.len()
                ),
            );
        }
        for (j, &i) in members.iter().enumerate() {
            taken.insert(i);
            let share = 1.0 / feeds[j].len() as f64;
            for &c in &feeds[j] {
                lay.feeds.push((i, c, share));
            }
        }
    }

    let mut unused: Vec<u64> = bindings
        .keys()
        .filter(|i| !bound_used.contains(i))
        .map(|&i| ds.neurons[i as usize].id)
        .collect();
    if !unused.is_empty() {
        unused.sort_unstable();
        bail!(
            "afferent bindings not applied (not sensory, already in a pool, or a group without \
             afferents in this dataset): {unused:?}"
        );
    }
    let mut unused: Vec<u64> = fields
        .keys()
        .filter(|i| !fields_used.contains(i))
        .map(|&i| ds.neurons[i as usize].id)
        .collect();
    if !unused.is_empty() {
        unused.sort_unstable();
        bail!("field assignments not applied (the cell is in no contract pool): {unused:?}");
    }

    // 4. Type channels: every other sensory neuron, by cell type and side
    //    (untyped cells by sub-class, class or super class).
    let mut by_type: BTreeMap<(String, String), Vec<u32>> = BTreeMap::new();
    for &i in &sensory {
        if taken.contains(&i) {
            continue;
        }
        let n = &ds.neurons[i as usize];
        if !cfg.io.type_channels {
            bump(
                &mut lay.sensory_without_channel,
                format!(
                    "no contract channel, type channels off ({})",
                    n.cell_class.as_deref().unwrap_or("unannotated")
                ),
            );
            continue;
        }
        let tok = match (&n.cell_type, &n.cell_sub_class, &n.cell_class) {
            (Some(t), _, _) => token(t),
            (None, Some(s), _) => format!("class-{}", token(s)),
            (None, None, Some(c)) => format!("class-{}", token(c)),
            _ => format!("class-{}", token(&n.super_class)),
        };
        by_type
            .entry((tok, side_token(n).to_string()))
            .or_default()
            .push(i);
    }
    for ((tok, side), mut cells) in by_type {
        cells.sort_by_key(|&i| ds.neurons[i as usize].id);
        let n0 = &ds.neurons[cells[0] as usize];
        let ch = lay.channels.len() as u32;
        lay.channels.push(Channel {
            label: format!("dros_s_type_{tok}_{side}"),
            group: None,
            auto: Some([
                n0.super_class.clone(),
                n0.cell_class.clone().unwrap_or_default(),
                tok.clone(),
                side.clone(),
            ]),
        });
        for i in cells {
            lay.feeds.push((i, ch, 1.0));
        }
    }
    Ok(lay)
}

/// `io.afferent_inputs`: one input node per transduction entry of every
/// spiking channel with afferents, labelled `<channel label>@<cell id>` and in
/// cell-id order within the channel, so each afferent can be given its own
/// spike train. Eye channels (graded photoreceptors; the R1-R6
/// reconstruction reads them) and channels without an afferent keep one node.
/// An afferent fed by several channels (a pool smaller than its channels)
/// gets a node per channel, each with its share of the weight.
fn split_afferent_inputs(mut lay: Layout, ds: &Dataset) -> Layout {
    let n_ch = lay.channels.len();
    let mut per_ch: Vec<Vec<(u32, f64)>> = vec![Vec::new(); n_ch];
    for &(i, ch, share) in &lay.feeds {
        per_ch[ch as usize].push((i, share));
    }
    let mut channels = Vec::with_capacity(n_ch + lay.feeds.len());
    let mut feeds = Vec::with_capacity(lay.feeds.len());
    let mut kept = vec![u32::MAX; n_ch];
    let (mut split, mut nodes) = (0u64, 0u64);
    for (k, c) in lay.channels.iter().enumerate() {
        let fs = &mut per_ch[k];
        let eye = c.group.is_some_and(|g| eye_group(&lay.groups[g]).is_some());
        if eye || fs.is_empty() {
            let n = channels.len() as u32;
            kept[k] = n;
            feeds.extend(fs.iter().map(|&(i, share)| (i, n, share)));
            channels.push(c.clone());
            continue;
        }
        fs.sort_by_key(|&(i, _)| ds.neurons[i as usize].id);
        split += 1;
        for &(i, share) in fs.iter() {
            feeds.push((i, channels.len() as u32, share));
            channels.push(Channel {
                label: format!("{}@{}", c.label, ds.neurons[i as usize].id),
                group: c.group,
                auto: c.auto.clone(),
            });
            nodes += 1;
        }
    }
    // The R1-R6 reconstruction and the eye plan name eye channels only,
    // which are kept.
    for e in &mut lay.r16 {
        e.0 = kept[e.0 as usize];
        debug_assert_ne!(e.0, u32::MAX, "R1-R6 entry on a split channel");
    }
    if let Some(plan) = lay.vision.as_mut() {
        for cols in plan.columns.iter_mut() {
            for col in cols.iter_mut() {
                for ch in col.channels.values_mut() {
                    *ch = kept[*ch as usize];
                    debug_assert_ne!(*ch, u32::MAX, "eye plan on a split channel");
                }
            }
        }
    }
    lay.channels = channels;
    lay.feeds = feeds;
    lay.afferent_split = Some([split, nodes]);
    lay
}

/// A BANC MN matched to a male CNS type (BANC `malecns_cell_type`).
#[derive(Debug, Clone, Default)]
struct Xref {
    target: Option<String>,
    cell_type: Option<String>,
    effector: Option<String>,
}

type XrefMap = HashMap<String, Xref>;

// ---------------------------------------------------------------- matrices

#[derive(Default, Serialize, Clone, Copy)]
struct Tally {
    edges: u64,
    synapses: u64,
}

/// The written matrices and the retention ledger counted from them.
struct Built {
    w_in: Csr,
    w_rec: Csr,
    w_out: Csr,
    ledger: Ledger,
    /// Source rows that name no synapse (count 0).
    zero_rows: u64,
    /// Synapses per (pre super class -> post super class), from the output.
    by_class_pair: BTreeMap<(String, String), Tally>,
    /// R1-R6 reconstruction entries in w_in (not connectome).
    synthetic_r16: Tally,
    /// Afferents per channel.
    ch_afferents: Vec<u64>,
    /// Input synapses per neuron (all of them; the import keeps every one).
    in_syn: Vec<u64>,
    sign: Vec<f64>,
    /// Input-resistance gains (report).
    gain_report: Value,
    /// Weight per synapse and where it comes from (report).
    scale_report: Value,
    /// Synapses under each receptor rule (report).
    receptor_report: Value,
}

/// Mean synapses x postsynaptic gain of an ORN -> uniglomerular PN
/// connection, over every pair of a receptor neuron `ORN_<G>` and a
/// projection neuron `<G>_*PN` of the same glomerulus (a pair without a
/// synapse counts as 0, as a recording from any pair would), and the number
/// of pairs.
fn mean_orn_pn_connection(ds: &Dataset, es: &EdgeStore, gain: &[f64]) -> (f64, u64) {
    let glomerulus = |i: usize| -> Option<(&str, bool)> {
        let t = ds.neurons[i].cell_type.as_deref()?;
        match t.strip_prefix("ORN_") {
            Some(g) => Some((g, true)),
            None if is_uniglomerular_pn(t) => Some((t.split_once('_')?.0, false)),
            None => None,
        }
    };
    let cell: Vec<Option<(&str, bool)>> = (0..ds.neurons.len()).map(glomerulus).collect();
    let mut n: HashMap<&str, [u64; 2]> = HashMap::new();
    for &(g, orn) in cell.iter().flatten() {
        n.entry(g).or_default()[usize::from(orn)] += 1;
    }
    let pairs: u64 = n.values().map(|[pn, orn]| pn * orn).sum();
    let sum: f64 = (0..es.len())
        .filter_map(|e| {
            let (a, b) = (es.pre[e] as usize, es.post[e] as usize);
            match (cell[a], cell[b]) {
                (Some((g, true)), Some((p, false))) if g == p => Some(es.count[e] as f64 * gain[b]),
                _ => None,
            }
        })
        .sum();
    (sum / pairs.max(1) as f64, pairs)
}

fn build(cfg: &BioConfig, ds: &Dataset, es: &EdgeStore, lay: &Layout) -> Result<Built> {
    let h = ds.neurons.len();
    let (s, o) = (lay.channels.len(), lay.outputs.len());
    let sign: Vec<f64> = ds
        .neurons
        .iter()
        .map(|n| cfg.sign(n.nt.as_deref()))
        .collect();

    // Recurrent: every connectome synapse, scaled by the postsynaptic
    // neuron's input resistance (1 unless configured).
    let mut in_syn = vec![0u64; h];
    for e in 0..es.len() {
        in_syn[es.post[e] as usize] += es.count[e] as u64;
    }
    let (mut gain, mut gain_report) = input_gains(cfg, ds, lay, &in_syn);
    let (scale, scale_report) = match cfg.dynamics.unitary_orn_pn_weight {
        None => (
            cfg.dynamics.scale,
            json!({"weight_per_synapse": cfg.dynamics.scale, "from": "dynamics.scale"}),
        ),
        Some(w) => {
            let (mean, pairs) = mean_orn_pn_connection(ds, es, &gain);
            if !(mean.is_finite() && mean > 0.0) {
                bail!(
                    "dynamics.unitary_orn_pn_weight: the dataset has no ORN -> uniglomerular PN \
                     connection to calibrate on"
                );
            }
            let scale = w / mean;
            eprintln!(
                "[bio] weight per synapse {scale:.4}: {w} per ORN -> PN connection, {mean:.2} \
                 synapses on average over {pairs} pairs"
            );
            (
                scale,
                json!({"weight_per_synapse": scale, "from": "dynamics.unitary_orn_pn_weight",
                       "unitary_weight": w, "mean_synapses_x_gain": mean, "pairs": pairs}),
            )
        }
    };
    let unitary = unitary_class_gains(cfg, ds, es, lay, scale, &mut gain)?;
    if let Some(r) = gain_report.as_object_mut() {
        r.insert("unitary_pn_input".into(), unitary);
    }
    let receptors = Receptors::new(cfg, ds);
    let mut under_rule = vec![Tally::default(); cfg.receptors.len()];
    let mut e_rec: Vec<(u32, u32, f64)> = Vec::with_capacity(es.len());
    let mut ledger = Ledger::new();
    for e in 0..es.len() {
        let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
        ledger.source(
            format!("synapses from {}", ds.neurons[a as usize].super_class),
            c as u64,
        );
        if let Some(k) = receptors.rule(a as usize, b as usize) {
            under_rule[k].edges += 1;
            under_rule[k].synapses += c as u64;
        }
        let effect = receptors.effect(a as usize, b as usize, sign[a as usize]);
        e_rec.push((b, a, c as f64 * scale * effect * gain[b as usize]));
    }
    let account = cfg.io.fragments == FragmentPolicy::Account;
    ledger.source(
        "edge rows naming two neurons of the neuron table",
        es.rows - es.zero_count_rows - if account { es.unknown_endpoint_rows } else { 0 },
    );
    if !account {
        // Synapses on rows that name a body outside the neuron table: never
        // placed, so any makes the import fail with their count.
        ledger.source(
            "synapses on rows naming a body outside the neuron table",
            es.unknown_endpoint_synapses,
        );
        ledger.placed("synapses on rows naming a body outside the neuron table", 0);
    }
    ledger.placed(
        "edge rows naming two neurons of the neuron table",
        es.len() as u64,
    );
    // Distinct connections in the source, counted on a copy.
    let mut pairs: Vec<u64> = (0..es.len())
        .map(|e| ((es.post[e] as u64) << 32) | es.pre[e] as u64)
        .collect();
    pairs.sort_unstable();
    pairs.dedup();
    ledger.source(
        "connections (distinct pre -> post pairs)",
        pairs.len() as u64,
    );
    drop(pairs);
    let w_rec = Csr::from_entries(h, h, e_rec)?;

    // Count what the written matrix holds: each entry's synapses from its
    // weight (count x scale x |effect| x the postsynaptic gain, a whole
    // number of synapses to rounding).
    let mut by_class_pair: BTreeMap<(String, String), Tally> = BTreeMap::new();
    let mut class_ix: HashMap<&str, usize> = HashMap::new();
    let mut classes: Vec<&str> = Vec::new();
    let cls: Vec<usize> = ds
        .neurons
        .iter()
        .map(|n| {
            *class_ix.entry(n.super_class.as_str()).or_insert_with(|| {
                classes.push(n.super_class.as_str());
                classes.len() - 1
            })
        })
        .collect();
    let nc = classes.len();
    let mut pair_tally = vec![Tally::default(); nc * nc];
    for (post, pre, v) in w_rec.iter() {
        let effect = receptors.effect(pre as usize, post as usize, sign[pre as usize]);
        let x = v.abs() / (scale * effect.abs() * gain[post as usize]);
        let c = x.round();
        if (x - c).abs() > 1e-6 * c.max(1.0) || c < 1.0 {
            bail!(
                "w_hh_rec ({post}, {pre}) = {v}: not a whole number of synapses ({x}); \
                 a gain or a cut crept into the weights"
            );
        }
        let t = &mut pair_tally[cls[pre as usize] * nc + cls[post as usize]];
        t.edges += 1;
        t.synapses += c as u64;
    }
    for a in 0..nc {
        let mut syn = 0u64;
        for b in 0..nc {
            let t = pair_tally[a * nc + b];
            if t.edges > 0 {
                by_class_pair.insert((classes[a].to_string(), classes[b].to_string()), t);
            }
            syn += t.synapses;
        }
        ledger.placed(format!("synapses from {}", classes[a]), syn);
    }
    ledger.placed(
        "connections (distinct pre -> post pairs)",
        w_rec.nnz() as u64,
    );

    // Inputs: transduction onto every afferent, and the R1-R6 reconstruction.
    let mut e_in: Vec<(u32, u32, f64)> = Vec::with_capacity(lay.feeds.len() + lay.r16.len());
    let mut ch_afferents = vec![0u64; s];
    for &(i, ch, share) in &lay.feeds {
        e_in.push((i, ch, cfg.dynamics.transduction_weight * share));
        ch_afferents[ch as usize] += 1;
    }
    let mut synthetic_r16 = Tally::default();
    if let Some(vc) = &cfg.vision {
        let sg = cfg.sign(Some(vc.r16_transmitter.as_str()));
        for &(ch, cell, syn) in &lay.r16 {
            e_in.push((cell, ch, syn * scale * sg));
            synthetic_r16.edges += 1;
            synthetic_r16.synapses += syn.round() as u64;
        }
    }
    let w_in = Csr::from_entries(h, s, e_in)?;
    // Outputs: each effector unit reads its MN.
    let e_out: Vec<(u32, u32, f64)> = lay
        .outputs
        .iter()
        .enumerate()
        .map(|(k, &i)| (k as u32, i, cfg.dynamics.nmj_weight))
        .collect();
    let w_out = Csr::from_entries(o, h, e_out)?;
    Ok(Built {
        w_in,
        w_rec,
        w_out,
        ledger,
        zero_rows: es.zero_count_rows,
        by_class_pair,
        synthetic_r16,
        ch_afferents,
        in_syn,
        sign,
        gain_report,
        scale_report,
        receptor_report: cfg
            .receptors
            .iter()
            .zip(&under_rule)
            .map(|(r, t)| {
                json!({"name": r.name, "transmitter": r.transmitter, "effect": r.effect,
                       "connections": t.edges, "synapses": t.synapses, "why": r.why})
            })
            .collect(),
    })
}

/// Whether `t` names a uniglomerular antennal-lobe projection neuron
/// (`DA1_lPN`, `VA1v_adPN`, `VP1d_il2PN`, ...): a glomerulus (`D...`/`V...`)
/// and a lineage tag ending in `PN`.
fn is_uniglomerular_pn(t: &str) -> bool {
    let Some((glom, tag)) = t.split_once('_') else {
        return false;
    };
    glom.starts_with(['D', 'V'])
        && glom.chars().all(|c| c.is_ascii_alphanumeric())
        && tag.len() > 2
        && tag.ends_with("PN")
        && tag[..tag.len() - 2]
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// Scales the gains of every spiking class with `unitary_pn_input` so that
/// its mean uniglomerular PN connection (synapses x `scale` x gain, over the
/// connected pairs) has that weight; returns the report.
fn unitary_class_gains(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    lay: &Layout,
    scale: f64,
    gain: &mut [f64],
) -> Result<Value> {
    let mut report = serde_json::Map::new();
    let pn: Vec<bool> = ds
        .neurons
        .iter()
        .map(|n| n.cell_type.as_deref().is_some_and(is_uniglomerular_pn))
        .collect();
    for c in &cfg.spiking {
        let Some(w) = c.unitary_pn_input else {
            continue;
        };
        let member: Vec<bool> = (0..ds.neurons.len())
            .map(|k| lay.type_override.get(&(k as u32)) == Some(&c.name))
            .collect();
        let (mut sum, mut pairs) = (0.0, 0u64);
        for e in 0..es.len() {
            let (a, b) = (es.pre[e] as usize, es.post[e] as usize);
            if pn[a] && member[b] && es.count[e] > 0 {
                sum += es.count[e] as f64 * scale * gain[b];
                pairs += 1;
            }
        }
        if pairs == 0 || !(sum.is_finite() && sum > 0.0) {
            bail!(
                "spiking class {}: unitary_pn_input is set but no uniglomerular PN connects to it",
                c.name
            );
        }
        let mean = sum / pairs as f64;
        let factor = w / mean;
        let cells = member.iter().filter(|m| **m).count();
        for (g, _) in gain.iter_mut().zip(&member).filter(|(_, m)| **m) {
            *g *= factor;
        }
        eprintln!(
            "[bio] {}: {pairs} PN connections onto {cells} cells, mean {mean:.3} -> {w} (inputs x {factor:.4})",
            c.name
        );
        report.insert(
            c.name.clone(),
            json!({"unitary_weight": w, "pn_connections": pairs, "cells": cells,
                   "mean_before": mean, "input_factor": factor,
                   "rule": "every input of the class's cells times the factor that makes the \
                            mean uniglomerular PN connection the unitary weight"}),
        );
    }
    Ok(Value::Object(report))
}

/// Per-neuron synaptic gain from input resistance (see
/// `BioDynamics::input_resistance_scaling`) and its report.
fn input_gains(cfg: &BioConfig, ds: &Dataset, lay: &Layout, in_syn: &[u64]) -> (Vec<f64>, Value) {
    let h = ds.neurons.len();
    if !cfg.dynamics.input_resistance_scaling {
        return (vec![1.0; h], json!({"enabled": false}));
    }
    // Graded classes keep their own membrane's gain (1) unless they opt in.
    let graded: HashSet<&str> = cfg
        .graded_classes()
        .filter(|g| !g.input_resistance)
        .map(|g| g.name.as_str())
        .collect();
    let is_graded = |k: usize| {
        lay.type_override
            .get(&(k as u32))
            .is_some_and(|t| graded.contains(t.as_str()))
    };
    let graded_scaled: HashSet<&str> = cfg
        .graded_classes()
        .filter(|g| g.input_resistance)
        .map(|g| g.name.as_str())
        .collect();
    let is_graded_scaled = |k: usize| {
        lay.type_override
            .get(&(k as u32))
            .is_some_and(|t| graded_scaled.contains(t.as_str()))
    };
    let is_sensory = |k: usize| ds.neurons[k].super_class.starts_with("sensory");
    let mut ref_n: Vec<u64> = (0..h)
        .filter(|&k| {
            ds.neurons[k]
                .cell_type
                .as_deref()
                .is_some_and(is_uniglomerular_pn)
        })
        .map(|k| in_syn[k])
        .collect();
    ref_n.sort_unstable();
    let n_ref = ref_n.get(ref_n.len() / 2).copied().unwrap_or(0).max(1) as f64;
    let floor = cfg.dynamics.input_resistance_min_synapses.max(1);
    let unknown = &cfg.dynamics.input_resistance_unknown_size_super_classes;
    let is_unknown = |k: usize| unknown.contains(&ds.neurons[k].super_class);
    let mut gain: Vec<f64> = (0..h)
        .map(|k| {
            if is_sensory(k) || is_graded(k) {
                1.0
            } else {
                n_ref / in_syn[k].max(floor) as f64
            }
        })
        .collect();
    // The typical gain is that of the sized spiking neurons.
    let mut sized: Vec<f64> = (0..h)
        .filter(|&k| !(is_sensory(k) || is_graded(k) || is_graded_scaled(k) || is_unknown(k)))
        .map(|k| gain[k])
        .collect();
    sized.sort_by(f64::total_cmp);
    let typical = sized.get(sized.len() / 2).copied().unwrap_or(1.0);
    let mut unknown_cells = 0usize;
    for k in 0..h {
        if is_unknown(k) && !(is_sensory(k) || is_graded(k) || is_graded_scaled(k)) {
            gain[k] = gain[k].min(typical);
            unknown_cells += 1;
        }
    }
    let mut by_class: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
    for (k, n) in ds.neurons.iter().enumerate() {
        by_class
            .entry(n.super_class.as_str())
            .or_default()
            .push(gain[k]);
    }
    let pct = |v: &mut Vec<f64>| {
        v.sort_by(f64::total_cmp);
        let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
        json!({"cells": v.len(), "p5": q(0.05), "median": q(0.5), "p95": q(0.95), "max": q(1.0)})
    };
    let classes: serde_json::Map<String, Value> = by_class
        .iter_mut()
        .map(|(c, v)| (c.to_string(), pct(v)))
        .collect();
    let mut scaled: Vec<f64> = (0..h)
        .filter(|&k| !(is_sensory(k) || is_graded(k)))
        .map(|k| gain[k])
        .collect();
    let report = json!({
        "enabled": true,
        "rule": "gain = n_ref / max(input synapses, floor) on every synapse onto a spiking \
                 central neuron and onto the graded classes that opt in; sensory afferents \
                 and the other graded classes keep 1",
        "graded_classes_scaled": graded_scaled.iter().collect::<std::collections::BTreeSet<_>>(),
        "reference": "median input synapse count of the uniglomerular antennal-lobe PNs",
        "reference_cells": ref_n.len(),
        "n_ref": n_ref,
        "floor_input_synapses": floor,
        "unknown_size": {"super_classes": unknown, "cells": unknown_cells,
                         "gain": typical,
                         "rule": "the smaller of the body's own gain and the median gain of \
                                  the sized spiking neurons"},
        "scaled_cells": pct(&mut scaled),
        "by_super_class": classes,
    });
    (gain, report)
}

// ------------------------------------------------------------- positions

/// Quantiles of the measured soma positions that bound the bulk of the
/// nervous system on each axis.
const POSITION_BULK_QUANTILES: (f64, f64) = (0.001, 0.999);
/// A measured position further outside the bulk than this fraction of the
/// bulk's width, on any axis, is rejected as a registration error.
const POSITION_OUTLIER_MARGIN: f64 = 0.25;

/// Every neuron's position in network units, and how it was placed.
struct Placement {
    pos: Vec<[f64; 3]>,
    report: Value,
}

/// Sorted-sample quantile by linear interpolation.
fn quantile(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let x = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let (i, f) = (x.floor() as usize, x - x.floor());
    let j = (i + 1).min(sorted.len() - 1);
    sorted[i] + (sorted[j] - sorted[i]) * f
}

/// Positions of `cells`, isotropically scaled so the largest extent maps to
/// [-0.95, 0.95].
///
/// A measured position far outside the bulk of the nervous system (more than
/// `POSITION_OUTLIER_MARGIN` of the bulk's width beyond its 0.1 % / 99.9 %
/// quantiles on any axis) is not where that neuron's synapses are, and a
/// single one would set the scale for every other neuron. Such a neuron is
/// placed where its synapses are, at the synapse-weighted centroid of its
/// partners that have accepted positions, and listed in the report with its
/// measured position. A neuron without a measured position (a soma outside
/// the reconstructed volume) is placed the same way. A second pass places
/// neurons whose partners were all unplaced from the first pass's
/// placements; a neuron with no placed partner at all sits at the centroid
/// of its super class, with a deterministic jitter of +-5 um. The report
/// gives the physical scale (um per network unit) and the placement of
/// every unmeasured neuron by super class.
fn place_neurons(ds: &Dataset, es: &EdgeStore, cells: &[u32]) -> Placement {
    let measured: Vec<Option<[f64; 3]>> = cells
        .iter()
        .map(|&i| ds.neurons[i as usize].position_nm)
        .collect();
    let mut bulk = [(0.0f64, 0.0f64); 3];
    let mut q_nm = Vec::new();
    for (k, b) in bulk.iter_mut().enumerate() {
        let mut v: Vec<f64> = measured.iter().flatten().map(|p| p[k]).collect();
        v.sort_by(f64::total_cmp);
        let (lo, hi) = (
            quantile(&v, POSITION_BULK_QUANTILES.0),
            quantile(&v, POSITION_BULK_QUANTILES.1),
        );
        *b = (lo, hi);
        q_nm.push(json!({
            "min": v.first(), "q0.1%": lo, "median": quantile(&v, 0.5), "q99.9%": hi,
            "max": v.last()
        }));
    }
    let accept = |p: &[f64; 3]| {
        (0..3).all(|k| {
            let (lo, hi) = bulk[k];
            let m = POSITION_OUTLIER_MARGIN * (hi - lo);
            p[k] >= lo - m && p[k] <= hi + m
        })
    };
    let mut placed: Vec<Option<[f64; 3]>> =
        measured.iter().map(|p| p.filter(|p| accept(p))).collect();
    let outliers: Vec<usize> = (0..cells.len())
        .filter(|&c| measured[c].is_some() && placed[c].is_none())
        .collect();

    // Missing positions: centroid of cells of the same super class.
    let mut by_class: HashMap<&str, ([f64; 3], u64)> = HashMap::new();
    for (c, &i) in cells.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        if let Some(p) = placed[c] {
            let e = by_class
                .entry(n.super_class.as_str())
                .or_insert(([0.0; 3], 0));
            for (acc, x) in e.0.iter_mut().zip(p) {
                *acc += x;
            }
            e.1 += 1;
        }
    }
    // Sum in class order: float addition in HashMap order is not
    // reproducible bit for bit.
    let mut classes: Vec<(&&str, &([f64; 3], u64))> = by_class.iter().collect();
    classes.sort_by_key(|(k, _)| **k);
    let mut global = ([0.0; 3], 0u64);
    for (_, (s, c)) in classes {
        for (acc, x) in global.0.iter_mut().zip(s) {
            *acc += x;
        }
        global.1 += c;
    }
    let mean = |s: [f64; 3], c: u64| -> [f64; 3] {
        let c = c.max(1) as f64;
        [s[0] / c, s[1] / c, s[2] / c]
    };
    let g = mean(global.0, global.1);
    let class_centroid = |n: &Neuron| {
        by_class
            .get(n.super_class.as_str())
            .map(|(s, c)| mean(*s, *c))
            .unwrap_or(g)
    };

    // Rejected and missing positions: synapse-weighted centroid of the
    // partners with placed positions, in edge order (deterministic); two
    // passes, the second also using the first pass's placements.
    let position_of: HashMap<u32, usize> = cells.iter().enumerate().map(|(c, &i)| (i, c)).collect();
    let mut how: Vec<&'static str> = vec!["measured"; cells.len()];
    for &c in &outliers {
        how[c] = "rejected";
    }
    for (c, p) in measured.iter().enumerate() {
        if p.is_none() {
            how[c] = "missing";
        }
    }
    let mut partner_pairs = vec![0u64; cells.len()];
    let mut partner_syn = vec![0.0f64; cells.len()];
    for pass in ["partner centroid", "partner centroid (second pass)"] {
        let todo: Vec<usize> = (0..cells.len()).filter(|&c| placed[c].is_none()).collect();
        if todo.is_empty() {
            break;
        }
        let mut slot: HashMap<u32, usize> = HashMap::with_capacity(todo.len());
        for (t, &c) in todo.iter().enumerate() {
            slot.insert(cells[c], t);
        }
        let mut acc: Vec<([f64; 3], f64, u64)> = vec![([0.0; 3], 0.0, 0); todo.len()];
        for k in 0..es.len() {
            for (me, other) in [(es.pre[k], es.post[k]), (es.post[k], es.pre[k])] {
                let Some(&t) = slot.get(&me) else {
                    continue;
                };
                let Some(p) = position_of.get(&other).and_then(|&o| placed[o]) else {
                    continue;
                };
                let w = f64::from(es.count[k]);
                let e = &mut acc[t];
                for (a, x) in e.0.iter_mut().zip(p) {
                    *a += w * x;
                }
                e.1 += w;
                e.2 += 1;
            }
        }
        for (t, &c) in todo.iter().enumerate() {
            let (sum, w, pairs) = acc[t];
            if w > 0.0 {
                placed[c] = Some([sum[0] / w, sum[1] / w, sum[2] / w]);
                partner_pairs[c] = pairs;
                partner_syn[c] = w;
                how[c] = pass;
            }
        }
    }
    let mut outlier_rows = Vec::with_capacity(outliers.len());
    for &c in &outliers {
        let n = &ds.neurons[cells[c] as usize];
        let placed_at = if placed[c].is_some() {
            how[c]
        } else {
            placed[c] = Some(class_centroid(n));
            "class centroid"
        };
        outlier_rows.push(json!({
            "id": n.id.to_string(), "type": n.cell_type, "super_class": n.super_class,
            "measured_nm": measured[c], "root_nm": n.root_nm,
            "placed_nm": placed[c], "placed_at": placed_at,
            "partner_connections": partner_pairs[c], "partner_synapses": partner_syn[c],
        }));
    }
    let mut unmeasured: BTreeMap<&str, BTreeMap<&str, u64>> = BTreeMap::new();
    for (c, &i) in cells.iter().enumerate() {
        if measured[c].is_none() {
            let how = if placed[c].is_some() {
                how[c]
            } else {
                "class centroid (+-5 um jitter)"
            };
            *unmeasured
                .entry(ds.neurons[i as usize].super_class.as_str())
                .or_default()
                .entry(how)
                .or_default() += 1;
        }
    }

    let raw: Vec<[f64; 3]> = cells
        .iter()
        .enumerate()
        .map(|(c, &i)| {
            let n = &ds.neurons[i as usize];
            placed[c].unwrap_or_else(|| {
                let base = class_centroid(n);
                // Deterministic jitter of +-5 um from the id.
                let h = n.id.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                let j = |s: u32| (((h >> s) & 0xffff) as f64 / 65535.0 - 0.5) * 10_000.0;
                [base[0] + j(0), base[1] + j(16), base[2] + j(32)]
            })
        })
        .collect();
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for p in &raw {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let span = (0..3).map(|k| hi[k] - lo[k]).fold(1.0f64, f64::max);
    let mid = [
        (lo[0] + hi[0]) / 2.0,
        (lo[1] + hi[1]) / 2.0,
        (lo[2] + hi[2]) / 2.0,
    ];
    // Isotropic: the largest extent maps to [-0.95, 0.95].
    let pos = raw
        .iter()
        .map(|p| {
            [
                (p[0] - mid[0]) / span * 1.9,
                (p[1] - mid[1]) / span * 1.9,
                (p[2] - mid[2]) / span * 1.9,
            ]
        })
        .collect();
    let report = json!({
        "rule": format!(
            "measured soma positions more than {} of the bulk width beyond the \
             {} / {} quantiles on any axis are rejected; rejected and missing \
             positions are placed at the synapse-weighted centroid of their placed \
             partners (two passes), else at their super class centroid (+-5 um \
             jitter); the largest extent maps to [-0.95, 0.95]",
            POSITION_OUTLIER_MARGIN, POSITION_BULK_QUANTILES.0, POSITION_BULK_QUANTILES.1
        ),
        "cells": cells.len(),
        "measured": measured.iter().flatten().count(),
        "missing": measured.iter().filter(|p| p.is_none()).count(),
        "rejected": outlier_rows.len(),
        "rejected_cells": outlier_rows,
        "unmeasured_by_super_class": unmeasured,
        "measured_quantiles_nm": {"x": q_nm[0], "y": q_nm[1], "z": q_nm[2]},
        "extent_nm": {"lo": lo, "hi": hi},
        "span_um": span / 1000.0,
        "um_per_unit": span / 1.9 / 1000.0,
    });
    Placement { pos, report }
}

fn region_of(n: &Neuron) -> &'static str {
    match n.super_class.as_str() {
        "optic_lobe_intrinsic" | "visual_projection" | "visual_centrifugal" => "optic_lobe",
        "central_brain_intrinsic" | "endocrine" => "central_brain",
        "descending" => "descending",
        "ascending" => "ascending",
        "ventral_nerve_cord_intrinsic" => "ventral_nerve_cord",
        "motor" => "motor",
        s if s.starts_with("sensory") => "sensory",
        _ => "other",
    }
}

/// Topology type of a network neuron (every dataset neuron is one).
fn type_of(n: &Neuron) -> String {
    // Aminergic cells carry their transmitter in the type name so the
    // runner's neuromodulation (`classify_modulatory_cell`) releases it.
    if let Some(nt @ ("dopamine" | "serotonin" | "octopamine" | "tyramine")) = n.nt.as_deref() {
        return format!("Neuromodulatory:{nt}");
    }
    match n.super_class.as_str() {
        s if s.starts_with("sensory") => "Sensory".into(),
        "motor" => "Motor".into(),
        "descending" => "Descending".into(),
        "ascending" => "Ascending".into(),
        "ventral_nerve_cord_intrinsic" => "VNCInterneuron".into(),
        _ => "BrainInterneuron".into(),
    }
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            ':' | '/' | ',' | ' ' | '"' | '\\' => '-',
            c => c,
        })
        .collect()
}

fn output_label(n: &Neuron, m: &MnMap) -> String {
    let ty = n
        .cell_type
        .as_deref()
        .or(n.manc_type.as_deref())
        .unwrap_or("MN");
    // Flight and proboscis MNs carry their class token; leg MNs resolve by id.
    let token = if m.class.is_empty() {
        clean(ty)
    } else {
        format!("{}:{}", clean(ty), m.class)
    };
    // The side is the muscle's (exit nerve), not the soma's; U = unresolved.
    let side = match m.side.as_str() {
        "left" => "L",
        "right" => "R",
        _ => "U",
    };
    format!("MN:{token}:{side}:{}", n.id)
}

// ------------------------------------------------------------------- write

pub struct BioOutput {
    pub report: Value,
    pub labels: Value,
    pub tables: Vec<(String, String)>,
}

const FRAGMENT_NOTE: &str = "accounted, not simulated: the other end is a segmentation \
     fragment outside the neuron table (not a cell); the synapses are counted here and kept \
     in the sidecar, and the runner does not load them";

/// Write the neuron <-> fragment synapses as two zstd Arrow IPC tables in
/// CSR order (rows = neuron index, then fragment body), add their ledger
/// rows (counted from what was written) and return the report section.
fn write_fragments(
    out: &Path,
    ds: &Dataset,
    es: &mut EdgeStore,
    ledger: &mut Ledger,
) -> Result<Value> {
    use arrow_array::{ArrayRef, RecordBatch, UInt32Array, UInt64Array};
    use arrow_ipc::CompressionType;
    use arrow_ipc::writer::{FileWriter, IpcWriteOptions};
    use arrow_schema::{DataType, Field, Schema};
    use std::sync::Arc;

    let h = ds.neurons.len();
    let stem = out
        .file_name()
        .and_then(|n| n.to_str())
        .context("network file name")?
        .trim_end_matches(".json")
        .to_string();
    let schema = Arc::new(Schema::new(vec![
        Field::new("neuron", DataType::UInt32, false),
        Field::new("neuron_body", DataType::UInt64, false),
        Field::new("fragment_body", DataType::UInt64, false),
        Field::new("synapses", DataType::UInt32, false),
    ]));
    let mut per = [vec![0u64; h], vec![0u64; h]];
    let mut files = Vec::new();
    for (dir, rows, cat) in [
        (
            "out",
            &mut es.frag_out,
            "unattributed_fragment_synapses: neuron -> fragment",
        ),
        (
            "in",
            &mut es.frag_in,
            "unattributed_fragment_synapses: fragment -> neuron",
        ),
    ] {
        ledger.source(cat, rows.iter().map(|r| r.2 as u64).sum::<u64>());
        rows.sort_unstable();
        let path = out.with_file_name(format!("{stem}.fragment-synapses-{dir}.feather"));
        let f = File::create(&path).with_context(|| format!("create {}", path.display()))?;
        let opts = IpcWriteOptions::default().try_with_compression(Some(CompressionType::ZSTD))?;
        let mut w = FileWriter::try_new_with_options(BufWriter::new(f), &schema, opts)?;
        let (mut written_rows, mut written_syn) = (0u64, 0u64);
        let k = if dir == "out" { 0 } else { 1 };
        for chunk in rows.chunks(1 << 20) {
            let neuron: Vec<u32> = chunk.iter().map(|r| r.0).collect();
            let body: Vec<u64> = chunk.iter().map(|r| ds.neurons[r.0 as usize].id).collect();
            let frag: Vec<u64> = chunk.iter().map(|r| r.1).collect();
            let syn: Vec<u32> = chunk.iter().map(|r| r.2).collect();
            for r in chunk {
                per[k][r.0 as usize] += r.2 as u64;
            }
            written_rows += chunk.len() as u64;
            written_syn += syn.iter().map(|&c| c as u64).sum::<u64>();
            let cols: Vec<ArrayRef> = vec![
                Arc::new(UInt32Array::from(neuron)),
                Arc::new(UInt64Array::from(body)),
                Arc::new(UInt64Array::from(frag)),
                Arc::new(UInt32Array::from(syn)),
            ];
            w.write(&RecordBatch::try_new(schema.clone(), cols)?)?;
        }
        w.finish()?;
        drop(w);
        ledger.placed(cat, written_syn);
        ledger.note(cat, FRAGMENT_NOTE);
        files.push(json!({"direction": format!("neuron {dir}"), "path": path.display().to_string(),
            "bytes": std::fs::metadata(&path)?.len(), "sha256": crate::feather::sha256_file(&path)?,
            "rows": written_rows, "synapses": written_syn,
            "order": "CSR: sorted by neuron (hidden index), then fragment body; indptr = cumulative rows per neuron"}));
        rows.clear();
        rows.shrink_to_fit();
    }
    let ff = "unattributed_fragment_synapses: fragment -> fragment";
    ledger.source(ff, es.frag_frag_synapses);
    ledger.placed(ff, es.frag_frag_synapses);
    ledger.note(
        ff,
        "accounted, not simulated: neither end is a cell; counted here, the rows stay in the \
         source file (sha256 in source_files)",
    );
    let total: u64 = per[0].iter().chain(per[1].iter()).sum();
    let touched = (0..h).filter(|&i| per[0][i] + per[1][i] > 0).count();
    Ok(json!({
        "policy": "account",
        "status": "accounted, not simulated",
        "bodies_outside_the_neuron_table": es.unknown_bodies,
        "rows": es.unknown_endpoint_rows,
        "synapses": es.unknown_endpoint_synapses,
        "neuron_fragment_synapses": total,
        "fragment_fragment": {"rows": es.frag_frag_rows, "synapses": es.frag_frag_synapses},
        "neurons_with_fragment_synapses": touched,
        "sidecar": files,
        "per_neuron": {"definition": "synapses per neuron (hidden index order) to (out) and from (in) fragment bodies",
                       "out": per[0], "in": per[1]},
    }))
}

fn hidden_label(n: &Neuron) -> String {
    format!(
        "{}:{}:{}:{}",
        clean(region_of(n)),
        clean(n.cell_type.as_deref().unwrap_or("untyped")),
        n.side_letter(),
        n.id
    )
}

/// Run the import and stream the snapshot to `out`.
pub fn run(cfg: &BioConfig, src: &Sources, out: &Path, fmt: MatrixFormat) -> Result<BioOutput> {
    let t0 = std::time::Instant::now();
    let mut ds = match src.kind {
        Kind::Banc => dataset::load_banc(src.meta)?,
        Kind::MaleCns => {
            dataset::load_malecns(src.meta, src.nts.context("the male CNS needs --nts")?)?
        }
    };
    let monoamines = ds.apply_monoamine_min_score(cfg.transmitters.monoamine_min_score);
    let mut es = match src.kind {
        Kind::Banc => dataset::load_banc_edges(&mut ds, src.edges)?,
        Kind::MaleCns => dataset::load_malecns_edges(&mut ds, src.edges)?,
    };
    let bref = match src.xref_banc {
        Some(p) => banc_xref(p)?,
        None => BancRef::default(),
    };
    eprintln!(
        "[bio] loaded {} neurons, {} edge rows in {:.1}s",
        ds.neurons.len(),
        es.rows,
        t0.elapsed().as_secs_f64()
    );
    let groups = channels::load(src.channels)?;
    let bindings = match src.afferent_bindings {
        Some(p) => read_afferent_bindings(p, &ds, &groups)?,
        None => HashMap::new(),
    };
    let fields = match src.field_assignments {
        Some(p) => read_afferent_bindings(p, &ds, &groups)?,
        None => HashMap::new(),
    };
    let mut lay = layout(cfg, &ds, &es, &bref, groups, &bindings, &fields)?;
    if !lay.bound_by_table.is_empty() {
        eprintln!(
            "[bio] afferent bindings: {} cells added to contract pools",
            lay.bound_by_table.values().sum::<u64>()
        );
    }
    if !lay.field_assigned.is_empty() {
        eprintln!(
            "[bio] field assignments: {} afferents in {} fields; {} channels left without an afferent",
            lay.field_assigned.values().sum::<u64>(),
            lay.field_assigned.len(),
            lay.unfed_after_field_assignment.len()
        );
    }
    if cfg.io.afferent_inputs {
        lay = split_afferent_inputs(lay, &ds);
        if let Some([split, nodes]) = lay.afferent_split {
            eprintln!(
                "[bio] afferent inputs: {split} spiking channels split into {nodes} per-afferent nodes"
            );
        }
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for c in &lay.channels {
        if !seen.insert(c.label.as_str()) {
            bail!("sensory label {} appears twice", c.label);
        }
    }
    let mut b = build(cfg, &ds, &es, &lay)?;
    let (s, h, o) = (lay.channels.len(), ds.neurons.len(), lay.outputs.len());
    eprintln!(
        "[bio] network: {s} sensory channels, {h} neurons (all), {o} effector units; \
         w_hh_rec {} entries, w_in {}, w_out {}",
        b.w_rec.nnz(),
        b.w_in.nnz(),
        b.w_out.nnz()
    );

    // Fragment synapses (rows naming a body outside the neuron table):
    // accounted and written losslessly beside the network, not simulated.
    let fragments = if cfg.io.fragments == FragmentPolicy::Account {
        Some(write_fragments(out, &ds, &mut es, &mut b.ledger)?)
    } else {
        None
    };

    // Neurons: the hidden list as written (every dataset neuron, in order).
    let all: Vec<u32> = (0..h as u32).collect();
    let hidden_labels: Vec<String> = all
        .iter()
        .map(|&i| hidden_label(&ds.neurons[i as usize]))
        .collect();
    for n in &ds.neurons {
        b.ledger.source(format!("neurons: {}", n.super_class), 1);
    }
    for &i in &all {
        b.ledger.placed(
            format!("neurons: {}", ds.neurons[i as usize].super_class),
            1,
        );
    }
    let mut ids: HashSet<u64> = HashSet::with_capacity(h);
    for l in &hidden_labels {
        let id: u64 = l.rsplit(':').next().unwrap_or("").parse()?;
        ids.insert(id);
    }
    if ids.len() != h || ds.neurons.iter().any(|n| !ids.contains(&n.id)) {
        bail!("hidden labels do not name every dataset neuron exactly once");
    }
    let retention = b.ledger.check().with_context(|| {
        if es.unknown_endpoint_rows > 0 {
            format!(
                "{} edge rows ({} synapses) name {} bodies that are not in the neuron table \
                 ({}); if they are segmentation fragments, set io.fragments = \"account\" \
                 (accounted and kept in a sidecar, not simulated)",
                es.unknown_endpoint_rows,
                es.unknown_endpoint_synapses,
                es.unknown_bodies,
                src.meta.display()
            )
        } else {
            "retention".to_string()
        }
    })?;
    eprintln!(
        "[bio] retention 100.000 % in {} categories",
        retention.as_object().map_or(0, |m| m.len())
    );

    // Positions: every neuron; a channel sits at the centroid of its
    // afferents' positions (the sensory centroid when it has none); an
    // effector unit at its MN.
    let placement = place_neurons(&ds, &es, &all);
    let pos = placement.pos;
    eprintln!(
        "[bio] positions: {} measured, {} missing, {} rejected as outliers; {:.1} um per unit",
        placement.report["measured"],
        placement.report["missing"],
        placement.report["rejected"],
        placement.report["um_per_unit"].as_f64().unwrap_or(0.0)
    );
    let mut ch_pos: Vec<([f64; 3], f64)> = vec![([0.0; 3], 0.0); s];
    for &(i, ch, _) in &lay.feeds {
        let e = &mut ch_pos[ch as usize];
        for (acc, x) in e.0.iter_mut().zip(pos[i as usize]) {
            *acc += x;
        }
        e.1 += 1.0;
    }
    let mut sens_c = [0.0; 3];
    let mut n_sens = 0.0;
    for (i, n) in ds.neurons.iter().enumerate() {
        if n.super_class.starts_with("sensory") {
            for k in 0..3 {
                sens_c[k] += pos[i][k];
            }
            n_sens += 1.0;
        }
    }
    for x in &mut sens_c {
        *x /= f64::max(n_sens, 1.0);
    }

    // Brain regions: per-region ellipsoids (2 sd).
    let mut reg: BTreeMap<&'static str, Vec<[f64; 3]>> = BTreeMap::new();
    for (k, n) in ds.neurons.iter().enumerate() {
        reg.entry(region_of(n)).or_default().push(pos[k]);
    }
    let regions: Vec<Value> = reg
        .iter()
        .filter(|(_, v)| v.len() >= 3)
        .map(|(name, v)| {
            let nn = v.len() as f64;
            let c: Vec<f64> = (0..3)
                .map(|k| v.iter().map(|p| p[k]).sum::<f64>() / nn)
                .collect();
            let r: Vec<f64> = (0..3)
                .map(|k| {
                    let var = v.iter().map(|p| (p[k] - c[k]).powi(2)).sum::<f64>() / nn;
                    (2.0 * var.sqrt()).max(0.02)
                })
                .collect();
            let td = match *name {
                "sensory" => json!([["Sensory", 1.0]]),
                "motor" => json!([["Motor", 1.0]]),
                "descending" => json!([["Descending", 1.0]]),
                "ascending" => json!([["Ascending", 1.0]]),
                "ventral_nerve_cord" => json!([["VNCInterneuron", 1.0]]),
                _ => json!([["BrainInterneuron", 1.0]]),
            };
            json!({"name": name, "shape": {"shape": "ellipsoid", "center": c, "radii": r},
                   "center": c, "radii": r, "type_distribution": td})
        })
        .collect();

    let base_bio = json!({"izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0});
    let mut neuron_types = vec![];
    for t in [
        "Sensory",
        "Motor",
        "Effector",
        "Descending",
        "Ascending",
        "VNCInterneuron",
        "BrainInterneuron",
        "Neuromodulatory:dopamine",
        "Neuromodulatory:serotonin",
        "Neuromodulatory:octopamine",
        "Neuromodulatory:tyramine",
    ] {
        neuron_types.push(json!({"name": t, "bio_params": base_bio}));
    }
    // Non-spiking classes (vision.graded, graded): graded membrane, release
    // from the tonic resting potential.
    for g in cfg.graded_classes() {
        neuron_types.push(json!({"name": g.name, "bio_params": {
            "izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0,
            "graded_enabled": true, "graded_tau_ms": g.tau_ms,
            "graded_release_max_hz": g.release_max_hz,
            "graded_release_v_half_mv": -50.0, "graded_release_slope_mv": 5.0,
            "tonic_current": g.tonic_current}}));
    }
    for c in &cfg.spiking {
        neuron_types
            .push(json!({"name": c.name, "bio_params": c.bio_params(&cfg.dynamics.izh_preset)}));
    }
    // Channel nodes: the stimulus-to-afferent coupling (see
    // `BioDynamics::transduction_depression`).
    let channel_type = if cfg.dynamics.transduction_depression {
        "Sensory"
    } else {
        neuron_types.push(json!({"name": "Sensory:transduction", "bio_params": {
            "izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0,
            "stp_u": 1.0, "stp_tau_rec_ms": 0.001, "stp_tau_facil_ms": 0.001}}));
        "Sensory:transduction"
    };
    let newborn = "Growth:newborn";
    neuron_types.push(json!({"name": newborn, "bio_params": {
        "izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0,
        "graded_enabled": true, "graded_tau_ms": 30.0, "graded_release_max_hz": 20.0,
        "graded_release_v_half_mv": -50.0, "graded_release_slope_mv": 5.0}}));

    let total = (s + h + o) as f64;
    let max_total = (total * (1.0 + cfg.growth.headroom_fraction)).ceil() as u64;
    let mut net = json!({
        "num_sensory_neurons": s,
        "num_hidden_layers": 1,
        "num_hidden_per_layer_initial": h,
        "num_output_neurons": o,
        "io_channels_are_biological": true,
        "max_total_neurons": max_total,
        "sensory_target_layer": 0,
        "output_source_layer": 0,
        "max_layers": 1,
        // CSR matrices stay sparse in the runner (sparse recurrent storage).
        "weight_storage": "auto",
        "clumping_design": "FruitFly",
        "brain_regions": regions,
        "neuron_types": neuron_types,
        "growth_enabled": cfg.growth.enabled,
        "morpho_growth_enabled": cfg.growth.enabled && cfg.dynamics.use_morphology,
        "use_morphology": cfg.dynamics.use_morphology,
        "use_aarnn_delays": cfg.dynamics.use_morphology,
        "new_edge_prob": cfg.growth.new_edge_prob,
        "growth_new_synapse_scale": cfg.growth.newborn_scale,
        "migrate_in_prob": 0.0,
        "migrate_out_prob": 0.0,
        "p_in": 0.25,
        "p_out": 0.25,
        "growth_io_floor_enabled": false,
        "growth_newborn_type": newborn,
        "initial_synaptic_weight": 0.15 * cfg.growth.newborn_scale,
        "aarnn_plasticity_enabled": cfg.dynamics.plasticity_enabled,
        "morpho_synapse_migration_enabled": false,
        "aarnn_import_topology_rewire_enabled": false,
        "aarnn_import_topology_rewire_keep_fraction": 1.0,
        "aarnn_import_topology_rewire_region_bias": 0.0,
        "aarnn_gap_junction_strength": 0.0,
        // Each synapse's sign comes from its presynaptic cell's transmitter
        // (D38), or from the receptor where one is measured ([[receptors]]).
        // The runner's Dale pass would instead read polarity from the type
        // name and clamp every weight to the STDP bound; row scaling would
        // pull each cell's summed input towards 1.0. Both rewrite the
        // connectome after import, so both are off (D51).
        "aarnn_dale_strictness": 0.0,
        "aarnn_synaptic_scaling_strength": 0.0,
        // Developmental pruning counts boutons in the morphology only; these
        // networks hold their synapses in the weight matrices (D40), so it
        // would delete connectome cells one at a time (D55). Off.
        "development_pruning_interval_ms": 1.0e12,
        // Per-afferent nodes carry the afferents' own spikes: taken as they
        // come (threshold), without the profile encoder's random floor.
        "spike_io": {"profile": "drosophila",
                     "input_strategy": if cfg.io.afferent_inputs { "threshold" } else { "profile_default" },
                     "output_strategy": "profile_default"},
    });
    if let (Some(netm), Some(off)) = (net.as_object_mut(), no_artificial_drives().as_object()) {
        netm.extend(off.clone());
    }
    if let (Some(net), Some(m)) = (
        net.as_object_mut(),
        cfg.dynamics.synaptic_integration.as_ref(),
    ) {
        net.insert("aarnn_synaptic_integration".into(), json!(m));
    }
    if let (Some(net), Some(p)) = (net.as_object_mut(), cfg.plasticity.as_ref()) {
        net.extend(p.network_keys());
    }

    let input_labels: Vec<String> = lay.channels.iter().map(|c| c.label.clone()).collect();
    let output_labels: Vec<String> = lay
        .outputs
        .iter()
        .zip(&lay.output_map)
        .map(|(&i, m)| output_label(&ds.neurons[i as usize], m))
        .collect();
    let dataset = format!("{} {}", cfg.dataset.name, cfg.dataset.version);
    let labels = json!({
        "schema": LABEL_SCHEMA,
        // Marks an imported connectome: the runtime never rewires it at import.
        "provenance": {"kind": "connectome", "importer": "aarnn-connectome-import bio",
                       "dataset": dataset},
        "species": "drosophila_melanogaster",
        "dataset": dataset,
        "specimen": cfg.dataset.specimen,
        "licence": cfg.dataset.licence,
        "citation": cfg.dataset.citation,
        "source_files": ds.sources,
        "motor_contract": "drosophila_mn_muscles_v1",
        "sensory_contract": "drosophila_senses_v1",
        "complete": true,
        "sensory_nodes": input_labels,
        "output_nodes": output_labels,
        "hidden_nodes": hidden_labels,
        "hidden_layer_sizes": [h],
        "reconstructed": {"r1_r6": lay.r16.is_empty().then_some(Value::Null).unwrap_or_else(||
            json!("eye r16 channels drive each column's L1/L2/L3 with the traced-terminal template x terminals (reconstruction, D43): synapses, no neurons"))},
        "bio_profile": {"species": "drosophila", "dataset": cfg.dataset.name,
                        "growth3d": cfg.growth.enabled, "morphology": cfg.dynamics.use_morphology},
        "generator": format!("aarnn-connectome-import bio ({})", cfg.name),
    });

    // Stream the snapshot.
    let f = File::create(out).with_context(|| format!("create {}", out.display()))?;
    let mut w = BufWriter::with_capacity(8 << 20, f);
    write!(
        w,
        "{{\"net\":{},\"topo\":{{\"layers\":[[",
        serde_json::to_string(&net)?
    )?;
    for (k, n) in ds.neurons.iter().enumerate() {
        let ty = lay
            .type_override
            .get(&(k as u32))
            .cloned()
            .unwrap_or_else(|| type_of(n));
        if k > 0 {
            w.write_all(b",")?;
        }
        serde_json::to_writer(
            &mut w,
            &json!({"x": pos[k][0], "y": pos[k][1], "z": pos[k][2], "layer": 0,
                    "region_name": region_of(n), "type_name": ty}),
        )?;
    }
    w.write_all(b"]],\"sensory_nodes\":")?;
    let topo_sensory: Vec<Value> = ch_pos
        .iter()
        .map(|(p, c)| {
            let p = if *c > 0.0 {
                [p[0] / c, p[1] / c, p[2] / c]
            } else {
                sens_c
            };
            json!({"x": p[0], "y": p[1], "z": p[2], "layer": 0,
                   "region_name": "sensory", "type_name": channel_type})
        })
        .collect();
    serde_json::to_writer(&mut w, &topo_sensory)?;
    w.write_all(b",\"output_nodes\":")?;
    let topo_out: Vec<Value> = lay
        .outputs
        .iter()
        .map(|&i| {
            let p = pos[i as usize];
            json!({"x": p[0], "y": p[1], "z": p[2], "layer": 0,
                   "region_name": "motor", "type_name": "Effector"})
        })
        .collect();
    serde_json::to_writer(&mut w, &topo_out)?;
    w.write_all(b"},\"w_in\":")?;
    b.w_in.write_json(&mut w, fmt)?;
    w.write_all(b",\"w_hh_fwd\":[],\"w_hh_bwd\":[],\"w_hh_rec\":[")?;
    b.w_rec.write_json(&mut w, fmt)?;
    w.write_all(b"],\"w_out\":")?;
    b.w_out.write_json(&mut w, fmt)?;
    write!(
        w,
        ",\"w_gap\":[],\"p_in\":null,\"p_fwd\":null,\"p_bwd\":null,\"p_rec\":null,\"p_out\":null,\
         \"layer_range\":null,\"rng_seed\":7,\"connectome_labels\":"
    )?;
    serde_json::to_writer(&mut w, &labels)?;
    w.write_all(b"}")?;
    w.flush()?;
    drop(w);

    // ------------------------------------------------------------ reports
    let mut report = reports(cfg, &ds, &es, &lay, &b, &retention, max_total, fmt)?;
    report["transmitters"] = transmitter_summary(cfg, &ds, Some(&es), &monoamines);
    report["positions"] = placement.report;
    report["input_resistance"] = b.gain_report.clone();
    report["synapse_weight"] = b.scale_report.clone();
    report["receptors"] = b.receptor_report.clone();
    report["fragments"] =
        fragments.unwrap_or_else(|| json!({"policy": "error", "rows": es.unknown_endpoint_rows}));
    let tables = tables(&ds, &lay, &b, &output_labels)?;
    eprintln!("[bio] done in {:.1}s", t0.elapsed().as_secs_f64());
    Ok(BioOutput {
        report,
        labels,
        tables,
    })
}

/// The sign class of a cell under the bio rules: `modulatory` (a monoamine:
/// type `Neuromodulatory:<nt>`, a volume-transmission source when hidden;
/// its wired synapses still take `signs.<nt>`), else the sign of its
/// transmitter, `*-provisional` when the transmitter is unknown or has no
/// sign of its own (`signs.unknown`).
pub fn sign_class(cfg: &BioConfig, n: &Neuron) -> &'static str {
    match n.nt.as_deref() {
        Some(nt) if dataset::MONOAMINES.contains(&nt) => "modulatory",
        Some(nt) if nt != "unknown" && cfg.signs.contains_key(nt) => {
            if cfg.sign(Some(nt)) < 0.0 {
                "inhibitory"
            } else {
                "excitatory"
            }
        }
        _ => {
            if cfg.sign(None) < 0.0 {
                "inhibitory-provisional"
            } else {
                "excitatory-provisional"
            }
        }
    }
}

/// Sign classes of the whole dataset, every cell and edge before any
/// selection: cells, edges and synapses per class (an edge takes its
/// presynaptic cell's class), the transmitter sources, and the monoamine
/// predictions left below `transmitters.monoamine_min_score`.
pub fn transmitter_summary(
    cfg: &BioConfig,
    ds: &Dataset,
    es: Option<&EdgeStore>,
    cut: &dataset::MonoamineCut,
) -> Value {
    let class: Vec<&str> = ds.neurons.iter().map(|n| sign_class(cfg, n)).collect();
    let mut classes: BTreeMap<&str, [u64; 3]> = BTreeMap::new();
    for c in &class {
        classes.entry(c).or_default()[0] += 1;
    }
    if let Some(es) = es {
        for i in 0..es.len() {
            let t = classes.entry(class[es.pre[i] as usize]).or_default();
            t[1] += 1;
            t[2] += u64::from(es.count[i]);
        }
    }
    let mut by_source: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    for n in &ds.neurons {
        *by_source
            .entry(n.nt_source.to_string())
            .or_default()
            .entry(n.nt.clone().unwrap_or_else(|| "unknown".into()))
            .or_default() += 1;
    }
    json!({
        "definition": "every cell and edge of the dataset, before selection; an edge takes its presynaptic cell's class. modulatory: a monoamine (type Neuromodulatory:<nt>, a volume-transmission source when hidden; its wired synapses take signs.<nt>). *-provisional: transmitter unknown, signs.unknown",
        "monoamine_min_score": cut.min_score,
        "monoamines_kept": cut.kept,
        "monoamine_predictions_below_score": cut.dropped,
        "classes": classes.iter().map(|(k, [c, e, y])| ((*k).to_string(), json!({"cells": c, "edges": e, "synapses": y}))).collect::<serde_json::Map<_, _>>(),
        "edges_loaded": es.is_some(),
        "by_source": by_source,
    })
}

/// Hops from every neuron to the nearest MN with an effector unit, over the
/// complete recurrent matrix (rows = post: walking a row visits the cell's
/// presynaptic partners).
fn hops_to_mn(lay: &Layout, w_rec: &Csr) -> Vec<u32> {
    let mut dist = vec![u32::MAX; w_rec.rows];
    let mut q = VecDeque::new();
    for &i in &lay.outputs {
        if dist[i as usize] != 0 {
            dist[i as usize] = 0;
            q.push_back(i);
        }
    }
    while let Some(x) = q.pop_front() {
        let d = dist[x as usize];
        let (a, b) = (
            w_rec.indptr[x as usize] as usize,
            w_rec.indptr[x as usize + 1] as usize,
        );
        for &p in &w_rec.indices[a..b] {
            if dist[p as usize] == u32::MAX {
                dist[p as usize] = d + 1;
                q.push_back(p);
            }
        }
    }
    dist
}

/// Forward adjacency (pre -> posts) of the source edges.
fn forward(ds: &Dataset, es: &EdgeStore) -> (Vec<u64>, Vec<u32>) {
    let n = ds.neurons.len();
    let mut deg = vec![0u64; n + 1];
    for e in 0..es.len() {
        deg[es.pre[e] as usize + 1] += 1;
    }
    for i in 0..n {
        deg[i + 1] += deg[i];
    }
    let mut fill = deg.clone();
    let mut post = vec![0u32; es.len()];
    for e in 0..es.len() {
        let k = &mut fill[es.pre[e] as usize];
        post[*k as usize] = es.post[e];
        *k += 1;
    }
    (deg, post)
}

#[allow(clippy::too_many_arguments)]
fn reports(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    lay: &Layout,
    b: &Built,
    retention: &Value,
    max_total: u64,
    fmt: MatrixFormat,
) -> Result<Value> {
    let (s, h, o) = (lay.channels.len(), ds.neurons.len(), lay.outputs.len());
    let mut by_sc: BTreeMap<String, u64> = BTreeMap::new();
    let mut proofread: BTreeMap<String, u64> = BTreeMap::new();
    for n in &ds.neurons {
        *by_sc.entry(n.super_class.clone()).or_default() += 1;
        *proofread
            .entry(
                if n.proofread {
                    "proofread"
                } else {
                    "not proofread"
                }
                .into(),
            )
            .or_default() += 1;
    }
    let mut by_eff: BTreeMap<String, u64> = BTreeMap::new();
    let mut unresolved: BTreeMap<String, u64> = BTreeMap::new();
    for m in &lay.output_map {
        *by_eff.entry(m.effector.clone()).or_default() += 1;
        if m.confidence.starts_with("unresolved") {
            *unresolved
                .entry(format!("{}: {}", m.effector, m.confidence))
                .or_default() += 1;
        }
    }
    // MN sides: muscle side (exit nerve) against soma side.
    let mut side_basis: BTreeMap<String, u64> = BTreeMap::new();
    let mut side_differs = 0u64;
    let mut side_unresolved_by_effector: BTreeMap<String, u64> = BTreeMap::new();
    for (k, &i) in lay.outputs.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        let m = &lay.output_map[k];
        let kind = if m.side_basis.starts_with("exit nerve") {
            "exit nerve".to_string()
        } else if m.side_basis.contains("on the soma side") {
            "BANC type laterality: soma side".to_string()
        } else if m.side_basis.contains("opposite the soma") {
            "BANC type laterality: opposite the soma".to_string()
        } else {
            m.side_basis.split(" (").next().unwrap_or("").to_string()
        };
        *side_basis.entry(kind).or_default() += 1;
        if m.side.is_empty() {
            *side_unresolved_by_effector
                .entry(m.effector.clone())
                .or_default() += 1;
        } else if n.side.as_deref() != Some(m.side.as_str()) {
            side_differs += 1;
        }
    }

    // MN muscles: which annotation named each, and where BANC's peripheral
    // target and the curated MANC type disagree (fly_motor::resolve_target).
    let mut target_basis: BTreeMap<String, u64> = BTreeMap::new();
    let mut conflicts_by_type: BTreeMap<String, u64> = BTreeMap::new();
    let mut conflicts_by_rule: BTreeMap<String, u64> = BTreeMap::new();
    let mut conflict_rows: Vec<Value> = Vec::new();
    let (mut overridden, mut kept) = (0u64, 0u64);
    for (k, &i) in lay.outputs.iter().enumerate() {
        let m = &lay.output_map[k];
        *target_basis.entry(m.target_basis.clone()).or_default() += 1;
        if let Some(c) = &m.target_conflict {
            let n = &ds.neurons[i as usize];
            if c.chosen == c.peripheral_target {
                kept += 1;
            } else {
                overridden += 1;
            }
            *conflicts_by_rule.entry(c.rule.clone()).or_default() += 1;
            *conflicts_by_type
                .entry(format!(
                    "{} (MANC {}) vs BANC {} -> {} [{}]",
                    c.manc_cell_type, c.manc_target, c.peripheral_target, c.chosen, c.rule
                ))
                .or_default() += 1;
            conflict_rows.push(json!({"id": n.id, "cell_type": n.cell_type, "leg": m.leg,
                "side": m.side, "conflict": c}));
        }
    }
    let mn_target = json!({
        "basis": target_basis,
        "conflicts": conflict_rows.len(), "conflicts_manc_preferred": overridden,
        "conflicts_peripheral_target_kept": kept,
        "conflicts_by_rule": conflicts_by_rule,
        "conflicts_by_type": conflicts_by_type,
        "rules": {"bilateral_consensus": fly_motor::MANC_CONSENSUS,
                  "one_sided": fly_motor::BANC_ONE_SIDED,
                  "automated_match": fly_motor::MANC_AUTO_KEPT},
        "table": "mn_target_conflicts.csv", "rows": conflict_rows,
    });

    // Channels and devices: a contract group passes when one of its
    // channels drives an afferent; a device when one of its groups does.
    // R1-R6 channels drive the lamina through the reconstruction (no R1-R6
    // cell is traced): such a group is reconstructed, not failing.
    let r16_channels: HashSet<u32> = lay.r16.iter().map(|&(ch, _, _)| ch).collect();
    let mut group_rows: BTreeMap<usize, (u64, u64, u64, u64)> = BTreeMap::new();
    for (k, c) in lay.channels.iter().enumerate() {
        if let Some(g) = c.group {
            let e = group_rows.entry(g).or_default();
            e.0 += 1;
            e.1 += (b.ch_afferents[k] > 0) as u64;
            e.2 += b.ch_afferents[k];
            e.3 += r16_channels.contains(&(k as u32)) as u64;
        }
    }
    let mut device_pass: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut groups_failing: Vec<Value> = Vec::new();
    let mut groups_reconstructed: Vec<Value> = Vec::new();
    for (&g, &(n, with, aff, rec)) in &group_rows {
        let gr = &lay.groups[g];
        let e = device_pass.entry(gr.device_source.clone()).or_default();
        e.0 += 1;
        e.1 += (with > 0 || rec > 0) as u64;
        if with == 0 && rec > 0 {
            groups_reconstructed.push(json!({"group": gr.group, "channels": n,
                "channels_with_reconstructed_input": rec,
                "reason": "no R1-R6 cell in the dataset: each channel drives its cartridge's L1/L2/L3 through the R1-R6 template (reconstruction, not connectome)"}));
        } else if with == 0 {
            groups_failing.push(json!({"group": gr.group, "channels": n, "afferents": aff,
                "reason": "no afferent of this group in the dataset"}));
        }
    }
    let devices_failing: Vec<&String> = device_pass
        .iter()
        .filter(|(_, (_, ok))| *ok == 0)
        .map(|(k, _)| k)
        .collect();
    let n_contract = lay.channels.iter().filter(|c| c.group.is_some()).count();
    let n_eye = lay
        .channels
        .iter()
        .filter(|c| {
            c.group
                .is_some_and(|g| lay.groups[g].group.starts_with("eye_"))
        })
        .count();
    let n_type = s - n_contract;
    let driving = b.ch_afferents.iter().filter(|&&x| x > 0).count();

    // Every sensory cell type against the source: cells, cells with a
    // channel, channels (contract or type).
    let mut has_ch: HashMap<u32, Vec<u32>> = HashMap::new();
    for &(i, ch, _) in &lay.feeds {
        has_ch.entry(i).or_default().push(ch);
    }
    let mut types: BTreeMap<(String, String), [u64; 3]> = BTreeMap::new();
    let mut type_channels: BTreeMap<(String, String), HashSet<u32>> = BTreeMap::new();
    for (i, n) in ds.neurons.iter().enumerate() {
        if !n.super_class.starts_with("sensory") {
            continue;
        }
        let key = (
            n.cell_class.clone().unwrap_or_else(|| "unannotated".into()),
            n.cell_type.clone().unwrap_or_else(|| "untyped".into()),
        );
        let e = types.entry(key.clone()).or_default();
        e[0] += 1;
        if let Some(chs) = has_ch.get(&(i as u32)) {
            e[1] += 1;
            type_channels.entry(key).or_default().extend(chs);
        }
    }
    let mut by_class: BTreeMap<String, [u64; 4]> = BTreeMap::new();
    for ((class, _), v) in &types {
        let e = by_class.entry(class.clone()).or_default();
        e[0] += 1;
        e[1] += (v[1] > 0) as u64;
        e[2] += v[0];
        e[3] += v[1];
    }
    let sensory_classes: BTreeMap<String, Value> = by_class
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                json!({"types": v[0], "types_with_a_channel": v[1], "cells": v[2], "cells_with_a_channel": v[3]}),
            )
        })
        .collect();
    // Olfactory receptor neurons, type by type (cells and channels).
    let orn: BTreeMap<String, Value> = types
        .iter()
        .filter(|((class, _), _)| class.contains("olfactory"))
        .map(|(key, v)| {
            let chans = type_channels.get(key).map_or(0, |x| x.len());
            (
                format!("{}/{}", key.0, key.1),
                json!({"cells": v[0], "cells_with_a_channel": v[1], "channels": chans}),
            )
        })
        .collect();

    // DN paths over the complete network.
    let dist = hops_to_mn(lay, &b.w_rec);
    let mut dn_total = 0u64;
    let mut dn_path = 0u64;
    let mut dn_hops: BTreeMap<u32, u64> = BTreeMap::new();
    for (k, n) in ds.neurons.iter().enumerate() {
        if n.super_class != "descending" {
            continue;
        }
        dn_total += 1;
        if dist[k] != u32::MAX {
            dn_path += 1;
            *dn_hops.entry(dist[k]).or_default() += 1;
        }
    }
    let reach = dist.iter().filter(|d| **d != u32::MAX).count();

    // Pathways (connectivity in the complete network).
    let fwd = forward(ds, es);
    let pathways: Vec<Value> = cfg
        .pathways
        .iter()
        .map(|p| pathway_report(p, ds, es, &fwd, cfg))
        .collect();

    // Input breakdown by presynaptic type for the report types (vision).
    let mut by_pre: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    if let Some(vc) = &cfg.vision
        && !vc.report_types.is_empty()
    {
        let rtype: HashMap<u32, String> = (0..h as u32)
            .filter_map(|i| {
                vision::type_in(
                    &ds.neurons[i as usize],
                    &cfg.io.type_fields,
                    &vc.report_types,
                )
                .map(|t| (i, t))
            })
            .collect();
        for e in 0..es.len() {
            if let Some(pt) = rtype.get(&es.post[e]) {
                let pre_t = ds.neurons[es.pre[e] as usize]
                    .cell_type
                    .clone()
                    .unwrap_or_else(|| "(untyped)".into());
                *by_pre
                    .entry(pt.clone())
                    .or_default()
                    .entry(pre_t)
                    .or_default() += es.count[e] as u64;
            }
        }
    }
    let input_by_pre: BTreeMap<String, Value> = by_pre
        .into_iter()
        .map(|(pt, m)| {
            let total: u64 = m.values().sum();
            let mut v: Vec<(String, u64)> = m.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let top: Vec<Value> = v
                .iter()
                .take(15)
                .map(|(t, n)| json!({"pre_type": t, "share": *n as f64 / total.max(1) as f64}))
                .collect();
            (pt, json!({"synapses": total, "top_presynaptic_types": top}))
        })
        .collect();

    // Intrinsic drives the importer gives (tonic currents), by type, and
    // the APL cells' types (no tonic drive unless a graded class says so).
    let mut tonic: BTreeMap<String, Value> = BTreeMap::new();
    for g in cfg.graded_classes() {
        let cells = lay.type_override.values().filter(|t| **t == g.name).count();
        tonic.insert(
            g.name.clone(),
            json!({"cells": cells, "tonic_current": g.tonic_current, "assumed_graded": g.assumed,
                   "why": g.why}),
        );
    }
    let apl: Vec<Value> = ds
        .neurons
        .iter()
        .enumerate()
        .filter(|(_, n)| has_type(n, &cfg.io.type_fields, &["APL".to_string()]))
        .map(|(i, n)| {
            let ty = lay
                .type_override
                .get(&(i as u32))
                .cloned()
                .unwrap_or_else(|| type_of(n));
            json!({"id": n.id.to_string(), "type_name": ty, "tonic_current": 0.0,
                   "input_synapses": b.in_syn[i]})
        })
        .collect();

    let pairs: Vec<Value> = b
        .by_class_pair
        .iter()
        .map(|((a, c), t)| json!({"pre": a, "post": c, "connections": t.edges, "synapses": t.synapses}))
        .collect();
    let syn_total: u64 = b.by_class_pair.values().map(|t| t.synapses).sum();
    let photo = match &lay.vision {
        Some(p) => {
            let mut r = p.report.clone();
            let label = |ch: u32| lay.channels[ch as usize].label.clone();
            for (side, cells) in p.column_cells(ds, &label).into_iter().enumerate() {
                if let Some(sr) = r["sides"].get_mut(side) {
                    sr["column_cells"] = cells;
                }
            }
            r
        }
        None => Value::Null,
    };
    let dense_entries =
        (h as u128 * h as u128 + h as u128 * s as u128 + o as u128 * h as u128) as f64;
    Ok(json!({
        "schema": REPORT_SCHEMA,
        "name": cfg.name,
        "complete": true,
        "dataset": cfg.dataset,
        "config": cfg,
        "source_files": ds.sources,
        "retention": retention,
        "counts": {
            "neurons": h, "neurons_by_super_class": by_sc, "neurons_by_proofreading": proofread,
            "sensory_channels": s, "contract_channels": n_contract, "eye_channels": n_eye,
            "eye_channels_beyond_the_contract_eye": lay.eye_labels_from_lattice,
            "type_channels": n_type, "channels_driving_an_afferent": driving,
            "afferent_entries": lay.feeds.len(),
            "afferent_inputs": lay.afferent_split.map(|[split, nodes]| json!({
                "channels_split": split, "per_afferent_nodes": nodes,
                "label": "<channel label>@<cell id>",
                "note": "one input node per afferent of each spiking channel; eye channels and channels without an afferent stay one node"})),
            "sensory_neurons_without_a_channel": lay.sensory_without_channel,
            "afferents_bound_by_table": lay.bound_by_table,
            "afferents_field_assigned": lay.field_assigned,
            "channels_unfed_after_field_assignment": lay.unfed_after_field_assignment,
            "effector_units": o, "effector_units_by_effector": by_eff,
            "effector_units_unresolved": unresolved,
            "motor_neurons_without_an_effector_unit": lay.mn_without_unit,
            "channel_groups_skipped": lay.groups_skipped,
            "channel_fields_without_an_afferent": lay.fields_without_afferent,
            "max_total_neurons": max_total,
        },
        "edges": {
            "source_rows": es.rows, "zero_count_rows": b.zero_rows,
            "unknown_endpoint_rows": es.unknown_endpoint_rows,
            "unknown_bodies": es.unknown_bodies,
            "connections": b.w_rec.nnz(), "synapses": syn_total,
            "by_super_class_pair": pairs,
            "synthetic_r1_r6_to_lamina": {"entries": b.synthetic_r16.edges, "synapses": b.synthetic_r16.synapses,
                "note": "reconstruction (D43), input entries; not connectome synapses and not in the retention table"},
        },
        "matrices": {
            "format": format!("{fmt:?}"),
            "w_in": {"rows": h, "cols": s, "nnz": b.w_in.nnz()},
            "w_hh_rec": {"rows": h, "cols": h, "nnz": b.w_rec.nnz()},
            "w_out": {"rows": o, "cols": h, "nnz": b.w_out.nnz()},
            "dense_entries_if_dense": dense_entries,
            "dense_f64_gb_if_dense": dense_entries * 8.0 / 1e9,
        },
        "sensory": {
            "classes": sensory_classes,
            "olfactory_receptor_types": orn,
        },
        "vision": photo,
        "intrinsic_drive": {"tonic_by_graded_class": tonic, "apl": apl,
            "artificial_drives": no_artificial_drives()},
        "spiking_classes_by_size_rank": lay.size_ranked,
        "checks": {
            "devices_total": device_pass.len(),
            "devices_failing": devices_failing,
            "devices_pass": devices_failing.is_empty(),
            "channel_groups_failing": groups_failing, "channel_groups_reconstructed": groups_reconstructed,
            "dn_total": dn_total, "dn_with_path_to_mn": dn_path, "dn_hops_to_mn": dn_hops,
            "neurons_with_path_to_mn": reach,
            "pathways": pathways,
            "input_by_presynaptic_type": input_by_pre,
            "mn_side": {"basis": side_basis, "unresolved_by_effector": side_unresolved_by_effector,
                        "muscle_side_differs_from_soma": side_differs},
            "mn_target": mn_target,
        },
        "weights": {"w_in": weight_stats(&b.w_in), "w_hh_rec": weight_stats(&b.w_rec),
                    "w_out": weight_stats(&b.w_out),
                    "sign_negative_cells": b.sign.iter().filter(|x| **x < 0.0).count()},
    }))
}

/// Signs and largest magnitude of one weight matrix as written.
fn weight_stats(m: &Csr) -> Value {
    let positive = m.values.iter().filter(|w| **w > 0.0).count();
    let negative = m.values.iter().filter(|w| **w < 0.0).count();
    let max_abs = m.values.iter().fold(0.0f64, |a, w| a.max(w.abs()));
    let above_one = m.values.iter().filter(|w| w.abs() > 1.0).count();
    json!({"entries": m.nnz(), "positive": positive, "negative": negative,
           "max_abs": max_abs, "above_1": above_one})
}

fn pathway_report(
    p: &Pathway,
    ds: &Dataset,
    es: &EdgeStore,
    fwd: &(Vec<u64>, Vec<u32>),
    cfg: &BioConfig,
) -> Value {
    let stage_of: Vec<Vec<u32>> = p
        .stages
        .iter()
        .map(|st| {
            ds.neurons
                .iter()
                .enumerate()
                .filter(|(_, n)| st.matches(n, &cfg.io.type_fields))
                .map(|(i, _)| i as u32)
                .collect()
        })
        .collect();
    let sets: Vec<HashSet<u32>> = stage_of
        .iter()
        .map(|v| v.iter().copied().collect())
        .collect();
    let mut out_all = vec![0u64; p.stages.len()];
    let mut links = vec![0u64; p.stages.len().saturating_sub(1)];
    for e in 0..es.len() {
        let (a, bb, c) = (es.pre[e], es.post[e], es.count[e]);
        for (k, set) in sets.iter().enumerate() {
            if !set.contains(&a) {
                continue;
            }
            out_all[k] += c as u64;
            if k + 1 < sets.len() && sets[k + 1..].iter().any(|s| s.contains(&bb)) {
                links[k] += c as u64;
            }
        }
    }
    let stages: Vec<Value> = p
        .stages
        .iter()
        .enumerate()
        .map(|(k, st)| json!({"stage": st.name, "cells": stage_of[k].len(), "output_synapses": out_all[k]}))
        .collect();
    let links: Vec<Value> = links
        .iter()
        .enumerate()
        .map(|(k, n)| json!({"from": p.stages[k].name, "to": "later stages", "synapses": n}))
        .collect();
    // Shortest path from the first stage to the last (any cells).
    let last = sets.last().cloned().unwrap_or_default();
    let mut seen: HashMap<u32, u32> = HashMap::new();
    let mut q = VecDeque::new();
    for &i in stage_of.first().map(|v| v.as_slice()).unwrap_or(&[]) {
        seen.insert(i, 0);
        q.push_back(i);
    }
    let mut hops = None;
    while let Some(x) = q.pop_front() {
        let d = seen[&x];
        if last.contains(&x) {
            hops = Some(d);
            break;
        }
        let (a, bb) = (fwd.0[x as usize] as usize, fwd.0[x as usize + 1] as usize);
        for &y in &fwd.1[a..bb] {
            if let std::collections::hash_map::Entry::Vacant(v) = seen.entry(y) {
                v.insert(d + 1);
                q.push_back(y);
            }
        }
    }
    json!({"name": p.name, "stages": stages, "links": links, "first_to_last_path_hops": hops})
}

fn tables(
    ds: &Dataset,
    lay: &Layout,
    b: &Built,
    output_labels: &[String],
) -> Result<Vec<(String, String)>> {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "'"));
    let mut mn = String::from(
        "output_index,label,id,cell_type,manc_type,side,soma_side,side_basis,effector,leg,peripheral_target,action,dofs,model_units,class,confidence,source,nt,input_synapses,target_basis\n",
    );
    let mut tc = String::from(
        "output_index,label,id,cell_type,leg,side,banc_peripheral_target,manc_cell_type,manc_target,chosen,rule,reason\n",
    );
    for (k, &i) in lay.outputs.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        let m = &lay.output_map[k];
        mn.push_str(&format!(
            "{k},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            q(&output_labels[k]),
            n.id,
            q(n.cell_type.as_deref().unwrap_or("")),
            q(n.manc_type.as_deref().unwrap_or("")),
            if m.side.is_empty() {
                "unresolved"
            } else {
                m.side.as_str()
            },
            n.side.as_deref().unwrap_or(""),
            q(&m.side_basis),
            m.effector,
            m.leg,
            m.target,
            q(&m.action),
            q(&m.dofs.join(" ")),
            q(&m.model_units.join(" ")),
            m.class,
            q(&m.confidence),
            q(&m.source),
            n.nt.as_deref().unwrap_or(""),
            b.in_syn[i as usize],
            m.target_basis,
        ));
        if let Some(c) = &m.target_conflict {
            tc.push_str(&format!(
                "{k},{},{},{},{},{},{},{},{},{},{},{}\n",
                q(&output_labels[k]),
                n.id,
                q(n.cell_type.as_deref().unwrap_or("")),
                m.leg,
                m.side,
                c.peripheral_target,
                q(&c.manc_cell_type),
                c.manc_target,
                c.chosen,
                c.rule,
                q(&c.reason),
            ));
        }
    }
    let mut sn = String::from(
        "input_index,label,kind,group,organ,device_source,site,side,modality,afferents,afferent_ids,afferent_types\n",
    );
    let mut per_ch: Vec<Vec<(u64, String)>> = vec![Vec::new(); lay.channels.len()];
    for &(i, ch, _) in &lay.feeds {
        let n = &ds.neurons[i as usize];
        per_ch[ch as usize].push((n.id, n.cell_type.clone().unwrap_or_default()));
    }
    for (k, c) in lay.channels.iter().enumerate() {
        let mut types: Vec<&str> = per_ch[k].iter().map(|(_, t)| t.as_str()).collect();
        types.sort();
        types.dedup();
        let (kind, group, organ, dev, site, side, modality) = match (c.group, &c.auto) {
            (Some(g), _) => {
                let gr = &lay.groups[g];
                (
                    "contract",
                    gr.group.clone(),
                    gr.organ.clone(),
                    gr.device_source.clone(),
                    gr.site.clone(),
                    gr.side.clone(),
                    gr.modality.clone(),
                )
            }
            (None, Some(a)) => (
                "type",
                String::new(),
                a[1].clone(),
                String::new(),
                String::new(),
                a[3].clone(),
                a[0].clone(),
            ),
            _ => (
                "type",
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };
        sn.push_str(&format!(
            "{k},{},{kind},{group},{},{},{},{side},{},{},{},{}\n",
            q(&c.label),
            q(&organ),
            q(&dev),
            q(&site),
            q(&modality),
            per_ch[k].len(),
            q(&per_ch[k]
                .iter()
                .map(|(id, _)| id.to_string())
                .collect::<Vec<_>>()
                .join(" ")),
            q(&types.join(" ")),
        ));
    }
    let dist = hops_to_mn(lay, &b.w_rec);
    let mut dn = String::from("id,cell_type,side,nt,hops_to_mn\n");
    for (k, n) in ds.neurons.iter().enumerate() {
        if n.super_class != "descending" {
            continue;
        }
        dn.push_str(&format!(
            "{},{},{},{},{}\n",
            n.id,
            q(n.cell_type.as_deref().unwrap_or("")),
            n.side.as_deref().unwrap_or(""),
            n.nt.as_deref().unwrap_or(""),
            if dist[k] == u32::MAX {
                "none".to_string()
            } else {
                dist[k].to_string()
            }
        ));
    }
    // Every sensory cell type against the source.
    let mut has_ch: HashMap<u32, Vec<u32>> = HashMap::new();
    for &(i, ch, _) in &lay.feeds {
        has_ch.entry(i).or_default().push(ch);
    }
    let mut ty: BTreeMap<(String, String, String, String), (u64, u64, HashSet<u32>)> =
        BTreeMap::new();
    for (i, n) in ds.neurons.iter().enumerate() {
        if !n.super_class.starts_with("sensory") {
            continue;
        }
        let e = ty
            .entry((
                n.super_class.clone(),
                n.cell_class.clone().unwrap_or_default(),
                n.cell_sub_class.clone().unwrap_or_default(),
                n.cell_type.clone().unwrap_or_default(),
            ))
            .or_default();
        e.0 += 1;
        if let Some(chs) = has_ch.get(&(i as u32)) {
            e.1 += 1;
            e.2.extend(chs);
        }
    }
    let mut st = String::from(
        "super_class,cell_class,cell_sub_class,cell_type,cells,cells_with_a_channel,channels,channel_labels\n",
    );
    for ((sc, cc, sub, t), (n, with, chs)) in &ty {
        let mut l: Vec<&str> = chs
            .iter()
            .map(|&c| lay.channels[c as usize].label.as_str())
            .collect();
        l.sort();
        st.push_str(&format!(
            "{},{},{},{},{n},{with},{},{}\n",
            q(sc),
            q(cc),
            q(sub),
            q(t),
            chs.len(),
            q(&l.join(" "))
        ));
    }
    Ok(vec![
        ("mn_outputs.csv".into(), mn),
        ("mn_target_conflicts.csv".into(), tc),
        ("sensory_inputs.csv".into(), sn),
        ("sensory_types.csv".into(), st),
        ("dn_paths.csv".into(), dn),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn largest_per_pool_ranks_each_leg_and_muscle() {
        let mn = |cell, leg: &str, muscle: &str, input_synapses, id| RankedMn {
            cell,
            leg: leg.into(),
            muscle: muscle.into(),
            input_synapses,
            id,
        };
        let cells = [
            mn(0, "lf", "tibia_flexor_muscle", 300, 10),
            mn(1, "lf", "tibia_flexor_muscle", 900, 11),
            mn(2, "lf", "tibia_flexor_muscle", 500, 12),
            mn(3, "rf", "tibia_flexor_muscle", 400, 13),
            mn(4, "rf", "tibia_flexor_muscle", 400, 9),
            mn(5, "lf", "tibia_extensor_muscle", 50, 14),
        ];
        let one = largest_per_pool(&cells, 1);
        // lf flexors: the 900; rf: a tie, the smaller id (cell 4); the lone
        // extensor is its own pool.
        assert_eq!(one, HashSet::from([1, 4, 5]));
        let two = largest_per_pool(&cells, 2);
        assert_eq!(two, HashSet::from([1, 2, 3, 4, 5]));
    }

    #[test]
    fn uniglomerular_pn_names() {
        for t in ["DA1_lPN", "VA1v_adPN", "VP1d_il2PN", "DM1_lPN", "VM7d_adPN"] {
            assert!(is_uniglomerular_pn(t), "{t}");
        }
        for t in [
            "M_lvPNm40",
            "DA1",
            "lLN2F_b",
            "VP1d+VP4_l2PN1",
            "DNp01",
            "mALT_PN",
            "D_PN",
        ] {
            assert!(!is_uniglomerular_pn(t), "{t}");
        }
    }

    #[test]
    fn quantile_interpolates() {
        let v = [0.0, 10.0, 20.0, 30.0, 40.0];
        assert_eq!(quantile(&v, 0.0), 0.0);
        assert_eq!(quantile(&v, 0.5), 20.0);
        assert_eq!(quantile(&v, 0.125), 5.0);
        assert_eq!(quantile(&v, 1.0), 40.0);
        assert_eq!(quantile(&[], 0.5), 0.0);
    }

    /// Every outside current source the runner's Drosophila profile would
    /// backfill is named, and off.
    #[test]
    fn imported_flies_name_every_artificial_drive_off() {
        let off = no_artificial_drives();
        let off = off.as_object().expect("object");
        assert_eq!(off["theta_rhythm_enabled"], json!(false));
        assert_eq!(off["perceptual_loop_enabled"], json!(false));
        assert_eq!(off["aarnn_synaptic_energy_randomness"], json!(0.0));
        assert_eq!(off["aarnn_ambient_energy_level"], json!(0.0));
        assert_eq!(off.len(), 4);
    }

    /// A version-1 (cell-selecting) config is refused with the reason.
    #[test]
    fn selection_configs_are_refused() {
        let e = BioConfig::parse(
            "schema_version = 1\nname = \"x\"\n[selection]\nproofread_only = true\n",
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("complete"), "{e}");
    }

    /// The `[plasticity]` table maps onto the runner's keys; a config
    /// without it emits none.
    #[test]
    fn plasticity_table_sets_the_runner_keys() {
        let p: BioPlasticity = toml::from_str(
            r#"
            bound = { mode = "per_edge" }
            sites_only = true
            rate_homeostasis_gain = 0.0
            [[sites]]
            name = "MB KC->MBON"
            pre_types = ["KC"]
            post_types = ["MBON"]
            modulator_types = ["PAM", "PPL1"]
            "#,
        )
        .expect("table");
        let m = p.network_keys();
        assert_eq!(m["aarnn_plasticity_bound"]["mode"], json!("per_edge"));
        assert_eq!(m["aarnn_plasticity_bound"]["lo"], json!(0.2));
        assert_eq!(m["aarnn_plasticity_bound"]["hi"], json!(1.8));
        assert_eq!(m["aarnn_plasticity_sites_only"], json!(true));
        assert_eq!(m["aarnn_rate_homeostasis_gain"], json!(0.0));
        assert_eq!(
            m["aarnn_dopamine_gated_sites"][0]["pre_types"],
            json!(["KC"])
        );
        let none: BioPlasticity = toml::from_str(r#"bound = { mode = "per_edge" }"#).unwrap();
        assert!(
            !none
                .network_keys()
                .contains_key("aarnn_rate_homeostasis_gain")
        );
        for f in ["drosophila_banc_bio.toml", "drosophila_malecns_bio.toml"] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../configs/connectome")
                .join(f);
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            toml::from_str::<BioConfig>(&text).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
    }

    #[test]
    fn labels_are_tokens() {
        assert_eq!(token("ORN_DM1"), "orn-dm1");
        assert_eq!(token("  KCa'b'-ap1 "), "kca-b--ap1");
    }

    fn config(name: &str) -> BioConfig {
        let path = format!(
            "{}/../../configs/connectome/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        BioConfig::parse(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    /// Both fly configs take a monoamine prediction only at 0.8, and a
    /// monoamine cell is modulatory while an unknown one is provisional.
    #[test]
    fn bio_configs_threshold_monoamine_predictions() {
        for name in ["drosophila_banc_bio.toml", "drosophila_malecns_bio.toml"] {
            let cfg = config(name);
            assert_eq!(cfg.transmitters.monoamine_min_score, 0.8, "{name}");
            let cell = |nt: Option<&str>| Neuron {
                nt: nt.map(String::from),
                ..Neuron::default()
            };
            assert_eq!(sign_class(&cfg, &cell(Some("dopamine"))), "modulatory");
            assert_eq!(sign_class(&cfg, &cell(Some("gaba"))), "inhibitory");
            assert_eq!(sign_class(&cfg, &cell(Some("acetylcholine"))), "excitatory");
            assert_eq!(sign_class(&cfg, &cell(None)), "excitatory-provisional");
            assert_eq!(
                sign_class(&cfg, &cell(Some("nitric_oxide"))),
                "excitatory-provisional"
            );
        }
        let mut text = std::fs::read_to_string(format!(
            "{}/../../configs/connectome/drosophila_banc_bio.toml",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        text = text.replace("monoamine_min_score = 0.8", "monoamine_min_score = 1.5");
        let err = BioConfig::parse(&text).unwrap_err().to_string();
        assert!(err.contains("transmitters.monoamine_min_score"), "{err}");
    }

    fn group(name: &str, labels: &[&str]) -> ChannelGroup {
        ChannelGroup {
            group: name.into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            sex: "both".into(),
            organ: String::new(),
            device_source: String::new(),
            site: String::new(),
            side: String::new(),
            modality: String::new(),
            confidence: String::new(),
            banc: None,
            male_cns: None,
        }
    }

    #[test]
    fn afferent_inputs_give_each_afferent_its_own_node() {
        // cells: 0..4 with ids 50, 30, 10, 40, 20
        let neurons: Vec<Neuron> = [50u64, 30, 10, 40, 20]
            .iter()
            .map(|&id| Neuron {
                id,
                super_class: "sensory".into(),
                ..Neuron::default()
            })
            .collect();
        let index = neurons
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i as u32))
            .collect();
        let ds = Dataset {
            kind: Kind::Banc,
            neurons,
            index,
            sources: Vec::new(),
        };
        let ch = |label: &str, group: Option<usize>| Channel {
            label: label.into(),
            group,
            auto: None,
        };
        let mut lay = Layout {
            channels: vec![
                ch("dros_s_eye_l_000_r16", Some(0)), // R1-R6: reconstruction only
                ch("dros_s_eye_l_000_r7", Some(1)),
                ch("dros_s_brs_lf_ta_0", Some(2)),
                ch("dros_s_brs_lf_ta_1", Some(2)), // no afferent
                ch("dros_s_type_x_l", None),
            ],
            groups: vec![
                group("eye_l_r16", &["dros_s_eye_l_000_r16"]),
                group("eye_l_r7", &["dros_s_eye_l_000_r7"]),
                group("brs_lf_ta", &["dros_s_brs_lf_ta_0", "dros_s_brs_lf_ta_1"]),
            ],
            groups_skipped: BTreeMap::new(),
            fields_without_afferent: BTreeMap::new(),
            // cell 3 is shared by the bristle and the type channel
            feeds: vec![
                (4, 1, 1.0),
                (0, 2, 1.0),
                (2, 2, 1.0),
                (3, 2, 0.5),
                (3, 4, 0.5),
                (1, 4, 1.0),
            ],
            outputs: Vec::new(),
            output_map: Vec::new(),
            mn_without_unit: BTreeMap::new(),
            sensory_without_channel: BTreeMap::new(),
            bound_by_table: BTreeMap::new(),
            field_assigned: BTreeMap::new(),
            unfed_after_field_assignment: Vec::new(),
            type_override: HashMap::new(),
            r16: vec![(0, 7, 3.0)],
            vision: None,
            eye_labels_from_lattice: BTreeMap::new(),
            afferent_split: None,
            size_ranked: BTreeMap::new(),
        };
        lay = split_afferent_inputs(lay, &ds);
        let labels: Vec<&str> = lay.channels.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "dros_s_eye_l_000_r16",
                "dros_s_eye_l_000_r7",
                "dros_s_brs_lf_ta_0@10",
                "dros_s_brs_lf_ta_0@40",
                "dros_s_brs_lf_ta_0@50",
                "dros_s_brs_lf_ta_1",
                "dros_s_type_x_l@30",
                "dros_s_type_x_l@40",
            ]
        );
        // every split node drives exactly one afferent, with its share
        assert_eq!(
            lay.feeds,
            vec![
                (4, 1, 1.0),
                (2, 2, 1.0),
                (3, 3, 0.5),
                (0, 4, 1.0),
                (1, 6, 1.0),
                (3, 7, 0.5),
            ]
        );
        assert_eq!(lay.r16, vec![(0, 7, 3.0)]);
        assert_eq!(lay.afferent_split, Some([2, 5]));
        assert!(lay.channels[2..5].iter().all(|c| c.group == Some(2)));
    }

    #[test]
    fn deal_pool_gives_one_field_per_afferent_when_afferents_are_short() {
        // a mid-leg campaniform pool: five fields of two threshold channels
        // (contract order trd, trv, fe, ti, ta), channels 10..19
        let groups = ["cs_lm_trd", "cs_lm_trv", "cs_lm_fe", "cs_lm_ti", "cs_lm_ta"];
        let chans: Vec<u32> = (10..20).collect();
        let group_of = |c: u32| Some(groups[((c - 10) / 2) as usize]);
        // the round-robin deal: two afferents share all five fields
        let (rr, unfed) = deal_pool(2, &chans, group_of, None);
        assert_eq!(rr, vec![vec![10, 12, 14, 16, 18], vec![11, 13, 15, 17, 19]]);
        assert!(unfed.is_empty());
        // one field per afferent, trochanteral first
        let prio = ["_trd".to_string(), "_trv".to_string()];
        let (one, unfed) = deal_pool(2, &chans, group_of, Some(&prio[..]));
        assert_eq!(one, vec![vec![10, 11], vec![12, 13]]);
        assert_eq!(unfed, ["cs_lm_fe", "cs_lm_ti", "cs_lm_ta"]);
        // the priority decides the order, contract order breaks ties
        let prio_v = ["_trv".to_string()];
        let (one, unfed) = deal_pool(3, &chans, group_of, Some(&prio_v[..]));
        assert_eq!(one, vec![vec![12, 13], vec![10, 11], vec![14, 15]]);
        assert_eq!(unfed, ["cs_lm_ti", "cs_lm_ta"]);
        // as many afferents as fields or more: the round-robin deal stands
        let (rr5, unfed) = deal_pool(5, &chans, group_of, Some(&prio[..]));
        assert_eq!(rr5, deal_pool(5, &chans, group_of, None).0);
        assert_eq!(rr5[0], vec![10, 15]);
        assert!(unfed.is_empty());
        let (rr12, _) = deal_pool(12, &chans, group_of, Some(&prio[..]));
        assert_eq!(rr12[10], vec![10]);
        assert!(rr12.iter().all(|f| f.len() == 1));
    }

    #[test]
    fn assigned_afferents_feed_only_their_field() {
        // a claw pool: flex channels 0..2 and ext channels 2..4 (two set
        // points each); members 0..6 with ids 60, 10, 50, 20, 40, 30
        let groups = ["feco_lf_claw_flex", "feco_lf_claw_ext"];
        let chans: Vec<u32> = (0..4).collect();
        let group_of = |c: u32| Some(groups[(c / 2) as usize]);
        let ids = [60u64, 10, 50, 20, 40, 30];
        let members: Vec<u32> = (0..6).collect();
        let (mut feeds, _) = deal_pool(6, &chans, group_of, None);
        assert_eq!(feeds, [[0], [1], [2], [3], [0], [1]]);
        // members 1, 3, 5 extension-tuned, 0 flexion-tuned; 2 and 4 unassigned
        let fields: HashMap<u32, String> = [(1, 1), (3, 1), (5, 1), (0, 0)]
            .into_iter()
            .map(|(i, g)| (i, groups[g].to_string()))
            .collect();
        let id_of = |i: u32| ids[i as usize];
        let n = assign_fields(&members, id_of, &chans, group_of, &fields, &mut feeds).unwrap();
        assert_eq!(n["feco_lf_claw_ext"], 3);
        assert_eq!(n["feco_lf_claw_flex"], 1);
        // ext afferents by id (10, 20, 30) tile the ext set points 2, 3, 2
        assert_eq!(feeds[1], [2]);
        assert_eq!(feeds[3], [3]);
        assert_eq!(feeds[5], [2]);
        // one flex afferent takes both flex set points
        assert_eq!(feeds[0], [0, 1]);
        // unassigned afferents keep the pool's deal
        assert_eq!(feeds[2], [2]);
        assert_eq!(feeds[4], [0]);
        // a group outside the pool is an error
        let bad: HashMap<u32, String> = [(2, "hp_lf_cx_pro".to_string())].into_iter().collect();
        assert!(assign_fields(&members, id_of, &chans, group_of, &bad, &mut feeds).is_err());
    }

    #[test]
    fn bound_cells_join_a_pool_after_its_own_members() {
        // cells 0..5 with ids 50, 30, 10, 40, 20, 60; cells 0, 2, 4 match the selector
        let neurons: Vec<Neuron> = [50u64, 30, 10, 40, 20, 60]
            .iter()
            .map(|&id| Neuron {
                id,
                super_class: "sensory".into(),
                cell_class: Some(if [50, 10, 20].contains(&id) { "a" } else { "b" }.into()),
                ..Neuron::default()
            })
            .collect();
        let index = neurons
            .iter()
            .enumerate()
            .map(|(i, n)| (n.id, i as u32))
            .collect();
        let ds = Dataset {
            kind: Kind::Banc,
            neurons,
            index,
            sources: Vec::new(),
        };
        let sensory: Vec<u32> = (0..6).collect();
        let matches = |n: &Neuron| n.cell_class.as_deref() == Some("a");
        let none = HashSet::new();
        let (alone, n0) = pool_members(&sensory, &none, &ds, matches, &none);
        // the selector's own cells (ids 10, 20, 50: indices 2, 4, 0) by id
        assert_eq!((alone.clone(), n0), (vec![2, 4, 0], 0));
        // bound cells 5 (id 60) and 1 (id 30) come after them, by id; a taken
        // cell (3) is never added, and a bound cell that already matches (2)
        // is not added twice
        let bound: HashSet<u32> = [5, 1, 3, 2].into_iter().collect();
        let taken: HashSet<u32> = [3].into_iter().collect();
        let (with, n) = pool_members(&sensory, &taken, &ds, matches, &bound);
        assert_eq!(with, vec![2, 4, 0, 1, 5]);
        assert_eq!(n, 2);
        assert_eq!(
            &with[..alone.len()],
            &alone[..],
            "own members keep their order"
        );
    }
}
