// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `ciona-sim`: open-loop probes, explorer task-suite generation and MuJoCo
//! closed-loop trials of the *Ciona* tadpole larva network
//! (docs/connectome-explorer/ciona-tadpole.md).
//!
//! ```text
//! ciona-sim probe --network NET [--ms 2000] [--seed 1] [--set 'GLOB=V[@A-B]']... [--cells A,B] [--bin-ms 10]
//!                 [--pose YAW,PITCH,ROLL,LAMP --model XML --record JSON] [--trace 1]
//! ciona-sim suite --network NET --model XML --record JSON --output FILE.toml
//! ciona-sim closed-loop --network NET --model XML --record JSON --trial KIND [--seconds S] [--seed N] [--out FILE]
//! ciona-sim battery --network NET --model XML --record JSON --out FILE [--seconds 4] [--seeds 1,2,3,4] [--workers 4]
//! ciona-sim score --reference FULL.json --candidate CAND.json [--out FILE]
//! ciona-sim contract --reference NET --candidate NET --suite TOML [--split development] [--out FILE]
//! ciona-sim random-plan --network NET --k N --seeds 1,2,... --output PLAN.json [--include A,B] [--source ciona]
//! ```

use std::path::PathBuf;

use ciona_tadpole::{battery, closed_loop, net, suite, write_json};
use serde_json::json;

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1).cloned())
}

fn all(args: &[String], key: &str) -> Vec<String> {
    args.iter()
        .enumerate()
        .filter(|(_, a)| *a == key)
        .filter_map(|(i, _)| args.get(i + 1).cloned())
        .collect()
}

fn need(args: &[String], key: &str) -> Result<String, String> {
    arg(args, key).ok_or_else(|| format!("missing {key}"))
}

fn num<T: std::str::FromStr>(args: &[String], key: &str, default: T) -> Result<T, String> {
    match arg(args, key) {
        Some(s) => s.parse().map_err(|_| format!("{key}: not a number")),
        None => Ok(default),
    }
}

/// `GLOB=V[@A-B]`: channels matching GLOB (trailing `*` = prefix) at value V
/// from A to B ms (default the whole run).
struct SetSpec {
    glob: String,
    value: f32,
    start_ms: u32,
    end_ms: u32,
}

fn parse_set(s: &str) -> Result<SetSpec, String> {
    let (glob, rest) = s.split_once('=').ok_or("--set expects GLOB=V[@A-B]")?;
    let (v, window) = match rest.split_once('@') {
        Some((v, w)) => (v, Some(w)),
        None => (rest, None),
    };
    let value: f32 = v.parse().map_err(|_| "--set value")?;
    let (start_ms, end_ms) = match window {
        Some(w) => {
            let (a, b) = w.split_once('-').ok_or("--set window A-B")?;
            (
                a.parse().map_err(|_| "--set A")?,
                b.parse().map_err(|_| "--set B")?,
            )
        }
        None => (0, u32::MAX),
    };
    Ok(SetSpec {
        glob: glob.to_string(),
        value,
        start_ms,
        end_ms,
    })
}

pub fn matches(glob: &str, name: &str) -> bool {
    match glob.strip_suffix('*') {
        Some(p) => name.starts_with(p),
        None => glob == name,
    }
}

fn probe(args: &[String]) -> Result<(), String> {
    let network = net::load(&PathBuf::from(need(args, "--network")?))?;
    let ms: usize = num(args, "--ms", 2000)?;
    let seed: u64 = num(args, "--seed", 1)?;
    let bin_ms: usize = num(args, "--bin-ms", 10)?;
    let sets: Vec<SetSpec> = all(args, "--set")
        .iter()
        .map(|s| parse_set(s))
        .collect::<Result<_, _>>()?;
    let s = network.sensory.len();
    let mut idx: Vec<Vec<usize>> = Vec::new();
    for set in &sets {
        let m: Vec<usize> = (0..s)
            .filter(|&i| matches(&set.glob, &network.sensory[i]))
            .collect();
        if m.is_empty() {
            return Err(format!("--set {}: no sensory channel matches", set.glob));
        }
        idx.push(m);
    }
    // Optional base values: the body's sensors at a static pose
    // (`--pose yaw,pitch,roll,lamp` with `--model` and `--record`).
    let mut base = vec![0.0f32; s];
    if let Some(p) = arg(args, "--pose") {
        let v: Vec<f64> = p
            .split(',')
            .map(|x| x.parse().map_err(|_| "--pose yaw,pitch,roll,lamp"))
            .collect::<Result<_, _>>()?;
        if v.len() != 4 {
            return Err("--pose yaw,pitch,roll,lamp".into());
        }
        let model = PathBuf::from(need(args, "--model")?);
        let record = PathBuf::from(need(args, "--record")?);
        for (name, x) in closed_loop::pose_sensors(&model, &record, v[0], v[1], v[2], v[3])? {
            if let Some(i) = network.sensory.iter().position(|n| *n == name) {
                base[i] = x as f32;
            }
        }
    }
    let frames = ms / 2;
    let mut input = |f: usize, _: &[f32]| {
        let t = (f * 2) as u32;
        let mut v = base.clone();
        for (set, m) in sets.iter().zip(&idx) {
            if t >= set.start_ms && t < set.end_ms {
                for &i in m {
                    v[i] = set.value;
                }
            }
        }
        v
    };
    let out = net::run(&network, seed, frames, true, &mut input)?;
    let (l, r) = net::sides(&network, &out.output_series);
    let b = net::beats(&l, &r, 2.0);
    // Hidden cell rates (spikes + graded-equivalent events).
    let h = network.hidden.len();
    let mut counts = vec![0u64; h];
    for e in &out.events {
        let n = e.neuron as usize;
        if n >= s && n < s + h {
            counts[n - s] += 1;
        }
    }
    let secs = ms as f64 / 1000.0;
    let wanted: Vec<String> = arg(args, "--cells")
        .map(|c| c.split(',').map(str::to_string).collect())
        .unwrap_or_default();
    let mut rates: Vec<(String, f64)> = network
        .hidden
        .iter()
        .zip(&counts)
        .map(|(n, c)| (n.clone(), *c as f64 / secs))
        .collect();
    let chosen: Vec<_> = if wanted.is_empty() {
        rates.sort_by(|a, b| b.1.total_cmp(&a.1));
        rates.iter().take(25).cloned().collect()
    } else {
        rates
            .iter()
            .filter(|(n, _)| wanted.iter().any(|w| matches(w, n)))
            .cloned()
            .collect()
    };
    let bins = frames / (bin_ms / 2).max(1);
    let per = (bin_ms / 2).max(1);
    let mut trace = Vec::new();
    for k in 0..bins {
        let a = k * per;
        let e = ((k + 1) * per).min(l.len());
        let ml = l[a..e].iter().sum::<f64>() / (e - a).max(1) as f64;
        let mr = r[a..e].iter().sum::<f64>() / (e - a).max(1) as f64;
        trace.push(format!("{:>5} L{:5.2} R{:5.2}", a * 2, ml, mr));
    }
    let silent = rates.iter().filter(|(_, x)| *x == 0.0).count();
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "beats": b, "hidden_events_total": counts.iter().sum::<u64>(),
            "silent_hidden_cells": silent, "hidden_cells": h,
            "rates_hz": chosen, "wall_ms": out.wall_ms,
        }))
        .unwrap()
    );
    if arg(args, "--trace").is_some() {
        for line in trace {
            println!("{line}");
        }
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("probe") => probe(&args),
        Some("suite") => {
            let network = net::load(&PathBuf::from(need(&args, "--network")?))?;
            let output = PathBuf::from(need(&args, "--output")?);
            let model = PathBuf::from(need(&args, "--model")?);
            let record = PathBuf::from(need(&args, "--record")?);
            let text = suite::generate(&network, &model, &record)?;
            std::fs::write(&output, text).map_err(|e| format!("{}: {e}", output.display()))?;
            println!("{}", json!({"suite": output}));
            Ok(())
        }
        Some("closed-loop") => {
            let opts = closed_loop::Options {
                network: PathBuf::from(need(&args, "--network")?),
                model: PathBuf::from(need(&args, "--model")?),
                record: PathBuf::from(need(&args, "--record")?),
                trial: need(&args, "--trial")?,
                seconds: num(&args, "--seconds", 10.0)?,
                seed: num(&args, "--seed", 1)?,
                trace_every: num(&args, "--trace-every", 0)?,
            };
            let result = closed_loop::run(&opts)?;
            if let Some(out) = arg(&args, "--out") {
                write_json(&PathBuf::from(out), &result)?;
            }
            println!("{}", serde_json::to_string(&result["summary"]).unwrap());
            Ok(())
        }
        Some("battery") => {
            let b = battery::Battery {
                network: PathBuf::from(need(&args, "--network")?),
                model: PathBuf::from(need(&args, "--model")?),
                record: PathBuf::from(need(&args, "--record")?),
                seconds: num(&args, "--seconds", 4.0)?,
                seeds: arg(&args, "--seeds")
                    .unwrap_or_else(|| "1,2,3,4".into())
                    .split(',')
                    .map(|s| s.parse().map_err(|_| "--seeds: comma-separated integers".to_string()))
                    .collect::<Result<_, _>>()?,
                workers: num(&args, "--workers", 4)?,
            };
            let out = PathBuf::from(need(&args, "--out")?);
            let result = battery::run(&b)?;
            write_json(&out, &result)?;
            let errors = result["rows"].as_array().map(|r| r.iter().filter(|x| x.get("error").is_some()).count());
            println!("{}", json!({"battery": out, "rows": result["rows"].as_array().map(Vec::len), "errors": errors}));
            Ok(())
        }
        Some("random-plan") => {
            // Size-matched random reductions for the explorer's `experiment`:
            // per seed, `--include` cells (e.g. the verified-inert set) plus
            // k - |include| cells drawn without replacement from the other
            // hidden cells, as one neuron-ablation intervention.
            let network = net::load(&PathBuf::from(need(&args, "--network")?))?;
            let k: usize = need(&args, "--k")?.parse().map_err(|_| "--k: integer")?;
            let seeds: Vec<u64> = need(&args, "--seeds")?
                .split(',')
                .map(|s| s.parse().map_err(|_| "--seeds: comma-separated integers".to_string()))
                .collect::<Result<_, _>>()?;
            let include: Vec<String> = arg(&args, "--include")
                .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect())
                .unwrap_or_default();
            for c in &include {
                if !network.hidden.contains(c) {
                    return Err(format!("--include: {c} is not a hidden cell"));
                }
            }
            if include.len() > k {
                return Err("--include has more cells than --k".into());
            }
            let pool: Vec<&String> = network.hidden.iter().filter(|h| !include.contains(h)).collect();
            let mut interventions = Vec::new();
            for seed in &seeds {
                let mut rng = fastrand::Rng::with_seed(*seed);
                let mut idx: Vec<usize> = (0..pool.len()).collect();
                rng.shuffle(&mut idx);
                let mut ids: Vec<String> = include.clone();
                ids.extend(idx.into_iter().take(k - include.len()).map(|i| pool[i].clone()));
                ids.sort();
                interventions.push(json!({
                    "id": format!("random-k{k}-seed{seed}"),
                    "selection": {"kind": "neurons", "ids": ids},
                    "action": {"kind": "neuron-ablation"},
                }));
            }
            let plan = json!({
                "schema": "aarnn-explorer-plan-v1",
                "source": arg(&args, "--source").unwrap_or_else(|| "ciona".into()),
                "split": arg(&args, "--split").unwrap_or_else(|| "development".into()),
                "interventions": interventions,
            });
            let out = PathBuf::from(need(&args, "--output")?);
            write_json(&out, &plan)?;
            println!("{}", json!({"plan": out, "k": k, "include": include.len(), "pool": pool.len(), "seeds": seeds}));
            Ok(())
        }
        Some("contract") => {
            // The explorer's own oracle (aarnn_explorer::tasks), with the
            // reference measured on another network: scores a different
            // source (the shuffled control) against the full network.
            use aarnn_explorer::tasks::{self, TaskSuite};
            let reference = net::load(&PathBuf::from(need(&args, "--reference")?))?;
            let candidate = net::load(&PathBuf::from(need(&args, "--candidate")?))?;
            let suite_path = PathBuf::from(need(&args, "--suite")?);
            let split = arg(&args, "--split").unwrap_or_else(|| "development".into());
            let suite = TaskSuite::parse(
                &std::fs::read_to_string(&suite_path).map_err(|e| format!("{}: {e}", suite_path.display()))?,
            )
            .map_err(|e| e.to_string())?;
            let rv = tasks::evaluate(&reference.snapshot, &suite, &split, "frozen", None, &[]).map_err(|e| e.to_string())?;
            let rm = tasks::reference_measures(&rv);
            let cv = tasks::evaluate(&candidate.snapshot, &suite, &split, "frozen", Some(&rm), &[]).map_err(|e| e.to_string())?;
            let summary = json!({
                "suite": suite.name, "split": split, "reference_passed": rv.passed,
                "candidate_passed": cv.passed, "candidate_quiescent": cv.quiescent,
                "tasks": cv.tasks.iter().map(|t| json!({"task": t.task, "passed": t.passed, "successes": t.successes, "trials": t.trials})).collect::<Vec<_>>(),
            });
            if let Some(out) = arg(&args, "--out") {
                write_json(&PathBuf::from(out), &json!({"summary": summary, "reference": rv, "candidate": cv}))?;
            }
            println!("{summary}");
            Ok(())
        }
        Some("score") => {
            let read = |k: &str| -> Result<serde_json::Value, String> {
                let p = PathBuf::from(need(&args, k)?);
                serde_json::from_str(&std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?)
                    .map_err(|e| e.to_string())
            };
            let s = battery::score(&read("--reference")?, &read("--candidate")?)?;
            if let Some(out) = arg(&args, "--out") {
                write_json(&PathBuf::from(out), &s)?;
            }
            println!(
                "{}",
                json!({"behaviour_preserved": s["behaviour_preserved"], "trial_seeds_passed": s["trial_seeds_passed"],
                       "trial_seeds_total": s["trial_seeds_total"], "trials": s["trials"]})
            );
            Ok(())
        }
        _ => Err("usage: ciona-sim probe | suite | closed-loop | battery | score (see the module documentation)".into()),
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("ciona-sim: {e}");
        std::process::exit(2);
    }
}
