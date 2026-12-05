// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Experiment results: `examples/fpaa_orchestrator_loop.rs --json` arms
//! (off, software, sim, pika, replay, fixed), `fpaa-orchestrator simulate
//! --json` reports, and orchestrator decision logs (JSON lines from
//! `simulate`/`hil --decisions`). Decision logs are summarised while
//! streaming, never held in memory whole.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use serde::Serialize;
use serde_json::{Value, json};

use crate::store::valid_id;

const MAX_EXPERIMENT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_DECISION_LOG_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Experiment {
    pub name: String,
    /// `loop` (orchestrator loop arm) or `simulate` (simulate report).
    pub kind: &'static str,
    pub summary: Value,
    #[serde(skip)]
    pub raw: Value,
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip)]
    pub stamp: (u64, Option<SystemTime>),
}

/// Per-layer end state of a decision log.
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct LayerState {
    pub layer: u32,
    pub kernel: Option<String>,
    pub slot: Option<(u64, u64)>,
    pub demand: Option<String>,
    pub demand_base_hz: Option<f64>,
    pub context: Option<String>,
    pub last_primary: Option<f64>,
    /// The latest selection wanted the FPAA but found no free slot.
    pub fpaa_wanted_no_slot: bool,
    /// Mean evaluated primary per kernel: (sum, n).
    #[serde(skip)]
    pub rewards: BTreeMap<String, (f64, u64)>,
    pub mean_primary_by_kernel: BTreeMap<String, f64>,
    pub windows_by_kernel: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct DecisionSummary {
    pub name: String,
    pub lines: u64,
    pub events: BTreeMap<String, u64>,
    pub board: Option<String>,
    pub board_errors: u64,
    pub first_tick: Option<u64>,
    pub last_tick: Option<u64>,
    pub layers: BTreeMap<u32, LayerState>,
    /// kernel -> reason, for kernels rejected as unavailable.
    pub kernels_unavailable: BTreeMap<String, String>,
    /// kernel -> how many selections wanted it while it was unavailable.
    pub kernel_rejections: BTreeMap<String, u64>,
    pub circuits_logged: Vec<String>,
    /// Selections where the FPAA kernel was refused for lack of a slot.
    pub demand_unmet_events: u64,
    pub slots_in_use: Vec<(u64, u64)>,
    #[serde(skip)]
    pub file: PathBuf,
    #[serde(skip)]
    pub stamp: (u64, Option<SystemTime>),
}

fn context_key(v: &Value) -> Option<String> {
    let kind = v.get("kind")?.as_str()?;
    let band = v.get("band").and_then(Value::as_i64).unwrap_or(0);
    let size = v.get("size").and_then(Value::as_i64).unwrap_or(0);
    Some(format!("{kind}/band{band}/size{size}"))
}

/// The same key from a record's `Context { kind: Organise, band: 6, size: 9 }`.
pub fn record_context_key(s: &str) -> Option<String> {
    let field = |name: &str| -> Option<String> {
        let at = s.find(&format!("{name}:"))? + name.len() + 1;
        let rest = s[at..].trim_start();
        let end = rest.find([',', ' ', '}']).unwrap_or(rest.len());
        Some(rest[..end].trim().to_string())
    };
    Some(format!(
        "{}/band{}/size{}",
        field("kind")?.to_ascii_lowercase(),
        field("band")?,
        field("size")?
    ))
}

pub fn summarise_decisions(name: &str, reader: impl BufRead) -> DecisionSummary {
    let mut s = DecisionSummary {
        name: name.to_string(),
        ..Default::default()
    };
    for line in reader.lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() || line.len() > 4 * 1024 * 1024 {
            continue;
        }
        let Ok(d) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        s.lines += 1;
        let event = d
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        *s.events.entry(event.clone()).or_default() += 1;
        let tick = d.get("tick").and_then(Value::as_u64);
        if let Some(t) = tick {
            s.first_tick = Some(s.first_tick.map_or(t, |f| f.min(t)));
            s.last_tick = Some(s.last_tick.map_or(t, |l| l.max(t)));
        }
        let reason = d.get("reason").and_then(Value::as_str).unwrap_or("");
        let layer = d.get("layer").and_then(Value::as_u64).unwrap_or(u64::MAX);
        if event == "board" {
            if s.board.is_none() {
                s.board = Some(reason.to_string());
            }
            if !reason.trim_end().ends_with("usable") {
                s.board_errors += 1;
            }
            continue;
        }
        if event == "fallback" {
            s.board_errors += 1;
        }
        if layer > u64::from(u32::MAX - 1) {
            continue;
        }
        let ls = s.layers.entry(layer as u32).or_insert_with(|| LayerState {
            layer: layer as u32,
            ..Default::default()
        });
        if let Some(demand) = d.get("demand") {
            ls.demand = demand
                .get("kind")
                .and_then(Value::as_str)
                .map(str::to_string);
            ls.demand_base_hz = demand.get("base_hz").and_then(Value::as_f64);
        }
        if let Some(ctx) = d.get("context").and_then(context_key) {
            ls.context = Some(ctx);
        }
        match event.as_str() {
            "select" => {
                let sel = d.get("selection").cloned().unwrap_or(Value::Null);
                ls.kernel = sel
                    .get("chosen")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                ls.slot = sel.get("slot").and_then(|slot| {
                    Some((slot.get("chip")?.as_u64()?, slot.get("cab")?.as_u64()?))
                });
                ls.fpaa_wanted_no_slot = false;
                for c in sel
                    .get("candidates")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let kernel = c.get("kernel").and_then(Value::as_str).unwrap_or("");
                    let verdict = c.get("verdict").and_then(Value::as_str).unwrap_or("");
                    let why = c.get("reason").and_then(Value::as_str).unwrap_or("");
                    if verdict != "rejected" {
                        continue;
                    }
                    if why.starts_with("no verified bitstream") {
                        s.kernels_unavailable
                            .entry(kernel.to_string())
                            .or_insert_with(|| why.to_string());
                        *s.kernel_rejections.entry(kernel.to_string()).or_default() += 1;
                    }
                    if why.starts_with("no free FPAA oscillator") {
                        s.demand_unmet_events += 1;
                        ls.fpaa_wanted_no_slot = true;
                    }
                }
            }
            "fallback" | "retire" => {
                ls.slot = None;
                if event == "retire" {
                    ls.kernel = None;
                }
            }
            "evaluate" | "accept" | "reject" => {
                if let (Some(kernel), Some(p)) = (
                    d.get("kernel").and_then(Value::as_str),
                    d.pointer("/fitness/primary").and_then(Value::as_f64),
                ) {
                    ls.last_primary = Some(p);
                    if event == "evaluate" {
                        let e = ls.rewards.entry(kernel.to_string()).or_default();
                        e.0 += p;
                        e.1 += 1;
                    }
                }
            }
            "circuit_logged" => {
                if let Some(id) = reason.split(':').next()
                    && valid_id(id.trim())
                {
                    s.circuits_logged.push(id.trim().to_string());
                }
            }
            _ => {}
        }
    }
    let mut slots = BTreeSet::new();
    for ls in s.layers.values_mut() {
        for (k, (sum, n)) in &ls.rewards {
            if *n > 0 {
                ls.mean_primary_by_kernel.insert(k.clone(), sum / *n as f64);
                ls.windows_by_kernel.insert(k.clone(), *n);
            }
        }
        if let Some(slot) = ls.slot {
            slots.insert(slot);
        }
    }
    s.slots_in_use = slots.into_iter().collect();
    s
}

fn frames_dropped(orchestrator: &Value) -> Option<u64> {
    let text = orchestrator.as_str()?;
    let at = text.find("frames_dropped:")? + "frames_dropped:".len();
    text[at..]
        .trim_start()
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The arm family: off, software, sim, pika, replay or fixed.
pub fn arm_kind(arm: &str) -> &str {
    arm.split(':').next().unwrap_or(arm)
}

fn summarise_loop(name: &str, v: &Value, mtime: Option<SystemTime>) -> Value {
    let layers = v
        .get("per_layer")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let healthy = layers
        .iter()
        .filter(|l| l.pointer("/stats/health").and_then(Value::as_str) == Some("healthy"))
        .count();
    let late: Vec<f64> = layers
        .iter()
        .filter_map(|l| l.get("fitness_late").and_then(Value::as_f64))
        .collect();
    let arm = v.get("arm").and_then(Value::as_str).unwrap_or("");
    json!({
        "name": name,
        "kind": "loop",
        "arm": arm,
        "arm_kind": arm_kind(arm),
        "seed": v.get("seed"),
        "seconds": v.get("seconds"),
        "layers": v.get("layers"),
        "model": v.get("model"),
        "growth": v.get("growth"),
        "input_hz": v.get("input_hz"),
        "mean_step_us": v.get("mean_step_us"),
        "wall_s": v.get("wall_s"),
        "healthy_layers": healthy,
        "layers_total": layers.len(),
        "mean_fitness_late": if late.is_empty() { Value::Null } else { json!(late.iter().sum::<f64>() / late.len() as f64) },
        "kernels": layers.iter().map(|l| l.get("kernel").cloned().unwrap_or(Value::Null)).collect::<Vec<_>>(),
        "frames_dropped": v.get("orchestrator").and_then(frames_dropped),
        "applied_events": v.get("applied_events"),
        "decision_events": v.get("decision_events"),
        "modified_unix_s": mtime.and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()),
    })
}

fn summarise_simulate(name: &str, v: &Value, mtime: Option<SystemTime>) -> Value {
    json!({
        "name": name,
        "kind": "simulate",
        "arm": "simulate",
        "arm_kind": "simulate",
        "seed": v.get("seed"),
        "seconds": v.get("seconds"),
        "board": v.get("board"),
        "evolve": v.get("evolve"),
        "layers_total": v.get("layers").and_then(Value::as_array).map(Vec::len),
        "accepted": v.get("accepted"),
        "rejected": v.get("rejected"),
        "fallbacks": v.get("fallbacks"),
        "commands_fpaa": v.get("commands_fpaa"),
        "commands_software": v.get("commands_software"),
        "early_mean_primary": v.get("early_mean_primary"),
        "late_mean_primary": v.get("late_mean_primary"),
        "window_share": v.get("window_share"),
        "circuits": v.get("circuits").and_then(Value::as_array).map(Vec::len),
        "digest": v.get("digest"),
        "modified_unix_s": mtime.and_then(|m| m.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()),
    })
}

fn classify(name: &str, v: &Value, mtime: Option<SystemTime>) -> Option<(&'static str, Value)> {
    if v.get("arm").is_some() && v.get("per_layer").is_some() {
        Some(("loop", summarise_loop(name, v, mtime)))
    } else if v.get("digest").is_some() && v.get("layers").is_some() && v.get("seed").is_some() {
        Some(("simulate", summarise_simulate(name, v, mtime)))
    } else {
        None
    }
}

#[derive(Default)]
pub struct Results {
    pub experiments: RwLock<BTreeMap<String, Arc<Experiment>>>,
    pub decisions: RwLock<BTreeMap<String, Arc<DecisionSummary>>>,
}

fn stamp(meta: &std::fs::Metadata) -> (u64, Option<SystemTime>) {
    (meta.len(), meta.modified().ok())
}

impl Results {
    pub fn experiment(&self, name: &str) -> Option<Arc<Experiment>> {
        self.experiments
            .read()
            .expect("results lock")
            .get(name)
            .cloned()
    }

    pub fn experiments(&self) -> Vec<Arc<Experiment>> {
        self.experiments
            .read()
            .expect("results lock")
            .values()
            .cloned()
            .collect()
    }

    pub fn decision_logs(&self) -> Vec<Arc<DecisionSummary>> {
        self.decisions
            .read()
            .expect("results lock")
            .values()
            .cloned()
            .collect()
    }

    /// Rescan (blocking). Returns (name, kind) of new or changed entries.
    pub fn scan(&self, dir: Option<&Path>, extra_logs: &[PathBuf]) -> Vec<(String, &'static str)> {
        let mut changed = Vec::new();
        let mut files: Vec<PathBuf> = Vec::new();
        if let Some(dir) = dir
            && let Ok(rd) = std::fs::read_dir(dir)
        {
            files.extend(rd.filter_map(|e| e.ok().map(|e| e.path())));
        }
        files.extend(extra_logs.iter().cloned());
        files.sort();
        let mut seen_exp = BTreeSet::new();
        let mut seen_log = BTreeSet::new();
        for path in files {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if !valid_id(stem) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            match ext {
                "json" => {
                    seen_exp.insert(stem.to_string());
                    if self
                        .experiment(stem)
                        .is_some_and(|e| e.stamp == stamp(&meta))
                    {
                        continue;
                    }
                    if meta.len() > MAX_EXPERIMENT_BYTES {
                        continue;
                    }
                    let mut bytes = Vec::new();
                    if std::fs::File::open(&path)
                        .and_then(|f| f.take(MAX_EXPERIMENT_BYTES).read_to_end(&mut bytes))
                        .is_err()
                    {
                        continue;
                    }
                    let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                        continue;
                    };
                    let Some((kind, summary)) = classify(stem, &v, meta.modified().ok()) else {
                        continue;
                    };
                    let e = Experiment {
                        name: stem.to_string(),
                        kind,
                        summary,
                        raw: v,
                        file: path.clone(),
                        stamp: stamp(&meta),
                    };
                    self.experiments
                        .write()
                        .expect("results lock")
                        .insert(stem.to_string(), Arc::new(e));
                    changed.push((stem.to_string(), kind));
                }
                "jsonl" => {
                    if stem == "index" {
                        continue;
                    }
                    seen_log.insert(stem.to_string());
                    let known = self
                        .decisions
                        .read()
                        .expect("results lock")
                        .get(stem)
                        .is_some_and(|d| d.stamp == stamp(&meta));
                    if known || meta.len() > MAX_DECISION_LOG_BYTES {
                        continue;
                    }
                    let Ok(f) = std::fs::File::open(&path) else {
                        continue;
                    };
                    let mut s = summarise_decisions(stem, BufReader::new(f));
                    if s.lines == 0 || (s.events.is_empty()) {
                        continue;
                    }
                    s.file = path.clone();
                    s.stamp = stamp(&meta);
                    self.decisions
                        .write()
                        .expect("results lock")
                        .insert(stem.to_string(), Arc::new(s));
                    changed.push((stem.to_string(), "decisions"));
                }
                _ => {}
            }
        }
        self.experiments
            .write()
            .expect("results lock")
            .retain(|k, _| seen_exp.contains(k));
        self.decisions
            .write()
            .expect("results lock")
            .retain(|k, _| seen_log.contains(k));
        changed
    }
}

/// Same-configuration arm comparisons: each FPAA arm (pika, sim) against
/// each software arm with the same model, layers, seconds, seed, input rate
/// and growth setting.
pub fn arm_comparisons(experiments: &[Arc<Experiment>]) -> Vec<Value> {
    let key = |v: &Value| {
        format!(
            "{}|{}|{}|{}|{}|{}",
            v.get("model").map(|x| x.to_string()).unwrap_or_default(),
            v.get("layers").map(|x| x.to_string()).unwrap_or_default(),
            v.get("seconds").map(|x| x.to_string()).unwrap_or_default(),
            v.get("seed").map(|x| x.to_string()).unwrap_or_default(),
            v.get("input_hz").map(|x| x.to_string()).unwrap_or_default(),
            v.get("growth").map(|x| x.to_string()).unwrap_or_default(),
        )
    };
    let loops: Vec<&Arc<Experiment>> = experiments.iter().filter(|e| e.kind == "loop").collect();
    let mut groups: BTreeMap<String, Vec<&Arc<Experiment>>> = BTreeMap::new();
    for e in &loops {
        groups.entry(key(&e.raw)).or_default().push(e);
    }
    let mut out = Vec::new();
    for members in groups.values() {
        let software: Vec<&&Arc<Experiment>> = members
            .iter()
            .filter(|e| arm_kind(e.raw["arm"].as_str().unwrap_or("")) == "software")
            .collect();
        let off: Vec<f64> = members
            .iter()
            .filter(|e| arm_kind(e.raw["arm"].as_str().unwrap_or("")) == "off")
            .filter_map(|e| e.raw["mean_step_us"].as_f64())
            .collect();
        // Run-to-run spread of the CPU cost among repeats of one arm.
        let mut by_arm: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
        for e in members.iter() {
            if let Some(us) = e.raw["mean_step_us"].as_f64() {
                by_arm
                    .entry(arm_kind(e.raw["arm"].as_str().unwrap_or("")))
                    .or_default()
                    .push(us);
            }
        }
        let spread = by_arm
            .values()
            .filter(|v| v.len() >= 2)
            .map(|v| {
                let lo = v.iter().cloned().fold(f64::INFINITY, f64::min);
                let hi = v.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                100.0 * (hi - lo) / lo
            })
            .fold(None, |acc: Option<f64>, x| {
                Some(acc.map_or(x, |a| a.max(x)))
            });
        for f in members.iter().filter(|e| {
            matches!(
                arm_kind(e.raw["arm"].as_str().unwrap_or("")),
                "pika" | "sim"
            )
        }) {
            for s in &software {
                let us_f = f.raw["mean_step_us"].as_f64();
                let us_s = s.raw["mean_step_us"].as_f64();
                let layers: Vec<Value> = f.raw["per_layer"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|fl| {
                        let l = fl["layer"].as_u64();
                        let sl = s.raw["per_layer"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|x| x["layer"].as_u64() == l)
                            .cloned()
                            .unwrap_or(Value::Null);
                        let side = |x: &Value| {
                            json!({
                                "kernel": x.get("kernel"),
                                "health": x.pointer("/stats/health"),
                                "rate_hz": x.pointer("/stats/rate_hz"),
                                "dominant_hz": x.pointer("/stats/dominant_hz"),
                                "rhythm_hz": x.pointer("/rhythm/freq_hz"),
                                "fitness_late": x.get("fitness_late"),
                                "accepted": x.get("accepted"),
                            })
                        };
                        let delta = match (fl["fitness_late"].as_f64(), sl["fitness_late"].as_f64()) {
                            (Some(a), Some(b)) => json!(a - b),
                            _ => Value::Null,
                        };
                        json!({"layer": l, "fpaa": side(fl), "software": side(&sl), "delta_fitness_late": delta})
                    })
                    .collect();
                let mean = |e: &Value| {
                    let v: Vec<f64> = e["per_layer"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|l| l["fitness_late"].as_f64())
                        .collect();
                    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
                };
                let healthy = |e: &Value| {
                    e["per_layer"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|l| {
                            l.pointer("/stats/health").and_then(Value::as_str) == Some("healthy")
                        })
                        .count()
                };
                out.push(json!({
                    "fpaa": f.name,
                    "fpaa_arm": f.raw["arm"],
                    "fpaa_arm_kind": arm_kind(f.raw["arm"].as_str().unwrap_or("")),
                    "software": s.name,
                    "seed": f.raw["seed"],
                    "seconds": f.raw["seconds"],
                    "layers_total": f.raw["layers"],
                    "mean_step_us": {
                        "fpaa": us_f,
                        "software": us_s,
                        "off": if off.is_empty() { Value::Null } else { json!(off.iter().sum::<f64>() / off.len() as f64) },
                        "delta_pct": match (us_f, us_s) { (Some(a), Some(b)) if b > 0.0 => json!(100.0 * (a / b - 1.0)), _ => Value::Null },
                        "repeat_spread_pct": spread,
                    },
                    "mean_fitness_late": {"fpaa": mean(&f.raw), "software": mean(&s.raw)},
                    "healthy_layers": {"fpaa": healthy(&f.raw), "software": healthy(&s.raw)},
                    "frames_dropped": f.raw.get("orchestrator").and_then(frames_dropped),
                    "per_layer": layers,
                }));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_context_parses() {
        assert_eq!(
            record_context_key("Context { kind: Organise, band: 6, size: 9 }").as_deref(),
            Some("organise/band6/size9")
        );
        assert_eq!(
            context_key(&json!({"kind":"organise","band":6,"size":9})).as_deref(),
            Some("organise/band6/size9")
        );
    }

    #[test]
    fn decision_summary_counts_slots_unmet_and_unavailable() {
        let log = r#"{"tick":0,"layer":4294967295,"event":"board","kernel":"fpaa_rhythm","reason":"pika: usable"}
{"tick":10,"layer":0,"event":"select","demand":{"kind":"drive","base_hz":8.0},"context":{"kind":"drive","band":6,"size":8},"selection":{"chosen":"fpaa_rhythm","slot":{"chip":0,"cab":1},"candidates":[{"kernel":"active_dendrite","verdict":"rejected","reason":"no verified bitstream: x"}]},"kernel":"fpaa_rhythm","reason":"s"}
{"tick":10,"layer":1,"event":"select","selection":{"chosen":"software_rhythm","slot":null,"candidates":[{"kernel":"fpaa_rhythm","verdict":"rejected","reason":"no free FPAA oscillator (all in use, or chips backing off)"}]},"kernel":"software_rhythm","reason":"s"}
{"tick":20,"layer":1,"event":"evaluate","kernel":"software_rhythm","fitness":{"health":"healthy","primary":0.5,"cost":0.1},"reason":"parent window"}
{"tick":30,"layer":0,"event":"circuit_logged","kernel":"fpaa_rhythm","reason":"osc-c0-cab1-aa: 8 Hz"}
{"tick":40,"layer":2,"event":"fallback","kernel":"fpaa_rhythm","reason":"board error"}
"#;
        let s = summarise_decisions("t", log.as_bytes());
        assert_eq!(s.lines, 6);
        assert_eq!(s.slots_in_use, vec![(0, 1)]);
        assert_eq!(s.demand_unmet_events, 1);
        assert!(s.layers[&1].fpaa_wanted_no_slot);
        assert!(s.kernels_unavailable.contains_key("active_dendrite"));
        assert_eq!(s.circuits_logged, vec!["osc-c0-cab1-aa"]);
        assert_eq!(s.board_errors, 1);
        assert_eq!(s.layers[&1].mean_primary_by_kernel["software_rhythm"], 0.5);
    }
}
