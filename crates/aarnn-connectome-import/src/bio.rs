// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Whole-body fly import (biomimetic Drosophila plan, milestone M4): a
//! connectome release -> a runner network snapshot whose outputs are the
//! body's motor neurons, whose inputs are the body's sensory neurons and whose
//! hidden cells are descending neurons, the ventral nerve cord and the brain
//! neurons coupled to them, with every connectome edge between selected cells
//! kept where the runner has a slot for it.
//!
//! Runner layout (`Runner::import_snapshot`): one hidden layer, so every
//! hidden->hidden edge has a slot (`w_hh_rec[0]`, dense H x H), sensory ->
//! hidden is `w_in` (H x S) and hidden -> MN is `w_out` (O x H). This is the
//! designed-circuit layout (`scripts/aarnn_circuit.py`). The runner has no
//! sensory -> output slot, MNs have no outgoing slot and inputs take no
//! synapses; those edges are counted, not silently lost.
//!
//! The snapshot is streamed to disk (a dense 15k x 15k matrix as JSON is too
//! large to build in memory as a value tree).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::channels::{self, ChannelGroup};
use crate::dataset::{self, Dataset, EdgeStore, Kind, Neuron};
use crate::fly_motor::{self, MnMap};
use crate::vision::{self, VisionConfig};

pub const REPORT_SCHEMA: &str = "aarnn-fly-bio-import-report-v1";
pub const LABEL_SCHEMA: &str = "aarnn-fly-bio-labels-v1";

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
    pub selection: BioSelection,
    pub channels: BioChannels,
    pub edges: BioEdges,
    pub signs: BTreeMap<String, f64>,
    pub dynamics: BioDynamics,
    pub growth: BioGrowth,
    #[serde(default)]
    pub pathways: Vec<Pathway>,
    /// Eye channels into a column-reduced optic lobe (`vision.rs`).
    #[serde(default)]
    pub vision: Option<VisionConfig>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioSelection {
    pub proofread_only: bool,
    /// `body_part_effector` values whose MNs become outputs (the body has the effector).
    pub output_effectors: Vec<String>,
    /// Normalised super classes taken whole as hidden cells.
    pub hidden_super_classes: Vec<String>,
    /// Cell types always taken as hidden cells (named pathways).
    #[serde(default)]
    pub hidden_types: Vec<String>,
    /// Annotation fields a named type may match (the male CNS keeps the
    /// FlyWire/BANC names in `xref_type`).
    #[serde(default = "type_fields_default")]
    pub type_fields: Vec<String>,
    /// Cell types taken as hidden cells by name prefix (MBON, PAM, ...).
    #[serde(default)]
    pub hidden_type_prefixes: Vec<String>,
    /// Cells taken as hidden cells by annotation (all clauses of a set).
    #[serde(default)]
    pub hidden_when: Vec<ClauseSet>,
    /// Populations kept as a stated fraction of each type (coarse-grained:
    /// their synapses are multiplied by cells / kept).
    #[serde(default)]
    pub subsample: Vec<Subsample>,
    /// Cells added by coupling, tier after tier (each tier a budget over its
    /// super classes; empty: none).
    #[serde(default)]
    pub fill: Vec<FillTier>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClauseSet {
    pub name: String,
    /// All of these hold...
    pub when: Vec<Clause>,
    /// ...and none of these.
    #[serde(default)]
    pub unless: Vec<Clause>,
}

/// A population of interchangeable cells (Kenyon cells) kept as `fraction`
/// of each cell type, chosen by a hash of the id (deterministic). Each kept
/// cell stands for cells / kept of its type: its outgoing synapses are
/// multiplied by that ratio, so its targets receive the population's total
/// drive; its inputs keep their counts (every kept cell keeps all of them).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subsample {
    pub name: String,
    pub type_prefixes: Vec<String>,
    pub fraction: f64,
    #[serde(default)]
    pub why: String,
}

/// One fill tier: up to `budget` cells of `super_classes`, chosen over
/// `rounds` rounds by the synapses (edges of at least `min_count`) they
/// exchange with the cells selected so far (`couple_to = "any"`), only
/// the synapses they make onto the output MNs (`"outputs"`: premotor cells),
/// or the synapses they exchange with the visual projection neurons
/// (`"vision"`: the central targets and sources of LC/LPLC cells).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FillTier {
    pub name: String,
    pub super_classes: Vec<String>,
    pub budget: usize,
    #[serde(default = "couple_any")]
    pub couple_to: String,
    #[serde(default = "five")]
    pub min_count: u32,
    #[serde(default = "three")]
    pub rounds: usize,
}

fn type_fields_default() -> Vec<String> {
    vec!["cell_type".into()]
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

fn couple_any() -> String {
    "any".into()
}

fn five() -> u32 {
    5
}
fn three() -> usize {
    3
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
    /// Channel groups left out (prefix match on `group`), each with its reason
    /// in the report.
    #[serde(default)]
    pub exclude_groups: Vec<String>,
    #[serde(default)]
    pub exclude_reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioEdges {
    pub min_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BioDynamics {
    /// Weight per synapse (runner current units).
    pub scale: f64,
    pub izh_preset: String,
    /// Feed the runner's morphology (axon/dendrite delays from positions).
    pub use_morphology: bool,
    /// Long-term plasticity of the imported synapses (D54). Off: the
    /// runtime clamps learning synapses at |w| <= 1 (`STDPParams`, not set
    /// by the snapshot), and a synapse above that bound can only be
    /// depressed, so plasticity ratchets every edge of more than 20 synapses
    /// (count x 0.05 > 1) down towards the bound and flattens the
    /// connectome. Growth stays on: newborn cells and their synapses are how
    /// these networks change by experience until the bound covers them.
    pub plasticity_enabled: bool,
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

/// A named pathway whose retention is reported: consecutive stages, each a
/// set of cell types (or clauses).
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
        let c: BioConfig = toml::from_str(text).context("bio config")?;
        if c.schema_version != 1 {
            bail!(
                "bio config schema_version {} (1 expected)",
                c.schema_version
            );
        }
        if c.dynamics.scale <= 0.0 {
            bail!("dynamics.scale must be positive");
        }
        for s in &c.selection.subsample {
            if !(s.fraction > 0.0 && s.fraction <= 1.0) {
                bail!("subsample {}: fraction must be in (0, 1]", s.name);
            }
        }
        for t in &c.selection.fill {
            if !matches!(t.couple_to.as_str(), "any" | "outputs" | "vision") {
                bail!(
                    "fill tier {}: couple_to {:?} (any, outputs or vision)",
                    t.name,
                    t.couple_to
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
            .unwrap_or(1.0)
    }
}

// --------------------------------------------------------------- selection

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Role {
    Input,
    Hidden,
    Output,
}

pub struct Selection {
    /// Dataset index -> (role, position in that role). Inputs are the
    /// afferent neurons (members); the network's sensory nodes are channels.
    pub role: HashMap<u32, (Role, u32)>,
    pub inputs: Vec<u32>,
    /// Per member: the channels it feeds and its share (1 / channels fed).
    pub member_ch: Vec<Vec<(u32, f64)>>,
    /// Network sensory nodes: (label, group index).
    pub channels: Vec<(String, usize)>,
    pub groups: Vec<ChannelGroup>,
    /// Groups left out of this body and why.
    pub groups_skipped: BTreeMap<String, String>,
    pub hidden: Vec<u32>,
    pub hidden_reason: Vec<&'static str>,
    /// Cells added by each fill tier.
    pub tier_added: Vec<(String, usize)>,
    pub outputs: Vec<u32>,
    pub output_map: Vec<MnMap>,
    pub excluded: BTreeMap<String, u64>,
    /// Cells left out by a subsample (never added by a later rule or tier).
    pub blocked: HashSet<u32>,
    /// Coarse-graining gain of a cell's outgoing synapses (kept optic-lobe
    /// columns, subsampled populations).
    pub pre_gain: HashMap<u32, f64>,
    /// Optic-lobe column cells (and routed photoreceptors): synapses between
    /// two of them keep their counts.
    pub columnar: HashSet<u32>,
    /// Topology type name for cells with their own neuron type (graded).
    pub type_override: HashMap<u32, String>,
    pub vision_proj: HashSet<u32>,
    /// R1-R6 channels: (channel, side, kept column).
    pub r16: Vec<(u32, usize, usize)>,
    pub vision: Option<vision::Plan>,
    pub subsampled: Vec<Value>,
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

fn select(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    bref: &BancRef,
    groups: Vec<ChannelGroup>,
) -> Result<Selection> {
    let xref = &bref.xref;
    let eligible = |n: &Neuron| !cfg.selection.proofread_only || n.proofread;
    let mut sel = Selection {
        role: HashMap::new(),
        inputs: Vec::new(),
        member_ch: Vec::new(),
        channels: Vec::new(),
        groups,
        groups_skipped: BTreeMap::new(),
        hidden: Vec::new(),
        hidden_reason: Vec::new(),
        tier_added: Vec::new(),
        outputs: Vec::new(),
        output_map: Vec::new(),
        excluded: BTreeMap::new(),
        blocked: HashSet::new(),
        pre_gain: HashMap::new(),
        columnar: HashSet::new(),
        type_override: HashMap::new(),
        vision_proj: HashSet::new(),
        r16: Vec::new(),
        vision: None,
        subsampled: Vec::new(),
    };
    let bump = |m: &mut BTreeMap<String, u64>, k: String| *m.entry(k).or_default() += 1;

    // 1. Outputs: MNs whose effector the body has. Cells with a motor
    //    super class that synapse onto MN axons rather than muscle (PSI)
    //    join the hidden layer instead.
    let mut peripheral_interneurons: Vec<u32> = Vec::new();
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
        if !eligible(n) {
            bump(&mut sel.excluded, "motor: not proofread".into());
            continue;
        }
        if !cfg.selection.output_effectors.contains(&eff) {
            bump(
                &mut sel.excluded,
                format!("motor: no body effector ({eff})"),
            );
            continue;
        }
        let mut nn = n.clone();
        nn.body_part_effector = Some(eff.clone());
        let side = resolve_side(n, bref);
        let m = fly_motor::map_mn(&nn, x.target.as_deref(), x.cell_type.as_deref(), &side);
        if m.effector == "none" && m.action.starts_with("PSI") {
            peripheral_interneurons.push(i as u32);
            continue;
        }
        if m.effector == "none" {
            bump(&mut sel.excluded, format!("motor: {}", m.action));
            continue;
        }
        sel.role
            .insert(i as u32, (Role::Output, sel.outputs.len() as u32));
        sel.outputs.push(i as u32);
        sel.output_map.push(m);
    }

    // 2. Inputs: one sensory node per contract channel. Groups with the same
    //    selector share one pool of afferents; a pool's neurons (sorted by id)
    //    are dealt round-robin to its channels. A pool with fewer neurons than
    //    channels lets channels share a neuron, each with a share of its
    //    synapses, so the pool's total drive is unchanged.
    //    With [vision], the eye groups keep the channels of the kept optic-lobe
    //    columns' ommatidia, and each R7/R8 drives the channel of its column.
    let sensory: Vec<u32> = (0..ds.neurons.len() as u32)
        .filter(|&i| ds.neurons[i as usize].super_class.starts_with("sensory"))
        .collect();
    // eye group -> (side, receptor), and the photoreceptor candidates
    let eye_group = |g: &ChannelGroup| -> Option<(usize, &'static str)> {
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
    };
    let mut receptor_of: HashMap<u32, &'static str> = HashMap::new();
    if let Some(vc) = &cfg.vision {
        for g in &sel.groups {
            let Some((_, rec)) = eye_group(g) else {
                continue;
            };
            if rec == "r16" {
                continue;
            }
            let Some(selector) = g.selector(ds.kind) else {
                continue;
            };
            for &i in &sensory {
                let n = &ds.neurons[i as usize];
                if eligible(n) && selector.matches(n) {
                    receptor_of.entry(i).or_insert(rec);
                }
            }
        }
        let mut extras: Vec<u32> = receptor_of.keys().copied().collect();
        extras.sort_by_key(|&i| ds.neurons[i as usize].id);
        let plan = vision::plan(vc, ds, es, &cfg.selection.type_fields, &eligible, &extras)?;
        eprintln!(
            "[bio] vision: {} + {} kept columns, {} columnar cells, {} projection cells, {} photoreceptors routed",
            plan.kept[0].len(),
            plan.kept[1].len(),
            plan.columnar.len(),
            plan.projection.len(),
            plan.extra_kept.len()
        );
        sel.vision = Some(plan);
    }
    // (side, ommatidium, receptor) -> channel
    let mut eye_ch: HashMap<(usize, usize, &'static str), u32> = HashMap::new();
    let mut pools: Vec<(String, Vec<u32>)> = Vec::new(); // (selector key, channel ids)
    let mut pool_sel: Vec<channels::Selector> = Vec::new();
    for (gi, g) in sel.groups.iter().enumerate() {
        if let (Some(plan), Some((side, rec))) = (&sel.vision, eye_group(g)) {
            if g.sex != "both" && g.sex != cfg.channels.sex {
                sel.groups_skipped
                    .insert(g.group.clone(), format!("{} body only", g.sex));
                continue;
            }
            let kept: HashSet<usize> = plan.kept[side].iter().map(|k| k.omm).collect();
            for (omm, l) in g.labels.iter().enumerate() {
                if kept.contains(&omm) {
                    eye_ch.insert((side, omm, rec), sel.channels.len() as u32);
                    sel.channels.push((l.clone(), gi));
                }
            }
            continue;
        }
        if let Some(p) = cfg
            .channels
            .exclude_groups
            .iter()
            .find(|p| g.group.starts_with(p.as_str()))
        {
            sel.groups_skipped.insert(
                g.group.clone(),
                format!("excluded ({p}*): {}", cfg.channels.exclude_reason),
            );
            continue;
        }
        if g.sex != "both" && g.sex != cfg.channels.sex {
            sel.groups_skipped
                .insert(g.group.clone(), format!("{} body only", g.sex));
            continue;
        }
        let first = sel.channels.len() as u32;
        for l in &g.labels {
            sel.channels.push((l.clone(), gi));
        }
        let ids: Vec<u32> = (first..sel.channels.len() as u32).collect();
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
    let mut taken: HashSet<u32> = HashSet::new();
    if let Some(plan) = &sel.vision {
        // R7/R8 of kept columns: one channel each, the full synapse count.
        let mut routed: Vec<(u32, u32)> = Vec::new();
        for (&i, &rec) in &receptor_of {
            let Some(&(side, k)) = plan.extra_kept.get(&i) else {
                continue;
            };
            let omm = plan.kept[side][k].omm;
            if let Some(&ch) = eye_ch.get(&(side, omm, rec)) {
                routed.push((i, ch));
            }
        }
        routed.sort_by_key(|&(i, _)| ds.neurons[i as usize].id);
        for (i, ch) in routed {
            taken.insert(i);
            sel.role.insert(i, (Role::Input, sel.inputs.len() as u32));
            sel.inputs.push(i);
            sel.member_ch.push(vec![(ch, 1.0)]);
            sel.columnar.insert(i);
            if let Some(g) = plan.gain(i) {
                sel.pre_gain.insert(i, g);
            }
        }
        for &i in receptor_of.keys() {
            if !taken.contains(&i) {
                taken.insert(i);
                let why = if plan.extra_kept.contains_key(&i) {
                    "vision: photoreceptor channel not in the contract"
                } else {
                    "vision: photoreceptor of a column not kept (or without a column)"
                };
                bump(&mut sel.excluded, why.into());
            }
        }
        for (side, ks) in plan.kept.iter().enumerate() {
            for (k, kc) in ks.iter().enumerate() {
                if let Some(&ch) = eye_ch.get(&(side, kc.omm, "r16")) {
                    sel.r16.push((ch, side, k));
                }
            }
        }
    }
    for (p, (_, chans)) in pools.iter().enumerate() {
        let mut members: Vec<u32> = sensory
            .iter()
            .copied()
            .filter(|i| !taken.contains(i))
            .filter(|&i| {
                let n = &ds.neurons[i as usize];
                eligible(n) && pool_sel[p].matches(n)
            })
            .collect();
        members.sort_by_key(|&i| ds.neurons[i as usize].id);
        if members.is_empty() {
            continue;
        }
        let mut feeds: Vec<Vec<u32>> = vec![Vec::new(); members.len()];
        if members.len() >= chans.len() {
            for (j, f) in feeds.iter_mut().enumerate() {
                f.push(chans[j % chans.len()]);
            }
        } else {
            for (k, &c) in chans.iter().enumerate() {
                feeds[k % members.len()].push(c);
            }
        }
        for (j, &i) in members.iter().enumerate() {
            taken.insert(i);
            let share = 1.0 / feeds[j].len() as f64;
            sel.role.insert(i, (Role::Input, sel.inputs.len() as u32));
            sel.inputs.push(i);
            sel.member_ch
                .push(feeds[j].iter().map(|&c| (c, share)).collect());
        }
    }
    for &i in &sensory {
        if taken.contains(&i) {
            continue;
        }
        let n = &ds.neurons[i as usize];
        let why = if eligible(n) {
            format!(
                "sensory: no body channel ({})",
                n.cell_class.as_deref().unwrap_or("unannotated")
            )
        } else {
            "sensory: not proofread".to_string()
        };
        bump(&mut sel.excluded, why);
    }

    // 3. Hidden core: whole super classes and named types.
    let add_hidden = |sel: &mut Selection, i: u32, why: &'static str| {
        if sel.role.contains_key(&i) {
            return;
        }
        sel.role.insert(i, (Role::Hidden, sel.hidden.len() as u32));
        sel.hidden.push(i);
        sel.hidden_reason.push(why);
    };
    for &i in &peripheral_interneurons {
        add_hidden(&mut sel, i, "peripheral_interneuron");
    }
    // Optic lobe: the kept columns' cells (with their coarse-graining gain)
    // and every projection neuron.
    if let Some(plan) = sel.vision.take() {
        let mut col: Vec<(u32, f64)> = plan
            .columnar
            .keys()
            .map(|&i| (i, plan.gain(i).unwrap_or(1.0)))
            .collect();
        col.sort_by_key(|&(i, _)| ds.neurons[i as usize].id);
        for (i, g) in col {
            add_hidden(&mut sel, i, "vision_column");
            sel.columnar.insert(i);
            sel.pre_gain.insert(i, g);
            if let Some(t) = plan.graded.get(&i) {
                sel.type_override.insert(i, t.clone());
            }
        }
        for &i in &plan.projection {
            add_hidden(&mut sel, i, "vision_projection");
            sel.vision_proj.insert(i);
        }
        sel.vision = Some(plan);
    }
    // Subsampled populations (Kenyon cells): a fraction of each type.
    for rule in &cfg.selection.subsample {
        let mut by_type: BTreeMap<String, Vec<u32>> = BTreeMap::new();
        for (i, n) in ds.neurons.iter().enumerate() {
            if !eligible(n) || n.super_class.starts_with("sensory") || n.super_class == "motor" {
                continue;
            }
            let Some(t) = n.cell_type.as_deref() else {
                continue;
            };
            if rule.type_prefixes.iter().any(|p| t.starts_with(p.as_str())) {
                by_type.entry(t.to_string()).or_default().push(i as u32);
            }
        }
        let (mut all, mut kept_n) = (0usize, 0usize);
        let mut per_type = BTreeMap::new();
        for (t, mut cells) in by_type {
            // deterministic pseudo-random order: a hash of the id
            cells.sort_by_key(|&i| {
                (
                    ds.neurons[i as usize]
                        .id
                        .wrapping_mul(0x9E37_79B9_7F4A_7C15),
                    ds.neurons[i as usize].id,
                )
            });
            let n = cells.len();
            let k = ((n as f64 * rule.fraction).round() as usize).clamp(1, n);
            let gain = n as f64 / k as f64;
            for (j, &i) in cells.iter().enumerate() {
                if j < k && !sel.role.contains_key(&i) {
                    add_hidden(&mut sel, i, "subsample");
                    sel.pre_gain.insert(i, gain);
                } else if j >= k && !sel.role.contains_key(&i) {
                    sel.blocked.insert(i);
                }
            }
            all += n;
            kept_n += k;
            per_type.insert(t, json!([n, k]));
        }
        sel.subsampled.push(json!({"name": rule.name, "fraction": rule.fraction, "cells": all,
                                   "kept": kept_n, "per_type_cells_kept": per_type, "why": rule.why}));
    }
    for (i, n) in ds.neurons.iter().enumerate() {
        if !eligible(n)
            || n.super_class.starts_with("sensory")
            || n.super_class == "motor"
            || sel.blocked.contains(&(i as u32))
        {
            continue;
        }
        if cfg.selection.hidden_super_classes.contains(&n.super_class) {
            add_hidden(&mut sel, i as u32, "super_class");
        } else if has_type(n, &cfg.selection.type_fields, &cfg.selection.hidden_types) {
            add_hidden(&mut sel, i as u32, "named_type");
        } else if n.cell_type.as_deref().is_some_and(|t| {
            cfg.selection
                .hidden_type_prefixes
                .iter()
                .any(|p| t.starts_with(p.as_str()))
        }) {
            add_hidden(&mut sel, i as u32, "named_type_prefix");
        } else if cfg.selection.hidden_when.iter().any(|cs| {
            !cs.when.is_empty()
                && cs.when.iter().all(|c| c.matches(n))
                && !cs.unless.iter().any(|c| c.matches(n))
        }) {
            add_hidden(&mut sel, i as u32, "annotation");
        }
    }

    // 4. Fill tiers: cells by synapses exchanged with the selection.
    for tier in &cfg.selection.fill {
        let budget = tier.budget;
        let rounds = tier.rounds.max(1);
        let mut added = 0usize;
        for r in 0..rounds {
            let want = (budget - added).div_ceil(rounds - r);
            if want == 0 {
                break;
            }
            let mut score: HashMap<u32, u64> = HashMap::new();
            for e in 0..es.len() {
                let c = es.count[e];
                if c < tier.min_count {
                    continue;
                }
                let (a, b) = (es.pre[e], es.post[e]);
                let (ra, rb) = (sel.role.get(&a), sel.role.get(&b));
                let cand = match (tier.couple_to.as_str(), ra, rb) {
                    ("outputs", None, Some((Role::Output, _))) => a,
                    ("outputs", _, _) => continue,
                    ("vision", Some(_), None) if sel.vision_proj.contains(&a) => b,
                    ("vision", None, Some(_)) if sel.vision_proj.contains(&b) => a,
                    ("vision", _, _) => continue,
                    (_, Some(_), None) => b,
                    (_, None, Some(_)) => a,
                    _ => continue,
                };
                let n = &ds.neurons[cand as usize];
                if !eligible(n)
                    || !tier.super_classes.contains(&n.super_class)
                    || sel.blocked.contains(&cand)
                {
                    continue;
                }
                *score.entry(cand).or_default() += c as u64;
            }
            let mut v: Vec<(u32, u64)> = score.into_iter().collect();
            v.sort_by(|a, b| {
                b.1.cmp(&a.1).then(
                    ds.neurons[a.0 as usize]
                        .id
                        .cmp(&ds.neurons[b.0 as usize].id),
                )
            });
            for (i, _) in v.into_iter().take(want) {
                add_hidden(&mut sel, i, "coupling_fill");
                added += 1;
            }
        }
        sel.tier_added.push((tier.name.clone(), added));
    }
    Ok(sel)
}

/// A BANC MN matched to a male CNS type (BANC `malecns_cell_type`).
#[derive(Debug, Clone, Default)]
struct Xref {
    target: Option<String>,
    cell_type: Option<String>,
    effector: Option<String>,
}

type XrefMap = HashMap<String, Xref>;

// ---------------------------------------------------------------- edges

#[derive(Default, Serialize, Clone)]
struct EdgeTally {
    edges: u64,
    synapses: u64,
}

impl EdgeTally {
    fn add(&mut self, c: u32) {
        self.edges += 1;
        self.synapses += c as u64;
    }
}

/// Kept edges as (post, pre) within each matrix, with signed weights.
struct Matrices {
    w_in: HashMap<(u32, u32), f64>,
    w_rec: HashMap<(u32, u32), f64>,
    w_out: HashMap<(u32, u32), f64>,
    tally: BTreeMap<&'static str, EdgeTally>,
    /// Per output MN: (all input synapses, kept, from sensory direct, below min).
    mn_in: Vec<[u64; 4]>,
    /// Per output MN: interneuron (non-sensory) input synapses (all, kept).
    mn_in_premotor: Vec<[u64; 2]>,
    /// Per hidden cell: all input synapses and kept.
    hid_in: Vec<[u64; 2]>,
    /// Per hidden cell: kept input synapses times the coarse-graining gain,
    /// all and from kept columnar cells.
    hid_in_eff: Vec<[f64; 2]>,
    /// Vision projection neurons: dataset input synapses by (projection
    /// type, presynaptic cell type), and how many of them were kept.
    proj_in_by_pre: HashMap<(String, String), [u64; 2]>,
    /// Per input member: kept outgoing edges.
    member_out: Vec<u64>,
    /// Sensory -> hidden entries whose afferents cancel (see `build_matrices`).
    w_in_cancelled: usize,
}

fn build_matrices(cfg: &BioConfig, ds: &Dataset, es: &EdgeStore, sel: &Selection) -> Matrices {
    let mut m = Matrices {
        w_in: HashMap::new(),
        w_rec: HashMap::new(),
        w_out: HashMap::new(),
        tally: BTreeMap::new(),
        mn_in: vec![[0; 4]; sel.outputs.len()],
        mn_in_premotor: vec![[0; 2]; sel.outputs.len()],
        hid_in: vec![[0; 2]; sel.hidden.len()],
        hid_in_eff: vec![[0.0; 2]; sel.hidden.len()],
        proj_in_by_pre: HashMap::new(),
        member_out: vec![0; sel.inputs.len()],
        w_in_cancelled: 0,
    };
    let min = cfg.edges.min_count;
    let scale = cfg.dynamics.scale;
    let proj_type: HashMap<u32, String> = match &cfg.vision {
        Some(vc) => sel
            .vision_proj
            .iter()
            .filter_map(|&i| {
                crate::vision::type_in(
                    &ds.neurons[i as usize],
                    &cfg.selection.type_fields,
                    &vc.projection_types,
                )
                .map(|t| (i, t))
            })
            .collect(),
        None => HashMap::new(),
    };
    for e in 0..es.len() {
        let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
        let ra = sel.role.get(&a).copied();
        let rb = sel.role.get(&b).copied();
        if let Some(pt) = proj_type.get(&b) {
            let pre_t = ds.neurons[a as usize]
                .cell_type
                .clone()
                .unwrap_or_else(|| "(untyped)".into());
            let kept = ra.is_some() && c >= min;
            let slot = m.proj_in_by_pre.entry((pt.clone(), pre_t)).or_default();
            slot[0] += c as u64;
            if kept {
                slot[1] += c as u64;
            }
        }
        let pre_sensory = ds.neurons[a as usize].super_class.starts_with("sensory");
        // Input accounting for MNs and hidden cells (every presynaptic cell).
        if let Some((Role::Output, k)) = rb {
            m.mn_in[k as usize][0] += c as u64;
            if !pre_sensory {
                m.mn_in_premotor[k as usize][0] += c as u64;
            }
        }
        if let Some((Role::Hidden, k)) = rb {
            m.hid_in[k as usize][0] += c as u64;
        }
        let (Some((rpa, ia)), Some((rpb, ib))) = (ra, rb) else {
            m.tally.entry("endpoint_not_selected").or_default().add(c);
            continue;
        };
        if c < min {
            m.tally.entry("below_min_count").or_default().add(c);
            if rpb == Role::Output {
                m.mn_in[ib as usize][3] += c as u64;
            }
            continue;
        }
        // Coarse graining: a kept column's (or subsample's) cell stands for
        // several; its synapses onto cells outside the column circuit carry
        // all of theirs.
        let gain = if sel.columnar.contains(&a) && sel.columnar.contains(&b) {
            1.0
        } else {
            sel.pre_gain.get(&a).copied().unwrap_or(1.0)
        };
        let w = c as f64 * scale * gain * cfg.sign(ds.neurons[a as usize].nt.as_deref());
        match (rpa, rpb) {
            (Role::Input, Role::Hidden) => {
                for &(ch, share) in &sel.member_ch[ia as usize] {
                    *m.w_in.entry((ib, ch)).or_default() += w * share;
                }
                m.member_out[ia as usize] += 1;
                m.tally.entry("kept_sensory_to_hidden").or_default().add(c);
                m.hid_in[ib as usize][1] += c as u64;
                m.hid_in_eff[ib as usize][0] += c as f64 * gain;
            }
            (Role::Hidden, Role::Hidden) => {
                *m.w_rec.entry((ib, ia)).or_default() += w;
                m.tally.entry("kept_hidden_to_hidden").or_default().add(c);
                m.hid_in[ib as usize][1] += c as u64;
                m.hid_in_eff[ib as usize][0] += c as f64 * gain;
                if sel.columnar.contains(&a) {
                    m.hid_in_eff[ib as usize][1] += c as f64 * gain;
                }
            }
            (Role::Hidden, Role::Output) => {
                *m.w_out.entry((ib, ia)).or_default() += w;
                m.tally.entry("kept_hidden_to_mn").or_default().add(c);
                m.mn_in[ib as usize][1] += c as u64;
                m.mn_in_premotor[ib as usize][1] += c as u64;
            }
            (Role::Input, Role::Output) => {
                m.tally
                    .entry("dropped_sensory_to_mn_no_slot")
                    .or_default()
                    .add(c);
                m.mn_in[ib as usize][2] += c as u64;
            }
            (_, Role::Input) => {
                m.tally
                    .entry("dropped_onto_sensory_input")
                    .or_default()
                    .add(c);
            }
            (Role::Output, _) => {
                m.tally
                    .entry("dropped_mn_central_output")
                    .or_default()
                    .add(c);
            }
        }
    }
    // R1-R6 (reconstruction, D43): each kept column's R1-R6 channel drives
    // its own lamina cells with the per-terminal template x terminals.
    if let (Some(vc), Some(plan)) = (&cfg.vision, &sel.vision) {
        let sign = cfg.sign(Some(vc.r16_transmitter.as_str()));
        for &(ch, side, k) in &sel.r16 {
            let col = &plan.kept[side][k];
            for (ty, syn) in &vc.r16_template {
                let Some(cell) = col.cells.get(ty) else {
                    continue;
                };
                let Some(&(Role::Hidden, ib)) = sel.role.get(cell) else {
                    continue;
                };
                let total = syn * vc.r16_terminals;
                *m.w_in.entry((ib, ch)).or_default() += total * scale * sign;
                m.tally
                    .entry("synthetic_r16_to_lamina")
                    .or_default()
                    .add(total.round() as u32);
            }
        }
    }
    // A channel pools several afferents, and excitatory and inhibitory
    // afferents of one channel can cancel onto a target: the sum is then zero
    // or rounding noise (|w| ~ 1e-17) that the runtime reads as no synapse.
    // Drop those entries so the file holds only synapses with an effect.
    let before = m.w_in.len();
    m.w_in.retain(|_, w| w.abs() > 1e-9);
    m.w_in_cancelled = before - m.w_in.len();
    m
}

// ------------------------------------------------------------- positions

fn normalise_positions(ds: &Dataset, cells: &[u32]) -> Vec<[f64; 3]> {
    // Missing positions: centroid of cells of the same super class.
    let mut by_class: HashMap<&str, ([f64; 3], u64)> = HashMap::new();
    for &i in cells {
        let n = &ds.neurons[i as usize];
        if let Some(p) = n.position_nm {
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
    let raw: Vec<[f64; 3]> = cells
        .iter()
        .map(|&i| {
            let n = &ds.neurons[i as usize];
            n.position_nm.unwrap_or_else(|| {
                let base = by_class
                    .get(n.super_class.as_str())
                    .map(|(s, c)| mean(*s, *c))
                    .unwrap_or(g);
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
    raw.iter()
        .map(|p| {
            [
                (p[0] - mid[0]) / span * 1.9,
                (p[1] - mid[1]) / span * 1.9,
                (p[2] - mid[2]) / span * 1.9,
            ]
        })
        .collect()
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

fn type_of(n: &Neuron, role: Role) -> String {
    match role {
        Role::Input => "Sensory".into(),
        Role::Output => "Motor".into(),
        Role::Hidden => {
            // Aminergic cells carry their transmitter in the type name so the
            // runner's neuromodulation (`classify_modulatory_cell`) releases it.
            if let Some(nt @ ("dopamine" | "serotonin" | "octopamine" | "tyramine")) =
                n.nt.as_deref()
            {
                format!("Neuromodulatory:{nt}")
            } else {
                match n.super_class.as_str() {
                    "descending" => "Descending".into(),
                    "ascending" => "Ascending".into(),
                    // PSI: a motor-class VNC cell that synapses onto MN axons.
                    "ventral_nerve_cord_intrinsic" | "motor" => "VNCInterneuron".into(),
                    _ => "BrainInterneuron".into(),
                }
            }
        }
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

// -------------------------------------------------------------- writing

fn write_dense<W: Write>(
    w: &mut W,
    rows: usize,
    cols: usize,
    entries: &HashMap<(u32, u32), f64>,
) -> Result<()> {
    // Row-major (post, pre). Sort the sparse entries once.
    let mut v: Vec<(&(u32, u32), &f64)> = entries.iter().collect();
    v.sort_by_key(|(k, _)| **k);
    write!(w, "{{\"rows\":{rows},\"cols\":{cols},\"data\":[")?;
    let mut it = v.into_iter().peekable();
    let mut first = true;
    for r in 0..rows {
        for c in 0..cols {
            if !first {
                w.write_all(b",")?;
            }
            first = false;
            match it.peek() {
                Some((k, val)) if k.0 as usize == r && k.1 as usize == c => {
                    let x = **val;
                    // Shortest round-trip form.
                    write!(w, "{x}")?;
                    it.next();
                }
                _ => w.write_all(b"0")?,
            }
        }
    }
    w.write_all(b"]}")?;
    Ok(())
}

pub struct BioOutput {
    pub report: Value,
    pub labels: Value,
    pub tables: Vec<(String, String)>,
}

/// Run the import and stream the snapshot to `out`.
pub fn run(cfg: &BioConfig, src: &Sources, out: &Path) -> Result<BioOutput> {
    let t0 = std::time::Instant::now();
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
    let bref = match src.xref_banc {
        Some(p) => banc_xref(p)?,
        None => BancRef::default(),
    };
    eprintln!(
        "[bio] loaded {} neurons, {} edges in {:.1}s",
        ds.neurons.len(),
        es.len(),
        t0.elapsed().as_secs_f64()
    );
    let groups = channels::load(src.channels)?;
    let sel = select(cfg, &ds, &es, &bref, groups)?;
    let mats = build_matrices(cfg, &ds, &es, &sel);
    let (s, h, o) = (sel.channels.len(), sel.hidden.len(), sel.outputs.len());
    let members = sel.inputs.len();
    eprintln!("[bio] selected channels {s} ({members} afferents), hidden {h}, outputs {o}");

    // Kept targets per channel. A channel that drives nothing stays in the
    // network (its device keeps its node) and is reported.
    let mut input_out: Vec<u64> = vec![0; s];
    for (&(_, ch), _) in mats.w_in.iter() {
        input_out[ch as usize] += 1;
    }

    // Positions and topology. A channel sits at the centroid of its
    // afferents' entry points (the sensory centroid when it has none).
    let mut all: Vec<u32> = Vec::with_capacity(members + h + o);
    all.extend(&sel.hidden);
    all.extend(&sel.inputs);
    all.extend(&sel.outputs);
    let pos = normalise_positions(&ds, &all);
    let mut ch_pos: Vec<([f64; 3], f64)> = vec![([0.0; 3], 0.0); s];
    for (j, feeds) in sel.member_ch.iter().enumerate() {
        for &(ch, _) in feeds {
            let e = &mut ch_pos[ch as usize];
            for (acc, x) in e.0.iter_mut().zip(pos[h + j]) {
                *acc += x;
            }
            e.1 += 1.0;
        }
    }
    let mut sens_c = [0.0; 3];
    for j in 0..members {
        for k in 0..3 {
            sens_c[k] += pos[h + j][k] / members.max(1) as f64;
        }
    }
    let node = |k: usize, i: u32, role: Role| -> Value {
        let n = &ds.neurons[i as usize];
        let ty = match (role, sel.type_override.get(&i)) {
            (Role::Hidden, Some(t)) => t.clone(),
            _ => type_of(n, role),
        };
        json!({"x": pos[k][0], "y": pos[k][1], "z": pos[k][2], "layer": 0,
               "region_name": region_of(n), "type_name": ty})
    };
    let topo_hidden: Vec<Value> = sel
        .hidden
        .iter()
        .enumerate()
        .map(|(k, &i)| node(k, i, Role::Hidden))
        .collect();
    let topo_sensory: Vec<Value> = ch_pos
        .iter()
        .map(|(p, c)| {
            let p = if *c > 0.0 {
                [p[0] / c, p[1] / c, p[2] / c]
            } else {
                sens_c
            };
            json!({"x": p[0], "y": p[1], "z": p[2], "layer": 0,
                   "region_name": "sensory", "type_name": "Sensory"})
        })
        .collect();
    let topo_out: Vec<Value> = sel
        .outputs
        .iter()
        .enumerate()
        .map(|(k, &i)| node(h + members + k, i, Role::Output))
        .collect();

    // Brain regions: per-region ellipsoids from the selected cells (2 sd).
    let mut reg: BTreeMap<&'static str, Vec<[f64; 3]>> = BTreeMap::new();
    for (k, &i) in all.iter().enumerate() {
        reg.entry(region_of(&ds.neurons[i as usize]))
            .or_default()
            .push(pos[k]);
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
    // Non-spiking optic-lobe column cells (vision.graded): graded membrane,
    // release from the tonic resting potential.
    if let Some(vc) = &cfg.vision {
        for g in &vc.graded {
            neuron_types.push(json!({"name": g.name, "bio_params": {
                "izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0,
                "graded_enabled": true, "graded_tau_ms": g.tau_ms,
                "graded_release_max_hz": g.release_max_hz,
                "graded_release_v_half_mv": -50.0, "graded_release_slope_mv": 5.0,
                "tonic_current": g.tonic_current}}));
        }
    }
    let newborn = "Growth:newborn";
    neuron_types.push(json!({"name": newborn, "bio_params": {
        "izh_preset": cfg.dynamics.izh_preset, "synaptic_gain": 1.0,
        "graded_enabled": true, "graded_tau_ms": 30.0, "graded_release_max_hz": 20.0,
        "graded_release_v_half_mv": -50.0, "graded_release_slope_mv": 5.0}}));

    let total = (s + h + o) as f64;
    let max_total = (total * (1.0 + cfg.growth.headroom_fraction)).ceil() as u64;
    let net = json!({
        "num_sensory_neurons": s,
        "num_hidden_layers": 1,
        "num_hidden_per_layer_initial": h,
        "num_output_neurons": o,
        "io_channels_are_biological": true,
        "max_total_neurons": max_total,
        "sensory_target_layer": 0,
        "output_source_layer": 0,
        "max_layers": 1,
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
        // The connectome fixes each synapse's sign by its presynaptic cell's
        // transmitter (D38), so the network obeys Dale's law by construction.
        // The runner's Dale pass would instead read polarity from the type
        // name ("interneuron" = inhibitory, a mammalian-cortex rule) and clamp
        // every weight to the STDP bound; row scaling would pull each cell's
        // summed input towards 1.0. Both rewrite the connectome after import,
        // so both are off here (as in `scripts/aarnn_circuit.py`); the species
        // profile would otherwise supply Dale 0.82 and scaling 0.025 (D51).
        "aarnn_dale_strictness": 0.0,
        "aarnn_synaptic_scaling_strength": 0.0,
        // Developmental pruning removes a hidden cell that has had no bouton
        // for `neuron_removal_delay_ms`, counting boutons in the morphology
        // only. These networks hold their synapses in the weight matrices and
        // have no morphology (D40), so every cell reads as bouton-less and
        // from the refinement stage (80 s) the runner would delete connectome
        // cells one at a time (measured, D55). Off as in
        // `scripts/aarnn_circuit.py` until the count includes matrix synapses.
        "development_pruning_interval_ms": 1.0e12,
        "spike_io": {"profile": "drosophila", "input_strategy": "profile_default",
                     "output_strategy": "profile_default"},
    });
    let mut net = net;
    if let (Some(net), Some(off)) = (net.as_object_mut(), no_artificial_drives().as_object()) {
        net.extend(off.clone());
    }

    let input_labels: Vec<String> = sel.channels.iter().map(|(l, _)| l.clone()).collect();
    let output_labels: Vec<String> = sel
        .outputs
        .iter()
        .zip(&sel.output_map)
        .map(|(&i, m)| output_label(&ds.neurons[i as usize], m))
        .collect();
    let hidden_labels: Vec<String> = sel
        .hidden
        .iter()
        .map(|&i| {
            let n = &ds.neurons[i as usize];
            format!(
                "{}:{}:{}:{}",
                clean(region_of(n)),
                clean(n.cell_type.as_deref().unwrap_or("untyped")),
                n.side_letter(),
                n.id
            )
        })
        .collect();

    let labels = json!({
        "schema": LABEL_SCHEMA,
        "species": "drosophila_melanogaster",
        "dataset": format!("{} {}", cfg.dataset.name, cfg.dataset.version),
        "specimen": cfg.dataset.specimen,
        "licence": cfg.dataset.licence,
        "citation": cfg.dataset.citation,
        "source_files": ds.sources,
        "motor_contract": "drosophila_mn_muscles_v1",
        "sensory_contract": "drosophila_senses_v1",
        "sensory_nodes": input_labels,
        "output_nodes": output_labels,
        "hidden_nodes": hidden_labels,
        "hidden_layer_sizes": [h],
        "bio_profile": {"species": "drosophila", "dataset": cfg.dataset.name,
                        "growth3d": cfg.growth.enabled, "morphology": cfg.dynamics.use_morphology},
        "generator": format!("aarnn-connectome-import bio ({})", cfg.name),
    });

    // Stream the snapshot.
    let f = File::create(out).with_context(|| format!("create {}", out.display()))?;
    let mut w = BufWriter::with_capacity(8 << 20, f);
    write!(w, "{{\"net\":{},", serde_json::to_string(&net)?)?;
    write!(
        w,
        "\"topo\":{},",
        serde_json::to_string(
            &json!({"layers": [topo_hidden], "sensory_nodes": topo_sensory,
                                      "output_nodes": topo_out})
        )?
    )?;
    w.write_all(b"\"w_in\":")?;
    write_dense(&mut w, h, s, &mats.w_in)?;
    w.write_all(b",\"w_hh_fwd\":[],\"w_hh_bwd\":[],\"w_hh_rec\":[")?;
    write_dense(&mut w, h, h, &mats.w_rec)?;
    w.write_all(b"],\"w_out\":")?;
    write_dense(&mut w, o, h, &mats.w_out)?;
    write!(
        w,
        ",\"w_gap\":[],\"p_in\":null,\"p_fwd\":null,\"p_bwd\":null,\"p_rec\":null,\"p_out\":null,\
         \"layer_range\":null,\"rng_seed\":7,\"connectome_labels\":{}}}",
        serde_json::to_string(&labels)?
    )?;
    w.flush()?;
    drop(w);

    // ------------------------------------------------------------ reports
    let mut report = reports(cfg, &ds, &es, &sel, &mats, &input_out, max_total)?;
    if let Some(obj) = report.as_object_mut() {
        if let Some(plan) = &sel.vision {
            obj.insert("vision".into(), plan.report.clone());
        }
        if !sel.subsampled.is_empty() {
            obj.insert("subsampled".into(), json!(sel.subsampled));
        }
    }
    let tables = tables(&ds, &sel, &mats, &output_labels, &input_out);
    eprintln!("[bio] done in {:.1}s", t0.elapsed().as_secs_f64());
    Ok(BioOutput {
        report,
        labels,
        tables,
    })
}

fn quantiles(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    json!({"n": v.len(), "min": v[0], "p10": q(0.1), "median": q(0.5), "p90": q(0.9), "max": v[v.len()-1],
           "mean": v.iter().sum::<f64>() / v.len() as f64})
}

/// Distance (hops over kept edges) from every hidden cell to the nearest MN.
fn hops_to_mn(sel: &Selection, mats: &Matrices) -> Vec<u32> {
    let h = sel.hidden.len();
    let mut rev: Vec<Vec<u32>> = vec![Vec::new(); h];
    for &(post, pre) in mats.w_rec.keys() {
        rev[post as usize].push(pre);
    }
    let mut dist = vec![u32::MAX; h];
    let mut q = VecDeque::new();
    for &(_, pre) in mats.w_out.keys() {
        if dist[pre as usize] != 1 {
            dist[pre as usize] = 1;
            q.push_back(pre);
        }
    }
    while let Some(x) = q.pop_front() {
        let d = dist[x as usize];
        for &p in &rev[x as usize] {
            if dist[p as usize] == u32::MAX {
                dist[p as usize] = d + 1;
                q.push_back(p);
            }
        }
    }
    dist
}

fn reports(
    cfg: &BioConfig,
    ds: &Dataset,
    es: &EdgeStore,
    sel: &Selection,
    mats: &Matrices,
    input_out: &[u64],
    max_total: u64,
) -> Result<Value> {
    let (s, h, o) = (sel.channels.len(), sel.hidden.len(), sel.outputs.len());
    let mut by_sc: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_reason: BTreeMap<&str, u64> = BTreeMap::new();
    for (k, &i) in sel.hidden.iter().enumerate() {
        *by_sc
            .entry(ds.neurons[i as usize].super_class.clone())
            .or_default() += 1;
        *by_reason.entry(sel.hidden_reason[k]).or_default() += 1;
    }
    let mut by_eff: BTreeMap<String, u64> = BTreeMap::new();
    let mut unresolved: BTreeMap<String, u64> = BTreeMap::new();
    for m in &sel.output_map {
        *by_eff.entry(m.effector.clone()).or_default() += 1;
        if m.confidence.starts_with("unresolved") {
            *unresolved
                .entry(format!("{}: {}", m.effector, m.confidence))
                .or_default() += 1;
        }
    }
    // MN sides: muscle side (exit nerve) against soma side.
    let mut side_basis: BTreeMap<String, u64> = BTreeMap::new();
    let mut side_differs: Vec<Value> = Vec::new();
    let mut side_unresolved_by_effector: BTreeMap<String, u64> = BTreeMap::new();
    for (k, &i) in sel.outputs.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        let m = &sel.output_map[k];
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
            side_differs.push(json!({"id": n.id.to_string(), "type": n.cell_type,
                "effector": m.effector, "soma_side": n.side, "muscle_side": m.side,
                "basis": m.side_basis}));
        }
    }
    // Channels and devices. A channel group passes when at least one of its
    // channels has an afferent with a kept synapse; a device (the body part
    // that drives the groups) passes when one of its groups does.
    let mut ch_members: Vec<u64> = vec![0; s];
    let mut ch_shared: Vec<bool> = vec![false; s];
    for feeds in &sel.member_ch {
        for &(ch, share) in feeds {
            ch_members[ch as usize] += 1;
            if share < 1.0 {
                ch_shared[ch as usize] = true;
            }
        }
    }
    let mut group_rows: BTreeMap<usize, (u64, u64, u64, u64)> = BTreeMap::new();
    for (k, (_, g)) in sel.channels.iter().enumerate() {
        let e = group_rows.entry(*g).or_default();
        e.0 += 1;
        e.1 += (ch_members[k] > 0) as u64;
        e.2 += ch_members[k];
        e.3 += (input_out[k] > 0) as u64;
    }
    let mut device_pass: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut groups_failing: Vec<Value> = Vec::new();
    for (&g, &(n, with_members, afferents, driving)) in &group_rows {
        let gr = &sel.groups[g];
        let dev = gr.device_source.clone();
        let e = device_pass.entry(dev).or_default();
        e.0 += 1;
        e.1 += (driving > 0) as u64;
        if driving == 0 {
            groups_failing.push(json!({"group": gr.group, "channels": n,
                "channels_with_afferents": with_members, "afferents": afferents,
                "reason": if afferents == 0 { "no afferent selected in this dataset" }
                          else { "afferents have no kept synapse onto the network" }}));
        }
    }
    let devices_failing: Vec<&String> = device_pass
        .iter()
        .filter(|(_, (_, ok))| *ok == 0)
        .map(|(k, _)| k)
        .collect();
    let channels_driving = input_out.iter().filter(|&&x| x > 0).count();
    let channels_with_afferents = ch_members.iter().filter(|&&x| x > 0).count();
    let channels_shared = ch_shared.iter().filter(|&&x| x).count();
    let members_driving = mats.member_out.iter().filter(|&&x| x > 0).count();

    // MN retention.
    let all_ret: Vec<f64> = mats
        .mn_in
        .iter()
        .map(|r| r[1] as f64 / r[0].max(1) as f64)
        .collect();
    let pm_ret: Vec<f64> = mats
        .mn_in_premotor
        .iter()
        .map(|r| r[1] as f64 / r[0].max(1) as f64)
        .collect();
    let sens_share: Vec<f64> = mats
        .mn_in
        .iter()
        .map(|r| r[2] as f64 / r[0].max(1) as f64)
        .collect();
    let hid_ret: Vec<f64> = mats
        .hid_in
        .iter()
        .map(|r| r[1] as f64 / r[0].max(1) as f64)
        .collect();
    // Vision: input of the projection neurons and column cells by type, as
    // a fraction of their dataset input (kept; kept x coarse-graining gain;
    // from kept column cells x gain).
    let mut vis_in: BTreeMap<String, [Vec<f64>; 4]> = BTreeMap::new();
    if let Some(vc) = &cfg.vision {
        let types: Vec<String> = vc
            .projection_types
            .iter()
            .chain(&vc.columnar_types)
            .cloned()
            .collect();
        for (k, &i) in sel.hidden.iter().enumerate() {
            let n = &ds.neurons[i as usize];
            let Some(t) = crate::vision::type_in(n, &cfg.selection.type_fields, &types) else {
                continue;
            };
            if !sel.vision_proj.contains(&i) && !sel.columnar.contains(&i) {
                continue;
            }
            let all = mats.hid_in[k][0].max(1) as f64;
            let e = vis_in.entry(t).or_default();
            e[0].push(mats.hid_in[k][0] as f64);
            e[1].push(mats.hid_in[k][1] as f64 / all);
            e[2].push(mats.hid_in_eff[k][0] / all);
            e[3].push(mats.hid_in_eff[k][1] / all);
        }
    }
    let vis_in: BTreeMap<String, Value> = vis_in
        .into_iter()
        .map(|(t, [n, kept, eff, col])| {
            (
                t,
                json!({"cells": n.len(), "dataset_input_synapses": quantiles(n),
                       "kept_fraction": quantiles(kept), "kept_x_gain_fraction": quantiles(eff),
                       "from_kept_columns_x_gain_fraction": quantiles(col)}),
            )
        })
        .collect();
    let mut by_proj: BTreeMap<String, Vec<(String, [u64; 2])>> = BTreeMap::new();
    for ((pt, pre), n) in &mats.proj_in_by_pre {
        by_proj
            .entry(pt.clone())
            .or_default()
            .push((pre.clone(), *n));
    }
    let proj_in_by_pre: BTreeMap<String, Value> = by_proj
        .into_iter()
        .map(|(pt, mut v)| {
            let total: u64 = v.iter().map(|x| x.1[0]).sum();
            let kept: u64 = v.iter().map(|x| x.1[1]).sum();
            v.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then(a.0.cmp(&b.0)));
            let top: Vec<Value> = v
                .iter()
                .take(15)
                .map(|(t, n)| {
                    json!({"pre_type": t, "share": n[0] as f64 / total.max(1) as f64,
                           "kept_share": n[1] as f64 / total.max(1) as f64})
                })
                .collect();
            (
                pt,
                json!({"synapses": total, "kept_share": kept as f64 / total.max(1) as f64,
                       "top_presynaptic_types": top}),
            )
        })
        .collect();
    let mut ret_by_eff: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (k, m) in sel.output_map.iter().enumerate() {
        ret_by_eff
            .entry(m.effector.clone())
            .or_default()
            .push(pm_ret[k]);
    }
    let ret_by_eff: BTreeMap<String, Value> = ret_by_eff
        .into_iter()
        .map(|(k, v)| (k, quantiles(v)))
        .collect();

    // DN paths.
    let dist = hops_to_mn(sel, mats);
    let mut dn_total = 0u64;
    let mut dn_path = 0u64;
    let mut dn_hops: BTreeMap<u32, u64> = BTreeMap::new();
    let mut dn_without: Vec<Value> = Vec::new();
    for (k, &i) in sel.hidden.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        if n.super_class != "descending" {
            continue;
        }
        dn_total += 1;
        if dist[k] != u32::MAX {
            dn_path += 1;
            *dn_hops.entry(dist[k]).or_default() += 1;
        } else {
            dn_without.push(json!({"id": n.id.to_string(), "type": n.cell_type, "side": n.side}));
        }
    }
    let hidden_reach = dist.iter().filter(|d| **d != u32::MAX).count();

    // Pathways.
    let pathways: Vec<Value> = cfg
        .pathways
        .iter()
        .map(|p| pathway_report(p, ds, es, sel, cfg))
        .collect();

    // Edge tally.
    let tally: BTreeMap<&str, Value> = mats
        .tally
        .iter()
        .map(|(k, t)| (*k, json!({"edges": t.edges, "synapses": t.synapses})))
        .collect();

    // Dense size.
    let dense_entries = (h * h + h * s + o * h) as u64;
    Ok(json!({
        "schema": REPORT_SCHEMA,
        "name": cfg.name,
        "dataset": cfg.dataset,
        "config": cfg,
        "source_files": ds.sources,
        "edge_rows": es.rows,
        "edge_rows_unknown_endpoint": es.unknown_endpoint_rows,
        "counts": {"inputs": s, "hidden": h, "outputs": o, "total": s + h + o,
                   "max_total_neurons": max_total,
                   "hidden_by_super_class": by_sc, "hidden_by_reason": by_reason,
                   "fill_tiers": sel.tier_added.iter().map(|(n, k)| json!({"tier": n, "added": k})).collect::<Vec<_>>(),
                   "outputs_by_effector": by_eff, "outputs_unresolved": unresolved,
                   "afferents": sel.inputs.len(), "afferents_with_kept_synapse": members_driving,
                   "channels_with_afferents": channels_with_afferents,
                   "channels_driving_network": channels_driving,
                   "channels_sharing_an_afferent": channels_shared,
                   "channel_groups_skipped": sel.groups_skipped},
        "excluded": sel.excluded,
        "edges": tally,
        "matrix_entries": {"w_in": mats.w_in.len(), "w_hh_rec": mats.w_rec.len(), "w_out": mats.w_out.len(),
                           "dense_entries": dense_entries},
        "checks": {
            "devices_total": device_pass.len(),
            "devices_failing": devices_failing,
            "devices_pass": devices_failing.is_empty(),
            "channel_groups_failing": groups_failing,
            "mn_input_retention_all": quantiles(all_ret),
            "mn_premotor_input_retention": quantiles(pm_ret),
            "mn_premotor_input_retention_by_effector": ret_by_eff,
            "mn_input_share_direct_sensory_dropped": quantiles(sens_share),
            "hidden_input_retention": quantiles(hid_ret),
            "vision_input_by_type": vis_in,
            "vision_projection_input_by_presynaptic_type": proj_in_by_pre,
            "dn_total": dn_total, "dn_with_path_to_mn": dn_path,
            "dn_hops_to_mn": dn_hops, "dn_without_path": dn_without,
            "hidden_with_path_to_mn": hidden_reach,
            "pathways": pathways,
            "mn_side": {"basis": side_basis, "unresolved_by_effector": side_unresolved_by_effector,
                        "muscle_side_differs_from_soma": side_differs.len(),
                        "differs": side_differs},
        },
        "weights": {"w_in": weight_stats(&mats.w_in), "w_hh_rec": weight_stats(&mats.w_rec),
                    "w_out": weight_stats(&mats.w_out),
                    "w_in_cancelled_entries": mats.w_in_cancelled},
    }))
}

/// Signs and largest magnitude of one weight matrix as written.
fn weight_stats(m: &HashMap<(u32, u32), f64>) -> Value {
    let positive = m.values().filter(|w| **w > 0.0).count();
    let negative = m.values().filter(|w| **w < 0.0).count();
    let max_abs = m.values().fold(0.0f64, |a, w| a.max(w.abs()));
    let above_one = m.values().filter(|w| w.abs() > 1.0).count();
    json!({"entries": m.len(), "positive": positive, "negative": negative,
           "max_abs": max_abs, "above_1": above_one})
}

/// Whether the network holds an edge between cells of these roles (D34):
/// sensory -> hidden, hidden -> hidden and hidden -> MN. Sensory -> MN
/// synapses, MN outputs and synapses onto afferents have no slot, so the
/// pathway metrics must not count them (`build_matrices` drops them).
fn held(ra: Option<&(Role, u32)>, rb: Option<&(Role, u32)>) -> bool {
    matches!(
        (ra.map(|r| r.0), rb.map(|r| r.0)),
        (Some(Role::Input), Some(Role::Hidden))
            | (Some(Role::Hidden), Some(Role::Hidden | Role::Output))
    )
}

fn pathway_report(
    p: &Pathway,
    ds: &Dataset,
    es: &EdgeStore,
    sel: &Selection,
    cfg: &BioConfig,
) -> Value {
    let min = cfg.edges.min_count;
    let stage_of: Vec<Vec<u32>> = p
        .stages
        .iter()
        .map(|st| {
            ds.neurons
                .iter()
                .enumerate()
                .filter(|(_, n)| st.matches(n, &cfg.selection.type_fields))
                .map(|(i, _)| i as u32)
                .collect()
        })
        .collect();
    let sets: Vec<HashSet<u32>> = stage_of
        .iter()
        .map(|v| v.iter().copied().collect())
        .collect();
    // Per stage: output synapses (all partners), the share onto VNC partners
    // (VNC intrinsic, ascending, motor) and the share kept in the network.
    let mut out_all = vec![0u64; p.stages.len()];
    let mut out_vnc = vec![0u64; p.stages.len()];
    let mut out_kept = vec![0u64; p.stages.len()];
    for e in 0..es.len() {
        let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
        for (k, set) in sets.iter().enumerate() {
            if !set.contains(&a) {
                continue;
            }
            out_all[k] += c as u64;
            if matches!(
                ds.neurons[b as usize].super_class.as_str(),
                "ventral_nerve_cord_intrinsic" | "ascending" | "motor"
            ) {
                out_vnc[k] += c as u64;
            }
            if c >= min && held(sel.role.get(&a), sel.role.get(&b)) {
                out_kept[k] += c as u64;
            }
        }
    }
    let frac = |a: u64, b: u64| if b > 0 { a as f64 / b as f64 } else { 0.0 };
    let mut stages = Vec::new();
    for (k, st) in p.stages.iter().enumerate() {
        let present = stage_of[k]
            .iter()
            .filter(|i| sel.role.contains_key(i))
            .count();
        stages.push(
            json!({"stage": st.name, "in_dataset": stage_of[k].len(), "in_network": present,
            "output_synapses": out_all[k], "output_share_onto_vnc": frac(out_vnc[k], out_all[k]),
            "output_share_kept": frac(out_kept[k], out_all[k])}),
        );
    }
    // Links: stage k -> any later stage (direct synapses), all vs kept.
    let mut links = Vec::new();
    for k in 0..p.stages.len().saturating_sub(1) {
        let mut all = 0u64;
        let mut kept = 0u64;
        for e in 0..es.len() {
            let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
            if !sets[k].contains(&a) || !sets[k + 1..].iter().any(|s| s.contains(&b)) {
                continue;
            }
            all += c as u64;
            let ok = c >= min && held(sel.role.get(&a), sel.role.get(&b));
            if ok {
                kept += c as u64;
            }
        }
        links.push(json!({"from": p.stages[k].name, "to": "later stages",
                          "synapses_in_dataset": all, "synapses_kept": kept,
                          "retention": if all > 0 { kept as f64 / all as f64 } else { 0.0 }}));
    }
    // Path from the first stage to the last over kept edges (any cells).
    let mut adj: HashMap<u32, Vec<u32>> = HashMap::new();
    for e in 0..es.len() {
        let (a, b, c) = (es.pre[e], es.post[e], es.count[e]);
        if c < min {
            continue;
        }
        if held(sel.role.get(&a), sel.role.get(&b)) {
            adj.entry(a).or_default().push(b);
        }
    }
    let last = sets.last().cloned().unwrap_or_default();
    let mut seen: HashMap<u32, u32> = HashMap::new();
    let mut q = VecDeque::new();
    for &i in stage_of.first().map(|v| v.as_slice()).unwrap_or(&[]) {
        if sel.role.contains_key(&i) {
            seen.insert(i, 0);
            q.push_back(i);
        }
    }
    let mut hops = None;
    while let Some(x) = q.pop_front() {
        let d = seen[&x];
        if last.contains(&x) {
            hops = Some(d);
            break;
        }
        for &y in adj.get(&x).map(|v| v.as_slice()).unwrap_or(&[]) {
            if let std::collections::hash_map::Entry::Vacant(v) = seen.entry(y) {
                v.insert(d + 1);
                q.push_back(y);
            }
        }
    }
    json!({"name": p.name, "stages": stages, "links": links,
           "first_to_last_path_hops": hops})
}

fn tables(
    ds: &Dataset,
    sel: &Selection,
    mats: &Matrices,
    output_labels: &[String],
    input_out: &[u64],
) -> Vec<(String, String)> {
    let q = |s: &str| format!("\"{}\"", s.replace('"', "'"));
    let mut mn = String::from(
        "output_index,label,id,cell_type,manc_type,side,soma_side,side_basis,effector,leg,peripheral_target,action,dofs,model_units,class,confidence,source,nt,input_syn_all,input_syn_kept,premotor_syn_all,premotor_syn_kept,premotor_retention,direct_sensory_syn_dropped,below_min_syn\n",
    );
    for (k, &i) in sel.outputs.iter().enumerate() {
        let n = &ds.neurons[i as usize];
        let m = &sel.output_map[k];
        let r = mats.mn_in[k];
        let p = mats.mn_in_premotor[k];
        mn.push_str(&format!(
            "{k},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{:.4},{},{}\n",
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
            r[0],
            r[1],
            p[0],
            p[1],
            p[1] as f64 / p[0].max(1) as f64,
            r[2],
            r[3]
        ));
    }
    let mut sn = String::from(
        "input_index,label,group,organ,device_source,site,side,modality,afferents,afferent_ids,afferent_types,shared,kept_targets\n",
    );
    let mut per_ch: Vec<Vec<(u64, String)>> = vec![Vec::new(); sel.channels.len()];
    let mut shared = vec![false; sel.channels.len()];
    for (j, feeds) in sel.member_ch.iter().enumerate() {
        let n = &ds.neurons[sel.inputs[j] as usize];
        for &(ch, share) in feeds {
            per_ch[ch as usize].push((n.id, n.cell_type.clone().unwrap_or_default()));
            shared[ch as usize] |= share < 1.0;
        }
    }
    for (k, (label, g)) in sel.channels.iter().enumerate() {
        let gr = &sel.groups[*g];
        let mut types: Vec<&str> = per_ch[k].iter().map(|(_, t)| t.as_str()).collect();
        types.sort();
        types.dedup();
        sn.push_str(&format!(
            "{k},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            q(label),
            gr.group,
            q(&gr.organ),
            q(&gr.device_source),
            q(&gr.site),
            gr.side,
            q(&gr.modality),
            per_ch[k].len(),
            q(&per_ch[k]
                .iter()
                .map(|(id, _)| id.to_string())
                .collect::<Vec<_>>()
                .join(" ")),
            q(&types.join(" ")),
            shared[k],
            input_out[k]
        ));
    }
    let dist = hops_to_mn(sel, mats);
    let mut dn = String::from("id,cell_type,side,nt,hops_to_mn\n");
    for (k, &i) in sel.hidden.iter().enumerate() {
        let n = &ds.neurons[i as usize];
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
    vec![
        ("mn_outputs.csv".into(), mn),
        ("sensory_inputs.csv".into(), sn),
        ("dn_paths.csv".into(), dn),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
