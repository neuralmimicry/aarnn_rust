// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Mushroom-body probe of an imported fly connectome: the olfactory pathway's
//! wiring (uPN claws per Kenyon cell, PN->KC and APL->KC drive, APL's inputs by
//! source) and, under a chosen drive, firing rates and mean input current per
//! stage (ORN channels -> uPN -> KC -> APL/MBON/DAN).
//!
//! `--mode condition` runs a differential conditioning protocol on the
//! KC->MBON dopamine-gated site: odour A paired with the US (sugar GRNs ->
//! PAM through the connectome, or `--us dan` = direct PAM stimulation as a
//! labelled test manipulation), odour B unpaired, before and after tests of
//! both with plasticity off. Trace reset between trials stands for an
//! inter-trial interval much longer than the traces. `--frozen` keeps
//! plasticity off throughout (control).
//!
//! ```text
//! cargo run --release --features growth3d,morpho --example mb_conditioning_probe -- \
//!   --network network_drosophila_malecns_bio.json --mode diagnose --all-hz 20 --steps 300
//! ... --mode diagnose --odour or42b --odour-hz 100 --base-hz 2 --steps 300
//! ... --mode condition --odour-a or42b --odour-b or59b [--us sugar|dan] [--frozen]
//! ```
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{DopamineGatedSite, LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::{
    Runner, decode_snapshot_with_profile_backfill, resolve_dopamine_gated_sites,
};
use aarnn_rust::sim::{Learning, NeuronModel};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default)]
struct Args {
    network: PathBuf,
    mode: String,
    steps: usize,
    all_hz: f64,
    base_hz: f64,
    odour: Vec<String>,
    odour_hz: f64,
    odour_a: String,
    odour_b: String,
    us: String,
    us_hz: f64,
    dan_hz: f64,
    odour_ms: usize,
    us_delay_ms: usize,
    tail_ms: usize,
    test_ms: usize,
    trials: usize,
    frozen: bool,
    seed: u64,
    out: PathBuf,
    net_set: Vec<(String, Value)>,
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        mode: "diagnose".into(),
        steps: 300,
        base_hz: 2.0,
        odour_hz: 100.0,
        odour_a: "or42b".into(),
        odour_b: "or59b".into(),
        us: "sugar".into(),
        us_hz: 100.0,
        dan_hz: 50.0,
        odour_ms: 500,
        us_delay_ms: 100,
        tail_ms: 500,
        test_ms: 300,
        trials: 2,
        seed: 7,
        out: PathBuf::from("mb_probe.json"),
        ..Default::default()
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut v = || it.next().ok_or(format!("{k} needs a value"));
        let num = |s: String| s.parse::<f64>().map_err(|_| format!("{k}: {s}"));
        match k.as_str() {
            "--network" => a.network = v()?.into(),
            "--mode" => a.mode = v()?,
            "--steps" => a.steps = num(v()?)? as usize,
            "--all-hz" => a.all_hz = num(v()?)?,
            "--base-hz" => a.base_hz = num(v()?)?,
            "--odour" => a.odour = v()?.split(',').map(str::to_owned).collect(),
            "--odour-hz" => a.odour_hz = num(v()?)?,
            "--odour-a" => a.odour_a = v()?,
            "--odour-b" => a.odour_b = v()?,
            "--us" => a.us = v()?,
            "--us-hz" => a.us_hz = num(v()?)?,
            "--dan-hz" => a.dan_hz = num(v()?)?,
            "--odour-ms" => a.odour_ms = num(v()?)? as usize,
            "--us-delay-ms" => a.us_delay_ms = num(v()?)? as usize,
            "--tail-ms" => a.tail_ms = num(v()?)? as usize,
            "--test-ms" => a.test_ms = num(v()?)? as usize,
            "--trials" => a.trials = num(v()?)? as usize,
            "--frozen" => a.frozen = true,
            "--seed" => a.seed = num(v()?)? as u64,
            "--out" => a.out = v()?.into(),
            "--net" => {
                let kv = v()?;
                let (k, val) = kv.split_once('=').ok_or(format!("--net {kv}"))?;
                let val = serde_json::from_str(val).unwrap_or(Value::String(val.into()));
                a.net_set.push((k.into(), val));
            }
            o => return Err(format!("unknown argument {o}")),
        }
    }
    if a.network.as_os_str().is_empty() {
        return Err("--network is required".into());
    }
    Ok(a)
}

#[derive(Deserialize, Default)]
struct LabelsOnly {
    #[serde(default)]
    connectome_labels: Option<Labels>,
}

#[derive(Deserialize, Default)]
struct Labels {
    #[serde(default)]
    hidden_nodes: Vec<String>,
    #[serde(default)]
    sensory_nodes: Vec<String>,
}

/// `runner_step_bench`'s generator.
struct SplitMix(u64);
impl SplitMix {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Mushroom-body pathway class of a hidden cell from its connectome type.
fn class_of(t: &str) -> &'static str {
    for (p, c) in [
        ("KC", "KC"),
        ("APL", "APL"),
        ("DPM", "DPM"),
        ("MBON", "MBON"),
        ("PAM", "PAM"),
        ("PPL1", "PPL1"),
        ("PPL2", "PPL2"),
    ] {
        if t.starts_with(p) {
            return c;
        }
    }
    if t.ends_with("PN") && t.contains('_') && !t.starts_with("M_") {
        return "uPN";
    }
    "other"
}

/// Glomerulus of a uniglomerular PN type (`DA1_lPN` -> `DA1`).
fn glomerulus(t: &str) -> &str {
    t.split('_').next().unwrap_or("")
}

/// Glomerulus each modelled olfactory receptor's ORNs target.
fn receptor_glomerulus(r: &str) -> &'static str {
    match r {
        "or42b" => "DM1",
        "or59b" => "DM4",
        "or65a" => "DL3",
        "or67d" => "DA1",
        "or92a" => "VA2",
        "or42a" => "VM7d",
        "gr21a" => "V",
        _ => "?",
    }
}

fn stats(mut v: Vec<f64>) -> Value {
    if v.is_empty() {
        return Value::Null;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let q = |p: f64| v[((v.len() - 1) as f64 * p).round() as usize];
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    json!({"n": v.len(), "mean": mean, "p10": q(0.1), "p50": q(0.5), "p90": q(0.9), "max": q(1.0)})
}

struct Net {
    runner: Runner,
    class: Vec<&'static str>,
    types: Vec<String>,
    channels: Vec<String>,
}

fn load(a: &Args) -> Result<Net, String> {
    let raw = std::fs::read_to_string(&a.network).map_err(|e| e.to_string())?;
    let labels = serde_json::from_str::<LabelsOnly>(&raw)
        .map_err(|e| e.to_string())?
        .connectome_labels
        .unwrap_or_default();
    let mut snap = decode_snapshot_with_profile_backfill(&raw).map_err(|e| e.to_string())?;
    drop(raw);
    let net = &mut snap.net;
    net.aarnn_plasticity_enabled = !a.frozen && a.mode == "condition";
    net.aarnn_plasticity_bound.mode = "per_edge".into();
    net.aarnn_plasticity_sites_only = true;
    net.aarnn_rate_homeostasis_gain = 0.0;
    net.aarnn_dopamine_gated_sites = vec![DopamineGatedSite {
        name: "mushroom body KC->MBON".into(),
        pre_types: vec!["KC".into()],
        post_types: vec!["MBON".into()],
        modulator_types: vec!["PAM".into(), "PPL1".into(), "PPL2".into()],
        ..Default::default()
    }];
    if !a.net_set.is_empty() {
        let mut v = serde_json::to_value(&*net).map_err(|e| e.to_string())?;
        for (k, val) in &a.net_set {
            let o = v.as_object_mut().ok_or("net")?;
            if !o.contains_key(k) {
                return Err(format!("no network field {k}"));
            }
            o.insert(k.clone(), val.clone());
        }
        *net = serde_json::from_value(v).map_err(|e| e.to_string())?;
    }
    let lv = json!({"hidden_nodes": labels.hidden_nodes, "hidden_layer_sizes": [labels.hidden_nodes.len()]});
    resolve_dopamine_gated_sites(net, &lv);
    let types: Vec<String> = labels
        .hidden_nodes
        .iter()
        .map(|l| l.split(':').nth(1).unwrap_or("").to_owned())
        .collect();
    let class = types.iter().map(|t| class_of(t)).collect();
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner.import_snapshot(snap).map_err(|e| e.to_string())?;
    runner.set_dt(1.0);
    fastrand::seed(a.seed);
    runner.rng = fastrand::Rng::with_seed(a.seed);
    Ok(Net {
        runner,
        class,
        types,
        channels: labels.sensory_nodes,
    })
}

/// Static wiring of the olfactory pathway into and around the KCs.
fn wiring(n: &Net, driven: &[&str]) -> Value {
    // Either weight storage (a sparse layer's dense slot is a placeholder).
    let rec = n.runner.rec_rows(0).expect("hidden layer 0");
    let h = rec.nrows().min(n.class.len());
    let mut claws_cells = Vec::new();
    let mut claws_glom = Vec::new();
    let mut claws_driven = Vec::new();
    let mut pn_sum = Vec::new();
    let mut apl_sum = Vec::new();
    let mut other_exc = Vec::new();
    let mut kc_driven_ge = [0usize; 4];
    for j in (0..h).filter(|&j| n.class[j] == "KC") {
        let (mut cells, mut gloms, mut pn, mut apl, mut oth) =
            (0usize, BTreeMap::<&str, ()>::new(), 0.0, 0.0, 0.0);
        for (i, w) in rec.row(j).iter().filter(|(i, _)| *i < h) {
            match n.class[i] {
                "uPN" => {
                    cells += 1;
                    gloms.insert(glomerulus(&n.types[i]), ());
                    pn += w;
                }
                "APL" => apl += w,
                _ if w > 0.0 => oth += w,
                _ => {}
            }
        }
        let d = gloms.keys().filter(|g| driven.contains(g)).count();
        for (k, c) in kc_driven_ge.iter_mut().enumerate() {
            *c += usize::from(d > k);
        }
        claws_cells.push(cells as f64);
        claws_glom.push(gloms.len() as f64);
        claws_driven.push(d as f64);
        pn_sum.push(pn);
        apl_sum.push(apl);
        other_exc.push(oth);
    }
    let mut apl_in: BTreeMap<String, (f64, usize)> = BTreeMap::new();
    let mut apl_out_kc = Vec::new();
    for j in (0..h).filter(|&j| n.class[j] == "APL") {
        for (i, w) in rec.row(j).iter().filter(|(i, _)| *i < h) {
            let key = format!("{}:{}", n.class[i], if w > 0.0 { "+" } else { "-" });
            let e = apl_in.entry(key).or_default();
            e.0 += w;
            e.1 += 1;
        }
        for k in (0..h).filter(|&k| n.class[k] == "KC") {
            let w = rec.row(k).get(j);
            if w != 0.0 {
                apl_out_kc.push(w);
            }
        }
    }
    // Sensory inputs straight onto MB cells (w_in rows are hidden cells).
    let mut direct: BTreeMap<&str, (f64, usize)> = BTreeMap::new();
    let w_in = n.runner.in_rows();
    if w_in.nrows() >= h {
        for j in 0..h {
            if matches!(n.class[j], "KC" | "APL" | "uPN" | "MBON" | "PAM" | "PPL1") {
                let s: f64 = w_in.row(j).iter().map(|(_, w)| w).sum();
                if s != 0.0 {
                    let e = direct.entry(n.class[j]).or_default();
                    e.0 += s;
                    e.1 += 1;
                }
            }
        }
    }
    let counts: BTreeMap<&str, usize> = n.class.iter().fold(BTreeMap::new(), |mut m, c| {
        *m.entry(*c).or_default() += 1;
        m
    });
    json!({
        "cells": counts,
        "kc_upn_claws_cells": stats(claws_cells),
        "kc_upn_claws_glomeruli": stats(claws_glom),
        "kc_claws_from_driven_glomeruli": stats(claws_driven),
        "kcs_with_ge_1_2_3_4_driven_glomeruli": kc_driven_ge,
        "kc_pn_input_sum": stats(pn_sum),
        "kc_apl_input_sum": stats(apl_sum),
        "kc_other_excitatory_sum": stats(other_exc),
        "apl_inputs_by_source": apl_in.iter().map(|(k, (w, c))| (k.clone(), json!({"sum": w, "synapses": c}))).collect::<BTreeMap<_, _>>(),
        "apl_to_kc": stats(apl_out_kc),
        "direct_sensory_input": direct.iter().map(|(k, (w, c))| (k.to_string(), json!({"sum": w, "cells": c}))).collect::<BTreeMap<_, _>>(),
    })
}

/// Per-stage rates and mean input current over one window.
struct Window {
    steps: usize,
    spikes: Vec<u64>,
    current: Vec<f64>,
}

impl Window {
    fn new(h: usize) -> Self {
        Self {
            steps: 0,
            spikes: vec![0; h],
            current: vec![0.0; h],
        }
    }
    fn summary(&self, n: &Net, upn_driven: &[&str]) -> Value {
        let secs = (self.steps as f64 / 1000.0).max(1e-9);
        let mut by: BTreeMap<String, (u64, f64, usize, usize)> = BTreeMap::new();
        let h = self.spikes.len().min(n.class.len());
        for j in 0..h {
            let mut keys = vec![n.class[j].to_string()];
            if n.class[j] == "uPN" {
                let g = glomerulus(&n.types[j]);
                keys.push(format!(
                    "uPN:{}",
                    if upn_driven.contains(&g) {
                        g
                    } else {
                        "undriven"
                    }
                ));
            }
            for k in keys {
                let e = by.entry(k).or_default();
                e.0 += self.spikes[j];
                e.1 += self.current[j];
                e.2 += 1;
                e.3 += usize::from(self.spikes[j] > 0);
            }
        }
        by.iter()
            .map(|(k, (s, i, c, act))| {
                (
                    k.clone(),
                    json!({
                        "cells": c,
                        "rate_hz": *s as f64 / *c as f64 / secs,
                        "active_fraction": *act as f64 / *c as f64,
                        "mean_input": *i / *c as f64 / self.steps.max(1) as f64,
                    }),
                )
            })
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect::<serde_json::Map<_, _>>()
            .into()
    }
}

struct Drive<'a> {
    channels: &'a [String],
    base_hz: f64,
    odour: Option<&'a str>,
    odour_hz: f64,
    us: bool,
    us_hz: f64,
}

fn input(d: &Drive, rng: &mut SplitMix) -> Vec<i8> {
    d.channels
        .iter()
        .map(|c| {
            let mut hz = d.base_hz;
            if let Some(o) = d.odour
                && c.starts_with("dros_s_orn_")
                && c.contains(&format!("_{o}_"))
            {
                hz = d.odour_hz;
            }
            if d.us && c.contains("_sugar_") {
                hz = d.us_hz;
            }
            i8::from(rng.next_f64() < hz / 1000.0)
        })
        .collect()
}

/// Run `steps` steps under `drive`, optionally forcing PAM cells to spike
/// (direct DAN stimulation), accumulating into `w`.
fn run(n: &mut Net, d: &Drive, steps: usize, dan: f64, rng: &mut SplitMix, w: &mut Window) {
    for _ in 0..steps {
        let s = input(d, rng);
        if dan > 0.0 {
            let h = n.runner.v_h[0].len();
            for j in 0..h.min(n.class.len()) {
                if n.class[j] == "PAM" && rng.next_f64() < dan / 1000.0 {
                    // Test manipulation (optogenetic-like): depolarise to spike.
                    n.runner.v_h[0][j] = 40.0;
                }
            }
        }
        let out = n.runner.step_sync(1.0, Some(&s));
        if let Some(i_h) = n.runner.last_i_h0.as_ref() {
            for (j, x) in i_h.iter().enumerate().take(w.current.len()) {
                w.current[j] += x;
            }
        }
        if let Some(l) = out.spk_h.first() {
            for (j, x) in l.iter().enumerate().take(w.spikes.len()) {
                if *x != 0 {
                    w.spikes[j] += 1;
                }
            }
        }
        w.steps += 1;
    }
}

/// KC->MBON weights relative to their imported values, split by which KCs
/// responded to odour A and to odour B, per MBON dopamine source.
fn site_change(n: &Net, w0: &[f64], kc_a: &[bool], kc_b: &[bool], src: &[&str]) -> Value {
    let rec = n.runner.rec_rows(0).expect("hidden layer 0");
    let h = rec.nrows().min(n.class.len());
    let mut acc: BTreeMap<String, (f64, f64, usize)> = BTreeMap::new();
    let mut idx = 0;
    for j in (0..h).filter(|&j| n.class[j] == "MBON") {
        for i in (0..h).filter(|&i| n.class[i] == "KC") {
            let w_0 = w0[idx];
            idx += 1;
            if w_0 == 0.0 {
                continue;
            }
            let group = match (kc_a[i], kc_b[i]) {
                (true, false) => "A_only",
                (false, true) => "B_only",
                (true, true) => "A_and_B",
                _ => "neither",
            };
            let e = acc.entry(format!("{}:{group}", src[j])).or_default();
            e.0 += rec.row(j).get(i).abs();
            e.1 += w_0.abs();
            e.2 += 1;
        }
    }
    acc.iter()
        .map(|(k, (w, w0, c))| (k.clone(), json!({"synapses": c, "sum_w_over_w0": w / w0})))
        .collect::<serde_json::Map<_, _>>()
        .into()
}

fn main() -> Result<(), String> {
    let a = parse()?;
    let t0 = Instant::now();
    let mut n = load(&a)?;
    let h = n.runner.v_h[0].len();
    let mut rng = SplitMix(a.seed ^ 0xC0FFEE);
    let odours: Vec<&str> = if a.mode == "condition" {
        vec![a.odour_a.as_str(), a.odour_b.as_str()]
    } else {
        a.odour.iter().map(String::as_str).collect()
    };
    let driven: Vec<&str> = odours.iter().map(|o| receptor_glomerulus(o)).collect();
    let wiring = wiring(&n, &driven);
    eprintln!(
        "[mb] loaded in {:.0} s; wiring {wiring}",
        t0.elapsed().as_secs_f64()
    );
    let channels = n.channels.clone();
    let mut report =
        json!({"network": a.network.display().to_string(), "mode": a.mode, "wiring": wiring});
    if a.mode == "diagnose" {
        let d = Drive {
            channels: &channels,
            base_hz: if a.all_hz > 0.0 { a.all_hz } else { a.base_hz },
            odour: a.odour.first().map(String::as_str),
            odour_hz: a.odour_hz,
            us: false,
            us_hz: 0.0,
        };
        let mut w = Window::new(h);
        run(&mut n, &d, a.steps, 0.0, &mut rng, &mut w);
        report["window"] = w.summary(&n, &driven);
        eprintln!("[mb] window {}", report["window"]);
    } else {
        // Dopamine source of each MBON: its strongest modulatory input class.
        let rec = n.runner.rec_rows(0).ok_or("no hidden layer")?;
        let src: Vec<&str> = (0..h.min(n.class.len()))
            .map(|j| {
                if n.class[j] != "MBON" {
                    return "";
                }
                let mut best = ("none", 0.0);
                for c in ["PAM", "PPL1", "PPL2"] {
                    let s: f64 = (0..h)
                        .filter(|&i| n.class[i] == c)
                        .map(|i| rec.row(j).get(i).abs())
                        .sum();
                    if s > best.1 {
                        best = (c, s);
                    }
                }
                best.0
            })
            .collect();
        let mut w0 = Vec::new();
        for j in (0..h).filter(|&j| n.class[j] == "MBON") {
            for i in (0..h).filter(|&i| n.class[i] == "KC") {
                w0.push(rec.row(j).get(i));
            }
        }
        let quiet = |odour| Drive {
            channels: &channels,
            base_hz: a.base_hz,
            odour,
            odour_hz: a.odour_hz,
            us: false,
            us_hz: 0.0,
        };
        let plastic = n.runner.net.aarnn_plasticity_enabled;
        let test = |n: &mut Net,
                    rng: &mut SplitMix,
                    tag: &str,
                    out: &mut Value|
         -> (Vec<bool>, Vec<bool>) {
            n.runner.net.aarnn_plasticity_enabled = false;
            let mut res: Vec<Vec<bool>> = Vec::new();
            for o in [a.odour_a.as_str(), a.odour_b.as_str()] {
                let mut w = Window::new(h);
                run(n, &quiet(Some(o)), a.test_ms, 0.0, rng, &mut w);
                let mut mbon: BTreeMap<&str, (u64, usize)> = BTreeMap::new();
                for j in 0..h.min(n.class.len()) {
                    if n.class[j] == "MBON" {
                        let e = mbon.entry(src[j]).or_default();
                        e.0 += w.spikes[j];
                        e.1 += 1;
                    }
                }
                let secs = a.test_ms as f64 / 1000.0;
                out[format!("{tag}_{o}")] = json!({
                    "stages": w.summary(n, &driven),
                    "mbon_rate_by_dopamine_source": mbon.iter().map(|(k, (s, c))| (k.to_string(), *s as f64 / *c as f64 / secs)).collect::<BTreeMap<_, _>>(),
                });
                res.push(
                    (0..h)
                        .map(|j| n.class.get(j) == Some(&"KC") && w.spikes[j] > 0)
                        .collect(),
                );
                let mut gap = Window::new(h);
                run(n, &quiet(None), a.test_ms, 0.0, rng, &mut gap);
            }
            n.runner.net.aarnn_plasticity_enabled = plastic;
            (res[0].clone(), res[1].clone())
        };
        let mut phases = json!({});
        let (kc_a, kc_b) = test(&mut n, &mut rng, "pre", &mut phases);
        for trial in 0..a.trials {
            for (o, paired) in [(a.odour_a.as_str(), true), (a.odour_b.as_str(), false)] {
                n.runner.reset_dopamine_site_traces();
                let mut w = Window::new(h);
                let delay = a.us_delay_ms.min(a.odour_ms);
                run(&mut n, &quiet(Some(o)), delay, 0.0, &mut rng, &mut w);
                let us_on = Drive {
                    us: paired && a.us == "sugar",
                    us_hz: a.us_hz,
                    ..quiet(Some(o))
                };
                let dan = if paired && a.us == "dan" {
                    a.dan_hz
                } else {
                    0.0
                };
                run(&mut n, &us_on, a.odour_ms - delay, dan, &mut rng, &mut w);
                run(&mut n, &quiet(None), a.tail_ms, 0.0, &mut rng, &mut w);
                phases[format!("train{trial}_{o}")] = w.summary(&n, &driven);
            }
        }
        n.runner.reset_dopamine_site_traces();
        let _ = test(&mut n, &mut rng, "post", &mut phases);
        report["phases"] = phases;
        report["site_change"] = site_change(&n, &w0, &kc_a, &kc_b, &src);
        report["site_stats"] = json!(n.runner.dopamine_site_stats);
        report["frozen"] = json!(a.frozen);
        report["us"] = json!(a.us);
        eprintln!("[mb] site_change {}", report["site_change"]);
    }
    report["wall_s"] = json!(t0.elapsed().as_secs_f64());
    std::fs::write(
        &a.out,
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    )
    .map_err(|e| e.to_string())?;
    eprintln!("[mb] wrote {}", a.out.display());
    Ok(())
}
