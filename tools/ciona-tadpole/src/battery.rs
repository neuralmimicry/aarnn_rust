// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Closed-loop behaviour battery and its scoring against the full network
//! (feature `sim`).
//!
//! A battery runs every closed-loop trial kind for every seed (same seeds,
//! same start poses for every network). `score` compares a candidate battery
//! with the full network's, trial by trial and seed by seed, on the
//! behavioural measures each trial is about:
//!
//! | Trial | Behaviour | Measures (tolerance) |
//! |---|---|---|
//! | swim | swimming, tail beats | beat frequency (25 % + 1 Hz), L/R antiphase index (+-0.2), path speed (25 % + 0.1 BL/s) |
//! | shadow | shadow response | activity ratio after/before dimming (25 % + 0.1), beat frequency after (25 % + 1 Hz) |
//! | phototaxis | light orientation | mean heading toward the lamp, second half (+-0.2); approach (25 % + 0.2 BL) |
//! | gravity-up / gravity-down | gravitaxis | vertical displacement (25 % + 0.2 BL), mean up-heading, second half (+-0.2) |
//! | touch-trunk / touch-tail | touch response | response latency (+-20 ms; both or neither respond), path in the 1 s after touch (25 % + 0.1 BL) |
//!
//! These are output-equivalence criteria for a simulated body, as in the
//! explorer's open-loop contract; they make no claim about larval behaviour.

use std::path::PathBuf;

use serde_json::{Value, json};

use crate::closed_loop::{self, Options};

pub const TRIALS: [&str; 7] = [
    "swim",
    "shadow",
    "phototaxis",
    "gravity-up",
    "gravity-down",
    "touch-trunk",
    "touch-tail",
];

pub struct Battery {
    pub network: PathBuf,
    pub model: PathBuf,
    pub record: PathBuf,
    pub seconds: f64,
    pub seeds: Vec<u64>,
    pub workers: usize,
}

pub fn run(b: &Battery) -> Result<Value, String> {
    let jobs: Vec<(String, u64)> = TRIALS
        .iter()
        .flat_map(|t| b.seeds.iter().map(move |s| (t.to_string(), *s)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let results = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..b.workers.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some((trial, seed)) = jobs.get(i) else {
                        break;
                    };
                    let o = Options {
                        network: b.network.clone(),
                        model: b.model.clone(),
                        record: b.record.clone(),
                        trial: trial.clone(),
                        seconds: b.seconds,
                        seed: *seed,
                        trace_every: 0,
                    };
                    let r = closed_loop::run(&o).map(|v| v["summary"].clone());
                    results.lock().unwrap().push((i, trial.clone(), *seed, r));
                }
            });
        }
    });
    let mut rows = results.into_inner().unwrap();
    rows.sort_by_key(|r| r.0);
    let mut out = Vec::new();
    for (_, trial, seed, r) in rows {
        match r {
            Ok(s) => out.push(json!({"trial": trial, "seed": seed, "summary": s})),
            Err(e) => out.push(json!({"trial": trial, "seed": seed, "error": e})),
        }
    }
    Ok(json!({
        "schema": "ciona-closed-loop-battery-v1",
        "network": b.network.display().to_string(),
        "seconds": b.seconds, "seeds": b.seeds, "rows": out,
    }))
}

fn get(v: &Value, path: &str) -> Option<f64> {
    let mut x = v;
    for k in path.split('.') {
        x = x.get(k)?;
    }
    x.as_f64()
}

/// (measure path, relative tolerance, absolute tolerance)
fn measures(trial: &str) -> Vec<(&'static str, f64, f64)> {
    match trial {
        "swim" => vec![
            ("beats.beat_hz", 0.25, 1.0),
            ("beats.antiphase", 0.0, 0.2),
            ("path_bl_per_s", 0.25, 0.1),
        ],
        "shadow" => vec![
            ("event.activity_ratio", 0.25, 0.1),
            ("event.beats_after.beat_hz", 0.25, 1.0),
        ],
        "phototaxis" => vec![
            ("mean_lamp_heading_second_half", 0.0, 0.2),
            ("lamp_approach_bl", 0.25, 0.2),
        ],
        "gravity-up" | "gravity-down" => vec![
            ("dz_bl", 0.25, 0.2),
            ("mean_up_heading_second_half", 0.0, 0.2),
        ],
        "touch-trunk" | "touch-tail" => vec![
            ("event.latency_ms", 0.0, 20.0),
            ("event.path_after_bl", 0.25, 0.1),
        ],
        _ => vec![],
    }
}

fn derived(mut s: Value) -> Value {
    if let (Some(a), Some(b)) = (
        get(&s, "event.activity_after"),
        get(&s, "event.activity_before"),
    ) {
        s["event"]["activity_ratio"] = json!(a / b.max(1e-3));
    }
    s
}

/// Score a candidate battery against the reference (full network) battery.
pub fn score(reference: &Value, candidate: &Value) -> Result<Value, String> {
    let rows = |v: &Value| -> Result<Vec<Value>, String> {
        Ok(v["rows"].as_array().ok_or("battery has no rows")?.clone())
    };
    let (rr, cr) = (rows(reference)?, rows(candidate)?);
    let mut per_trial: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
    let mut details = Vec::new();
    for r in &rr {
        let (trial, seed) = (
            r["trial"].as_str().unwrap_or(""),
            r["seed"].as_u64().unwrap_or(0),
        );
        let Some(c) = cr
            .iter()
            .find(|c| c["trial"] == r["trial"] && c["seed"].as_u64() == Some(seed))
        else {
            return Err(format!("candidate battery lacks {trial} seed {seed}"));
        };
        let (rs, cs) = (derived(r["summary"].clone()), derived(c["summary"].clone()));
        let mut ok = r.get("error").is_none() && c.get("error").is_none();
        let mut checks = Vec::new();
        for (m, rel, abs) in measures(trial) {
            let (a, b) = (get(&rs, m), get(&cs, m));
            let pass = match (a, b) {
                (Some(a), Some(b)) => (b - a).abs() <= rel * a.abs() + abs,
                // Latency: both silent is agreement; one silent is not.
                (None, None) => true,
                _ => false,
            };
            ok &= pass;
            checks.push(json!({"measure": m, "reference": a, "candidate": b, "pass": pass}));
        }
        let e = per_trial.entry(trial.to_string()).or_default();
        e.0 += 1;
        e.1 += usize::from(ok);
        details.push(json!({"trial": trial, "seed": seed, "pass": ok, "checks": checks}));
    }
    let trials: Vec<Value> = per_trial
        .iter()
        .map(|(t, (n, k))| json!({"trial": t, "seeds": n, "passed": k, "pass": k == n}))
        .collect();
    let all = per_trial.values().all(|(n, k)| n == k);
    let seeds_passed: usize = per_trial.values().map(|v| v.1).sum();
    let seeds_total: usize = per_trial.values().map(|v| v.0).sum();
    Ok(json!({
        "schema": "ciona-closed-loop-score-v1",
        "reference": reference["network"], "candidate": candidate["network"],
        "behaviour_preserved": all, "trial_seeds_passed": seeds_passed, "trial_seeds_total": seeds_total,
        "trials": trials, "details": details,
    }))
}
