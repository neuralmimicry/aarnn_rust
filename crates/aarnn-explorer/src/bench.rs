// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `bench-stable`: scale evidence for the stable-sparse backend.
//!
//! Generates a seeded random sparse graph in Rust (no JSON), compiles it
//! through the same path as an imported document (explorer `Topology` ->
//! stable topology model -> compiled plan -> indexed executor), then runs
//! ticks with a fixed fraction of hidden cells driven to fire each tick, and
//! reports resident memory at each stage plus time per tick and per
//! committed transition. Run heavy sizes under a memory-capped scope:
//! `systemd-run --user --scope -p MemoryMax=40G -p MemorySwapMax=0 ...`.
//!
//! Graph: `sensory` and `outputs` I/O cells, the rest hidden; each edge has
//! a uniformly random presynaptic cell (sensory or hidden), postsynaptic
//! cell (hidden or output) and delay in 1..=3 ticks; 75 % carry +1 charge
//! unit and 25 % -3 (zero mean), with a 40-unit threshold, so recurrent
//! activity stays near the driven activity.

use std::collections::BTreeMap;
use std::time::Instant;

use aarnn_rust::deterministic::{EventId, LogicalTag};
use aarnn_rust::sparse_shard_executor::ExternalInput;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Result, invalid};
use crate::model::{
    Capability, Neuron, Role, STABLE_KERNEL_MODEL, StableKernelDecl, SynClass, Synapse,
    TOPOLOGY_SCHEMA, Topology,
};
use crate::stable_exec::{StableOptions, StableProgram};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchParams {
    pub neurons: usize,
    pub edges: usize,
    pub ticks: u64,
    pub seed: u64,
    pub shards: u32,
    /// Fraction of hidden cells driven to fire at each tick.
    pub drive_fraction: f64,
    pub sensory: usize,
    pub outputs: usize,
}

/// CPU time (ns) this process or thread has run, from Linux `schedstat`.
/// Under a shared, oversubscribed host this is the work done, while wall
/// time also counts waiting for a core.
pub fn cpu_ns(path: &str) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| t.split_whitespace().next().and_then(|v| v.parse().ok()))
        .unwrap_or(0)
}

/// Resident and peak memory of this process (Linux `/proc/self/status`).
pub fn rss_mib() -> (f64, f64) {
    let text = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let field = |key: &str| {
        text.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<f64>().ok())
            .map(|kib| kib / 1024.0)
            .unwrap_or(f64::NAN)
    };
    (field("VmRSS:"), field("VmHWM:"))
}

fn stage(name: &str, started: Instant) -> Value {
    let (rss, peak) = rss_mib();
    eprintln!(
        "[bench-stable] {name}: {:.1} s, RSS {rss:.0} MiB, peak {peak:.0} MiB",
        started.elapsed().as_secs_f64()
    );
    let cpu_s = cpu_ns("/proc/self/schedstat") as f64 / 1.0e9;
    json!({"stage": name, "elapsed_s": started.elapsed().as_secs_f64(), "cpu_s": cpu_s, "rss_mib": rss, "peak_rss_mib": peak})
}

/// Generate the benchmark topology (explorer representation).
pub fn random_topology(p: &BenchParams) -> Result<Topology> {
    if p.neurons < p.sensory + p.outputs + 1 || p.sensory == 0 || p.outputs == 0 {
        return invalid("bench-stable: needs sensory, hidden and output cells");
    }
    let hidden = p.neurons - p.sensory - p.outputs;
    let mut neurons = Vec::with_capacity(p.neurons);
    let mut push = |role: Role, dense: usize, base: u64| {
        neurons.push(Neuron {
            // Integer IDs in the FlyWire root-ID range exercise exact
            // large-ID handling.
            id: (720_575_940_600_000_000u64 + base).to_string(),
            role,
            dense: dense as u32,
            type_name: "Cell".into(),
            region: String::new(),
            graded: false,
            position: None,
            position_kind: "unknown".into(),
        });
    };
    for i in 0..p.sensory {
        push(Role::Sensory, i, i as u64);
    }
    for i in 0..hidden {
        push(Role::Hidden, i, (p.sensory + i) as u64);
    }
    for i in 0..p.outputs {
        push(Role::Output, i, (p.sensory + hidden + i) as u64);
    }
    let mut rng = fastrand::Rng::with_seed(p.seed);
    let pre_pool = (p.sensory + hidden) as u32;
    let post_base = p.sensory as u32;
    let post_pool = (hidden + p.outputs) as u32;
    let mut synapses = Vec::with_capacity(p.edges);
    for _ in 0..p.edges {
        let pre = rng.u32(..pre_pool);
        let post = post_base + rng.u32(..post_pool);
        synapses.push(Synapse {
            id: format!(
                "{}->{}",
                neurons[pre as usize].id, neurons[post as usize].id
            ),
            pre,
            post,
            class: SynClass::Chemical,
            weight: if rng.u8(..4) == 0 { -3.0 } else { 1.0 },
            delay_ticks: rng.u32(1..=3),
        });
    }
    Ok(Topology {
        schema_version: TOPOLOGY_SCHEMA,
        source_format: "bench-stable-random-v1".into(),
        generation: 1,
        dt_ms: 1.0,
        neurons,
        synapses,
        capability: Capability::DeclaredColdStart,
        assumptions: vec!["synthetic random graph (bench-stable)".into()],
        model_flags: BTreeMap::new(),
        limitations: Vec::new(),
    })
}

pub fn bench_stable(p: &BenchParams) -> Result<Value> {
    if !(0.0..=1.0).contains(&p.drive_fraction) {
        return invalid("bench-stable: drive fraction must be in [0, 1]");
    }
    let started = Instant::now();
    let mut stages = vec![stage("start", started)];
    let topo = random_topology(p)?;
    stages.push(stage("generated explorer topology", started));
    let decl = StableKernelDecl {
        model: STABLE_KERNEL_MODEL.into(),
        charge_quantum: 1.0,
        default_threshold: 40.0,
        thresholds: BTreeMap::new(),
    };
    let options = StableOptions {
        shards: p.shards,
        ..Default::default()
    };
    let program = StableProgram::compile(&topo, &decl, &options)?;
    stages.push(stage(
        "compiled program (topology model, plan, executor)",
        started,
    ));
    let hidden_ids: Vec<_> = topo
        .neurons
        .iter()
        .filter(|n| n.role == Role::Hidden)
        .map(|n| n.id.parse::<u64>().expect("numeric bench IDs"))
        .collect();
    drop(topo);
    stages.push(stage("dropped explorer topology", started));
    let compile = program.stats().clone();
    let mut executor = program.executor();
    drop(program);
    let mut rng = fastrand::Rng::with_seed(p.seed ^ 0xd1e5);
    let driven = ((hidden_ids.len() as f64) * p.drive_fraction).round() as usize;
    let mut ticks = Vec::new();
    let mut next_event = 1u64;
    for tick in 0..p.ticks {
        for _ in 0..driven {
            let id = hidden_ids[rng.usize(..hidden_ids.len())];
            executor
                .admit_external(ExternalInput {
                    event: EventId::new(next_event).expect("non-zero"),
                    target: aarnn_rust::deterministic::NeuronId::new(id).expect("non-zero"),
                    tag: LogicalTag::new(tick, 0),
                    charge: 40,
                })
                .map_err(|e| crate::error::ExplorerError::Budget(e.to_string()))?;
            next_event += 1;
        }
        let t0 = Instant::now();
        let c0 = cpu_ns("/proc/thread-self/schedstat");
        let summary = executor
            .run_tick_unobserved(tick)
            .map_err(|e| crate::error::ExplorerError::Budget(e.to_string()))?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let cpu_ms = cpu_ns("/proc/thread-self/schedstat").saturating_sub(c0) as f64 / 1.0e6;
        eprintln!(
            "[bench-stable] tick {tick}: {} transitions, {} spikes, {} emitted, {ms:.1} ms wall, {cpu_ms:.1} ms CPU",
            summary.transitions, summary.fired, summary.emitted
        );
        ticks.push(json!({
            "tick": tick, "transitions": summary.transitions, "fired": summary.fired,
            "emitted": summary.emitted, "ms": ms, "cpu_ms": cpu_ms,
            "pending_after": executor.total_pending(),
        }));
    }
    stages.push(stage("ran ticks", started));
    // Steady state: skip the first `max delay` ticks of warm-up.
    let steady: Vec<&Value> = ticks.iter().skip(3).collect();
    let mean = |k: &str| {
        steady
            .iter()
            .map(|t| t[k].as_f64().unwrap_or(0.0))
            .sum::<f64>()
            / steady.len().max(1) as f64
    };
    let ms = mean("ms");
    let cpu_ms = mean("cpu_ms");
    let transitions = mean("transitions");
    let (rss, peak) = rss_mib();
    let h = (p.neurons - p.sensory - p.outputs) as f64;
    let dense_gib = 8.0 * h * h / (1024.0 * 1024.0 * 1024.0);
    Ok(json!({
        "schema": "aarnn-explorer-bench-stable-v1",
        "params": p,
        "compile": compile,
        "executor_memory": executor.memory_report(),
        "executor_memory_total_mib": executor.memory_report().total() as f64 / (1024.0 * 1024.0),
        "stages": stages,
        "ticks": ticks,
        "steady_state": {
            "ms_per_tick": ms,
            "cpu_ms_per_tick": cpu_ms,
            "transitions_per_tick": transitions,
            "spikes_per_tick": mean("fired"),
            "ns_per_transition": if transitions > 0.0 { ms * 1.0e6 / transitions } else { 0.0 },
            "cpu_ns_per_transition": if transitions > 0.0 { cpu_ms * 1.0e6 / transitions } else { 0.0 },
            "load_average": std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim(),
        },
        "rss_mib": rss,
        "peak_rss_mib": peak,
        "dense_equivalent_gib_per_matrix": dense_gib,
    }))
}
