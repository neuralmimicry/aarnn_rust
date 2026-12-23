// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `Runner::step` benchmark and equivalence probe.
//!
//! Loads a persisted network snapshot (for example a read-only copy of the
//! shared brain's `latest.snapshot.json`), or builds a fresh network from a
//! `NetworkConfig` JSON file, then steps it with a fixed seed and
//! deterministic Bernoulli sensory input. It reports:
//!
//! - wall time per step (mean, p50, p95, max) and steps/s;
//! - mean time per step of every `observe_time!` phase
//!   (`Runner::step/learning`, `Runner::step/weight_maintenance`, ...);
//! - with `--state-out`, a JSON summary of the final biological state
//!   (per-layer firing, weight moments per matrix, homeostat state,
//!   presence counters, synapse counts) plus a bitwise digest of the
//!   weights, presence counters and membrane state, and the largest number
//!   of Dale violations seen after any step (`--check-dale`).
//!
//! Two runs with the same arguments must print the same digest, and so must
//! a run with `--node-load`, which imports the snapshot into the runner a
//! node's `LoadNetwork` builds (an import shell for a snapshot whose
//! weights load sparse) rather than into a default-configured one.
//!
//! Usage:
//!   cargo run --release --features growth3d,morpho --example runner_step_bench -- \
//!     --snapshot latest.snapshot.json --steps 50 --warmup 5 --state-out a.json
//!   cargo run --release --features growth3d,morpho --example runner_step_bench -- \
//!     --config shared-net.json --hidden-per-layer 400 --steps 3000 --check-dale

use std::path::PathBuf;
use std::time::Instant;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};
use ndarray::Array2;

struct Args {
    snapshot: Option<PathBuf>,
    config: Option<PathBuf>,
    hidden_per_layer: Option<usize>,
    steps: usize,
    warmup: usize,
    rate_hz: f64,
    seed: u64,
    layer_range: Option<(usize, usize)>,
    state_out: Option<PathBuf>,
    check_dale: bool,
    overrides: Vec<(String, serde_json::Value)>,
    report_every: usize,
    /// Write the built network as a snapshot (before stepping) and exit, so
    /// runs of different builds can start from the same weights.
    write_snapshot: Option<PathBuf>,
    /// Record the sign of every synapse after load and report, after the
    /// run, how many changed sign, vanished, appeared or were pulled down to
    /// the plasticity bound (`--sign-check`).
    sign_check: bool,
    /// Build the runner the snapshot is imported into as a node's
    /// `LoadNetwork` does (`Runner::for_snapshot_import` of the snapshot's
    /// configuration with the AARNN defaults; an import shell for a
    /// snapshot that loads sparse) instead of from the default
    /// configuration (`--node-load`). Both must give the same digest.
    node_load: bool,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        snapshot: None,
        config: None,
        hidden_per_layer: None,
        steps: 50,
        warmup: 5,
        rate_hz: 20.0,
        seed: 0x5eed,
        layer_range: None,
        state_out: None,
        check_dale: false,
        sign_check: false,
        overrides: Vec::new(),
        report_every: 0,
        write_snapshot: None,
        node_load: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} requires a value"));
        match arg.as_str() {
            "--snapshot" => args.snapshot = Some(PathBuf::from(value("--snapshot")?)),
            "--config" => args.config = Some(PathBuf::from(value("--config")?)),
            "--hidden-per-layer" => {
                args.hidden_per_layer = Some(
                    value("--hidden-per-layer")?
                        .parse()
                        .map_err(|e| format!("{e}"))?,
                )
            }
            "--steps" => args.steps = value("--steps")?.parse().map_err(|e| format!("{e}"))?,
            "--warmup" => args.warmup = value("--warmup")?.parse().map_err(|e| format!("{e}"))?,
            "--rate-hz" => {
                args.rate_hz = value("--rate-hz")?.parse().map_err(|e| format!("{e}"))?
            }
            "--seed" => args.seed = value("--seed")?.parse().map_err(|e| format!("{e}"))?,
            "--layer-range" => {
                let v = value("--layer-range")?;
                let (a, b) = v.split_once("..").ok_or("--layer-range expects a..b")?;
                args.layer_range = Some((
                    a.parse().map_err(|e| format!("{e}"))?,
                    b.parse().map_err(|e| format!("{e}"))?,
                ));
            }
            "--state-out" => args.state_out = Some(PathBuf::from(value("--state-out")?)),
            "--write-snapshot" => {
                args.write_snapshot = Some(PathBuf::from(value("--write-snapshot")?))
            }
            "--check-dale" => args.check_dale = true,
            "--sign-check" => args.sign_check = true,
            "--node-load" => args.node_load = true,
            "--report-every" => {
                args.report_every = value("--report-every")?
                    .parse()
                    .map_err(|e| format!("{e}"))?
            }
            "--set" => {
                let kv = value("--set")?;
                let (k, v) = kv.split_once('=').ok_or("--set expects key=json")?;
                let v: serde_json::Value = serde_json::from_str(v)
                    .unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
                args.overrides.push((k.to_string(), v));
            }
            "--help" | "-h" => {
                return Err("usage: (--snapshot <path> | --config <net.json> \
                     [--hidden-per-layer N]) [--steps N] [--warmup N] [--rate-hz R] \
                     [--seed S] [--layer-range a..b] [--state-out out.json] \
                     [--check-dale] [--sign-check] [--set key=json] [--report-every N] \
                     [--write-snapshot out.json] [--node-load]"
                    .to_string());
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if args.snapshot.is_none() == args.config.is_none() {
        return Err("exactly one of --snapshot or --config is required".to_string());
    }
    Ok(args)
}

/// SplitMix64: a small deterministic generator for the input spike trains.
struct SplitMix(u64);

impl SplitMix {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

fn apply_overrides(
    net: &NetworkConfig,
    overrides: &[(String, serde_json::Value)],
) -> Result<NetworkConfig, String> {
    let mut v = serde_json::to_value(net).map_err(|e| e.to_string())?;
    for (k, val) in overrides {
        let obj = v.as_object_mut().ok_or("net is not an object")?;
        if !obj.contains_key(k) {
            return Err(format!("unknown net field {k}"));
        }
        obj.insert(k.clone(), val.clone());
    }
    serde_json::from_value(v).map_err(|e| e.to_string())
}

fn build(args: &Args) -> Result<Runner, String> {
    let mut runner = if let Some(path) = args.snapshot.as_ref().filter(|_| args.node_load) {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read snapshot: {e}"))?;
        let snap = aarnn_rust::runner::decode_snapshot_with_profile_backfill(&raw)
            .map_err(|e| format!("decode snapshot: {e}"))?;
        drop(raw);
        // As `LoadNetwork` for an AARNN network.
        let loads_sparse = snap.loads_sparse();
        let mut cfg = snap.net.clone();
        cfg.growth_enabled = true;
        cfg.use_morphology = true;
        cfg.use_aarnn_delays = true;
        cfg.morpho_growth_enabled = true;
        if cfg.aarnn_velocity <= 0.0 {
            cfg.aarnn_velocity = 10.0;
        }
        let mut runner = Runner::for_snapshot_import(
            LIFParams::default(),
            STDPParams::default(),
            cfg,
            NeuronModel::Aarnn,
            Learning::Aarnn,
            loads_sparse,
        );
        eprintln!(
            "[bench] node load: loads_sparse={loads_sparse} pre-import resident_weight_bytes={} \
             layers={:?}",
            runner.resident_weight_bytes(),
            (0..runner.net.num_hidden_layers)
                .map(|l| runner.layer_size(l))
                .collect::<Vec<_>>(),
        );
        runner
            .import_snapshot(snap)
            .map_err(|e| format!("import failed: {e}"))?;
        runner
    } else if let Some(path) = &args.snapshot {
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read snapshot: {e}"))?;
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        runner
            .import_network_json(&raw)
            .map_err(|e| format!("import failed: {e}"))?;
        runner
    } else {
        let path = args.config.as_ref().expect("checked in parse_args");
        let raw = std::fs::read_to_string(path).map_err(|e| format!("read config: {e}"))?;
        let mut net: NetworkConfig =
            serde_json::from_str(&raw).map_err(|e| format!("config: {e}"))?;
        if let Some(n) = args.hidden_per_layer {
            net.num_hidden_per_layer_initial = n;
        }
        fastrand::seed(args.seed);
        Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Aarnn,
            Learning::Aarnn,
        )
    };
    if !args.overrides.is_empty() {
        runner.net = apply_overrides(&runner.net, &args.overrides)?;
    }
    if let Some((a, b)) = args.layer_range {
        runner.layer_range = Some(a..b);
    }
    // One seed for the global generator and the runner's own, so two runs
    // with the same arguments take the same random draws.
    fastrand::seed(args.seed);
    runner.rng = fastrand::Rng::with_seed(args.seed);
    Ok(runner)
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// FNV-1a over raw bytes: a bitwise digest for determinism checks.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
    fn bytes(&mut self, b: &[u8]) {
        for &x in b {
            self.0 ^= x as u64;
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }
    fn f64s<'a>(&mut self, it: impl IntoIterator<Item = &'a f64>) {
        for v in it {
            self.bytes(&v.to_bits().to_le_bytes());
        }
    }
    fn u32s<'a>(&mut self, it: impl IntoIterator<Item = &'a u32>) {
        for v in it {
            self.bytes(&v.to_le_bytes());
        }
    }
}

fn matrix_summary(name: &str, m: &Array2<f64>) -> serde_json::Value {
    matrix_summary_of(name, m.nrows(), m.ncols(), m.iter().copied())
}

/// [`matrix_summary`] of a matrix given by its weights (a sparse matrix
/// gives only its stored synapses; absent zeros change no statistic).
fn matrix_summary_of(
    name: &str,
    rows: usize,
    cols: usize,
    weights: impl Iterator<Item = f64>,
) -> serde_json::Value {
    let mut nnz = 0u64;
    let mut neg = 0u64;
    let mut sum = 0.0f64;
    let mut sum_abs = 0.0f64;
    let mut sum_sq = 0.0f64;
    let mut max_abs = 0.0f64;
    for w in weights {
        if w.abs() > 1e-8 {
            nnz += 1;
        }
        if w < 0.0 {
            neg += 1;
        }
        sum += w;
        sum_abs += w.abs();
        sum_sq += w * w;
        max_abs = max_abs.max(w.abs());
    }
    let n = nnz.max(1) as f64;
    serde_json::json!({
        "name": name,
        "rows": rows,
        "cols": cols,
        "nnz": nnz,
        "negative": neg,
        "sum": sum,
        "mean_abs_nnz": sum_abs / n,
        "rms_nnz": (sum_sq / n).sqrt(),
        "max_abs": max_abs,
    })
}

/// Sign of every synapse of one weight matrix at load (`--sign-check`).
struct SignBase {
    name: String,
    sign: Array2<i8>,
    /// Every non-zero synapse at load: (row, column, weight).
    values: Vec<(u32, u32, f64)>,
    max_abs: f64,
    above_bound: u64,
}

fn weight_matrices(r: &Runner) -> Vec<(String, &Array2<f64>)> {
    let mut v = vec![("w_in".to_string(), &r.w_in)];
    for (l, m) in r.w_hh_fwd.iter().enumerate() {
        v.push((format!("w_hh_fwd[{l}]"), m));
    }
    for (l, m) in r.w_hh_bwd.iter().enumerate() {
        v.push((format!("w_hh_bwd[{l}]"), m));
    }
    for (l, m) in r.w_hh_rec.iter().enumerate() {
        v.push((format!("w_hh_rec[{l}]"), m));
    }
    v.push(("w_out".to_string(), &r.w_out));
    v
}

fn sign_of(w: f64) -> i8 {
    if w > 1e-12 {
        1
    } else if w < -1e-12 {
        -1
    } else {
        0
    }
}

fn sign_base(r: &Runner, bound: f64) -> Vec<SignBase> {
    weight_matrices(r)
        .into_iter()
        .map(|(name, m)| SignBase {
            name,
            sign: m.mapv(sign_of),
            values: m
                .indexed_iter()
                .filter(|(_, w)| sign_of(**w) != 0)
                .map(|((j, i), &w)| (j as u32, i as u32, w))
                .collect(),
            max_abs: m.iter().fold(0.0f64, |a, w| a.max(w.abs())),
            above_bound: m.iter().filter(|w| w.abs() > bound).count() as u64,
        })
        .collect()
}

/// Synapses (the region both states share; growth appends rows and columns)
/// that changed sign, vanished, appeared or changed value, and those above
/// `bound` at load and end. A removed neuron shifts every later row and
/// column, so after a removal the shared-region counts compare different
/// cells.
fn sign_compare(r: &Runner, base: &[SignBase], bound: f64) -> serde_json::Value {
    let now = weight_matrices(r);
    let mut out = Vec::new();
    for b in base {
        let Some((_, m)) = now.iter().find(|(n, _)| *n == b.name) else {
            out.push(serde_json::json!({"name": b.name, "missing": true}));
            continue;
        };
        let rows = b.sign.nrows().min(m.nrows());
        let cols = b.sign.ncols().min(m.ncols());
        let (mut pos0, mut neg0, mut pos1, mut neg1) = (0u64, 0u64, 0u64, 0u64);
        let (mut to_neg, mut to_pos, mut vanished, mut appeared) = (0u64, 0u64, 0u64, 0u64);
        for j in 0..b.sign.nrows() {
            for i in 0..b.sign.ncols() {
                match b.sign[(j, i)] {
                    1 => pos0 += 1,
                    -1 => neg0 += 1,
                    _ => {}
                }
            }
        }
        let mut max_abs_shared = 0.0f64;
        for j in 0..rows {
            for i in 0..cols {
                let s0 = b.sign[(j, i)];
                let w = m[(j, i)];
                let s1 = sign_of(w);
                max_abs_shared = max_abs_shared.max(w.abs());
                match (s0, s1) {
                    (1, -1) => to_neg += 1,
                    (-1, 1) => to_pos += 1,
                    (0, s) if s != 0 => appeared += 1,
                    (s, 0) if s != 0 => vanished += 1,
                    _ => {}
                }
            }
        }
        let (mut changed, mut max_change) = (0u64, 0.0f64);
        for &(j, i, w0) in &b.values {
            let (j, i) = (j as usize, i as usize);
            if j < rows && i < cols {
                let d = (m[(j, i)] - w0).abs();
                if d > 1e-12 {
                    changed += 1;
                    max_change = max_change.max(d);
                }
            }
        }
        for &w in m.iter() {
            match sign_of(w) {
                1 => pos1 += 1,
                -1 => neg1 += 1,
                _ => {}
            }
        }
        let above_now = m.iter().filter(|w| w.abs() > bound).count() as u64;
        out.push(serde_json::json!({
            "name": b.name,
            "shape_load": [b.sign.nrows(), b.sign.ncols()],
            "shape_end": [m.nrows(), m.ncols()],
            "positive_load": pos0, "negative_load": neg0,
            "positive_end": pos1, "negative_end": neg1,
            "flipped_pos_to_neg": to_neg, "flipped_neg_to_pos": to_pos,
            "vanished": vanished, "appeared_in_shared_region": appeared,
            "synapses_load": b.values.len(), "value_changed": changed,
            "max_abs_value_change": max_change,
            "max_abs_load": b.max_abs,
            "max_abs_end": m.iter().fold(0.0f64, |a, w| a.max(w.abs())),
            "max_abs_end_shared_region": max_abs_shared,
            "above_bound_load": b.above_bound, "above_bound_end": above_now,
        }));
    }
    serde_json::json!({"bound": bound, "matrices": out})
}

fn presence_sum(m: &Array2<u32>) -> u64 {
    m.iter().map(|&p| p as u64).sum()
}

fn mean(v: &[f64]) -> f64 {
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn state_summary(
    r: &Runner,
    spikes_h: &[u64],
    spikes_o: u64,
    measured_steps: usize,
    max_dale: Option<usize>,
) -> serde_json::Value {
    let mut fnv = Fnv::new();
    let mut matrices = Vec::new();
    let mut presence = Vec::new();
    // A sparse matrix is summarised from its stored synapses and CSR
    // presence (the digest then covers `(row, column, weight)` and differs
    // from the dense one); densifying it here would cost the dense memory.
    fn io(
        out: (
            &mut Fnv,
            &mut Vec<serde_json::Value>,
            &mut Vec<serde_json::Value>,
        ),
        name: &str,
        m: &Array2<f64>,
        sp: Option<&aarnn_rust::aarnn::sparse::SparseRows>,
        p: &aarnn_rust::aarnn::maintenance::PresenceCounts,
    ) {
        let (fnv, matrices, presence) = out;
        if let Some(sp) = sp {
            let (rows, cols) = sp.dim();
            matrices.push(matrix_summary_of(name, rows, cols, sp.iter().map(|e| e.2)));
            for (j, i, w) in sp.iter() {
                fnv.u32s([j as u32, i as u32].iter());
                fnv.f64s(std::iter::once(&w));
            }
            let csr = p.to_csr();
            fnv.u32s(csr.values.iter());
            let sum: u64 = csr.values.iter().map(|&v| v as u64).sum();
            presence.push(serde_json::json!({"name": name, "sum": sum}));
        } else {
            matrices.push(matrix_summary(name, m));
            fnv.f64s(m.iter());
            fnv.u32s(p.to_dense().iter());
            presence.push(serde_json::json!({"name": name, "sum": presence_sum(&p.to_dense())}));
        }
    }
    io(
        (&mut fnv, &mut matrices, &mut presence),
        "w_in",
        &r.w_in,
        r.sparse_in.as_ref(),
        &r.conn_presence_in,
    );
    for (l, m) in r.w_hh_fwd.iter().enumerate() {
        matrices.push(matrix_summary(&format!("w_hh_fwd[{l}]"), m));
        fnv.f64s(m.iter());
    }
    for (l, m) in r.conn_presence_fwd.iter().enumerate() {
        let m = &m.to_dense();
        fnv.u32s(m.iter());
        presence
            .push(serde_json::json!({"name": format!("w_hh_fwd[{l}]"), "sum": presence_sum(m)}));
    }
    for (l, m) in r.w_hh_bwd.iter().enumerate() {
        matrices.push(matrix_summary(&format!("w_hh_bwd[{l}]"), m));
        fnv.f64s(m.iter());
    }
    for (l, m) in r.conn_presence_bwd.iter().enumerate() {
        let m = &m.to_dense();
        fnv.u32s(m.iter());
        presence
            .push(serde_json::json!({"name": format!("w_hh_bwd[{l}]"), "sum": presence_sum(m)}));
    }
    for (l, m) in r.w_hh_rec.iter().enumerate() {
        let name = format!("w_hh_rec[{l}]");
        if let Some(sp) = r.rec_sparse(l) {
            // Sparse storage: the stored synapses (the digest then covers
            // `(row, column, weight)` and differs from the dense one).
            let (rows, cols) = sp.dim();
            matrices.push(matrix_summary_of(&name, rows, cols, sp.iter().map(|e| e.2)));
            for (j, i, w) in sp.iter() {
                fnv.u32s([j as u32, i as u32].iter());
                fnv.f64s(std::iter::once(&w));
            }
            continue;
        }
        matrices.push(matrix_summary(&name, m));
        fnv.f64s(m.iter());
    }
    for (l, m) in r.conn_presence_rec.iter().enumerate() {
        if r.rec_is_sparse(l) {
            let csr = m.to_csr();
            fnv.u32s(csr.values.iter());
            let sum: u64 = csr.values.iter().map(|&p| p as u64).sum();
            presence.push(serde_json::json!({"name": format!("w_hh_rec[{l}]"), "sum": sum}));
            continue;
        }
        let m = &m.to_dense();
        fnv.u32s(m.iter());
        presence
            .push(serde_json::json!({"name": format!("w_hh_rec[{l}]"), "sum": presence_sum(m)}));
    }
    io(
        (&mut fnv, &mut matrices, &mut presence),
        "w_out",
        &r.w_out,
        r.sparse_out.as_ref(),
        &r.conn_presence_out,
    );
    for v in &r.v_h {
        fnv.f64s(v.iter());
    }
    fnv.f64s(r.v_o.iter());

    let dt_s = r.lif.dt.max(1.0e-9) / 1000.0;
    let secs = (measured_steps.max(1) as f64) * dt_s;
    let layers: Vec<serde_json::Value> = spikes_h
        .iter()
        .enumerate()
        .map(|(l, &s)| {
            let n = r.layer_size(l).max(1) as f64;
            serde_json::json!({"layer": l, "size": r.layer_size(l), "spikes": s,
                "rate_hz": s as f64 / n / secs})
        })
        .collect();
    let h = &r.rate_homeostat;
    let homeostat: Vec<serde_json::Value> = (0..h.rate_hz.len())
        .map(|p| {
            serde_json::json!({
                "population": p,
                "mean_rate_hz": mean(&h.rate_hz[p]),
                "mean_set_point_hz": mean(h.set_point_hz.get(p).map(Vec::as_slice).unwrap_or(&[])),
                "mean_budget": mean(h.budget.get(p).map(Vec::as_slice).unwrap_or(&[])),
            })
        })
        .collect();
    let (longterm, total) = r.calculate_longterm_connections();
    serde_json::json!({
        "t": r.t,
        "total_neurons": r.total_neurons(),
        "layers": layers,
        "output_spikes": spikes_o,
        "output_rate_hz": spikes_o as f64 / (r.net.num_output_neurons.max(1) as f64) / secs,
        "matrices": matrices,
        "presence": presence,
        "longterm_connections": longterm,
        "total_connections": total,
        "homeostat": homeostat,
        "max_dale_violations_after_step": max_dale,
        "digest": format!("{:016x}", fnv.0),
    })
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let t_load = Instant::now();
    let mut r = match build(&args) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };
    let load_s = t_load.elapsed().as_secs_f64();
    // Load phases (`import/...`, `morph/reconstruct/...`), drained so the
    // step phases below start from zero. Set NM_METRICS_REPORT_INTERVAL_MS
    // high so the periodic report does not reset them mid-load.
    for (name, hits, total) in aarnn_rust::obs::Metrics::global().drain() {
        eprintln!(
            "load-phase {name:<45} hits={hits:<6} ms={:.1}",
            total.as_secs_f64() * 1000.0
        );
    }
    if let Some(path) = &args.write_snapshot {
        let json = serde_json::to_string(&r.snapshot()).expect("serialise snapshot");
        std::fs::write(path, json).expect("write snapshot");
        eprintln!("[bench] wrote {}", path.display());
        return;
    }
    let bound = r.stdp.w_max.abs().max(r.stdp.w_min.abs());
    if args.sign_check && r.any_sparse_weights() {
        eprintln!("--sign-check reads dense weight matrices; this network stores sparse ones");
        std::process::exit(2);
    }
    let sign_base = args.sign_check.then(|| sign_base(&r, bound));
    let channels = r.net.num_sensory_neurons;
    let layer_sizes: Vec<usize> = (0..r.net.num_hidden_layers)
        .map(|l| r.layer_size(l))
        .collect();
    eprintln!(
        "[bench] loaded in {load_s:.1}s: layers={layer_sizes:?} sensory={channels} \
         outputs={} layer_range={:?} rayon_threads={}",
        r.net.num_output_neurons,
        r.layer_range,
        rayon_threads(),
    );
    let sparse_layers: Vec<(usize, usize)> = (0..r.w_hh_rec.len())
        .filter_map(|l| r.rec_sparse(l).map(|m| (l, m.nnz())))
        .collect();
    eprintln!(
        "[bench] after load: {} resident_weight_bytes={} sparse_rec_layers(layer,nnz)={sparse_layers:?} \
         sparse_in_nnz={:?} sparse_out_nnz={:?}",
        proc_memory(),
        r.resident_weight_bytes(),
        r.sparse_in.as_ref().map(|m| m.nnz()),
        r.sparse_out.as_ref().map(|m| m.nnz()),
    );
    // Where the load went (the phases timed during import).
    let mut load_phases = aarnn_rust::obs::Metrics::global().drain();
    load_phases.sort_by(|a, b| b.2.cmp(&a.2));
    for (name, hits, total) in load_phases.iter().take(15) {
        eprintln!(
            "[bench] load phase {name:<45} total_ms={:>10.1} hits={hits}",
            total.as_secs_f64() * 1000.0
        );
    }
    let mut rng = SplitMix(args.seed ^ 0xC0FFEE);
    let mut step_ms = Vec::with_capacity(args.steps);
    let mut spikes_h = vec![0u64; r.net.num_hidden_layers];
    let mut spikes_o = 0u64;
    let mut max_dale: Option<usize> = None;
    let mut phases: std::collections::BTreeMap<&'static str, (u64, f64)> = Default::default();
    let total = args.warmup + args.steps;
    for step in 0..total {
        let p = (args.rate_hz * r.lif.dt / 1000.0).clamp(0.0, 1.0);
        let n_in = r.net.num_sensory_neurons;
        let s: Vec<i8> = (0..n_in)
            .map(|_| i8::from(p > 0.0 && rng.next_f64() < p))
            .collect();
        if step == args.warmup {
            // Discard the warm-up's phase timings.
            let _ = aarnn_rust::obs::Metrics::global().drain();
        }
        let t0 = Instant::now();
        if args.rate_hz > 0.0 {
            r.step(Some(&s));
        } else {
            r.step(None);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        if args.check_dale {
            let v = r.dale_violation_count();
            max_dale = Some(max_dale.unwrap_or(0).max(v));
        }
        if step < args.warmup {
            continue;
        }
        step_ms.push(ms);
        if spikes_h.len() < r.last_spk_h.len() {
            spikes_h.resize(r.last_spk_h.len(), 0);
        }
        for (l, a) in r.last_spk_h.iter().enumerate() {
            spikes_h[l] += a.iter().filter(|&&v| v != 0).count() as u64;
        }
        spikes_o += r.last_spk_o.iter().filter(|&&v| v != 0).count() as u64;
        for (name, hits, total) in aarnn_rust::obs::Metrics::global().drain() {
            let e = phases.entry(name).or_insert((0, 0.0));
            e.0 += hits;
            e.1 += total.as_secs_f64() * 1000.0;
        }
        if args.report_every > 0 && (step + 1 - args.warmup) % args.report_every == 0 {
            eprintln!(
                "[bench] step {} mean {:.1} ms",
                step + 1 - args.warmup,
                mean(&step_ms)
            );
        }
    }
    eprintln!("[bench] after run: {}", proc_memory());
    let measured = step_ms.len();
    let mut sorted = step_ms.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mean_ms = mean(&step_ms);
    println!(
        "steps={measured} mean_ms={mean_ms:.2} p50_ms={:.2} p95_ms={:.2} max_ms={:.2} \
         steps_per_s={:.2}",
        percentile(&sorted, 0.5),
        percentile(&sorted, 0.95),
        sorted.last().copied().unwrap_or(0.0),
        1000.0 / mean_ms.max(1e-9),
    );
    let mut rows: Vec<_> = phases.iter().collect();
    rows.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
    for (name, (hits, total)) in rows {
        if *total <= 0.0 {
            println!("count {name:<45} hits={hits}");
            continue;
        }
        println!(
            "phase {name:<45} per_step_ms={:>9.3} hits={hits}",
            total / measured.max(1) as f64
        );
    }
    let sign_report = sign_base.as_ref().map(|b| sign_compare(&r, b, bound));
    if let Some(rep) = &sign_report {
        println!("sign_check={}", serde_json::to_string(rep).unwrap());
    }
    if let Some(path) = &args.state_out {
        let mut summary = state_summary(&r, &spikes_h, spikes_o, measured, max_dale);
        if let Some(rep) = sign_report {
            summary["sign_check"] = rep;
        }
        summary["timing"] = serde_json::json!({
            "steps": measured,
            "mean_ms": mean_ms,
            "p50_ms": percentile(&sorted, 0.5),
            "p95_ms": percentile(&sorted, 0.95),
            "max_ms": sorted.last().copied().unwrap_or(0.0),
            "phases_per_step_ms": phases
                .iter()
                .map(|(k, (_, t))| (k.to_string(), serde_json::json!(t / measured.max(1) as f64)))
                .collect::<serde_json::Map<_, _>>(),
        });
        std::fs::write(path, serde_json::to_string_pretty(&summary).unwrap())
            .expect("write state summary");
        println!("digest={}", summary["digest"].as_str().unwrap_or(""));
    }
}

/// `VmRSS` and `VmHWM` (peak) of this process, from `/proc/self/status`.
fn proc_memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .filter(|l| l.starts_with("VmRSS") || l.starts_with("VmHWM"))
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(feature = "parallel")]
fn rayon_threads() -> usize {
    rayon::current_num_threads()
}

#[cfg(not(feature = "parallel"))]
fn rayon_threads() -> usize {
    1
}
