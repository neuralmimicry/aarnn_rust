// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Male CNS v1.0 R1-R6 completion (biomimetic Drosophila plan, M4): most
//! outer photoreceptors are missing or fragments, while the lamina cartridges
//! (one L1 per column) are complete. Each cartridge receives six R1-R6
//! terminals (neural superposition), so the column structure fixes how many
//! are missing per cartridge. The completion is RECONSTRUCTION, NOT
//! CONNECTOME: every reconstructed terminal gets the median synapse counts of
//! the traced R1-R6 terminals onto each lamina target type.
//!
//! Method:
//! 1. Cartridges: L1 cells (side from `somaSide`, column from
//!    `assignedOlHex1/2`).
//! 2. Every R1-R6 body is assigned to the cartridge of its strongest
//!    postsynaptic L1/L2/L3 partner (lamina cells share their L1's column).
//! 3. Template: per target type, the median synapses per traced R1-R6
//!    (status Traced) among those with at least `min_out` lamina synapses.
//! 4. Per cartridge: present = traced terminals assigned to it, missing =
//!    max(0, 6 - present); each missing terminal is a reconstructed unit
//!    with the template's synapses onto the cartridge's own target cells.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::Result;
use serde_json::{Value, json};

use crate::feather;
use crate::inspect::cell_text;

const LAMINA_TYPES: &[&str] = &[
    "L1", "L2", "L3", "L4", "L5", "C2", "C3", "T1", "Lawf1", "Lawf2",
];

struct Cell {
    ty: String,
    side: Option<String>,
    hex: Option<(i64, i64)>,
    traced: bool,
}

fn text(b: &arrow_array::RecordBatch, name: &str, i: usize) -> Option<String> {
    let a = b.column_by_name(name)?;
    cell_text(a.as_ref(), i).filter(|s| !s.is_empty())
}

pub struct Output {
    pub report: Value,
    pub cartridges_csv: String,
    pub template_csv: String,
}

pub fn reconstruct(annotations: &Path, weights: &Path, min_out: u32) -> Result<Output> {
    // Cells of interest: R1-R6 and the lamina types.
    let mut cells: HashMap<i64, Cell> = HashMap::new();
    feather::for_each_batch(annotations, |b| {
        let ids = feather::integers(b, "bodyId")?;
        let h1 = feather::floats(b, "assignedOlHex1")?;
        let h2 = feather::floats(b, "assignedOlHex2")?;
        for i in 0..b.num_rows() {
            let (Some(id), Some(ty)) = (ids[i], text(b, "type", i)) else {
                continue;
            };
            if ty != "R1-R6" && !LAMINA_TYPES.contains(&ty.as_str()) {
                continue;
            }
            let side = text(b, "somaSide", i).or_else(|| text(b, "rootSide", i));
            let hex = match (h1[i], h2[i]) {
                (Some(a), Some(c)) => Some((a as i64, c as i64)),
                _ => None,
            };
            let traced = matches!(text(b, "status", i).as_deref(), Some("Traced" | "Anchor"));
            cells.insert(
                id,
                Cell {
                    ty,
                    side,
                    hex,
                    traced,
                },
            );
        }
        Ok(())
    })?;
    // Cartridges keyed by (side, hex) from L1.
    let mut cart_of_l1: HashMap<(String, (i64, i64)), i64> = HashMap::new();
    for (&id, c) in &cells {
        if c.ty == "L1"
            && let (Some(s), Some(h)) = (&c.side, c.hex)
        {
            cart_of_l1.insert((s.clone(), h), id);
        }
    }
    // R1-R6 -> lamina synapses.
    let mut r_out: HashMap<i64, Vec<(i64, u32)>> = HashMap::new();
    feather::for_each_batch(weights, |b| {
        let pre = feather::integers(b, "body_pre")?;
        let post = feather::integers(b, "body_post")?;
        let w = feather::integers(b, "weight")?;
        for i in 0..b.num_rows() {
            let (Some(a), Some(p), Some(c)) = (pre[i], post[i], w[i]) else {
                continue;
            };
            let Some(ca) = cells.get(&a) else { continue };
            if ca.ty != "R1-R6" {
                continue;
            }
            if cells.get(&p).is_some_and(|cp| cp.ty != "R1-R6") {
                r_out.entry(a).or_default().push((p, c.max(0) as u32));
            }
        }
        Ok(())
    })?;
    // Assign every R1-R6 to the cartridge of its strongest L1/L2/L3 partner.
    let mut present: HashMap<(String, (i64, i64)), (u32, u32)> = HashMap::new(); // (traced, fragments)
    let mut per_type: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut traced_used = 0u32;
    let mut unassigned = 0u32;
    for (&r, outs) in &r_out {
        let rc = &cells[&r];
        let best = outs
            .iter()
            .filter(|(p, _)| matches!(cells[p].ty.as_str(), "L1" | "L2" | "L3"))
            .max_by_key(|(_, c)| *c);
        let key = best.and_then(|(p, _)| {
            let cp = &cells[p];
            Some((cp.side.clone()?, cp.hex?))
        });
        let Some(key) = key else {
            unassigned += 1;
            continue;
        };
        let e = present.entry(key).or_default();
        if rc.traced {
            e.0 += 1;
        } else {
            e.1 += 1;
        }
        let total: u32 = outs.iter().map(|(_, c)| c).sum();
        if rc.traced && total >= min_out {
            traced_used += 1;
            let mut by: BTreeMap<&str, u32> = BTreeMap::new();
            for (p, c) in outs {
                *by.entry(cells[p].ty.as_str()).or_default() += c;
            }
            for t in LAMINA_TYPES {
                per_type
                    .entry(t.to_string())
                    .or_default()
                    .push(by.get(t).copied().unwrap_or(0));
            }
        }
    }
    let median = |v: &mut Vec<u32>| -> u32 {
        if v.is_empty() {
            return 0;
        }
        v.sort_unstable();
        v[v.len() / 2]
    };
    let template: BTreeMap<String, u32> = per_type
        .iter_mut()
        .map(|(t, v)| (t.clone(), median(v)))
        .collect();
    let mut template_csv =
        String::from("target_type,median_synapses_per_r1r6_terminal,n_terminals\n");
    for (t, m) in &template {
        template_csv.push_str(&format!("{t},{m},{traced_used}\n"));
    }
    // Per cartridge.
    let mut keys: Vec<&(String, (i64, i64))> = cart_of_l1.keys().collect();
    keys.sort();
    let mut csv = String::from(
        "side,hex1,hex2,l1_body,r1r6_traced,r1r6_fragments,r1r6_reconstructed,source\n",
    );
    let mut by_side: BTreeMap<String, (u64, u64, u64, u64)> = BTreeMap::new();
    for k in keys {
        let (t, f) = present.get(k).copied().unwrap_or((0, 0));
        let recon = 6u32.saturating_sub(t);
        csv.push_str(&format!(
            "{},{},{},{},{t},{f},{recon},{}\n",
            k.0,
            k.1.0,
            k.1.1,
            cart_of_l1[k],
            if recon == 0 {
                "connectome"
            } else {
                "reconstruction (median template)"
            }
        ));
        let e = by_side.entry(k.0.clone()).or_default();
        e.0 += 1;
        e.1 += t as u64;
        e.2 += f as u64;
        e.3 += recon as u64;
    }
    let sides: BTreeMap<String, Value> = by_side
        .iter()
        .map(|(s, (n, t, f, r))| {
            (
                s.clone(),
                json!({"cartridges": n, "r1r6_traced_assigned": t,
                "r1r6_fragments_assigned": f, "r1r6_reconstructed": r,
                "r1r6_expected": n * 6}),
            )
        })
        .collect();
    let report = json!({
        "schema": "aarnn-malecns-r1r6-reconstruction-v1",
        "status": "reconstruction, not connectome",
        "method": "six R1-R6 terminals per lamina cartridge (L1 column); traced terminals assigned to the cartridge of their strongest L1/L2/L3 partner; each missing terminal gets the median synapses of traced terminals onto each lamina type; untraced fragments in a cartridge are replaced by its reconstructed terminals (not added to them)",
        "r1r6_bodies": cells.values().filter(|c| c.ty == "R1-R6").count(),
        "r1r6_traced": cells.values().filter(|c| c.ty == "R1-R6" && c.traced).count(),
        "r1r6_with_lamina_output": r_out.len(),
        "r1r6_unassigned": unassigned,
        "template_terminals": traced_used,
        "template_min_lamina_synapses": min_out,
        "template": template,
        "by_side": sides,
    });
    Ok(Output {
        report,
        cartridges_csv: csv,
        template_csv,
    })
}
