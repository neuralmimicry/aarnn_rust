// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Conversion of the reconciled connectome to `aarnn-explorer-sparse-v1`
//! (docs/connectome-explorer/data-formats.md) under a declared, versioned
//! assumption file, plus the degree-preserving shuffled control.
//!
//! Network interface: every real cell keeps its source ID. Receptor cells are
//! *hidden* cells so that their own synapses and gap junctions are kept (the
//! native format gives sensory channels no inputs). Each receptor cell is
//! driven by one transducer channel `in.<cell>` (role `sensory`) bound to a
//! body sensor of its modality. The four pooled tail-muscle columns are the
//! outputs (role `output`); the motor neurons reach them through their real
//! neuromuscular contacts.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::dataset::{Cell, Connectome, Group, MUSCLES, Transmitter};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assumptions {
    pub assumption_version: String,
    pub description: String,
    /// Sign per transmitter label (`Transmitter::label`); a label without a
    /// sign, or `unknown`, follows `unknown_sign`.
    pub signs: BTreeMap<String, i8>,
    /// `exclude` (edges from cells of unknown sign are left out of the
    /// executable network and listed) or `excitatory` / `inhibitory`.
    pub unknown_sign: String,
    /// Native weight per um of chemical contact depth (hidden -> hidden).
    pub chemical_scale: f64,
    /// Optional cap on the depth of one chemical pair (um) before scaling.
    #[serde(default)]
    pub chemical_cap_um: Option<f64>,
    /// Optional extra factor per presynaptic transmitter label on chemical
    /// (not neuromuscular) edges; absent labels use 1.
    #[serde(default)]
    pub transmitter_scale: BTreeMap<String, f64>,
    /// Native weight per um of neuromuscular contact depth (MN -> muscle).
    pub nmj_scale: f64,
    /// Native gap conductance per um of gap-junction contact depth.
    pub electrical_scale: f64,
    /// Keep chemical self-contacts (autapses); default false.
    #[serde(default)]
    pub keep_autapses: bool,
    /// Transducer weight onto the receptor cell, per modality.
    pub transducer_weight: BTreeMap<String, f64>,
    /// Bio parameters shared by every non-sensory cell, then per class.
    pub cell_defaults: BTreeMap<String, Value>,
    #[serde(default)]
    pub class_overrides: BTreeMap<String, BTreeMap<String, Value>>,
    /// Per-cell overrides (applied as a cell-specific type `<class>@<id>`).
    #[serde(default)]
    pub cell_overrides: BTreeMap<String, BTreeMap<String, Value>>,
    #[serde(default)]
    pub net_overrides: BTreeMap<String, Value>,
}

/// Modality of a receptor class (the body sensor kind that drives it).
pub fn modality(class: &str) -> Option<&'static str> {
    match class {
        "PR-I" | "PR-II" | "PR-III" => Some("light"),
        "Ant" => Some("gravity"),
        "Cor" => Some("pressure"),
        "RTEN" | "aATEN" | "pATEN" => Some("touch-trunk"),
        "DCEN" | "PNS" | "BTN" => Some("touch-tail"),
        _ => None,
    }
}

pub fn transducer_id(cell: &str) -> String {
    format!("in.{cell}")
}

/// Ordered receptor cells (the transducer channel order of every network
/// and of the body's sensors).
pub fn receptors(c: &Connectome) -> Vec<&Cell> {
    let order = [
        "PR-I", "PR-II", "PR-III", "Ant", "Cor", "RTEN", "aATEN", "pATEN", "DCEN", "PNS", "BTN",
    ];
    let mut out: Vec<&Cell> = c
        .cells
        .iter()
        .filter(|x| x.group == Group::Sensory)
        .collect();
    out.sort_by_key(|x| {
        (
            order
                .iter()
                .position(|o| *o == x.class)
                .unwrap_or(order.len()),
            natural_key(&x.id),
        )
    });
    out
}

/// Natural sort key: `pr2` before `pr10`.
pub fn natural_key(s: &str) -> (String, u64, String) {
    let i = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
    let j = s[i..]
        .find(|c: char| !c.is_ascii_digit())
        .map(|k| k + i)
        .unwrap_or(s.len());
    (
        s[..i].to_string(),
        s[i..j].parse().unwrap_or(0),
        s[j..].to_string(),
    )
}

pub struct Converted {
    pub executable: Value,
    pub structural: Value,
    pub report: Value,
}

fn sign_of(a: &Assumptions, t: Transmitter) -> Result<Option<i8>, String> {
    if let Some(s) = a.signs.get(t.label()) {
        if *s != 1 && *s != -1 {
            return Err(format!("sign for {} must be 1 or -1", t.label()));
        }
        return Ok(Some(*s));
    }
    match a.unknown_sign.as_str() {
        "exclude" => Ok(None),
        "excitatory" => Ok(Some(1)),
        "inhibitory" => Ok(Some(-1)),
        u => Err(format!(
            "unknown_sign {u:?}: exclude, excitatory or inhibitory"
        )),
    }
}

fn r6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

pub fn convert(
    c: &Connectome,
    a: &Assumptions,
    source_files: &[(String, String)],
) -> Result<Converted, String> {
    if !(a.chemical_scale.is_finite() && a.nmj_scale.is_finite() && a.electrical_scale.is_finite())
    {
        return Err("scales must be finite".into());
    }
    let receptors = receptors(c);
    let mut neurons = Vec::new();
    let mut edges_exec = Vec::new();
    let mut edges_struct = Vec::new();
    // Transducer channels first (their order is the sensory channel order).
    for r in &receptors {
        let m = modality(&r.class).ok_or("receptor without modality")?;
        neurons.push(json!({
            "id": transducer_id(&r.id), "role": "sensory", "type": "Transducer",
            "region": "transducer", "position_kind": "unknown",
            "cell_group": "transducer", "drives": r.id, "modality": m,
        }));
        let w = *a
            .transducer_weight
            .get(m)
            .ok_or_else(|| format!("no transducer weight for modality {m}"))?;
        let e = json!({"pre": transducer_id(&r.id), "post": r.id, "weight": w, "sign": 1,
                       "class": "chemical", "sign_source": "transducer (declared)"});
        edges_exec.push(e.clone());
        edges_struct.push(e);
    }
    // Hidden order: spiking cells first, then graded cells, muscles last.
    // The explorer's capture writes a tick's spikes before its graded
    // spike-equivalent events, and its GNAT construction requires events
    // sorted by (tick, micro, neuron): with mixed cell kinds that holds only
    // when every spiking cell precedes every graded one.
    let graded = |x: &Cell| -> bool {
        let mut g = a
            .cell_defaults
            .get("graded_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        for o in [a.class_overrides.get(&x.class), a.cell_overrides.get(&x.id)]
            .into_iter()
            .flatten()
        {
            if let Some(v) = o.get("graded_enabled").and_then(Value::as_bool) {
                g = v;
            }
        }
        g
    };
    let mut sorted: Vec<&Cell> = c.cells.iter().collect();
    sorted.sort_by_key(|x| (x.group == Group::Muscle, graded(x), natural_key(&x.id)));
    let mut type_of: BTreeMap<String, String> = BTreeMap::new();
    for cell in &sorted {
        let role = if cell.group == Group::Muscle {
            "output"
        } else {
            "hidden"
        };
        let ty = if a.cell_overrides.contains_key(&cell.id) {
            format!("{}@{}", cell.class, cell.id)
        } else {
            cell.class.clone()
        };
        type_of.insert(cell.id.clone(), ty.clone());
        let group = match cell.group {
            Group::Sensory => "sensory",
            Group::Inter => "interneuron",
            Group::Motor => "motor",
            Group::Muscle => "muscle",
        };
        let sign = sign_of(a, cell.transmitter)?;
        let mut n = json!({
            "id": cell.id, "role": role, "type": ty, "region": cell.region,
            "cell_group": group, "class": cell.class, "source_type": cell.source_type,
            "transmitter": cell.transmitter.label(), "sign": sign,
            "sign_source": cell.transmitter_source,
            "side": cell.side.map(|s| s.to_string()), "in_figure3": cell.in_fig3,
        });
        match cell.position {
            Some(p) => {
                n["position"] = json!(p);
                n["position_kind"] = json!("measured");
                n["position_units"] = json!("um (Figure 3: X, Y section plane; Z series depth)");
            }
            None => n["position_kind"] = json!("unknown"),
        }
        if !cell.cilium.is_empty() {
            n["cilium"] = json!(cell.cilium);
        }
        if !cell.notes.is_empty() {
            n["notes"] = json!(cell.notes);
        }
        neurons.push(n);
    }
    // Chemical and neuromuscular edges.
    let mut excluded_unknown: BTreeMap<String, (usize, f64)> = BTreeMap::new();
    let (mut chem_known, mut chem_unknown, mut nmj) = (0usize, 0usize, 0usize);
    let (mut depth_known, mut depth_unknown, mut depth_nmj) = (0.0, 0.0, 0.0);
    for ((pre, post), &d) in &c.chemical {
        let pc = c
            .cell(pre)
            .ok_or_else(|| format!("chemical pre {pre} unknown"))?;
        if pc.group == Group::Muscle {
            return Err(format!("muscle {pre} is presynaptic"));
        }
        let to_muscle = MUSCLES.contains(&post.as_str());
        let sign = sign_of(a, pc.transmitter)?;
        let depth = match a.chemical_cap_um {
            Some(cap) if !to_muscle => d.min(cap),
            _ => d,
        };
        let scale = if to_muscle {
            a.nmj_scale
        } else {
            a.chemical_scale
                * a.transmitter_scale
                    .get(pc.transmitter.label())
                    .copied()
                    .unwrap_or(1.0)
        };
        let mut e = json!({"pre": pre, "post": post, "class": "chemical", "depth_um": r6(d),
                           "sign_source": pc.transmitter_source});
        if to_muscle {
            e["nmj"] = json!(true);
            nmj += 1;
            depth_nmj += d;
        }
        match sign {
            Some(s) => {
                e["sign"] = json!(s);
                e["weight"] = json!(r6(f64::from(s) * scale * depth));
                edges_exec.push(e.clone());
                edges_struct.push(e);
                if !to_muscle {
                    chem_known += 1;
                    depth_known += d;
                }
            }
            None => {
                chem_unknown += 1;
                depth_unknown += d;
                let x = excluded_unknown.entry(pre.clone()).or_insert((0, 0.0));
                x.0 += 1;
                x.1 += d;
                edges_struct.push(e);
            }
        }
    }
    if a.keep_autapses {
        return Err("keep_autapses is not supported by the legacy runner's import".into());
    }
    // Electrical synapses.
    let mut gaps = 0usize;
    let mut depth_gap = 0.0;
    for ((x, y), &d) in &c.electrical {
        for id in [x, y] {
            let cell = c.cell(id).ok_or_else(|| format!("gap cell {id} unknown"))?;
            if cell.group == Group::Muscle {
                return Err(format!("gap junction on muscle {id}"));
            }
        }
        let e = json!({"pre": x, "post": y, "class": "electrical", "depth_um": r6(d),
                       "weight": r6(a.electrical_scale * d)});
        edges_exec.push(e.clone());
        edges_struct.push(e);
        gaps += 1;
        depth_gap += d;
    }
    // Dynamics: one declared type per class present (plus per-cell types).
    let mut types: BTreeMap<String, Value> = BTreeMap::new();
    for cell in &sorted {
        let ty = &type_of[&cell.id];
        if types.contains_key(ty) {
            continue;
        }
        let mut b: BTreeMap<String, Value> = a.cell_defaults.clone();
        if let Some(o) = a.class_overrides.get(&cell.class) {
            b.extend(o.clone());
        }
        if let Some(o) = a.cell_overrides.get(&cell.id) {
            b.extend(o.clone());
        }
        types.insert(ty.clone(), json!(b));
    }
    let dataset = json!({
        "name": "ciona-intestinalis-larva-ryan2016",
        "version": "eLife 5:e16962 source data v1 (Figure 16 data 1-2, Figure 3 data 1)",
        "specimen": "Ciona intestinalis tadpole larva, one serial-section EM specimen (Ryan, Lu and Meinertzhagen 2016)",
        "coverage": "CNS (177 neurons) plus PNS cells in the matrices and NMJs onto pooled left/right tail muscle; weights are cumulative contact depth (um), not synapse counts; signs from Kourakis et al. 2019",
        "licence": "CC-BY-4.0 (Ryan et al. 2016; Kourakis et al. 2019)",
        "source_files": source_files.iter().map(|(p, h)| json!({"path": p, "sha256": h})).collect::<Vec<_>>(),
    });
    let units = json!({"weight": "aarnn-native (sign x scale x cumulative contact depth um)", "delay": "ticks"});
    let dynamics = json!({
        "cell_types": types,
        "weight_conversion": "explicit-weight",
        "assumption_version": a.assumption_version,
        "net_overrides": a.net_overrides,
    });
    let executable = json!({
        "schema": "aarnn-explorer-sparse-v1", "dataset": dataset, "units": units,
        "neurons": neurons, "edges": edges_exec, "dynamics": dynamics,
    });
    let structural = json!({
        "schema": "aarnn-explorer-sparse-v1", "dataset": dataset, "units": units,
        "neurons": neurons, "edges": edges_struct,
    });
    let mut by_class: BTreeMap<String, usize> = BTreeMap::new();
    let mut by_transmitter: BTreeMap<String, usize> = BTreeMap::new();
    for cell in &c.cells {
        *by_class.entry(cell.class.clone()).or_default() += 1;
        *by_transmitter
            .entry(cell.transmitter.label().to_string())
            .or_default() += 1;
    }
    let report = json!({
        "schema": "ciona-connectome-report-v1",
        "assumption_version": a.assumption_version,
        "cells": c.cells.len(),
        "cells_in_figure3": c.cells.iter().filter(|x| x.in_fig3).count(),
        "receptor_cells": receptors.len(),
        "hidden_cells": c.cells.iter().filter(|x| x.group != Group::Muscle).count(),
        "motor_neurons": c.cells.iter().filter(|x| x.group == Group::Motor).count(),
        "muscle_outputs": c.cells.iter().filter(|x| x.group == Group::Muscle).count(),
        "by_class": by_class, "by_transmitter": by_transmitter,
        "chemical_pairs_total": c.chemical.len(),
        "chemical_pairs_signed": chem_known, "chemical_depth_signed_um": r6(depth_known),
        "chemical_pairs_unknown_sign_excluded": chem_unknown, "chemical_depth_unknown_um": r6(depth_unknown),
        "nmj_pairs": nmj, "nmj_depth_um": r6(depth_nmj),
        "electrical_pairs": gaps, "electrical_depth_um": r6(depth_gap),
        "autapses_left_out": c.autapses.len(), "gap_self_contacts_left_out": c.gap_self.len(),
        "gap_pairs_listed_in_both_orders_summed": c.gap_both_orders.len(),
        "unknown_sign_presynaptic_cells": excluded_unknown.iter().map(|(k, (n, d))| json!({"cell": k, "edges": n, "depth_um": r6(*d)})).collect::<Vec<_>>(),
        "exclusions": c.excluded,
        "notes": c.cells.iter().filter(|x| !x.notes.is_empty()).map(|x| json!({"cell": x.id, "notes": x.notes})).collect::<Vec<_>>(),
    });
    Ok(Converted {
        executable,
        structural,
        report,
    })
}

/// Degree-preserving shuffle of an executable sparse document.
///
/// - chemical hidden -> hidden edges: directed double-edge swaps
///   (a->b, c->d) => (a->d, c->b). Every cell keeps its in- and out-degree;
///   an edge keeps its weight with its presynaptic cell, so each cell keeps
///   its out-strength and its sign (Dale's principle as declared).
/// - electrical edges: undirected double-edge swaps preserving each cell's
///   gap degree; a weight stays with its edge slot.
/// - transducer and neuromuscular edges are fixed (the body interface).
///
/// Swaps never create self-contacts or duplicate pairs.
pub fn shuffle(doc: &Value, seed: u64, swaps_per_edge: usize) -> Result<(Value, Value), String> {
    let mut out = doc.clone();
    let role: BTreeMap<String, String> = doc["neurons"]
        .as_array()
        .ok_or("no neurons")?
        .iter()
        .map(|n| {
            (
                n["id"].as_str().unwrap_or("").to_string(),
                n["role"].as_str().unwrap_or("").to_string(),
            )
        })
        .collect();
    let edges = out["edges"].as_array_mut().ok_or("no edges")?;
    let is_hidden = |id: &str| role.get(id).map(String::as_str) == Some("hidden");
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut stats = BTreeMap::new();
    for class in ["chemical", "electrical"] {
        let idx: Vec<usize> = edges
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e["class"] == class
                    && is_hidden(e["pre"].as_str().unwrap_or(""))
                    && is_hidden(e["post"].as_str().unwrap_or(""))
            })
            .map(|(i, _)| i)
            .collect();
        let mut pairs: Vec<(String, String)> = idx
            .iter()
            .map(|&i| {
                (
                    edges[i]["pre"].as_str().unwrap().to_string(),
                    edges[i]["post"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let key = |a: &str, b: &str| -> (String, String) {
            if class == "electrical" && a > b {
                (b.to_string(), a.to_string())
            } else {
                (a.to_string(), b.to_string())
            }
        };
        let mut present: std::collections::BTreeSet<(String, String)> =
            pairs.iter().map(|(a, b)| key(a, b)).collect();
        let (mut done, mut tried) = (0usize, 0usize);
        let target = swaps_per_edge * pairs.len();
        while done < target && tried < 50 * target.max(1) {
            tried += 1;
            if pairs.len() < 2 {
                break;
            }
            let i = rng.usize(..pairs.len());
            let j = rng.usize(..pairs.len());
            if i == j {
                continue;
            }
            let (a, b) = pairs[i].clone();
            let (mut c, mut d) = pairs[j].clone();
            if class == "electrical" && rng.bool() {
                std::mem::swap(&mut c, &mut d);
            }
            if a == d || c == b || a == c || b == d {
                continue;
            }
            let (n1, n2) = (key(&a, &d), key(&c, &b));
            if present.contains(&n1) || present.contains(&n2) || n1 == n2 {
                continue;
            }
            present.remove(&key(&a, &b));
            present.remove(&key(&c, &d));
            present.insert(n1);
            present.insert(n2);
            pairs[i] = (a, d);
            pairs[j] = (c, b);
            done += 1;
        }
        for (k, &i) in idx.iter().enumerate() {
            edges[i]["pre"] = json!(pairs[k].0);
            edges[i]["post"] = json!(pairs[k].1);
            edges[i]["shuffled"] = json!(true);
        }
        stats.insert(
            class,
            json!({"edges": pairs.len(), "swaps": done, "attempts": tried}),
        );
    }
    let version = out["dynamics"]["assumption_version"]
        .as_str()
        .unwrap_or("")
        .to_string();
    out["dynamics"]["assumption_version"] = json!(format!("{version}+degree-shuffle-seed{seed}"));
    out["dataset"]["version"] = json!(format!(
        "{} | CONTROL: degree-preserving shuffle seed {seed}",
        out["dataset"]["version"].as_str().unwrap_or("")
    ));
    Ok((
        out,
        json!({"seed": seed, "swaps_per_edge": swaps_per_edge, "classes": stats}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn doc() -> Value {
        let mut neurons = vec![json!({"id": "in.a", "role": "sensory"})];
        let names: Vec<String> = (0..12).map(|i| format!("h{i}")).collect();
        for n in &names {
            neurons.push(json!({"id": n, "role": "hidden"}));
        }
        neurons.push(json!({"id": "mu", "role": "output"}));
        let mut edges = vec![
            json!({"pre": "in.a", "post": "h0", "class": "chemical", "weight": 1.0}),
            json!({"pre": "h11", "post": "mu", "class": "chemical", "weight": 2.0}),
        ];
        let mut rng = fastrand::Rng::with_seed(3);
        let mut seen = BTreeSet::new();
        while seen.len() < 40 {
            let (a, b) = (rng.usize(..12), rng.usize(..12));
            if a != b && seen.insert((a, b)) {
                let w = if a % 3 == 0 { -1.0 } else { 1.0 } * (1.0 + a as f64);
                edges.push(
                    json!({"pre": names[a], "post": names[b], "class": "chemical", "weight": w}),
                );
            }
        }
        let mut gseen = BTreeSet::new();
        while gseen.len() < 15 {
            let (a, b) = (rng.usize(..12), rng.usize(..12));
            if a < b && gseen.insert((a, b)) {
                edges.push(json!({"pre": names[a], "post": names[b], "class": "electrical", "weight": 0.5}));
            }
        }
        json!({"neurons": neurons, "edges": edges, "dynamics": {"assumption_version": "t"}, "dataset": {"version": "t"}})
    }

    fn degrees(
        d: &Value,
        class: &str,
    ) -> (
        BTreeMap<String, usize>,
        BTreeMap<String, usize>,
        BTreeMap<String, f64>,
    ) {
        let (mut out, mut inn, mut strength) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
        for e in d["edges"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["class"] == class)
        {
            let (a, b) = (e["pre"].as_str().unwrap(), e["post"].as_str().unwrap());
            *out.entry(a.to_string()).or_default() += 1;
            *inn.entry(b.to_string()).or_default() += 1;
            *strength.entry(a.to_string()).or_default() += e["weight"].as_f64().unwrap();
            if class == "electrical" {
                *out.entry(b.to_string()).or_default() += 1;
            }
        }
        (out, inn, strength)
    }

    #[test]
    fn shuffle_preserves_degrees_signs_and_io() {
        let d = doc();
        let (s, stats) = shuffle(&d, 7, 10).unwrap();
        assert!(stats["classes"]["chemical"]["swaps"].as_u64().unwrap() > 100);
        let (o0, i0, w0) = degrees(&d, "chemical");
        let (o1, i1, w1) = degrees(&s, "chemical");
        assert_eq!((o0, i0), (o1, i1));
        for (k, v) in w0 {
            assert!((w1[&k] - v).abs() < 1e-9, "out-strength of {k} changed");
        }
        assert_eq!(degrees(&d, "electrical").0, degrees(&s, "electrical").0);
        let edges = s["edges"].as_array().unwrap();
        let mut pairs = BTreeSet::new();
        for e in edges {
            let (a, b) = (e["pre"].as_str().unwrap(), e["post"].as_str().unwrap());
            assert_ne!(a, b, "self-contact created");
            let key = if e["class"] == "electrical" && a > b {
                (b, a)
            } else {
                (a, b)
            };
            assert!(
                pairs.insert((e["class"].to_string(), key)),
                "duplicate pair {key:?}"
            );
        }
        // Interface edges are untouched, and the shuffle differs from the source.
        assert_eq!(edges[0], d["edges"][0]);
        assert_eq!(edges[1], d["edges"][1]);
        assert_ne!(s["edges"], d["edges"]);
        let (again, _) = shuffle(&d, 7, 10).unwrap();
        assert_eq!(again, s, "shuffle is deterministic per seed");
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["pr10", "pr2", "pr1", "pra"];
        v.sort_by_key(|s| natural_key(s));
        assert_eq!(v, vec!["pr1", "pr2", "pr10", "pra"]);
    }
}
