// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Cross-check a SONATA circuit built from the male CNS v1.0 connectome
//! (the Open Brain Institute's `MaleCNS-v1.0-NEURON-v1`) against Janelia's
//! flat connectome: neuron set, per-neuron type and transmitter, connection
//! and synapse totals, and per-neuron weights for a sample.
//!
//! ```text
//! cargo run --release -p aarnn-connectome-import --example sonata_malecns_xcheck -- \
//!   --sonata <circuit_config.json> --annotations <body-annotations-...feather> \
//!   --nts <body-neurotransmitters-...feather> --weights <connectome-weights-...feather> \
//!   [--stats <aarnn-sonata stats output.json>] --out report.json
//! ```
//!
//! Reads the SONATA nodes only (no edges): edge totals and the sample's
//! per-partner synapse counts come from `aarnn-sonata stats` (one streamed
//! pass over the edges file), passed with `--stats`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use aarnn_connectome_import::feather;
use aarnn_sonata::table::Kind;
use aarnn_sonata::{ImportOptions, import};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

struct Args {
    sonata: PathBuf,
    annotations: PathBuf,
    nts: PathBuf,
    weights: Vec<PathBuf>,
    stats: Option<PathBuf>,
    out: PathBuf,
}

fn args() -> Result<Args> {
    let mut a = std::env::args().skip(1);
    let mut sonata = None;
    let mut annotations = None;
    let mut nts = None;
    let mut weights = Vec::new();
    let mut stats = None;
    let mut out = None;
    while let Some(k) = a.next() {
        let v = a.next().with_context(|| format!("{k} needs a value"))?;
        match k.as_str() {
            "--sonata" => sonata = Some(v.into()),
            "--annotations" => annotations = Some(v.into()),
            "--nts" => nts = Some(v.into()),
            "--weights" => weights.push(v.into()),
            "--stats" => stats = Some(v.into()),
            "--out" => out = Some(v.into()),
            _ => bail!("unknown argument {k}"),
        }
    }
    Ok(Args {
        sonata: sonata.context("--sonata")?,
        annotations: annotations.context("--annotations")?,
        nts: nts.context("--nts")?,
        weights,
        stats,
        out: out.context("--out")?,
    })
}

#[derive(Default, Clone)]
struct ObiCell {
    body: u64,
    cell_type: Option<String>,
    consensus_nt: Option<String>,
    predicted_nt: Option<String>,
    known_nt: Option<String>,
    top_nt: Option<String>,
    synapse_class: Option<String>,
    super_class: Option<String>,
}

fn norm(s: Option<String>) -> Option<String> {
    s.map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty() && x != "[unknown]" && x != "None" && x != "nan")
}

fn main() -> Result<()> {
    let a = args()?;
    let t0 = std::time::Instant::now();

    // ------------------------------------------------ SONATA nodes
    let store = import(
        &a.sonata,
        &ImportOptions {
            morphologies: false,
            components: false,
            edges: false,
            ..ImportOptions::default()
        },
    )?;
    let dyn_files = store.dyn_files();
    let pops = store.populations(Kind::Nodes);
    let p = pops.first().context("no node population")?;
    let v = store.view(p, Kind::Nodes, &dyn_files);
    let body_ds = p
        .group
        .path("0")
        .and_then(|g| g.dataset("body_id"))
        .context("nodes have no body_id")?;
    let mut obi: Vec<ObiCell> = Vec::with_capacity(v.n);
    for i in 0..v.n {
        let body = body_ds
            .values
            .i64_at(i)
            .context("body_id is not an integer")? as u64;
        obi.push(ObiCell {
            body,
            cell_type: norm(v.text(i, "cell_type")),
            consensus_nt: norm(v.text(i, "consensus_nt")),
            predicted_nt: norm(v.text(i, "predicted_nt")),
            known_nt: norm(v.text(i, "known_nt")),
            top_nt: norm(v.text(i, "top_nt")),
            synapse_class: norm(v.text(i, "synapse_class")),
            super_class: norm(v.text(i, "super_class")),
        });
    }
    drop(store);
    let node_of: HashMap<u64, usize> = obi.iter().enumerate().map(|(i, c)| (c.body, i)).collect();
    if node_of.len() != obi.len() {
        bail!("duplicate body ids in the SONATA nodes");
    }

    // ------------------------------------------------ Janelia annotations
    struct Jan {
        status: Option<String>,
        superclass: Option<String>,
        cell_type: Option<String>,
    }
    let mut jan: HashMap<u64, Jan> = HashMap::new();
    feather::for_each_batch(&a.annotations, |b| {
        let ids = feather::integers(b, "bodyId")?;
        let status = feather::strings(b, "status")?;
        let sc = feather::strings(b, "superclass")?;
        let ty = feather::strings(b, "type")?;
        for i in 0..b.num_rows() {
            let Some(id) = ids[i] else { continue };
            jan.insert(
                id as u64,
                Jan {
                    status: status[i].clone(),
                    superclass: sc[i].clone(),
                    cell_type: ty[i].clone(),
                },
            );
        }
        Ok(())
    })?;
    let traced_sc: HashSet<u64> = jan
        .iter()
        .filter(|(_, j)| j.status.as_deref() == Some("Traced") && j.superclass.is_some())
        .map(|(id, _)| *id)
        .collect();
    let obi_set: HashSet<u64> = node_of.keys().copied().collect();
    let missing_in_janelia = obi_set.iter().filter(|b| !jan.contains_key(b)).count();
    let obi_not_traced_sc = obi_set.difference(&traced_sc).count();
    let traced_sc_not_obi = traced_sc.difference(&obi_set).count();
    let mut type_same = 0u64;
    let mut type_diff: Vec<Value> = Vec::new();
    let mut type_diff_n = 0u64;
    let mut super_same = 0u64;
    for c in &obi {
        let Some(j) = jan.get(&c.body) else { continue };
        if c.cell_type == j.cell_type {
            type_same += 1;
        } else {
            type_diff_n += 1;
            if type_diff.len() < 10 {
                type_diff
                    .push(json!({"body": c.body, "sonata": c.cell_type, "janelia": j.cell_type}));
            }
        }
        if c.super_class == j.superclass {
            super_same += 1;
        }
    }

    // ------------------------------------------------ transmitters
    let mut nt_cmp: BTreeMap<&str, (u64, u64, Vec<Value>)> = BTreeMap::new();
    feather::for_each_batch(&a.nts, |b| {
        let body = feather::integers(b, "body")?;
        let gt = feather::strings(b, "ground_truth")?;
        let cons = feather::strings(b, "consensus_nt")?;
        let pred = feather::strings(b, "predicted_nt")?;
        for i in 0..b.num_rows() {
            let Some(id) = body[i] else { continue };
            let Some(&k) = node_of.get(&(id as u64)) else {
                continue;
            };
            let c = &obi[k];
            for (name, ours, theirs) in [
                ("consensus_nt", &c.consensus_nt, norm(cons[i].clone())),
                ("predicted_nt", &c.predicted_nt, norm(pred[i].clone())),
                ("known_nt (ground_truth)", &c.known_nt, norm(gt[i].clone())),
            ] {
                let e = nt_cmp.entry(name).or_default();
                let same = ours.as_deref().map(str::to_ascii_lowercase)
                    == theirs.as_deref().map(str::to_ascii_lowercase);
                if same {
                    e.0 += 1;
                } else {
                    e.1 += 1;
                    if e.2.len() < 6 {
                        e.2.push(json!({"body": id, "sonata": ours, "janelia": theirs}));
                    }
                }
            }
        }
        Ok(())
    })?;
    let mut ei: BTreeMap<String, u64> = BTreeMap::new();
    for c in &obi {
        let key = format!(
            "{} / top_nt {}",
            c.synapse_class.as_deref().unwrap_or("-"),
            c.top_nt.as_deref().unwrap_or("-")
        );
        *ei.entry(key).or_default() += 1;
    }

    // ------------------------------------------------ OBI edge stats
    let stats: Option<Value> = match &a.stats {
        Some(p) => Some(serde_json::from_slice(&std::fs::read(p)?)?),
        None => None,
    };
    let sample: Vec<u64> = stats
        .as_ref()
        .and_then(|s| s["sample"].as_array())
        .map(|v| v.iter().filter_map(|x| x["node_id"].as_u64()).collect())
        .unwrap_or_default();
    let sample_bodies: HashMap<u64, u64> = sample
        .iter()
        .filter_map(|&n| obi.get(n as usize).map(|c| (c.body, n)))
        .collect();

    // ------------------------------------------------ Janelia weights
    let mut weight_reports = Vec::new();
    for w in &a.weights {
        let mut rows = 0u64;
        let mut both_conn = 0u64;
        let mut both_syn = 0u64;
        let mut outside_rows = 0u64;
        let mut autapses = (0u64, 0u64);
        let mut by_pre_nt: BTreeMap<String, u64> = BTreeMap::new();
        // sample body -> (in syn, in conn, out syn, out conn, pre body -> w)
        let mut s_in: HashMap<u64, HashMap<u64, u64>> = HashMap::new();
        let mut s_out: HashMap<u64, HashMap<u64, u64>> = HashMap::new();
        feather::for_each_batch(w, |b| {
            let pre = feather::integers(b, "body_pre")?;
            let post = feather::integers(b, "body_post")?;
            let wt = feather::integers(b, "weight")?;
            for i in 0..b.num_rows() {
                let (Some(p), Some(q), Some(c)) = (pre[i], post[i], wt[i]) else {
                    continue;
                };
                rows += 1;
                let (p, q, c) = (p as u64, q as u64, c.max(0) as u64);
                if !(obi_set.contains(&p) && obi_set.contains(&q)) {
                    outside_rows += 1;
                    continue;
                }
                both_conn += 1;
                both_syn += c;
                if p == q {
                    autapses.0 += 1;
                    autapses.1 += c;
                }
                let nt = obi[node_of[&p]]
                    .consensus_nt
                    .clone()
                    .unwrap_or_else(|| "-".into());
                *by_pre_nt.entry(nt).or_default() += c;
                if sample_bodies.contains_key(&q) {
                    *s_in.entry(q).or_default().entry(p).or_default() += c;
                }
                if sample_bodies.contains_key(&p) {
                    *s_out.entry(p).or_default().entry(q).or_default() += c;
                }
            }
            Ok(())
        })?;
        // Sample comparison with the SONATA edge stats.
        let mut per_node = Vec::new();
        let mut partner_checks = 0u64;
        let mut partner_equal = 0u64;
        if let Some(st) = &stats {
            for s in st["sample"].as_array().into_iter().flatten() {
                let n = s["node_id"].as_u64().unwrap_or(u64::MAX);
                let Some(c) = obi.get(n as usize) else {
                    continue;
                };
                let jin = s_in.get(&c.body);
                let jout = s_out.get(&c.body);
                let sum =
                    |m: Option<&HashMap<u64, u64>>| m.map(|m| m.values().sum::<u64>()).unwrap_or(0);
                let cnt = |m: Option<&HashMap<u64, u64>>| m.map(|m| m.len() as u64).unwrap_or(0);
                let mut partners = Vec::new();
                for t in s["top_inputs"].as_array().into_iter().flatten() {
                    let pre_node = t[0].as_u64().unwrap_or(u64::MAX);
                    let syn = t[1].as_u64().unwrap_or(0);
                    let Some(pc) = obi.get(pre_node as usize) else {
                        continue;
                    };
                    let j = jin.and_then(|m| m.get(&pc.body)).copied().unwrap_or(0);
                    partner_checks += 1;
                    if j == syn {
                        partner_equal += 1;
                    }
                    if partners.len() < 5 {
                        partners.push(json!({"pre_node": pre_node, "pre_body": pc.body,
                            "sonata_synapses": syn, "janelia_weight": j}));
                    }
                }
                per_node.push(json!({
                    "node_id": n, "body": c.body, "cell_type": c.cell_type,
                    "sonata": {"in_synapses": s["in_synapses"], "in_connections": s["in_connections"],
                               "out_synapses": s["out_synapses"], "out_connections": s["out_connections"]},
                    "janelia": {"in_synapses": sum(jin), "in_connections": cnt(jin),
                                "out_synapses": sum(jout), "out_connections": cnt(jout)},
                    "top_input_partners": partners,
                }));
            }
        }
        weight_reports.push(json!({
            "file": w.file_name().map(|f| f.to_string_lossy().to_string()),
            "rows": rows,
            "rows_with_an_endpoint_outside_the_circuit": outside_rows,
            "connections_within_circuit": both_conn,
            "synapses_within_circuit": both_syn,
            "autapses_within_circuit": {"connections": autapses.0, "synapses": autapses.1},
            "synapses_by_presynaptic_consensus_nt": by_pre_nt,
            "sample": per_node,
            "sample_partner_weights_equal": [partner_equal, partner_checks],
        }));
    }

    let sonata_edges = stats.as_ref().map(|s| {
        json!({
            "rows (synapses)": s["rows"], "connections": s["connections"],
            "connections_basis": s["connections_basis"],
            "syn_type_ids": s["syn_type_ids"],
            "excitatory_rows": s["excitatory_rows"], "inhibitory_rows": s["inhibitory_rows"],
        })
    });
    let report = json!({
        "sonata": a.sonata,
        "neurons": {
            "sonata": obi.len(),
            "janelia_bodies": jan.len(),
            "janelia_traced_with_superclass": traced_sc.len(),
            "sonata_bodies_missing_in_janelia": missing_in_janelia,
            "sonata_not_traced_with_superclass": obi_not_traced_sc,
            "traced_with_superclass_not_in_sonata": traced_sc_not_obi,
        },
        "cell_type": {"same": type_same, "different": type_diff_n, "examples": type_diff},
        "super_class_same": super_same,
        "transmitters": nt_cmp.iter().map(|(k, (s, d, ex))| (k.to_string(), json!({"same": s, "different": d, "examples": ex}))).collect::<BTreeMap<_, _>>(),
        "synapse_class_by_top_nt": ei,
        "sonata_edges": sonata_edges,
        "janelia_weights": weight_reports,
        "seconds": t0.elapsed().as_secs_f64(),
    });
    std::fs::write(&a.out, serde_json::to_string_pretty(&report)?)?;
    println!("{}", serde_json::to_string_pretty(&report["neurons"])?);
    Ok(())
}
