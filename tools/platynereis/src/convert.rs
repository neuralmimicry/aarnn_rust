// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Conversion of the Platynereis 72 hpf synaptic connectome to
//! `aarnn-explorer-sparse-v1` (docs/connectome-explorer/data-formats.md).
//!
//! Identity: neuron IDs are the CATMAID skeleton IDs (strings); transducer
//! channels are the body's sensor names. Roles:
//! - every included neuron (sensory, inter- and motor neurons) is `hidden`,
//!   so synapses onto sensory neurons and from sensory neurons onto effectors
//!   (e.g. the cholinergic eyespot photoreceptors onto prototroch cells) keep
//!   a native slot;
//! - every included effector cell (ciliated, muscle, gland, pigment) is an
//!   `output`;
//! - `sensory` channels are the body's transducers, each projecting onto the
//!   sensory neurons it stimulates (as the C. elegans import does).
//!
//! Excluded by default, with counts in the report: developing neurons
//! (neuronal skeletons without one of the 202 neuronal cell types),
//! fragments (no soma), the `other` class and untyped effectors.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::parse;

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub schema_version: u32,
    pub assumption_version: String,
    pub dataset: DatasetCfg,
    pub files: BTreeMap<String, FileCfg>,
    pub policy: Policy,
    pub weights: Weights,
    pub signs: Signs,
    /// Bio parameters per dynamics class (AARNN `bio_params` keys).
    pub dynamics: BTreeMap<String, BTreeMap<String, toml::Value>>,
    /// Cell type -> dynamics class override (default: `neuron` for neurons,
    /// the effector group's class for effectors).
    #[serde(default)]
    pub type_dynamics: BTreeMap<String, String>,
    #[serde(default)]
    pub net_overrides: BTreeMap<String, toml::Value>,
    pub transducer: Vec<Transducer>,
    pub effector_group: Vec<EffectorGroup>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatasetCfg {
    pub name: String,
    pub version: String,
    pub specimen: String,
    pub coverage: String,
    pub licence: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileCfg {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub include_developing: bool,
    pub include_fragments: bool,
    pub include_other: bool,
    pub include_untyped_effectors: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Weights {
    /// weight = synapse count x sign x scale (native units).
    pub scale: f64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signs {
    /// Sign per presynaptic transmitter class (ACh, Glu, 5-HT, DA, NA,
    /// peptidergic, unknown).
    pub by_transmitter: BTreeMap<String, i8>,
    #[serde(default)]
    pub target_rule: Vec<TargetRule>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetRule {
    pub transmitter: String,
    /// Mechanics of the postsynaptic effector group (e.g. "cilia").
    pub post_mechanics: String,
    pub sign: i8,
    pub reason: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transducer {
    /// Body sensor name (sensory channel ID).
    pub name: String,
    pub types: Vec<String>,
    #[serde(default)]
    pub side: Option<String>,
    /// Cell-name prefixes (any matches), e.g. the eye of a PRC (`PRC_al`).
    #[serde(default)]
    pub name_prefix: Vec<String>,
    /// "anterior" / "posterior": that half (by body x) of the selected cells.
    #[serde(default)]
    pub ap: Option<String>,
    pub weight: f64,
    pub description: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EffectorGroup {
    pub group: String,
    /// Cell-type names (exact).
    pub types: Vec<String>,
    /// Optional cell-name prefix that further selects cells of the types.
    #[serde(default)]
    pub name_prefix: Option<String>,
    /// cilia | bend | chaeta | none
    pub mechanics: String,
    /// Dynamics class.
    pub dynamics: String,
    /// Measured by the behaviour contracts.
    pub measured: bool,
}

/// Options that derive control or ensemble variants from one config.
#[derive(Debug, Clone, Default)]
pub struct Variant {
    /// Degree-preserving directed edge swaps (Maslov-Sneppen), seeded.
    pub shuffle_seed: Option<u64>,
    /// Fraction of peptidergic/unknown presynaptic types made inhibitory.
    pub unknown_inhibitory_fraction: f64,
    pub ensemble_seed: u64,
}

pub fn sha256_file(p: &Path) -> Result<String> {
    let bytes = std::fs::read(p).with_context(|| format!("read {}", p.display()))?;
    Ok(hex::encode(Sha256::digest(&bytes)))
}

#[derive(Debug, Clone)]
struct Cell {
    id: String,
    name: String,
    class: String,
    celltype_annotation: String,
    type_name: String,
    type_class: String,
    type_region: String,
    segment: String,
    side: String,
    partition: String,
    transmitter: String,
    position_um: Option<[f64; 3]>,
    body_um: Option<[f64; 3]>,
    position_source: &'static str,
    role: &'static str,
    abbrev: &'static str,
    group: Option<String>,
    mechanics: Option<String>,
    measured: bool,
    dynamics: String,
}

fn transmitter_class(t: &str) -> &'static str {
    let t = t.to_ascii_lowercase();
    if t.contains("cholinergic") {
        "ACh"
    } else if t.contains("glutamatergic") {
        "Glu"
    } else if t.contains("serotonergic") {
        "5-HT"
    } else if t.contains("dopaminergic") {
        "DA"
    } else if t.contains("adrenergic") {
        "NA"
    } else if !t.trim().is_empty() {
        "peptidergic"
    } else {
        "unknown"
    }
}

fn norm(v: [f64; 3]) -> [f64; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    [v[0] / n, v[1] / n, v[2] / n]
}
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn centroid<'a>(ps: impl Iterator<Item = &'a [f64; 3]>) -> Option<[f64; 3]> {
    let mut s = [0.0; 3];
    let mut n = 0.0;
    for p in ps {
        for i in 0..3 {
            s[i] += p[i];
        }
        n += 1.0;
    }
    (n > 0.0).then(|| [s[0] / n, s[1] / n, s[2] / n])
}

fn toml_to_json(v: &toml::Value) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

pub struct Output {
    pub document: Value,
    pub report: Value,
}

pub fn convert(
    cfg: &Config,
    data: &Path,
    roots_path: &Path,
    soma_path: &Path,
    variant: &Variant,
) -> Result<Output> {
    if cfg.schema_version != 1 {
        bail!("config schema_version {} (expected 1)", cfg.schema_version);
    }
    // Verify every input against its pinned checksum before parsing.
    let mut source_files = Vec::new();
    let mut paths: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (key, f) in &cfg.files {
        let p = if key == "soma" {
            soma_path.to_path_buf()
        } else if key == "roots" {
            roots_path.to_path_buf()
        } else {
            data.join(&f.path)
        };
        let h = sha256_file(&p)?;
        if h != f.sha256 {
            bail!(
                "{} ({key}) sha256 {h} differs from the pinned {}",
                p.display(),
                f.sha256
            );
        }
        source_files.push(json!({"path": f.path, "sha256": h}));
        paths.insert(key.clone(), p);
    }
    let read = |k: &str| -> Result<String> {
        let p = paths
            .get(k)
            .with_context(|| format!("config.files.{k} missing"))?;
        std::fs::read_to_string(p).with_context(|| format!("read {}", p.display()))
    };
    let g = parse::gexf(&read("gexf")?)?;
    let d = parse::dput_nodes(&read("dput")?)?;
    let types = parse::cell_types(&read("celltypes")?)?;
    let annot = parse::annotations(&read("annotations")?)?;
    let roots = parse::roots(&read("roots")?)?;
    let somas = parse::somas(&read("soma")?)?;

    // The two published graph files describe the same nodes.
    let gset: BTreeSet<&String> = g.nodes.iter().collect();
    let dset: BTreeSet<&String> = d.skids.iter().collect();
    if gset != dset {
        bail!(
            "gexf and dput node sets differ ({} vs {})",
            gset.len(),
            dset.len()
        );
    }
    let row: BTreeMap<&String, usize> = d.skids.iter().enumerate().map(|(i, s)| (s, i)).collect();
    let syn_total: u64 = g.edges.iter().map(|e| e.2 as u64).sum();

    // Effector group membership by cell type (and optional name prefix).
    let group_of = |type_name: &str, name: &str| -> Option<&EffectorGroup> {
        cfg.effector_group.iter().find(|eg| {
            eg.types.iter().any(|t| t == "*" || t == type_name)
                && eg
                    .name_prefix
                    .as_ref()
                    .is_none_or(|p| name.starts_with(p.as_str()))
        })
    };

    let mut cells: Vec<Cell> = Vec::new();
    let mut excluded: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut annot_checked = 0usize;
    let mut annot_mismatch = Vec::new();
    let mut reclassified = Vec::new();
    for id in &g.nodes {
        let i = row[id];
        let mut class = d.class[i].clone();
        let ann = d.celltype[i].clone();
        let t = types.get(&ann);
        // A few cells of a neuronal cell type carry class `other` in the graph
        // (no class annotation was found for them); their type's class from
        // Supplementary Table 1 decides.
        if class == "other"
            && let Some(t) = t
        {
            let c = match t.class.as_str() {
                "Sensory neuron" => Some("Sensory neuron"),
                "Interneuron" => Some("interneuron"),
                "Motoneuron" => Some("motorneuron"),
                _ => None,
            };
            if let Some(c) = c {
                reclassified.push(json!({"id": id, "type": t.name, "class": c}));
                class = c.to_string();
            }
        }
        // Cross-check the graph's cell-type annotation with the per-cell
        // CATMAID annotation table where the cell has a soma.
        if let Some(a) = annot.get(id) {
            if ann != "not_celltype" {
                annot_checked += 1;
                if !a.contains(&ann) {
                    annot_mismatch.push(id.clone());
                }
            }
        }
        let neuron = matches!(
            class.as_str(),
            "Sensory neuron" | "interneuron" | "motorneuron"
        );
        let typed_neuron = neuron && ann.starts_with("celltype") && !ann.contains("non_neuronal");
        let reason = if class == "fragmentum" {
            (!cfg.policy.include_fragments).then_some("fragment (no soma)")
        } else if neuron && !typed_neuron {
            (!cfg.policy.include_developing).then_some("developing neuron (no neuronal cell type)")
        } else if class == "other" {
            (!cfg.policy.include_other).then_some("class other")
        } else if class == "effector" && t.is_none() {
            (!cfg.policy.include_untyped_effectors).then_some("untyped effector")
        } else {
            None
        };
        if let Some(r) = reason {
            excluded.entry(r.to_string()).or_default().push(id.clone());
            continue;
        }
        let type_name = t.map(|t| t.name.clone()).unwrap_or_else(|| {
            if neuron {
                "developing".into()
            } else {
                class.clone()
            }
        });
        let (role, abbrev) = match class.as_str() {
            "Sensory neuron" => ("hidden", "SN"),
            "interneuron" => ("hidden", "IN"),
            "motorneuron" => ("hidden", "MN"),
            "effector" => ("output", "EFF"),
            "fragmentum" => ("hidden", "FRAG"),
            _ => ("hidden", "OTHER"),
        };
        let eg = (role == "output")
            .then(|| group_of(&type_name, &d.names[i]))
            .flatten();
        if role == "output" && eg.is_none() {
            bail!("effector {id} ({type_name}) belongs to no effector_group in the config");
        }
        let dynamics = cfg
            .type_dynamics
            .get(&type_name)
            .cloned()
            .or_else(|| eg.map(|e| e.dynamics.clone()))
            .unwrap_or_else(|| "neuron".into());
        if !cfg.dynamics.contains_key(&dynamics) {
            bail!("dynamics class {dynamics} (cell {id}) is not declared");
        }
        cells.push(Cell {
            id: id.clone(),
            name: d.names[i].clone(),
            class,
            celltype_annotation: ann,
            type_class: t.map(|t| t.class.clone()).unwrap_or_default(),
            type_region: t
                .map(|t| format!("{} | soma {}", t.region, t.soma))
                .unwrap_or_default(),
            transmitter: t.map(|t| t.transmitter.clone()).unwrap_or_default(),
            type_name,
            segment: d.segment[i].clone(),
            side: d.side[i].clone(),
            partition: d.partition[i].clone(),
            position_um: somas
                .get(id)
                .copied()
                .flatten()
                .or_else(|| roots.get(id).copied())
                .map(|p| [p[0] / 1000.0, p[1] / 1000.0, p[2] / 1000.0]),
            position_source: if somas.get(id).is_some_and(|s| s.is_some()) {
                "catmaid-soma-tag"
            } else {
                "catmaid-root"
            },
            body_um: None,
            role,
            abbrev,
            group: eg.map(|e| e.group.clone()),
            mechanics: eg.map(|e| e.mechanics.clone()),
            measured: eg.is_some_and(|e| e.measured),
            dynamics,
        });
    }
    let missing_pos: Vec<String> = cells
        .iter()
        .filter(|c| c.position_um.is_none())
        .map(|c| c.id.clone())
        .collect();
    if !missing_pos.is_empty() {
        bail!(
            "{} included cells have no CATMAID root position (e.g. {})",
            missing_pos.len(),
            missing_pos[0]
        );
    }

    // Body frame from annotations: x anterior (episphere - pygidium), y left
    // (left_side - right_side, orthogonalised), z = x cross y (dorsal if the
    // check below holds). Origin: centroid of the included cells.
    let pos = |pred: &dyn Fn(&Cell) -> bool| {
        centroid(
            cells
                .iter()
                .filter(|c| pred(c))
                .filter_map(|c| c.position_um.as_ref()),
        )
    };
    let ant = pos(&|c| c.segment == "episphere").context("no episphere cells")?;
    let post = pos(&|c| c.segment == "pygidium").context("no pygidium cells")?;
    let left = pos(&|c| c.side == "left_side").context("no left cells")?;
    let right = pos(&|c| c.side == "right_side").context("no right cells")?;
    let origin = pos(&|_| true).context("no cells")?;
    let ex = norm(sub(ant, post));
    let lr = sub(left, right);
    let ey = norm(sub(lr, {
        let k = dot(lr, ex);
        [ex[0] * k, ex[1] * k, ex[2] * k]
    }));
    let ez = cross(ex, ey);
    let to_body = |p: [f64; 3]| {
        let r = sub(p, origin);
        [dot(r, ex), dot(r, ey), dot(r, ez)]
    };
    let dorsal = pos(&|c| c.type_name == "MUSlongD").map(to_body);
    let ventral = pos(&|c| c.type_name == "MUSlongV").map(to_body);
    for c in cells.iter_mut() {
        c.body_um = c.position_um.map(to_body);
    }
    let dv_check = match (dorsal, ventral) {
        (Some(a), Some(b)) => a[2] - b[2],
        _ => f64::NAN,
    };
    let extent = |k: usize| {
        let v: Vec<f64> = cells
            .iter()
            .filter_map(|c| c.body_um.map(|b| b[k]))
            .collect();
        let lo = v.iter().cloned().fold(f64::INFINITY, f64::min);
        let hi = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        [lo, hi]
    };

    // Transmitter-based signs, with an optional seeded ensemble that makes a
    // fraction of the peptidergic/unknown presynaptic types inhibitory.
    let mut inhibitory_types: BTreeSet<String> = BTreeSet::new();
    if variant.unknown_inhibitory_fraction > 0.0 {
        let mut rng = fastrand::Rng::with_seed(variant.ensemble_seed);
        let mut pool: Vec<String> = cells
            .iter()
            .filter(|c| c.role == "hidden")
            .filter(|c| matches!(transmitter_class(&c.transmitter), "peptidergic" | "unknown"))
            .map(|c| c.type_name.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        rng.shuffle(&mut pool);
        let k = (variant.unknown_inhibitory_fraction * pool.len() as f64).round() as usize;
        inhibitory_types.extend(pool.into_iter().take(k));
    }
    let index: BTreeMap<&str, usize> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| (c.id.as_str(), i))
        .collect();
    let sign_of = |pre: &Cell, post: &Cell| -> Result<(i8, String)> {
        let tc = transmitter_class(&pre.transmitter);
        if inhibitory_types.contains(&pre.type_name) {
            return Ok((-1, format!("ensemble-inhibitory ({tc})")));
        }
        for r in &cfg.signs.target_rule {
            if r.transmitter == tc && post.mechanics.as_deref() == Some(r.post_mechanics.as_str()) {
                return Ok((r.sign, format!("target-rule {tc}->{}", r.post_mechanics)));
            }
        }
        let s = *cfg
            .signs
            .by_transmitter
            .get(tc)
            .with_context(|| format!("signs.by_transmitter.{tc} missing"))?;
        let basis = match tc {
            "peptidergic" | "unknown" => format!("assumed ({tc}: no fast transmitter known)"),
            _ => format!("transmitter {tc} (receptor sign assumed)"),
        };
        Ok((s, basis))
    };

    // Synaptic edges among included cells.
    let mut dropped: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    let mut dropped_by: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let reason_of: BTreeMap<&str, &str> = excluded
        .iter()
        .flat_map(|(r, ids)| ids.iter().map(move |i| (i.as_str(), r.as_str())))
        .collect();
    let mut syn: Vec<(usize, usize, u32)> = Vec::new();
    for (s, t, w) in &g.edges {
        let (Some(&a), Some(&b)) = (index.get(s.as_str()), index.get(t.as_str())) else {
            let e = dropped.entry("endpoint excluded").or_default();
            e.0 += 1;
            e.1 += *w as u64;
            let r = |x: &str| reason_of.get(x).copied().unwrap_or("included");
            let e = dropped_by
                .entry(format!("{} -> {}", r(s), r(t)))
                .or_default();
            e.0 += 1;
            e.1 += *w as u64;
            continue;
        };
        if cells[a].role == "output" {
            let e = dropped
                .entry("presynaptic effector (no native slot)")
                .or_default();
            e.0 += 1;
            e.1 += *w as u64;
            continue;
        }
        if a == b {
            let e = dropped.entry("autapse").or_default();
            e.0 += 1;
            e.1 += *w as u64;
            continue;
        }
        syn.push((a, b, *w));
    }
    let mut shuffle_report = Value::Null;
    if let Some(seed) = variant.shuffle_seed {
        shuffle_report = shuffle(&mut syn, seed);
    }

    let mut edges = Vec::new();
    let mut sign_stats: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for &(a, b, w) in &syn {
        let (sg, basis) = sign_of(&cells[a], &cells[b])?;
        let e = sign_stats.entry(basis.clone()).or_default();
        e.0 += 1;
        e.1 += w as u64;
        edges.push(json!({
            "pre": cells[a].id, "post": cells[b].id, "count": w, "sign": sg,
            "class": "chemical", "delay_ticks": 1, "sign_basis": basis,
        }));
    }

    // Transducer channels onto their sensory neurons.
    let mut neurons = Vec::new();
    let mut tx_report = Vec::new();
    for tx in &cfg.transducer {
        let mut sel: Vec<&Cell> = cells
            .iter()
            .filter(|c| c.role == "hidden" && tx.types.iter().any(|t| *t == c.type_name))
            .filter(|c| {
                tx.side
                    .as_ref()
                    .is_none_or(|s| c.side == format!("{s}_side"))
            })
            .filter(|c| {
                tx.name_prefix.is_empty()
                    || tx
                        .name_prefix
                        .iter()
                        .any(|p| c.name.starts_with(p.as_str()))
            })
            .collect();
        if let Some(ap) = &tx.ap {
            let mut xs: Vec<f64> = sel.iter().filter_map(|c| c.body_um.map(|b| b[0])).collect();
            xs.sort_by(f64::total_cmp);
            let median = xs.get(xs.len() / 2).copied().unwrap_or(0.0);
            sel.retain(|c| {
                let x = c.body_um.map(|b| b[0]).unwrap_or(0.0);
                if ap == "anterior" {
                    x >= median
                } else {
                    x < median
                }
            });
        }
        if sel.is_empty() {
            bail!("transducer {} selects no cell", tx.name);
        }
        let c = centroid(sel.iter().filter_map(|c| c.body_um.as_ref())).unwrap_or([0.0; 3]);
        neurons.push(json!({
            "id": tx.name, "role": "sensory", "type": "transducer", "region": "body",
            "position": c, "position_kind": "procedural",
            "description": tx.description,
        }));
        for cell in &sel {
            edges.push(json!({
                "pre": tx.name, "post": cell.id, "weight": tx.weight, "class": "chemical",
                "delay_ticks": 1, "sign_basis": "transducer (body model)",
            }));
        }
        tx_report.push(json!({"channel": tx.name, "targets": sel.iter().map(|c| format!("{} {}", c.id, c.name)).collect::<Vec<_>>()}));
    }

    for c in &cells {
        neurons.push(json!({
            "id": c.id, "role": c.role, "type": format!("{}:{}", c.abbrev, c.type_name),
            "region": c.segment, "position": c.position_um, "position_kind": "measured", "position_source": c.position_source,
            "name": c.name, "class": c.class, "cell_type": c.type_name, "type_class": c.type_class,
            "celltype_annotation": c.celltype_annotation, "side": c.side, "module": c.partition,
            "transmitter": c.transmitter, "transmitter_class": transmitter_class(&c.transmitter),
            "type_region": c.type_region,
            "dynamics_class": c.dynamics, "group": c.group, "mechanics": c.mechanics, "measured": c.measured,
            "body_um": c.body_um,
        }));
    }

    // Dynamics: one AARNN cell type per (class abbreviation, cell type).
    let mut cell_types = serde_json::Map::new();
    for c in &cells {
        let key = format!("{}:{}", c.abbrev, c.type_name);
        if cell_types.contains_key(&key) {
            continue;
        }
        let bio: serde_json::Map<String, Value> = cfg.dynamics[&c.dynamics]
            .iter()
            .map(|(k, v)| (k.clone(), toml_to_json(v)))
            .collect();
        cell_types.insert(key, Value::Object(bio));
    }
    let mut assumption_version = cfg.assumption_version.clone();
    if variant.unknown_inhibitory_fraction > 0.0 {
        assumption_version += &format!(
            "+ens-inh{:.2}-s{}",
            variant.unknown_inhibitory_fraction, variant.ensemble_seed
        );
    }
    if let Some(s) = variant.shuffle_seed {
        assumption_version += &format!("+degree-shuffle-s{s}");
    }
    let net_overrides: serde_json::Map<String, Value> = cfg
        .net_overrides
        .iter()
        .map(|(k, v)| (k.clone(), toml_to_json(v)))
        .collect();
    let mut name = cfg.dataset.name.clone();
    if variant.shuffle_seed.is_some() {
        name += " (degree-preserving shuffle control)";
    }
    let document = json!({
        "schema": "aarnn-explorer-sparse-v1",
        "dataset": {
            "name": name, "version": cfg.dataset.version, "specimen": cfg.dataset.specimen,
            "coverage": cfg.dataset.coverage, "licence": cfg.dataset.licence,
            "source_files": source_files,
        },
        "units": {"weight": "synapse-count", "delay": "ticks"},
        "neurons": neurons,
        "edges": edges,
        "dynamics": {
            "cell_types": cell_types,
            "weight_conversion": "count-sign-scale",
            "scale": cfg.weights.scale,
            "assumption_version": assumption_version,
            "net_overrides": net_overrides,
        },
    });

    let count = |role: &str| cells.iter().filter(|c| c.role == role).count();
    let by = |f: &dyn Fn(&Cell) -> String| {
        let mut m: BTreeMap<String, usize> = BTreeMap::new();
        for c in &cells {
            *m.entry(f(c)).or_default() += 1;
        }
        m
    };
    let neuron_types: BTreeSet<&str> = cells
        .iter()
        .filter(|c| c.role == "hidden")
        .map(|c| c.type_name.as_str())
        .collect();
    let mut tx_classes: BTreeMap<&str, usize> = BTreeMap::new();
    for t in &neuron_types {
        let tr = cells
            .iter()
            .find(|c| c.type_name == *t)
            .map(|c| transmitter_class(&c.transmitter))
            .unwrap_or("unknown");
        *tx_classes.entry(tr).or_default() += 1;
    }
    let all_neuronal_types = types
        .values()
        .filter(|t| !t.annotation.contains("non_neuronal"))
        .count();
    let all_known_fast = types
        .values()
        .filter(|t| !t.annotation.contains("non_neuronal"))
        .filter(|t| !matches!(transmitter_class(&t.transmitter), "peptidergic" | "unknown"))
        .count();
    let all_with_any = types
        .values()
        .filter(|t| !t.annotation.contains("non_neuronal"))
        .filter(|t| transmitter_class(&t.transmitter) != "unknown")
        .count();
    let in_syn: u64 = syn.iter().map(|e| e.2 as u64).sum();
    let mut table_cells: BTreeMap<String, u32> = BTreeMap::new();
    for t in types.values() {
        *table_cells.entry(t.class.clone()).or_default() += t.cells;
    }
    let mut classes_in_graph: BTreeMap<String, usize> = BTreeMap::new();
    for c in &d.class {
        *classes_in_graph.entry(c.clone()).or_default() += 1;
    }
    let report = json!({
        "schema": "aarnn-platynereis-conversion-report-v1",
        "assumption_version": assumption_version,
        "graph": {"nodes": g.nodes.len(), "edges": g.edges.len(), "synapses": syn_total},
        "classes_in_graph": classes_in_graph,
        "cells_with_soma_in_annotation_table": annot.len(),
        "differentiated_neurons_with_celltype_annotation": annot.values().filter(|a| a.contains("celltype")).count(),
        "annotation_cross_check": {"checked": annot_checked, "mismatches": annot_mismatch},
        "reclassified_other_to_neuron": reclassified,
        "unnamed_nodes": d.names.iter().filter(|n| n.is_empty()).count(),
        "excluded": excluded.iter().map(|(k, v)| (k.clone(), json!({"cells": v.len()}))).collect::<serde_json::Map<_, _>>(),
        "included": {"hidden": count("hidden"), "output": count("output"), "sensory_channels": cfg.transducer.len(),
                      "by_class": by(&|c| c.class.clone()), "by_group": by(&|c| c.group.clone().unwrap_or_else(|| "-".into())),
                      "neuron_types": neuron_types.len(), "effector_types": cells.iter().filter(|c| c.role == "output").map(|c| c.type_name.clone()).collect::<BTreeSet<_>>().len()},
        "synaptic_edges": {"kept": syn.len(), "kept_synapses": in_syn,
                           "dropped": dropped.iter().map(|(k, v)| (k.to_string(), json!({"edges": v.0, "synapses": v.1}))).collect::<serde_json::Map<_, _>>(),
                           "dropped_by_endpoint": dropped_by.iter().map(|(k, v)| (k.clone(), json!({"edges": v.0, "synapses": v.1}))).collect::<serde_json::Map<_, _>>()},
        "signs": sign_stats.iter().map(|(k, v)| (k.clone(), json!({"edges": v.0, "synapses": v.1}))).collect::<serde_json::Map<_, _>>(),
        "transmitter_classes_of_included_neuron_types": tx_classes,
        "table_neuronal_types": {"all": all_neuronal_types, "with_small_molecule_transmitter": all_known_fast, "with_any_transmitter_or_peptide_entry": all_with_any},
        "ensemble_inhibitory_types": inhibitory_types,
        "sign_rules": {"by_transmitter": cfg.signs.by_transmitter,
                       "target_rules": cfg.signs.target_rule.iter().map(|r| json!({"transmitter": r.transmitter, "post_mechanics": r.post_mechanics, "sign": r.sign, "reason": r.reason})).collect::<Vec<_>>()},
        "table_cells_by_type_class": table_cells,
        "body_frame": {"origin_um": origin, "x_anterior": ex, "y_left": ey, "z": ez,
                        "dorsal_minus_ventral_longitudinal_muscle_z_um": dv_check,
                        "extent_um": {"x": extent(0), "y": extent(1), "z": extent(2)}},
        "transducers": tx_report,
        "shuffle": shuffle_report,
    });
    Ok(Output { document, report })
}

/// Degree-preserving directed double-edge swaps: (a->b, c->d) becomes
/// (a->d, c->b) when no self-loop or duplicate results. Each edge keeps its
/// synapse count with its presynaptic cell, so out-strength is preserved
/// exactly and in-degree exactly; signs are re-derived afterwards.
fn shuffle(syn: &mut [(usize, usize, u32)], seed: u64) -> Value {
    let mut rng = fastrand::Rng::with_seed(seed);
    let n = syn.len();
    let mut present: BTreeSet<(usize, usize)> = syn.iter().map(|e| (e.0, e.1)).collect();
    let attempts = 20 * n;
    let mut done = 0usize;
    for _ in 0..attempts {
        let i = rng.usize(..n);
        let j = rng.usize(..n);
        let (a, b, _) = syn[i];
        let (c, d, _) = syn[j];
        if i == j || a == d || c == b || present.contains(&(a, d)) || present.contains(&(c, b)) {
            continue;
        }
        present.remove(&(a, b));
        present.remove(&(c, d));
        present.insert((a, d));
        present.insert((c, b));
        syn[i].1 = d;
        syn[j].1 = b;
        done += 1;
    }
    json!({"seed": seed, "attempts": attempts, "swaps": done, "edges": n,
           "preserved": "out-degree, in-degree and out-strength of every cell; transducer edges unchanged"})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_preserves_degrees() {
        let mut e: Vec<(usize, usize, u32)> = vec![
            (0, 1, 3),
            (1, 2, 1),
            (2, 3, 2),
            (3, 0, 5),
            (0, 2, 1),
            (1, 3, 4),
        ];
        let deg = |e: &[(usize, usize, u32)]| {
            let mut o = [0u32; 4];
            let mut i = [0u32; 4];
            let mut s = [0u32; 4];
            for x in e {
                o[x.0] += 1;
                i[x.1] += 1;
                s[x.0] += x.2;
            }
            (o, i, s)
        };
        let before = deg(&e);
        let r = shuffle(&mut e, 7);
        assert_eq!(deg(&e), before);
        assert!(r["swaps"].as_u64().unwrap() > 0);
        let set: BTreeSet<_> = e.iter().map(|x| (x.0, x.1)).collect();
        assert_eq!(set.len(), e.len());
        assert!(e.iter().all(|x| x.0 != x.1));
    }

    #[test]
    fn transmitter_classes() {
        assert_eq!(
            transmitter_class("cholinergic pigment dispersing factor"),
            "ACh"
        );
        assert_eq!(
            transmitter_class("serotonergic orexin/allatotropin"),
            "5-HT"
        );
        assert_eq!(transmitter_class("dense cored vesicles"), "peptidergic");
        assert_eq!(transmitter_class(""), "unknown");
    }
}
