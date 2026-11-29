// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Closed-loop behaviour contract (`platynereis-behaviour-v1`): the readouts
//! of each `platynereis-trials` condition, averaged over seeds, and the score
//! of a candidate network against the full network.
//!
//! | condition | readout | meaning |
//! |---|---|---|
//! | swim | path speed, rotation period, helix radius, vertical velocity | ciliary helical swimming |
//! | light-side | toward-light index after onset | phototaxis |
//! | light-top | vertical velocity after minus before | phototaxis (upward) |
//! | uv | vertical velocity after minus before | UV avoidance (downward expected in the animal) |
//! | pressure | vertical velocity, first 4 s after minus before | barotaxis (upward expected in the animal) |
//! | startle | prototroch beat (first second after), speed ratio first second after / before, chaeta extension | startle (arrest plus parapodial extension) |
//!
//! A readout passes when |candidate - reference| <= rel x |reference| + abs
//! (per-readout tolerances below, in the readout's units). These are the
//! study's declared tolerances, not biological error bounds.

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// (condition, readout, relative tolerance, absolute tolerance, units)
pub const READOUTS: [(&str, &str, f64, f64, &str); 12] = [
    ("swim", "path_speed", 0.10, 0.02, "mm/s"),
    ("swim", "rotation_period", 0.10, 0.02, "s"),
    ("swim", "helix_radius", 0.20, 2.0, "um"),
    ("swim", "vertical_velocity", 0.15, 0.03, "mm/s"),
    ("light-side", "toward_light_index", 0.20, 0.03, "1"),
    ("light-top", "vertical_change", 0.20, 0.03, "mm/s"),
    ("uv", "vertical_change", 0.20, 0.03, "mm/s"),
    ("pressure", "vertical_change", 0.20, 0.03, "mm/s"),
    ("startle", "prototroch_beat", 0.10, 0.03, "1"),
    ("startle", "speed_ratio", 0.15, 0.05, "1"),
    ("startle", "chaeta_extension", 0.20, 0.03, "rad"),
    ("swim", "straightness", 0.10, 0.03, "1"),
];

fn get(m: &Value, w: &str, k: &str) -> Option<f64> {
    m[w][k].as_f64()
}

/// Readouts of one trial.
fn readouts(t: &Value) -> BTreeMap<String, f64> {
    let m = &t["metrics"];
    let c = t["condition"].as_str().unwrap_or("");
    let mut r = BTreeMap::new();
    let mut put = |k: &str, v: Option<f64>| {
        if let Some(v) = v {
            r.insert(k.to_string(), v);
        }
    };
    match c {
        "swim" => {
            put("path_speed", get(m, "after", "path_speed_mm_s"));
            put("rotation_period", get(m, "after", "rotation_period_s"));
            put("helix_radius", get(m, "after", "helix_radius_um"));
            put(
                "vertical_velocity",
                get(m, "after", "vertical_velocity_mm_s"),
            );
            put("straightness", get(m, "after", "straightness"));
        }
        "light-side" => put("toward_light_index", get(m, "after", "toward_light_index")),
        "light-top" | "uv" => put(
            "vertical_change",
            Some(
                get(m, "after", "vertical_velocity_mm_s").unwrap_or(0.0)
                    - get(m, "before", "vertical_velocity_mm_s").unwrap_or(0.0),
            ),
        ),
        "pressure" => put(
            "vertical_change",
            Some(
                get(m, "first_second_after", "vertical_velocity_mm_s").unwrap_or(0.0)
                    - get(m, "before", "vertical_velocity_mm_s").unwrap_or(0.0),
            ),
        ),
        "startle" => {
            put(
                "prototroch_beat",
                get(m, "first_second_after", "prototroch_beat"),
            );
            let (a, b) = (
                get(m, "first_second_after", "path_speed_mm_s"),
                get(m, "before", "path_speed_mm_s"),
            );
            if let (Some(a), Some(b)) = (a, b) {
                put("speed_ratio", Some(if b > 0.0 { a / b } else { 0.0 }));
            }
            put(
                "chaeta_extension",
                get(m, "first_second_after", "max_chaeta_rad"),
            );
        }
        _ => {}
    }
    r
}

/// condition -> readout -> (mean over seeds, values), over one or more
/// trials files (e.g. one per seed).
fn summary(paths: &[PathBuf]) -> Result<BTreeMap<String, BTreeMap<String, (f64, Vec<f64>)>>> {
    let mut out: BTreeMap<String, BTreeMap<String, (f64, Vec<f64>)>> = BTreeMap::new();
    for p in paths {
        let v: Value = serde_json::from_slice(&std::fs::read(p)?)?;
        for t in v["trials"].as_array().context("trials")? {
            let c = t["condition"].as_str().context("condition")?.to_string();
            for (k, x) in readouts(t) {
                out.entry(c.clone())
                    .or_default()
                    .entry(k)
                    .or_default()
                    .1
                    .push(x);
            }
        }
    }
    for m in out.values_mut() {
        for e in m.values_mut() {
            e.0 = e.1.iter().sum::<f64>() / e.1.len().max(1) as f64;
        }
    }
    Ok(out)
}

pub fn behave(reference: &[PathBuf], candidate: &[PathBuf]) -> Result<Value> {
    let r = summary(reference)?;
    let c = if candidate.is_empty() {
        None
    } else {
        Some(summary(candidate)?)
    };
    let mut rows = Vec::new();
    let mut passed = 0usize;
    let mut scored = 0usize;
    for (cond, key, rel, abs, units) in READOUTS {
        let Some((rv, rs)) = r.get(cond).and_then(|m| m.get(key)) else {
            continue;
        };
        let mut row = json!({"condition": cond, "readout": key, "units": units,
                             "reference": rv, "reference_seeds": rs, "tolerance": {"rel": rel, "abs": abs}});
        if let Some(c) = &c
            && let Some((cv, cs)) = c.get(cond).and_then(|m| m.get(key))
        {
            let ok = (cv - rv).abs() <= rel * rv.abs() + abs;
            scored += 1;
            passed += usize::from(ok);
            row["candidate"] = json!(cv);
            row["candidate_seeds"] = json!(cs);
            row["passed"] = json!(ok);
        }
        rows.push(row);
    }
    Ok(
        json!({"schema": "platynereis-behaviour-v1", "reference": reference, "candidate": candidate,
              "readouts_passed": passed, "readouts_scored": scored,
              "passed": c.is_some() && passed == scored && scored > 0, "rows": rows}),
    )
}
