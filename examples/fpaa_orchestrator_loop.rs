// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Closed-loop probe: an AARNN runner with the FPAA orchestrator beside it.
//!
//! Builds a network, drives its sensory channels with deterministic
//! Bernoulli spike trains, and runs it with one orchestrator "arm":
//!
//! - `off`: no orchestrator (the control),
//! - `software[:SEED]`: rhythm kernels computed by the runner only,
//! - `sim[:SEED]`: a simulated board with the Pi.Ka's measured error model,
//! - `pika[:HOST:PORT]`: the real Pi.Ka through `pika serve`,
//! - `pool[:ARGS]`: every FPAA this node can reach through `fpaa-gateway`s,
//!   local or remote, exactly as a node with `AARNN_FPAA_ORCHESTRATOR=pool:ARGS`
//!   gets it (`hub=URL`, `gateways=URL,...`; tokens from
//!   `AARNN_FPAA_TOKEN_FILE` and `AMES_HUB_TOKEN_FILE`),
//! - `replay:PATH`: a replay log from an earlier `--log` run (no orchestrator),
//! - `fixed:LAYERS:AMP:HZ`: a constant rhythm on comma-separated layers (no
//!   orchestrator), to separate the drive's effect from the orchestrator's.
//!
//! It applies the orchestrator's commands at tick boundaries exactly as
//! `Runner::attach_layer_field_source` does, and reports per layer: rate,
//! dominant rhythm, spectral concentration (the same metric the
//! orchestrator optimises), the kernel in use, the evolution record, the
//! step-time overhead and the orchestrator's own counters.
//!
//! Usage:
//!   cargo run --release --features fpaa-orchestrator --example fpaa_orchestrator_loop -- \
//!     --arm sim --model aarnn --layers 3 --seconds 120 --seed 1 --json out.json

#[cfg(feature = "fpaa-orchestrator")]
fn main() -> Result<(), String> {
    probe::main()
}

#[cfg(not(feature = "fpaa-orchestrator"))]
fn main() {
    eprintln!("fpaa_orchestrator_loop needs --features fpaa-orchestrator");
}

#[cfg(feature = "fpaa-orchestrator")]
mod probe {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::time::Instant;

    use aarnn_fpaa_orchestrator as orch;
    use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
    use aarnn_rust::field_events::LayerRhythm;
    use aarnn_rust::fpaa_link::{
        OrchestratorFieldSource, ReplayFieldSource, amplitude_max, runtime_config, source_from_spec,
    };
    use aarnn_rust::runner::{LayerFieldSource, Runner};
    use aarnn_rust::sim::{Learning, NeuronModel};

    struct Args {
        arm: String,
        model: String,
        layers: usize,
        per_layer: usize,
        sensory: usize,
        growth: bool,
        seconds: f64,
        input_hz: f64,
        seed: u64,
        log: Option<PathBuf>,
        json: Option<PathBuf>,
    }

    fn parse_args() -> Result<Args, String> {
        let mut a = Args {
            arm: "sim".into(),
            model: "aarnn".into(),
            layers: 3,
            per_layer: 40,
            sensory: 16,
            growth: false,
            seconds: 60.0,
            input_hz: 20.0,
            seed: 1,
            log: None,
            json: None,
        };
        let mut it = std::env::args().skip(1);
        while let Some(flag) = it.next() {
            let mut value = || it.next().ok_or(format!("{flag} needs a value"));
            let num = |v: String| v.parse::<f64>().map_err(|e| format!("{e}"));
            match flag.as_str() {
                "--arm" => a.arm = value()?,
                "--model" => a.model = value()?,
                "--layers" => a.layers = num(value()?)? as usize,
                "--per-layer" => a.per_layer = num(value()?)? as usize,
                "--sensory" => a.sensory = num(value()?)? as usize,
                "--growth" => a.growth = matches!(value()?.as_str(), "on" | "1" | "true"),
                "--seconds" => a.seconds = num(value()?)?,
                "--input-hz" => a.input_hz = num(value()?)?,
                "--seed" => a.seed = num(value()?)? as u64,
                "--log" => a.log = Some(PathBuf::from(value()?)),
                "--json" => a.json = Some(PathBuf::from(value()?)),
                "-h" | "--help" => {
                    println!("see the module documentation at the top of this file");
                    std::process::exit(0);
                }
                other => return Err(format!("unknown flag {other}")),
            }
        }
        Ok(a)
    }

    /// SplitMix64: deterministic input trains independent of the runner.
    struct Input(u64);
    impl Input {
        fn next_f64(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    fn source_for(
        arm: &str,
        runner: &Runner,
        log: Option<&PathBuf>,
    ) -> Result<Option<OrchestratorFieldSource>, String> {
        let (kind, arg) = arm.split_once(':').unwrap_or((arm, ""));
        if kind == "pool" {
            // The node's own path: hub discovery, gateway leases, demand
            // reports and circuit records, all as in production.
            let (source, note) = source_from_spec(runner, arm, log.map(|p| p.as_path()))?;
            eprintln!("{note}");
            return Ok(Some(source));
        }
        let mut cfg = orch::OrchestratorConfig::default();
        cfg.amplitude_max = amplitude_max(runner);
        let board: Box<dyn orch::FpaaBoard> = match kind {
            "off" => return Ok(None),
            "software" | "sim" => {
                if let Ok(seed) = arg.parse::<u64>() {
                    cfg.seed = seed;
                }
                if kind == "software" {
                    cfg.fpaa_slots.clear();
                }
                Box::new(orch::SimulatedBoard::new(orch::SimulatedBoardConfig {
                    seed: cfg.seed,
                    ..Default::default()
                }))
            }
            "pika" => Box::new(orch::PikaServeBoard::new(
                if arg.is_empty() {
                    "127.0.0.1:7979"
                } else {
                    arg
                },
                std::time::Duration::from_secs(15),
                std::env::var("AARNN_FPAA_ALLOW_BAND")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
            )),
            other => return Err(format!("unknown arm {other}")),
        };
        let mut runtime = runtime_config(runner);
        // Hardware circuits are always recorded; simulated ones only when a
        // directory is named (AARNN_FPAA_CIRCUIT_DIR).
        runtime.circuit_dir = if kind == "pika" {
            orch::circuit::default_dir()
        } else {
            std::env::var_os("AARNN_FPAA_CIRCUIT_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        runtime.spice_simulator = orch::circuit::default_simulator();
        if kind == "pika" {
            runtime.frame_queue = runtime.frame_queue.max(65_536);
        }
        if let Some(dir) = &runtime.circuit_dir {
            eprintln!("circuit provenance records: {}", dir.display());
        }
        let handle =
            orch::OrchestratorHandle::spawn(cfg, board, runtime).map_err(|e| e.to_string())?;
        OrchestratorFieldSource::new(handle, log.map(|p| p.as_path()))
            .map(Some)
            .map_err(|e| e.to_string())
    }

    pub fn main() -> Result<(), String> {
        let a = parse_args()?;
        let (model, learning) = match a.model.as_str() {
            "aarnn" => (NeuronModel::Aarnn, Learning::Aarnn),
            "lif" => (NeuronModel::Lif, Learning::Stdp),
            other => return Err(format!("unknown model {other}")),
        };
        let mut net = NetworkConfig::default();
        net.num_hidden_layers = a.layers.max(1);
        net.num_hidden_per_layer_initial = a.per_layer.max(1);
        net.num_sensory_neurons = a.sensory.max(1);
        net.growth_enabled = a.growth;
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            model,
            learning,
        );
        runner.rng.seed(a.seed);
        let dt_ms = runner.lif.dt;
        let steps = (a.seconds * 1000.0 / dt_ms).round() as u64;
        let mut replay: Option<ReplayFieldSource> = None;
        let mut source = None;
        if let Some(path) = a.arm.strip_prefix("replay:") {
            replay = Some(
                ReplayFieldSource::from_log(std::path::Path::new(path))
                    .map_err(|e| e.to_string())?,
            );
        } else if let Some(spec) = a.arm.strip_prefix("fixed:") {
            let parts: Vec<&str> = spec.split(':').collect();
            if parts.len() != 3 {
                return Err("fixed:LAYERS:AMP:HZ".into());
            }
            let amp: f64 = parts[1].parse().map_err(|e| format!("{e}"))?;
            let hz: f64 = parts[2].parse().map_err(|e| format!("{e}"))?;
            for layer in parts[0].split(',') {
                let l: usize = layer.parse().map_err(|e| format!("{e}"))?;
                if runner.layer_rhythms.len() <= l {
                    runner.layer_rhythms.resize(l + 1, LayerRhythm::default());
                }
                runner.layer_rhythms[l] = LayerRhythm {
                    amplitude: amp,
                    freq_hz: hz,
                    phase_rad: 0.0,
                };
            }
        } else {
            source = source_for(&a.arm, &runner, a.log.as_ref())?;
        }
        let tcfg = orch::telemetry::TelemetryConfig::default();
        let mut telemetry: Vec<orch::telemetry::LayerTelemetry> = Vec::new();
        let mut input = Input(a.seed ^ 0xA11CE);
        let p_spike = (a.input_hz * dt_ms / 1000.0).clamp(0.0, 1.0);
        let mut decisions: Vec<orch::Decision> = Vec::new();
        let mut step_ns_total: u128 = 0;
        let mut applied_events = 0u64;
        let started = Instant::now();

        for _ in 0..steps {
            let tick = runner.t as u64;
            let t_ms = runner.t_ms;
            let due = match (source.as_mut(), replay.as_mut()) {
                (Some(source), _) => source.due_events(tick, t_ms),
                (None, Some(replay)) => replay.due_events(tick, t_ms),
                _ => Vec::new(),
            };
            for event in due {
                if runner.apply_field_event(&event).is_ok() {
                    applied_events += 1;
                }
            }
            let n_s = runner.net.num_sensory_neurons;
            let spikes_in: Vec<i8> = (0..n_s)
                .map(|_| i8::from(input.next_f64() < p_spike))
                .collect();
            let t0 = Instant::now();
            let out = runner.step(Some(&spikes_in));
            step_ns_total += t0.elapsed().as_nanos();
            let layer_spikes: Vec<u32> = out
                .spk_h
                .iter()
                .map(|l| l.iter().filter(|&&s| s != 0).count() as u32)
                .collect();
            let cells: Vec<u32> = (0..layer_spikes.len())
                .map(|l| runner.layer_size(l) as u32)
                .collect();
            if let Some(source) = source.as_mut() {
                source.observe(tick, t_ms, dt_ms, &layer_spikes, &cells);
                if tick % 1000 == 0 {
                    decisions.extend(source.drain_decisions());
                }
            }
            while telemetry.len() < layer_spikes.len() {
                telemetry.push(orch::telemetry::LayerTelemetry::new(telemetry.len() as u32));
            }
            for (l, (&s, &c)) in layer_spikes.iter().zip(&cells).enumerate() {
                let frame = orch::telemetry::LayerFrame {
                    layer: l as u32,
                    cells: c,
                    spikes: s,
                };
                telemetry[l].push(t_ms, dt_ms, &frame, None, tcfg.window_ms);
            }
        }
        let wall_s = started.elapsed().as_secs_f64();
        let stats = source.as_ref().map(|s| s.stats());
        if let Some(source) = source.as_ref() {
            decisions.extend(source.drain_decisions());
        }

        // Evolution record per layer: fitness of the first and last third
        // of judged windows, accepted/rejected mutants, kernel in use.
        let mut per_layer: BTreeMap<u32, (Vec<f64>, u32, u32, String)> = BTreeMap::new();
        let mut events: BTreeMap<String, u32> = BTreeMap::new();
        for d in &decisions {
            *events.entry(format!("{:?}", d.event)).or_default() += 1;
            let entry = per_layer
                .entry(d.layer)
                .or_insert_with(|| (Vec::new(), 0, 0, String::new()));
            if let Some(f) = &d.fitness {
                entry.0.push(f.reward());
            }
            match d.event {
                orch::DecisionEvent::Accept => entry.1 += 1,
                orch::DecisionEvent::Reject => entry.2 += 1,
                _ => {}
            }
            if let Some(k) = &d.kernel {
                entry.3 = format!("{k:?}");
            }
        }

        println!(
            "arm={} model={} layers={} seconds={} seed={} wall={:.1}s mean_step={:.1}us applied_events={}",
            a.arm,
            a.model,
            a.layers,
            a.seconds,
            a.seed,
            wall_s,
            step_ns_total as f64 / steps.max(1) as f64 / 1000.0,
            applied_events
        );
        let mut layers_json = Vec::new();
        for t in &telemetry {
            let st = t.stats(&tcfg);
            let rhythm = runner
                .layer_rhythms
                .get(t.layer() as usize)
                .copied()
                .unwrap_or_default();
            let driven_conc = if rhythm.is_active() {
                t.concentration_at(rhythm.freq_hz)
            } else {
                f64::NAN
            };
            let (fit, acc, rej, kernel) = per_layer.get(&t.layer()).cloned().unwrap_or_default();
            let third = (fit.len() / 3).max(1);
            let mean = |v: &[f64]| {
                if v.is_empty() {
                    f64::NAN
                } else {
                    v.iter().sum::<f64>() / v.len() as f64
                }
            };
            let early = mean(&fit[..third.min(fit.len())]);
            let late = mean(&fit[fit.len().saturating_sub(third)..]);
            if let Some(st) = &st {
                println!(
                    "  L{}: cells={} rate={:.2}Hz dominant={:.2}Hz conc={:.3} health={:?} | drive {:.4}@{:.2}Hz conc_at_drive={:.3} | kernel={} accepted={} rejected={} fitness early={:.3} late={:.3} (n={})",
                    st.layer,
                    st.cells,
                    st.rate_hz,
                    st.dominant_hz,
                    st.concentration,
                    st.health,
                    rhythm.amplitude,
                    rhythm.freq_hz,
                    driven_conc,
                    if kernel.is_empty() { "-" } else { &kernel },
                    acc,
                    rej,
                    early,
                    late,
                    fit.len()
                );
            }
            layers_json.push(serde_json::json!({
                "layer": t.layer(),
                "stats": st,
                "rhythm": {"amplitude": rhythm.amplitude, "freq_hz": rhythm.freq_hz, "phase_rad": rhythm.phase_rad},
                "concentration_at_drive": if driven_conc.is_finite() { serde_json::json!(driven_conc) } else { serde_json::Value::Null },
                "kernel": kernel, "accepted": acc, "rejected": rej,
                "fitness_early": if early.is_finite() { serde_json::json!(early) } else { serde_json::Value::Null },
                "fitness_late": if late.is_finite() { serde_json::json!(late) } else { serde_json::Value::Null },
                "fitness_windows": fit.len(),
            }));
        }
        if let Some(stats) = &stats {
            println!("  orchestrator: {stats:?}");
            println!("  decisions: {events:?}");
        }
        if let Some(path) = &a.json {
            let doc = serde_json::json!({
                "arm": a.arm, "model": a.model, "layers": a.layers, "per_layer": a.per_layer,
                "growth": a.growth, "seconds": a.seconds, "seed": a.seed, "input_hz": a.input_hz,
                "wall_s": wall_s, "mean_step_us": step_ns_total as f64 / steps.max(1) as f64 / 1000.0,
                "applied_events": applied_events, "decision_events": events,
                "orchestrator": stats.map(|s| format!("{s:?}")), "per_layer": layers_json,
            });
            std::fs::write(
                path,
                serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?,
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
