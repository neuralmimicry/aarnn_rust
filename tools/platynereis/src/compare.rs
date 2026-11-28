// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Score a run against a reference run with the suite's `within-reference`
//! criteria (|candidate - reference| <= amount x |reference| + value, paired
//! by trial seed), as the explorer does, plus continuous measures: the
//! fraction of criteria met and the mean absolute deviation per effector
//! group. Accepts explorer result records (`verdict`) and worker results
//! (`output.verdict`), so a different source (e.g. the shuffled connectome)
//! can be scored against the intact network's baseline.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

fn verdict(v: &Value) -> Result<&Value> {
    if v["verdict"].is_object() {
        Ok(&v["verdict"])
    } else if v["output"]["verdict"].is_object() {
        Ok(&v["output"]["verdict"])
    } else {
        bail!("no verdict in the run record")
    }
}

/// task -> seed -> measure -> value
type Trials = BTreeMap<String, BTreeMap<String, BTreeMap<String, f64>>>;

fn trials(v: &Value) -> Result<Trials> {
    let mut out = Trials::new();
    for t in verdict(v)?["tasks"].as_array().context("verdict tasks")? {
        let id = t["task"].as_str().context("task id")?.to_string();
        let mut seeds = BTreeMap::new();
        for (seed, m) in t["trial_measures"].as_object().context("trial_measures")? {
            let ms: BTreeMap<String, f64> = m
                .as_object()
                .context("measures")?
                .iter()
                .filter_map(|(k, x)| Some((k.clone(), x.as_f64()?)))
                .collect();
            seeds.insert(seed.clone(), ms);
        }
        out.insert(id, seeds);
    }
    Ok(out)
}

pub fn compare(suite: &Path, reference: &Path, candidate: &Path) -> Result<Value> {
    let s: toml::Value = toml::from_str(&std::fs::read_to_string(suite)?)?;
    let r = trials(&serde_json::from_slice(&std::fs::read(reference)?)?)?;
    let c = trials(&serde_json::from_slice(&std::fs::read(candidate)?)?)?;
    let mut tasks = Vec::new();
    let (mut met, mut total) = (0usize, 0usize);
    let mut all_pass = true;
    for t in s["task"].as_array().context("suite tasks")? {
        let id = t["id"].as_str().context("task id")?;
        let (Some(rt), Some(ct)) = (r.get(id), c.get(id)) else {
            bail!("task {id} missing from a run");
        };
        let mut group_dev: BTreeMap<String, (f64, f64, usize)> = BTreeMap::new();
        let mut trial_ok = 0usize;
        let mut task_met = 0usize;
        let mut task_total = 0usize;
        for (seed, rm) in rt {
            let cm = ct
                .get(seed)
                .with_context(|| format!("seed {seed} missing in {id}"))?;
            let mut ok = true;
            for cr in t["criterion"].as_array().context("criteria")? {
                let name = cr["measure"].as_str().context("measure")?;
                if cr["op"].as_str() != Some("within-reference") {
                    bail!("compare supports within-reference criteria only");
                }
                let amount = cr["amount"].as_float().unwrap_or(0.0);
                let floor = cr["value"].as_float().unwrap_or(0.0);
                let (a, b) = (rm[name], cm[name]);
                let pass = (b - a).abs() <= amount * a.abs() + floor;
                ok &= pass;
                task_met += usize::from(pass);
                task_total += 1;
                let group = name
                    .split_once('_')
                    .map(|x| x.1)
                    .unwrap_or(name)
                    .to_string();
                let e = group_dev.entry(group).or_default();
                e.0 += (b - a).abs();
                e.1 += a;
                e.2 += 1;
            }
            trial_ok += usize::from(ok);
        }
        let passed = trial_ok == rt.len();
        all_pass &= passed;
        met += task_met;
        total += task_total;
        tasks.push(json!({
            "task": id, "passed": passed, "trials_passed": trial_ok, "trials": rt.len(),
            "criteria_met_fraction": task_met as f64 / task_total.max(1) as f64,
            "groups": group_dev.iter().map(|(g, (d, a, n))| (g.clone(), json!({
                "mean_abs_deviation": d / *n as f64, "reference_mean": a / *n as f64}))).collect::<serde_json::Map<_, _>>(),
        }));
    }
    Ok(json!({
        "schema": "platynereis-compare-v1", "suite": suite, "reference": reference, "candidate": candidate,
        "passed": all_pass, "tasks_passed": tasks.iter().filter(|t| t["passed"] == true).count(),
        "tasks": tasks.len(), "criteria_met_fraction": met as f64 / total.max(1) as f64, "per_task": tasks,
    }))
}
