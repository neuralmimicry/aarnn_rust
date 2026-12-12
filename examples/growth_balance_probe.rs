// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Offline probe for where neurogenesis puts new cells.
//!
//! Restores a persisted network snapshot (for example a copy of the shared
//! brain's `latest.snapshot.json`), drives every sensory channel with
//! deterministic Bernoulli spike trains, runs the network with growth on
//! and reports, at each interval:
//!
//! - the size of every hidden layer,
//! - the cells grown since the restore, per layer and region,
//! - which layer the pending early cells come from and go to, and
//! - the newborns' soma x range (x < 0 is the left hemisphere).
//!
//! With `--relayout` the restored legacy topology is first moved to the
//! dorsoventral laminar layout (`Runner::relayout_laminae`, the same step
//! `aarnn_relayout_laminae_on_import` runs on import) and the before/after
//! region counts are printed.
//!
//! Usage:
//!   cargo run --release --features growth3d,morpho --example growth_balance_probe -- \
//!     --snapshot latest.snapshot.json --steps 60000 --rate-hz 20 --json out.json

#[cfg(feature = "growth3d")]
fn main() -> Result<(), String> {
    probe::main()
}

#[cfg(not(feature = "growth3d"))]
fn main() {
    eprintln!("growth_balance_probe needs --features growth3d,morpho");
}

#[cfg(feature = "growth3d")]
mod probe {
    use std::collections::BTreeMap;
    use std::fs::File;
    use std::io::BufReader;
    use std::path::PathBuf;

    use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
    use aarnn_rust::runner::Runner;
    use aarnn_rust::sim::{Learning, NeuronModel};

    struct Args {
        snapshot: PathBuf,
        steps: usize,
        report_every: usize,
        rate_hz: f64,
        seed: u64,
        json: Option<PathBuf>,
        relayout: bool,
        /// `key=json` overrides applied to the imported `NetworkConfig`
        /// (for example `aarnn_nmda_gate_model="legacy_input_sigmoid"`).
        overrides: Vec<(String, serde_json::Value)>,
    }

    fn parse_args() -> Result<Args, String> {
        let mut args = Args {
            snapshot: PathBuf::new(),
            steps: 60_000,
            report_every: 10_000,
            rate_hz: 20.0,
            seed: 0x5eed,
            json: None,
            relayout: false,
            overrides: Vec::new(),
        };
        let mut have_snapshot = false;
        let mut it = std::env::args().skip(1);
        while let Some(flag) = it.next() {
            let mut value = || it.next().ok_or(format!("{flag} needs a value"));
            match flag.as_str() {
                "--snapshot" => {
                    args.snapshot = PathBuf::from(value()?);
                    have_snapshot = true;
                }
                "--steps" => args.steps = value()?.parse().map_err(|e| format!("{e}"))?,
                "--report-every" => {
                    args.report_every = value()?.parse().map_err(|e| format!("{e}"))?
                }
                "--rate-hz" => args.rate_hz = value()?.parse().map_err(|e| format!("{e}"))?,
                "--seed" => args.seed = value()?.parse().map_err(|e| format!("{e}"))?,
                "--json" => args.json = Some(PathBuf::from(value()?)),
                "--relayout" => args.relayout = true,
                // Keep a legacy-tuned network's stored NMDA ratios instead
                // of converting them for the Mg2+ block.
                "--no-nmda-migration" => {
                    aarnn_rust::aarnn::nmda_retune::set_legacy_nmda_migration_enabled(false)
                }
                "--set" => {
                    let kv = value()?;
                    let (k, v) = kv.split_once('=').ok_or("--set expects key=json")?;
                    let v: serde_json::Value = serde_json::from_str(v)
                        .unwrap_or_else(|_| serde_json::Value::String(v.to_string()));
                    args.overrides.push((k.to_string(), v));
                }
                other => return Err(format!("unknown flag {other}")),
            }
        }
        if !have_snapshot {
            return Err("--snapshot is required".into());
        }
        args.report_every = args.report_every.max(1);
        Ok(args)
    }

    /// SplitMix64: a small deterministic generator for the input spike trains.
    struct SplitMix(u64);

    impl SplitMix {
        fn next_f64(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Cells grown since the restore, per (layer, region), and their x range.
    fn newborns(r: &Runner, initial: &[usize]) -> (BTreeMap<String, usize>, (f32, f32)) {
        let mut counts = BTreeMap::new();
        let mut x_range = (f32::INFINITY, f32::NEG_INFINITY);
        for (layer, nodes) in r.topo.layers.iter().enumerate() {
            let first_new = initial.get(layer).copied().unwrap_or(0);
            for node in nodes.iter().skip(first_new) {
                let region = node
                    .region_name
                    .as_deref()
                    .unwrap_or("<none>")
                    .to_ascii_lowercase();
                let side = if node.x < 0.0 { "left" } else { "right" };
                *counts.entry(format!("L{layer} {region}")).or_default() += 1;
                *counts.entry(format!("L{layer} side {side}")).or_default() += 1;
                x_range = (x_range.0.min(node.x), x_range.1.max(node.x));
            }
        }
        (counts, x_range)
    }

    fn early_cell_flows(r: &Runner) -> BTreeMap<String, usize> {
        let mut flows = BTreeMap::new();
        for cell in &r.topo.early_cells {
            *flows
                .entry(format!("L{}->L{}", cell.source_layer, cell.target_layer))
                .or_default() += 1;
        }
        flows
    }

    pub fn main() -> Result<(), String> {
        let args = parse_args()?;
        let t_load = std::time::Instant::now();
        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        let mut reader = BufReader::with_capacity(
            1 << 22,
            File::open(&args.snapshot).map_err(|e| format!("open snapshot: {e}"))?,
        );
        r.import_network_reader(&mut reader)
            .map_err(|e| format!("import failed: {e}"))?;
        drop(reader);
        if !args.overrides.is_empty() {
            let mut v = serde_json::to_value(&r.net).map_err(|e| e.to_string())?;
            let obj = v.as_object_mut().ok_or("net is not an object")?;
            for (k, val) in &args.overrides {
                if !obj.contains_key(k) {
                    return Err(format!("unknown net field {k}"));
                }
                obj.insert(k.clone(), val.clone());
            }
            r.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
        }
        let relayout = if args.relayout {
            let report = r
                .relayout_laminae()
                .ok_or("relayout not applicable to this snapshot")?;
            eprintln!("{}", report.summary());
            Some(report)
        } else {
            None
        };
        let initial: Vec<usize> = (0..r.net.num_hidden_layers)
            .map(|l| r.layer_size(l))
            .collect();
        eprintln!(
            "restored in {:.1}s: layers {initial:?}, io layers {:?}, growth {}",
            t_load.elapsed().as_secs_f64(),
            r.get_io_layers(),
            r.net.growth_enabled
        );

        let channels = r.net.num_sensory_neurons;
        let dt_ms = r.lif.dt;
        let p_spike = (args.rate_hz * dt_ms / 1000.0).clamp(0.0, 1.0);
        let mut rng = SplitMix(args.seed);
        let mut reports = Vec::new();
        let mut win_h: Vec<u64> = Vec::new();
        let mut win_o = 0u64;
        let mut win_steps = 0u64;
        let mut nonfinite_steps = 0u64;
        let t_run = std::time::Instant::now();
        for step in 1..=args.steps {
            let s: Vec<i8> = (0..channels)
                .map(|_| i8::from(rng.next_f64() < p_spike))
                .collect();
            r.step(Some(&s));
            if win_h.len() < r.last_spk_h.len() {
                win_h.resize(r.last_spk_h.len(), 0);
            }
            for (l, spk) in r.last_spk_h.iter().enumerate() {
                win_h[l] += spk.iter().filter(|&&v| v != 0).count() as u64;
            }
            win_o += r.last_spk_o.iter().filter(|&&v| v != 0).count() as u64;
            win_steps += 1;
            if r.v_h
                .iter()
                .flatten()
                .chain(r.v_o.iter())
                .any(|v| !v.is_finite())
            {
                nonfinite_steps += 1;
            }
            if step % args.report_every == 0 || step == args.steps {
                let win_s = (win_steps as f64 * dt_ms / 1000.0).max(1.0e-9);
                let hidden_hz: Vec<f64> = win_h
                    .iter()
                    .enumerate()
                    .map(|(l, c)| *c as f64 / (r.layer_size(l).max(1) as f64 * win_s))
                    .collect();
                let output_hz = win_o as f64 / (r.net.num_output_neurons.max(1) as f64 * win_s);
                win_h.iter_mut().for_each(|c| *c = 0);
                win_o = 0;
                win_steps = 0;
                let sizes: Vec<usize> = (0..r.net.num_hidden_layers)
                    .map(|l| r.layer_size(l))
                    .collect();
                let (born, x_range) = newborns(&r, &initial);
                let flows = early_cell_flows(&r);
                let sim_s = step as f64 * dt_ms / 1000.0;
                eprintln!(
                    "t+{sim_s:.1}s ({:.0}s wall): layers {sizes:?} newborns {born:?} x [{:.2}, {:.2}] early {flows:?}",
                    t_run.elapsed().as_secs_f64(),
                    x_range.0,
                    x_range.1
                );
                reports.push(serde_json::json!({
                    "sim_s": sim_s,
                    "layers": sizes,
                    "newborns": born,
                    "newborn_x_range": [x_range.0, x_range.1],
                    "early_cells": flows,
                    "hidden_rate_hz": hidden_hz,
                    "output_rate_hz_mean": output_hz,
                    "nonfinite_steps": nonfinite_steps,
                }));
            }
        }
        if let Some(path) = &args.json {
            let out = serde_json::json!({
                "snapshot": args.snapshot,
                "initial_layers": initial,
                "rate_hz": args.rate_hz,
                "relayout": relayout.as_ref().map(|report| serde_json::json!({
                    "regions_before": report.regions_before,
                    "regions_after": report.regions_after,
                    "sides_before": report.sides_before,
                    "sides_after": report.sides_after,
                    "forward_synapse_length": report.forward_synapse_length,
                    "sensory_synapse_length": report.sensory_synapse_length,
                    "early_cells_dropped": report.early_cells_dropped,
                })),
                "steps": args.steps,
                "overrides": args.overrides.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>(),
                "reports": reports,
            });
            std::fs::write(
                path,
                serde_json::to_vec_pretty(&out).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        }
        Ok(())
    }
}
