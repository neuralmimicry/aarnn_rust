// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Offline probe: does a restored snapshot's output stage fire when the
//! network is split into hidden-layer shards the way the orchestrator places
//! it?
//!
//! Loads a persisted snapshot (for example a copy of the shared brain's
//! `latest.snapshot.json`) either as one runner (`--split 0`) or as a
//! two-shard [`LayerShardGroup`] whose second shard starts at execution layer
//! `--split` (the distributed placement keeps the readout layer and the
//! output stage together). The sensory channels are driven with Bernoulli
//! spike trains, cycling through input patterns in fixed segments, and every
//! segment reports output and hidden-layer rates plus the output owner's
//! homeostatic budgets and `w_out` row sums.
//!
//! Usage:
//!   cargo run --release --no-default-features --features parallel,growth3d,morpho \
//!     --example shard_output_probe -- --snapshot latest.snapshot.json --split 1 \
//!     --depth 1 --segments 20 --segment-ms 1000

use std::path::PathBuf;

use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::layer_shard::{BoundaryExchange, LayerShardGroup, execution_layer_count};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};

struct Args {
    snapshot: PathBuf,
    split: usize,
    depth: Option<usize>,
    segments: usize,
    segment_ms: usize,
    rate_hz: f64,
    patterns: Vec<String>,
    seed: u64,
}

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        snapshot: PathBuf::new(),
        split: 0,
        depth: None,
        segments: 10,
        segment_ms: 1000,
        rate_hz: 20.0,
        patterns: ["uniform", "silence", "low_half", "high_half"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        seed: 0x5eed,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} requires a value"));
        let parse = |v: String| v.parse::<f64>().map_err(|e| e.to_string());
        match arg.as_str() {
            "--snapshot" => args.snapshot = PathBuf::from(value("--snapshot")?),
            "--split" => args.split = parse(value("--split")?)? as usize,
            "--depth" => args.depth = Some(parse(value("--depth")?)? as usize),
            "--segments" => args.segments = parse(value("--segments")?)? as usize,
            "--segment-ms" => args.segment_ms = parse(value("--segment-ms")?)? as usize,
            "--rate-hz" => args.rate_hz = parse(value("--rate-hz")?)?,
            "--seed" => args.seed = parse(value("--seed")?)? as u64,
            "--patterns" => {
                args.patterns = value("--patterns")?
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .collect()
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if args.snapshot.as_os_str().is_empty() {
        return Err("--snapshot is required".into());
    }
    Ok(args)
}

/// SplitMix64 for the input spike trains.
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

fn pattern_rates(name: &str, channels: usize, rate_hz: f64) -> Result<Vec<f64>, String> {
    let half = channels / 2;
    Ok(match name {
        "silence" => vec![0.0; channels],
        "uniform" => vec![rate_hz; channels],
        "low_half" => (0..channels)
            .map(|i| if i < half { 2.0 * rate_hz } else { 0.0 })
            .collect(),
        "high_half" => (0..channels)
            .map(|i| if i >= half { 2.0 * rate_hz } else { 0.0 })
            .collect(),
        other => return Err(format!("unknown pattern {other}")),
    })
}

fn load(raw: &str, depth: Option<usize>) -> Result<Runner, String> {
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner
        .import_network_json(raw)
        .map_err(|e| format!("import failed: {e}"))?;
    if let Some(depth) = depth {
        runner.net.aarnn_layer_depth = depth;
    }
    Ok(runner)
}

fn stats(v: &[f64]) -> String {
    if v.is_empty() {
        return "-".into();
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    format!("{:.3}/{:.3}/{:.3}", s[0], s[s.len() / 2], s[s.len() - 1])
}

/// Output-owner summary: homeostat budgets of the readout layer and the
/// output population, and `w_out` row sums.
fn owner_summary(r: &Runner) -> String {
    let (_, out_l) = r.get_io_layers();
    let out_pop = r.last_spk_h.len();
    let h = &r.rate_homeostat;
    let budget = |pop: usize| h.budget.get(pop).map(|b| stats(b)).unwrap_or("-".into());
    let rate = |pop: usize| h.rate_hz.get(pop).map(|b| stats(b)).unwrap_or("-".into());
    let rows: Vec<f64> = r
        .w_out
        .rows()
        .into_iter()
        .map(|row| row.iter().map(|w| w.abs()).sum())
        .collect();
    format!(
        "readout L{out_l} budget {} rate {} | output budget {} rate {} | w_out rows {}",
        budget(out_l),
        rate(out_l),
        budget(out_pop),
        rate(out_pop),
        stats(&rows)
    )
}

enum Brain {
    Single(Box<Runner>),
    Split(Box<LayerShardGroup>),
}

impl Brain {
    fn step(&mut self, sensory: &[i8]) {
        match self {
            Brain::Single(r) => {
                r.step(Some(sensory));
            }
            Brain::Split(g) => {
                g.step(Some(sensory));
            }
        }
    }
    /// The runner whose output stage the API would report.
    fn output_runner(&self) -> &Runner {
        match self {
            Brain::Single(r) => r,
            Brain::Split(g) => g.output_runner(),
        }
    }
    /// Hidden-layer sizes as each runner (shard) sees them. Shards of one
    /// network must agree; a layer that grew on its owner only is dropped
    /// at the other shard's boundary admission.
    fn layer_sizes(&self) -> Vec<Vec<usize>> {
        let sizes = |r: &Runner| {
            (0..r.net.num_hidden_layers)
                .map(|l| r.layer_size(l))
                .collect::<Vec<_>>()
        };
        match self {
            Brain::Single(r) => vec![sizes(r)],
            Brain::Split(g) => g.shards().iter().map(sizes).collect(),
        }
    }
    /// Hidden-layer spikes, each taken from the layer's owner.
    fn hidden_spikes(&self) -> Vec<usize> {
        match self {
            Brain::Single(r) => r
                .last_spk_h
                .iter()
                .map(|l| l.iter().filter(|&&s| s != 0).count())
                .collect(),
            Brain::Split(g) => {
                let n = g.shards()[0].last_spk_h.len();
                (0..n)
                    .map(|l| {
                        g.shards()[g.layer_owner(l)].last_spk_h[l]
                            .iter()
                            .filter(|&&s| s != 0)
                            .count()
                    })
                    .collect()
            }
        }
    }
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    let raw = std::fs::read_to_string(&args.snapshot).expect("read snapshot");
    let t0 = std::time::Instant::now();
    let first = load(&raw, args.depth).expect("load");
    let layers = execution_layer_count(&first);
    println!(
        "loaded in {:.1}s: t_ms {} hidden {:?} sensory {} output {} depth {} layers {}",
        t0.elapsed().as_secs_f64(),
        first.t_ms,
        (0..first.net.num_hidden_layers)
            .map(|l| first.layer_size(l))
            .collect::<Vec<_>>(),
        first.net.num_sensory_neurons,
        first.net.num_output_neurons,
        first.net.aarnn_layer_depth,
        layers
    );
    println!("restored: {}", owner_summary(&first));
    let mut brain = if args.split == 0 {
        Brain::Single(Box::new(first))
    } else {
        let second = load(&raw, args.depth).expect("load second shard");
        let group = LayerShardGroup::new(
            vec![first, second],
            vec![0..args.split, args.split..layers],
            BoundaryExchange::Staged,
        )
        .expect("shard group");
        println!(
            "split: shard ranges {:?}; output owner owns_output_stage={}",
            group.ranges(),
            group.output_runner().owns_output_stage()
        );
        Brain::Split(Box::new(group))
    };
    drop(raw);

    let channels = brain.output_runner().net.num_sensory_neurons;
    let mut rng = SplitMix(args.seed);
    let mut total_out = 0usize;
    let mut total_ms = 0usize;
    for seg in 0..args.segments {
        let name = &args.patterns[seg % args.patterns.len()];
        let rates = pattern_rates(name, channels, args.rate_hz).expect("pattern");
        let n_out = brain.output_runner().net.num_output_neurons;
        let mut out_spikes = vec![0usize; n_out];
        let mut hidden: Vec<usize> = Vec::new();
        let t_seg = std::time::Instant::now();
        for _ in 0..args.segment_ms {
            let s: Vec<i8> = rates
                .iter()
                .map(|hz| i8::from(rng.next_f64() < hz / 1000.0))
                .collect();
            brain.step(&s);
            let r = brain.output_runner();
            for (k, v) in r.last_spk_o.iter().enumerate() {
                if *v != 0 && k < out_spikes.len() {
                    out_spikes[k] += 1;
                }
            }
            let h = brain.hidden_spikes();
            if hidden.len() < h.len() {
                hidden.resize(h.len(), 0);
            }
            for (a, b) in hidden.iter_mut().zip(h) {
                *a += b;
            }
        }
        let r = brain.output_runner();
        let secs = args.segment_ms as f64 / 1000.0;
        let n = out_spikes.iter().sum::<usize>();
        total_out += n;
        total_ms += args.segment_ms;
        let hidden_hz: Vec<String> = hidden
            .iter()
            .enumerate()
            .map(|(l, c)| {
                let size = r.layer_size(l).max(1);
                format!("{:.2}", *c as f64 / size as f64 / secs)
            })
            .collect();
        println!(
            "seg {seg:>3} t_ms {:>9} {:<9} out {:>4} spikes ({:.3} Hz/cell, {}/{} active) hidden Hz [{}] wall {:.1}s",
            r.t_ms,
            name,
            n,
            n as f64 / n_out.max(1) as f64 / secs,
            out_spikes.iter().filter(|&&c| c > 0).count(),
            n_out,
            hidden_hz.join(", "),
            t_seg.elapsed().as_secs_f64()
        );
        println!(
            "        {} | layer sizes per shard {:?}",
            owner_summary(r),
            brain.layer_sizes()
        );
    }
    let n_out = brain.output_runner().net.num_output_neurons.max(1);
    println!(
        "total output {} spikes in {} ms: {:.3} Hz/cell",
        total_out,
        total_ms,
        total_out as f64 / n_out as f64 / (total_ms as f64 / 1000.0)
    );
}
