// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The male CNS v1.0 SONATA circuit bound to the MuJoCo fly body
//! (`drosophila_banc`): a body binding for `aarnn-sonata import --body`,
//! the node subset that fits the dense runner, and a coverage report.
//!
//! Outputs. The body's 24 leg actuators each read two output channels: the
//! channel with the positive readout coefficient turns the joint towards
//! +theta, the other towards -theta. Leg joints open (extend) towards
//! +theta on the left and towards -theta on the right; coxa promotion is
//! +theta on the left and -theta on the right
//! (`docs/research/drosophila-io-map-2026-12-14.md`). In `joint` mode each
//! channel is bound to the leg motor neurons (MNs) whose muscle moves that
//! joint in that direction: the MN's MANC cell type names the muscle
//! (`fly_motor::manc_type_target`), `cell_sub_class` (`fl`, `ml`, `hl`)
//! names the leg and the side is the MN's (leg MNs leave through the
//! ipsilateral leg nerve, `exit_nerve`). The body's output labels are BANC
//! root ids of a legacy network; in `joint` mode they name channels only,
//! and the report says so. In `identity` mode each output label is bound
//! to its own male CNS counterpart instead (the type match of
//! `outputs_48.csv`: FlyWire type for descending neurons, MANC type and
//! neuromere for MNs), and the actuators read whatever those cells drive.
//!
//! Inputs. Senses the male CNS has afferents for are bound to them, dealt
//! round-robin by node id so that no afferent feeds two channels: Johnston's
//! organ auditory neurons for the acoustic channels (by side), leg bristle
//! afferents for the four touch channels (front legs, hind legs, left and
//! right middle leg), haltere afferents for the gyroscope and Johnston's
//! organ wind/gravity neurons for the accelerometer. Senses with no
//! afferents are virtual sensory populations: the compound eye (the male
//! CNS has no R1-R6 and no virtual input population) and the range finder
//! (no fly organ). They keep the body's channel list whole and project onto
//! nothing; the mapping report lists them as virtual.
//!
//! Subset. Every bound MN and afferent, then the cells with the most
//! synapses onto the bound MNs (premotor), then the cells with the most
//! synapses from the bound afferents, up to `max_hidden` cells, by one
//! streaming pass over the edge file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use aarnn_sonata::body::{BodyBinding, Selector, VirtualPopulation};
use aarnn_sonata::table::Kind;
use aarnn_sonata::{ImportOptions, import};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::fly_motor::manc_type_target;

/// Node attributes read from the circuit.
const ATTRS: &[&str] = &[
    "super_class",
    "cell_class",
    "cell_sub_class",
    "cell_type",
    "manc_type",
    "flywire_type",
    "side",
    "root_side",
    "soma_side",
    "soma_neuromere",
    "exit_nerve",
    "entry_nerve",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputMode {
    Joint,
    Identity,
}

impl std::str::FromStr for OutputMode {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "joint" => Ok(Self::Joint),
            "identity" => Ok(Self::Identity),
            _ => bail!("--outputs takes joint or identity"),
        }
    }
}

pub struct Options {
    pub circuit: PathBuf,
    pub graph: PathBuf,
    /// `outputs_48.csv` (identity mode).
    pub outputs_table: Option<PathBuf>,
    pub mode: OutputMode,
    pub max_hidden: usize,
    pub out: PathBuf,
    /// Rows per edge chunk; 0 skips the edge pass (bound cells only).
    pub chunk_rows: u64,
    pub progress: bool,
}

/// One node's annotations.
struct Node {
    id: u64,
    attrs: Vec<Option<String>>,
}

impl Node {
    fn get(&self, name: &str) -> Option<&str> {
        let k = ATTRS.iter().position(|a| *a == name)?;
        self.attrs[k].as_deref()
    }
}

/// Leg joint of the body and the direction a muscle turns it, from the
/// muscle (BANC peripheral target spelling).
fn muscle_joint(target: &str) -> Option<(&'static str, Action)> {
    use Action::*;
    Some(match target {
        "tergopleural_promotor_muscle" | "sternal_anterior_rotator_muscle" => ("coxa", Open),
        "pleural_remotor_and_abductor_muscle" | "sternal_posterior_rotator_muscle" => {
            ("coxa", Close)
        }
        "trochanter_extensor_muscle"
        | "sternotrochanter_extensor_muscle"
        | "tergotrochanter_extensor_muscle" => ("femur", Open),
        "trochanter_flexor_muscle" | "accessory_trochanter_flexor_muscle" => ("femur", Close),
        "tibia_extensor_muscle" => ("tibia", Open),
        "tibia_flexor_muscle" | "accessory_tibia_flexor_muscle" => ("tibia", Close),
        "tarsus_levator_muscle" => ("tarsus", Open),
        "tarsus_depressor_muscle" | "long_tendon_muscle" => ("tarsus", Close),
        _ => return None,
    })
}

/// Extension / promotion (`Open`) or flexion / remotion (`Close`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Open,
    Close,
}

impl Action {
    fn name(self, joint: &str) -> &'static str {
        match (self, joint) {
            (Action::Open, "coxa") => "promotion",
            (Action::Close, "coxa") => "remotion",
            (Action::Open, "tarsus") => "levation",
            (Action::Close, "tarsus") => "depression",
            (Action::Open, _) => "extension",
            (Action::Close, _) => "flexion",
        }
    }
}

fn leg_letter(sub_class: &str) -> Option<char> {
    match sub_class {
        "fl" => Some('f'),
        "ml" => Some('m'),
        "hl" => Some('r'),
        _ => None,
    }
}

fn side_letter(side: &str) -> Option<char> {
    match side {
        "left" | "L" | "l" => Some('l'),
        "right" | "R" | "r" => Some('r'),
        _ => None,
    }
}

/// A leg MN, resolved to a body actuator channel.
struct LegMn {
    node: usize,
    muscle: &'static str,
    actuator: String,
    action: Action,
    /// Sign of theta the muscle turns the joint towards.
    sign: f64,
    type_basis: &'static str,
    side_basis: &'static str,
}

/// Minimal comma CSV (quoted fields, doubled quotes).
fn parse_csv(text: &str) -> Vec<BTreeMap<String, String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            ('\r', false) => {}
            (c, _) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    let mut it = rows.into_iter();
    let header = it.next().unwrap_or_default();
    it.filter(|r| r.len() > 1)
        .map(|r| header.iter().cloned().zip(r).collect())
        .collect()
}

fn node_ref(pop: &str, id: u64) -> String {
    format!("{pop}:{id}")
}

fn nodes_selector(pop: &str, ids: &[u64]) -> Selector {
    Selector {
        nodes: ids.iter().map(|&i| node_ref(pop, i)).collect(),
        ..Selector::default()
    }
}

/// Deal `pool` (node ids, sorted) round-robin onto `channels`.
fn deal(pool: &[u64], channels: usize) -> Vec<Vec<u64>> {
    let mut out = vec![Vec::new(); channels];
    for (k, &id) in pool.iter().enumerate() {
        out[k % channels].push(id);
    }
    out
}

pub fn run(o: &Options) -> Result<Value> {
    let say = |m: &str| {
        if o.progress {
            eprintln!("[fly-binding] {m}");
        }
    };
    // ------------------------------------------------------------ body
    let graph_text = std::fs::read_to_string(&o.graph)
        .with_context(|| format!("reading {}", o.graph.display()))?;
    let graph: Value = serde_json::from_str(&graph_text)?;
    let (profile, inputs, outputs) = aarnn_sonata::body::labels_from_graph(&graph)?;
    let sensors: Vec<Value> = graph["io"]["sensors"]
        .as_array()
        .context("graph io.sensors")?
        .clone();
    if sensors.len() != inputs.len() {
        bail!(
            "graph lists {} sensors but {} sensory names",
            sensors.len(),
            inputs.len()
        );
    }
    let actuators: Vec<Value> = graph["actuators"]
        .as_array()
        .context("graph actuators")?
        .clone();

    // ------------------------------------------------------------ nodes
    say("reading the node table");
    let store = import(
        &o.circuit,
        &ImportOptions {
            edges: false,
            morphologies: false,
            components: false,
            ..ImportOptions::default()
        },
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let dyn_files = store.dyn_files();
    let pops = store.populations(Kind::Nodes);
    let pop = pops
        .iter()
        .max_by_key(|p| store.view(p, Kind::Nodes, &dyn_files).n)
        .context("the circuit has no node population")?;
    let pop_name = pop.name.to_string();
    let view = store.view(pop, Kind::Nodes, &dyn_files);
    let nodes: Vec<Node> = (0..view.n)
        .map(|i| Node {
            id: i as u64,
            attrs: ATTRS
                .iter()
                .map(|a| view.exact_text(i, a).filter(|s| !s.is_empty()))
                .collect(),
        })
        .collect();
    say(&format!("{} nodes in population {pop_name}", nodes.len()));
    let is = |n: &Node, a: &str, v: &str| n.get(a) == Some(v);

    // ------------------------------------------------------------ leg MNs
    let actuator_index: HashMap<String, usize> = actuators
        .iter()
        .enumerate()
        .filter_map(|(k, a)| a["name"].as_str().map(|n| (n.to_string(), k)))
        .collect();
    let mut leg_mns: Vec<LegMn> = Vec::new();
    let mut unassigned: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for (k, n) in nodes.iter().enumerate() {
        let Some(sub) = n.get("cell_sub_class") else {
            continue;
        };
        let Some(leg) = leg_letter(sub) else { continue };
        if !matches!(n.get("super_class"), Some("vnc_motor") | Some("motor")) {
            continue;
        }
        let (target, type_basis) = match n.get("cell_type").and_then(manc_type_target) {
            Some(t) => (Some(t), "cell_type"),
            None => (n.get("manc_type").and_then(manc_type_target), "manc_type"),
        };
        let Some(target) = target else {
            let key = format!(
                "{sub} {}: no muscle for the type",
                n.get("cell_type").unwrap_or("untyped")
            );
            unassigned.entry(key).or_default().push(n.id);
            continue;
        };
        let Some((joint, action)) = muscle_joint(target) else {
            let key = format!("{sub} {target}: no matching body joint axis");
            unassigned.entry(key).or_default().push(n.id);
            continue;
        };
        let (side, side_basis) = match n.get("root_side").and_then(side_letter) {
            Some(s) => (Some(s), "root_side"),
            None => match n.get("side").and_then(side_letter) {
                Some(s) => (Some(s), "side"),
                None => (n.get("soma_side").and_then(side_letter), "soma_side"),
            },
        };
        let Some(side) = side else {
            unassigned
                .entry(format!("{sub} {target}: no side"))
                .or_default()
                .push(n.id);
            continue;
        };
        let actuator = format!("{side}{leg}_{joint}");
        if !actuator_index.contains_key(&actuator) {
            unassigned
                .entry(format!("{actuator}: not an actuator of the body"))
                .or_default()
                .push(n.id);
            continue;
        }
        // Left: open = +theta; right: mirrored.
        let open_sign = if side == 'l' { 1.0 } else { -1.0 };
        let sign = match action {
            Action::Open => open_sign,
            Action::Close => -open_sign,
        };
        leg_mns.push(LegMn {
            node: k,
            muscle: target,
            actuator,
            action,
            sign,
            type_basis,
            side_basis,
        });
    }
    say(&format!(
        "{} leg MNs assigned to body joints, {} unassigned",
        leg_mns.len(),
        unassigned.values().map(Vec::len).sum::<usize>()
    ));

    // Output channel of each (actuator, sign) from the body's readout.
    let mut channel_of: HashMap<(String, i8), usize> = HashMap::new();
    for a in &actuators {
        let name = a["name"].as_str().unwrap_or_default().to_string();
        for r in a["readout"].as_array().into_iter().flatten() {
            let (Some(ch), Some(c)) = (r["channel"].as_u64(), r["coefficient"].as_f64()) else {
                continue;
            };
            let s = if c > 0.0 { 1 } else { -1 };
            channel_of.entry((name.clone(), s)).or_insert(ch as usize);
        }
    }

    let mut map: BTreeMap<String, Selector> = BTreeMap::new();
    let mut mandatory: BTreeSet<u64> = BTreeSet::new();
    let mut output_rows: Vec<Value> = Vec::new();
    let mut mn_rows: Vec<String> = vec![
        "node_id,cell_type,manc_type,cell_sub_class,side,side_basis,type_basis,muscle,actuator,action,theta_sign,channel,label"
            .to_string(),
    ];
    let mut joint_mn: BTreeSet<u64> = BTreeSet::new();
    match o.mode {
        OutputMode::Joint => {
            let mut per_channel: BTreeMap<usize, Vec<u64>> = BTreeMap::new();
            for m in &leg_mns {
                let s = if m.sign > 0.0 { 1 } else { -1 };
                let Some(&ch) = channel_of.get(&(m.actuator.clone(), s)) else {
                    continue;
                };
                let n = &nodes[m.node];
                per_channel.entry(ch).or_default().push(n.id);
                joint_mn.insert(n.id);
                mn_rows.push(format!(
                    "{},{},{},{},{},{},{},{},{},{},{},{},{}",
                    n.id,
                    n.get("cell_type").unwrap_or(""),
                    n.get("manc_type").unwrap_or(""),
                    n.get("cell_sub_class").unwrap_or(""),
                    n.get(m.side_basis).unwrap_or(""),
                    m.side_basis,
                    m.type_basis,
                    m.muscle,
                    m.actuator,
                    m.action.name(&m.actuator[3..]),
                    if m.sign > 0.0 { "+" } else { "-" },
                    ch,
                    outputs.get(ch).map(String::as_str).unwrap_or("")
                ));
            }
            for (ch, label) in outputs.iter().enumerate() {
                let ids = per_channel.remove(&ch).unwrap_or_default();
                let (act, sign) = channel_of
                    .iter()
                    .find(|(_, c)| **c == ch)
                    .map(|((a, s), _)| (a.clone(), *s))
                    .unwrap_or_default();
                let types: BTreeSet<&str> = ids
                    .iter()
                    .filter_map(|&i| nodes[i as usize].get("cell_type"))
                    .collect();
                output_rows.push(json!({
                    "channel": ch, "label": label, "actuator": act,
                    "theta": if sign > 0 { "+" } else { "-" },
                    "mns": ids.len(), "types": types,
                }));
                if !ids.is_empty() {
                    mandatory.extend(&ids);
                    map.insert(label.clone(), nodes_selector(&pop_name, &ids));
                }
            }
        }
        OutputMode::Identity => {
            let table = o
                .outputs_table
                .as_ref()
                .context("identity mode needs --outputs-table (outputs_48.csv)")?;
            let rows = parse_csv(&std::fs::read_to_string(table)?);
            for (ch, label) in outputs.iter().enumerate() {
                let Some(row) = rows.iter().find(|r| {
                    r.get("banc_888_id").map(String::as_str) == Some(label.as_str())
                        || r.get("actuator")
                            .is_some_and(|a| a.ends_with(&format!("_{label}")))
                }) else {
                    output_rows
                        .push(json!({"channel": ch, "label": label, "rule": null, "cells": 0}));
                    continue;
                };
                let side = row.get("side").cloned().unwrap_or_default();
                let neuromere = row.get("neuromere").cloned().unwrap_or_default();
                let mn = row.get("super_class").map(String::as_str) == Some("motor");
                // Descending neurons by FlyWire type, then the male CNS
                // type; MNs by MANC type (the VNC's own naming), then the
                // male CNS type.
                let order: [(&str, &str); 3] = if mn {
                    [
                        ("manc_type", "manc_type"),
                        ("cell_type", "malecns_type"),
                        ("flywire_type", "fafb_type"),
                    ]
                } else {
                    [
                        ("flywire_type", "fafb_type"),
                        ("cell_type", "malecns_type"),
                        ("manc_type", "manc_type"),
                    ]
                };
                let mut candidates: Vec<(&str, String)> = Vec::new();
                for (attr, col) in order {
                    if let Some(v) = row.get(col).filter(|v| !v.is_empty()) {
                        if !v.starts_with("auto:") {
                            candidates.push((attr, v.clone()));
                        }
                    }
                }
                let mut chosen: Option<(Selector, Vec<u64>, String)> = None;
                for (attr, value) in candidates {
                    let mut cond: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    cond.insert(attr.to_string(), vec![value.clone()]);
                    if !side.is_empty() {
                        cond.insert("side".into(), vec![side.clone()]);
                    }
                    if mn && !neuromere.is_empty() {
                        cond.insert("soma_neuromere".into(), vec![neuromere.clone()]);
                    }
                    let ids: Vec<u64> = nodes
                        .iter()
                        .filter(|n| cond.iter().all(|(a, v)| n.get(a) == Some(v[0].as_str())))
                        .map(|n| n.id)
                        .collect();
                    if !ids.is_empty() {
                        let rule = cond
                            .iter()
                            .map(|(a, v)| format!("{a}={}", v[0]))
                            .collect::<Vec<_>>()
                            .join(" & ");
                        chosen = Some((
                            Selector {
                                conditions: cond,
                                ..Selector::default()
                            },
                            ids,
                            rule,
                        ));
                        break;
                    }
                }
                match chosen {
                    Some((sel, ids, rule)) => {
                        output_rows.push(json!({"channel": ch, "label": label, "rule": rule,
                            "cells": ids.len(), "banc_type": row.get("cell_type_banc")}));
                        mandatory.extend(&ids);
                        map.insert(label.clone(), sel);
                    }
                    None => output_rows.push(json!({"channel": ch, "label": label,
                        "rule": null, "cells": 0, "banc_type": row.get("cell_type_banc")})),
                }
            }
        }
    }

    // ------------------------------------------------------------ inputs
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut by_kind: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (k, s) in sensors.iter().enumerate() {
        let kind = s["kind"].as_str().unwrap_or("unknown");
        let kind = kind.strip_prefix("legacy-").unwrap_or(kind).to_string();
        by_kind.entry(kind).or_default().push(k);
    }
    for (kind, idx) in &by_kind {
        groups.insert(
            format!("input:{kind}"),
            idx.iter().map(|&k| inputs[k].clone()).collect(),
        );
    }
    let sensor_name = |k: usize| sensors[k]["name"].as_str().unwrap_or_default().to_string();
    let pool = |pred: &dyn Fn(&Node) -> bool| -> Vec<u64> {
        nodes.iter().filter(|n| pred(n)).map(|n| n.id).collect()
    };
    let mut input_rows: Vec<Value> = Vec::new();
    let mut bind_dealt = |labels: &[usize], ids: Vec<u64>, rule: &str, note: &str| {
        let dealt = deal(&ids, labels.len());
        for (&k, cell_ids) in labels.iter().zip(dealt) {
            input_rows.push(
                json!({"label": inputs[k], "sensor": sensor_name(k), "rule": rule,
                "cells": cell_ids.len(), "pool": ids.len(), "note": note}),
            );
            if !cell_ids.is_empty() {
                mandatory.extend(&cell_ids);
                map.insert(inputs[k].clone(), nodes_selector(&pop_name, &cell_ids));
            }
        }
    };
    let pick = |kind: &str, f: &dyn Fn(&Value) -> bool| -> Vec<usize> {
        by_kind
            .get(kind)
            .map(|v| v.iter().copied().filter(|&k| f(&sensors[k])).collect())
            .unwrap_or_default()
    };
    // Johnston's organ, auditory (JO-A/B), by side.
    for side in ["left", "right"] {
        let labels = pick("acoustic", &|s| {
            s["name"]
                .as_str()
                .is_some_and(|n| n.contains(&format!("_{side}_")))
        });
        if labels.is_empty() {
            continue;
        }
        let ids = pool(&|n| is(n, "cell_sub_class", "auditory") && is(n, "side", side));
        bind_dealt(
            &labels,
            ids,
            &format!("cell_sub_class=auditory & side={side}"),
            "frequency tuning is not annotated per neuron: the side's JO-A/B afferents are dealt round-robin over the three bands",
        );
    }
    // Leg bristles: front legs, hind legs, middle leg by side.
    for (word, sub, side) in [
        ("front", "ProLN", None),
        ("rear", "MetaLN", None),
        ("left", "MesoLN", Some("left")),
        ("right", "MesoLN", Some("right")),
    ] {
        let labels = pick("contact", &|s| {
            s["name"]
                .as_str()
                .is_some_and(|n| n.ends_with(&format!("_{word}")))
        });
        if labels.is_empty() {
            continue;
        }
        let ids = pool(&|n| {
            is(n, "cell_sub_class", "leg bristle")
                && is(n, "entry_nerve", sub)
                && side.is_none_or(|s| is(n, "side", s))
        });
        let rule = match side {
            Some(s) => format!("cell_sub_class=leg bristle & entry_nerve={sub} & side={s}"),
            None => format!("cell_sub_class=leg bristle & entry_nerve={sub}"),
        };
        bind_dealt(
            &labels,
            ids,
            &rule,
            "the body's thorax touch sensor stands for the legs' bristles on that side of the body",
        );
    }
    // Halteres (gyroscope) and Johnston's organ wind/gravity (accelerometer).
    for (kind, sub, note) in [
        (
            "gyro",
            "haltere",
            "halteres sense body rotation (Coriolis); axes are not annotated, afferents dealt round-robin",
        ),
        (
            "accel",
            "wind_gravity",
            "JO-C/E sense antennal deflection by gravity and wind; axes are not annotated, afferents dealt round-robin",
        ),
    ] {
        let labels = pick(kind, &|_| true);
        if labels.is_empty() {
            continue;
        }
        let ids = pool(&|n| is(n, "cell_sub_class", sub));
        bind_dealt(&labels, ids, &format!("cell_sub_class={sub}"), note);
    }
    let mut virtual_populations = Vec::new();
    for (kind, name, reason) in [
        (
            "camera",
            "virtual_compound_eye",
            "the male CNS v1.0 has no R1-R6 photoreceptors and no virtual input population, and the eye's optic lobe is outside this VNC subset: the 384 eye channels are a virtual photoreceptor population with no projection (not connectome data)",
        ),
        (
            "range",
            "virtual_range_finder",
            "a range finder has no fly sense organ: the 24 proximity channels are a virtual population with no projection",
        ),
    ] {
        let labels: Vec<String> = pick(kind, &|_| true)
            .into_iter()
            .map(|k| inputs[k].clone())
            .collect();
        if !labels.is_empty() {
            virtual_populations.push(VirtualPopulation {
                name: name.into(),
                reason: reason.into(),
                channels: labels,
                targets: None,
            });
        }
    }
    for (kind, idx) in &by_kind {
        if !["acoustic", "contact", "gyro", "accel", "camera", "range"].contains(&kind.as_str()) {
            say(&format!("{} {kind} channels left unbound", idx.len()));
        }
    }
    // Output groups by leg (joint mode) or by class (identity mode).
    for (ch, label) in outputs.iter().enumerate() {
        let act = actuators
            .iter()
            .find(|a| {
                a["readout"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|r| r["channel"].as_u64() == Some(ch as u64))
            })
            .and_then(|a| a["name"].as_str())
            .unwrap_or("none");
        let leg = act.split('_').next().unwrap_or("none");
        groups
            .entry(format!("output:{leg}"))
            .or_default()
            .push(label.clone());
    }

    // ------------------------------------------------------------ subset
    let afferents: BTreeSet<u64> = map
        .iter()
        .filter(|(l, _)| inputs.contains(l))
        .flat_map(|(_, s)| s.nodes.iter())
        .filter_map(|r| r.rsplit_once(':').and_then(|(_, i)| i.parse().ok()))
        .collect();
    let motor_targets: BTreeSet<u64> = match o.mode {
        OutputMode::Joint => joint_mn.clone(),
        OutputMode::Identity => mandatory.difference(&afferents).copied().collect(),
    };
    let budget = o.max_hidden;
    if mandatory.len() > budget {
        bail!(
            "{} bound cells exceed --max-hidden {budget}",
            mandatory.len()
        );
    }
    let motor_like = |n: &Node| {
        matches!(
            n.get("super_class"),
            Some("vnc_motor") | Some("cb_motor") | Some("motor")
        )
    };
    let mut premotor_syn: HashMap<u64, u64> = HashMap::new();
    let mut sensory_syn: HashMap<u64, u64> = HashMap::new();
    let mut edge_rows = 0u64;
    if o.chunk_rows > 0 {
        say("streaming the edge file");
        let mut chunks =
            aarnn_sonata::stream::EdgeChunks::open(&o.circuit, None, &[], o.chunk_rows)?;
        let total = chunks.total;
        for c in chunks.by_ref() {
            let c = c?;
            for (s, t) in c.source.iter().zip(&c.target) {
                if motor_targets.contains(t) {
                    *premotor_syn.entry(*s).or_default() += 1;
                }
                if afferents.contains(s) {
                    *sensory_syn.entry(*t).or_default() += 1;
                }
            }
            edge_rows = c.rows.end;
            if o.progress && (edge_rows / o.chunk_rows) % 10 == 0 {
                eprintln!("[fly-binding] edges {edge_rows}/{total}");
            }
        }
    }
    let rank = |m: &HashMap<u64, u64>| -> Vec<(u64, u64)> {
        let mut v: Vec<(u64, u64)> = m
            .iter()
            .filter(|(id, _)| !mandatory.contains(id) && !motor_like(&nodes[**id as usize]))
            .map(|(id, n)| (*id, *n))
            .collect();
        v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        v
    };
    let premotor = rank(&premotor_syn);
    let sensory_targets = rank(&sensory_syn);
    let mut subset: BTreeSet<u64> = mandatory.clone();
    let room = budget - subset.len();
    let premotor_room = room * 2 / 3;
    let mut premotor_taken = 0usize;
    for (id, _) in &premotor {
        if premotor_taken >= premotor_room {
            break;
        }
        if subset.insert(*id) {
            premotor_taken += 1;
        }
    }
    let mut sensory_taken = 0usize;
    for (id, _) in &sensory_targets {
        if subset.len() >= budget {
            break;
        }
        if subset.insert(*id) {
            sensory_taken += 1;
        }
    }
    // Any room left: more premotor cells.
    for (id, _) in &premotor {
        if subset.len() >= budget {
            break;
        }
        if subset.insert(*id) {
            premotor_taken += 1;
        }
    }
    let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
    for &id in &subset {
        *by_class
            .entry(
                nodes[id as usize]
                    .get("super_class")
                    .unwrap_or("unannotated")
                    .to_string(),
            )
            .or_default() += 1;
    }
    say(&format!(
        "subset: {} cells ({} bound, {premotor_taken} premotor, {sensory_taken} sensory targets)",
        subset.len(),
        mandatory.len()
    ));

    // ------------------------------------------------------------ write
    std::fs::create_dir_all(&o.out)?;
    let set_name = "fly_binding_subset";
    let circuit_dir = o
        .circuit
        .canonicalize()?
        .parent()
        .context("circuit config directory")?
        .to_path_buf();
    let raw_cfg: Value = serde_json::from_str(&std::fs::read_to_string(&o.circuit)?)?;
    let mut node_sets: Value = match raw_cfg["node_sets_file"].as_str() {
        Some(p) => {
            let p = circuit_dir.join(p.replace("$BASE_DIR/", "").replace("$BASE_DIR", ""));
            serde_json::from_str(&std::fs::read_to_string(&p)?)?
        }
        None => json!({}),
    };
    node_sets[set_name] =
        json!({"population": pop_name, "node_id": subset.iter().collect::<Vec<_>>()});
    let node_sets_path = o.out.join("node_sets.json");
    std::fs::write(&node_sets_path, serde_json::to_vec(&node_sets)?)?;
    let mut cfg = raw_cfg.clone();
    cfg["manifest"]["$BASE_DIR"] = json!(circuit_dir.to_string_lossy());
    cfg["node_sets_file"] = json!(node_sets_path.canonicalize()?.to_string_lossy());
    let cfg_path = o.out.join("circuit_config.json");
    std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg)?)?;

    let mode = match o.mode {
        OutputMode::Joint => "joint",
        OutputMode::Identity => "identity",
    };
    let binding = BodyBinding {
        profile: profile.clone(),
        graph: None,
        inputs: inputs.clone(),
        outputs: outputs.clone(),
        map,
        match_attributes: Vec::new(),
        output_weight: 1.0,
        groups,
        virtual_populations,
        provenance: Some(json!({
            "generator": "aarnn-connectome-import sonata-fly-binding",
            "graph": o.graph.to_string_lossy(),
            "output_mode": mode,
            "output_rule": match o.mode {
                OutputMode::Joint => "each output channel = the leg MNs whose muscle (MANC cell type -> muscle, fly_motor.rs) turns the channel's actuator joint in the channel's readout direction; leg from cell_sub_class, side from root_side/side; the body's output labels (BANC ids of a legacy network) name channels only",
                OutputMode::Identity => "each output label = its male CNS counterpart by type (outputs_48.csv: FlyWire type, male CNS type or MANC type, with side and, for MNs, neuromere)",
            },
            "input_rule": "afferents dealt round-robin by node id; camera and range are virtual populations",
        })),
    };
    binding.validate()?;
    std::fs::write(
        o.out.join("binding.json"),
        serde_json::to_vec_pretty(&binding)?,
    )?;
    std::fs::write(o.out.join("mn_joints.csv"), mn_rows.join("\n") + "\n")?;
    let unassigned_json: BTreeMap<&String, usize> =
        unassigned.iter().map(|(k, v)| (k, v.len())).collect();
    let summary = json!({
        "schema": "aarnn-sonata-fly-binding-v1",
        "circuit": o.circuit.to_string_lossy(),
        "population": pop_name,
        "nodes": nodes.len(),
        "output_mode": mode,
        "leg_mns_assigned": leg_mns.len(),
        "leg_mns_unassigned": unassigned_json,
        "outputs": output_rows,
        "inputs": input_rows,
        "subset": {
            "node_set": set_name, "cells": subset.len(), "bound": mandatory.len(),
            "premotor": premotor_taken, "sensory_targets": sensory_taken,
            "by_super_class": by_class, "edge_rows_read": edge_rows,
            "premotor_candidates": premotor.len(),
            "sensory_target_candidates": sensory_targets.len(),
        },
        "files": {
            "binding": o.out.join("binding.json").to_string_lossy(),
            "circuit_config": cfg_path.to_string_lossy(),
            "node_sets": node_sets_path.to_string_lossy(),
            "mn_joints": o.out.join("mn_joints.csv").to_string_lossy(),
        },
    });
    std::fs::write(
        o.out.join("coverage.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    Ok(summary)
}

/// Used by tests: the joint and action a muscle maps to.
pub fn joint_of_muscle(target: &str) -> Option<(&'static str, &'static str)> {
    muscle_joint(target).map(|(j, a)| (j, a.name(j)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_leg_muscle_with_a_body_axis_maps_to_one_joint() {
        for t in [
            "Ti extensor MN",
            "Ti flexor MN",
            "Acc. ti flexor MN",
            "Tr extensor MN",
            "Tr flexor MN",
            "Acc. tr flexor MN",
            "Sternotrochanter MN",
            "Tergotr. MN",
            "ltm MN",
            "Ta depressor MN",
            "Ta levator MN",
            "Sternal anterior rotator MN",
            "Sternal posterior rotator MN",
            "Pleural remotor/abductor MN",
            "Tergopleural/Pleural promotor MN",
        ] {
            let m = manc_type_target(t).unwrap();
            assert!(joint_of_muscle(m).is_some(), "{t} -> {m}");
        }
        // No single-axis joint in the body for these.
        assert!(joint_of_muscle("femur_reductor_muscle").is_none());
        assert!(joint_of_muscle("sternal_adductor_muscle").is_none());
        assert_eq!(
            joint_of_muscle("tibia_extensor_muscle"),
            Some(("tibia", "extension"))
        );
        assert_eq!(
            joint_of_muscle("pleural_remotor_and_abductor_muscle"),
            Some(("coxa", "remotion"))
        );
    }

    #[test]
    fn dealing_gives_each_afferent_one_channel() {
        let d = deal(&[1, 2, 3, 4, 5, 6, 7], 3);
        assert_eq!(d, vec![vec![1, 4, 7], vec![2, 5], vec![3, 6]]);
        assert_eq!(deal(&[], 2), vec![Vec::<u64>::new(), Vec::new()]);
    }

    #[test]
    fn csv_reader_handles_quotes() {
        let r = parse_csv("a,b,c\n1,\"x, y\",\"he said \"\"hi\"\"\"\n2,,z\n");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["b"], "x, y");
        assert_eq!(r[0]["c"], "he said \"hi\"");
        assert_eq!(r[1]["b"], "");
    }
}
