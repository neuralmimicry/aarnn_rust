// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Weight-scale calibration probe for an extract (development tool).
//!
//! For each candidate `scale`, the extract is compiled by the explorer's own
//! importer and every task of a suite runs once (first development seed)
//! through the real AARNN runner. It prints, per task: hidden spikes, the
//! number of hidden cells that spiked, readouts with a window mean above
//! 0.01, the mean and maximum readout activity, and wall time. The scale is
//! a declared assumption; this probe documents how it was chosen.
//!
//! ```text
//! NM_SIM_PAR_MAX_WORKERS=1 RAYON_NUM_THREADS=1 cargo run --release \
//!   -p aarnn-connectome-import --features explorer-check --example calibrate_scale -- \
//!   EXTRACT.sparse.json SUITE.toml 0.1,0.25,0.5 [threads]
//! ```

use aarnn_explorer::model::from_sparse;
use aarnn_explorer::tasks::{TaskSuite, run_trial};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 4 {
        eprintln!("usage: calibrate_scale EXTRACT.sparse.json SUITE.toml SCALES [threads]");
        std::process::exit(2);
    }
    let raw = std::fs::read_to_string(&args[1]).expect("read extract");
    let mut doc: serde_json::Value = serde_json::from_str(&raw).expect("parse extract");
    let suite = TaskSuite::parse(&std::fs::read_to_string(&args[2]).expect("read suite"))
        .expect("parse suite");
    let scales: Vec<f64> = args[3]
        .split(',')
        .map(|s| s.parse().expect("scale"))
        .collect();
    let threads: usize = args
        .get(4)
        .map(|t| t.parse().expect("threads"))
        .unwrap_or(4);
    let seed = suite.splits.development[0];
    println!(
        "scale task hidden_spikes active_hidden readouts_active readout_mean readout_max wall_s"
    );
    for s in scales {
        doc["dynamics"]["scale"] = s.into();
        let t0 = std::time::Instant::now();
        let (topo, snap) = from_sparse(&doc.to_string(), 200_000, 100_000_000).expect("import");
        let snap = snap.expect("executable extract");
        eprintln!(
            "scale {s}: explorer import + compile {:.1} s",
            t0.elapsed().as_secs_f64()
        );
        let hidden = topo
            .neurons
            .iter()
            .filter(|n| n.role == aarnn_explorer::model::Role::Hidden)
            .count();
        let next = std::sync::Mutex::new(0usize);
        let rows = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|sc| {
            for _ in 0..threads {
                sc.spawn(|| {
                    loop {
                        let i = {
                            let mut g = next.lock().unwrap();
                            *g += 1;
                            *g - 1
                        };
                        let Some(task) = suite.tasks.get(i) else {
                            break;
                        };
                        let t1 = std::time::Instant::now();
                        let (_, out) =
                            run_trial(&snap, task, seed, "frozen", None, true, false).expect("run");
                        eprintln!(
                            "{}: trial {:.1} s, of which stepping {:.1} s; output digest {} events digest {}",
                            task.id,
                            t1.elapsed().as_secs_f64(),
                            out.wall_ms / 1000.0,
                            out.digest,
                            out.events_digest
                        );
                        let start = task.measures.first().map(|m| m.start_ms).unwrap_or(0) as usize / 2;
                        let win = &out.output_series[start.min(out.output_series.len())..];
                        let mut means = vec![0.0f64; out.outputs];
                        for r in win {
                            for (k, v) in r.iter().enumerate() {
                                means[k] += *v as f64 / win.len().max(1) as f64;
                            }
                        }
                        let active_hidden: std::collections::BTreeSet<u32> = out
                            .events
                            .iter()
                            .filter(|e| e.micro == aarnn_explorer::exec::MICRO_HIDDEN)
                            .map(|e| e.neuron)
                            .collect();
                        let act = means.iter().filter(|&&m| m > 0.01).count();
                        let mean = means.iter().sum::<f64>() / means.len().max(1) as f64;
                        let max = means.iter().cloned().fold(0.0, f64::max);
                        rows.lock().unwrap().push((
                            i,
                            means.clone(),
                            format!(
                                "{s} {} {} {}/{hidden} {act}/{} {mean:.4} {max:.4} {:.1}",
                                task.id,
                                out.hidden_spikes,
                                active_hidden.len(),
                                out.outputs,
                                out.wall_ms / 1000.0
                            ),
                        ));
                    }
                });
            }
        });
        let mut rows = rows.into_inner().unwrap();
        rows.sort_by_key(|r| r.0);
        for (_, _, r) in &rows {
            println!("{r}");
        }
        // Distinctness of the motor patterns: cosine similarity between the
        // readout-mean vectors of every pair of tasks with any output.
        let cos = |a: &[f64], b: &[f64]| {
            let d: f64 = a.iter().zip(b).map(|(x, y)| x * y).sum();
            let n = |v: &[f64]| v.iter().map(|x| x * x).sum::<f64>().sqrt();
            d / (n(a) * n(b))
        };
        let live: Vec<&(usize, Vec<f64>, String)> = rows
            .iter()
            .filter(|r| r.1.iter().any(|&x| x > 0.0))
            .collect();
        let mut sims = Vec::new();
        for a in 0..live.len() {
            for b in (a + 1)..live.len() {
                sims.push(cos(&live[a].1, &live[b].1));
            }
        }
        let mean = sims.iter().sum::<f64>() / sims.len().max(1) as f64;
        let max = sims.iter().cloned().fold(0.0, f64::max);
        let min = sims.iter().cloned().fold(1.0, f64::min);
        println!(
            "{s} pattern-similarity tasks_with_output {} cosine mean {mean:.3} min {min:.3} max {max:.3}",
            live.len()
        );
    }
}
