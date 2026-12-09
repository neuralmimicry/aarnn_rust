// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `fpaa-orchestrator`: print the kernel catalogue, run the decision loop
//! on a synthetic network (simulated board), or run it in real time
//! against a Pi.Ka through `pika serve` (hardware in the loop).

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use aarnn_an231::client::{ClientError, PikaClient};
use aarnn_fpaa_orchestrator::board::{
    FpaaBoard, PikaServeBoard, SimulatedBoard, SimulatedBoardConfig,
};
use aarnn_fpaa_orchestrator::catalogue::Catalogue;
use aarnn_fpaa_orchestrator::orchestrator::{
    Command, DecisionEvent, OrchestratorConfig, RhythmSource,
};
use aarnn_fpaa_orchestrator::runtime::{OrchestratorHandle, RuntimeConfig};
use aarnn_fpaa_orchestrator::simulate::{SimulationConfig, run_simulation};
use aarnn_fpaa_orchestrator::synthetic::{SyntheticConfig, SyntheticNetwork};
use clap::{Parser, Subcommand};
use serde_json::json;

#[derive(Parser)]
#[command(about = "AARNN FPAA orchestrator: kernel selection and evolution for running networks")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print the kernel catalogue (JSON).
    Catalogue,
    /// Run the loop on a synthetic network with a simulated board.
    Simulate {
        #[arg(long, default_value_t = 4)]
        layers: usize,
        #[arg(long, default_value_t = 120.0)]
        seconds: f64,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Select kernels but never evolve their parameters (control).
        #[arg(long)]
        no_evolve: bool,
        /// Chance that the simulated board rejects an update.
        #[arg(long, default_value_t = 0.01)]
        reject_probability: f64,
        /// Write every decision as JSON lines.
        #[arg(long)]
        decisions: Option<PathBuf>,
        /// Print the full report as JSON instead of a summary.
        #[arg(long)]
        json: bool,
        /// Write circuit provenance records here (marked simulated).
        #[arg(long)]
        circuit_dir: Option<PathBuf>,
        /// Check each record's netlist with this SPICE simulator.
        #[arg(long)]
        spice: Option<String>,
    },
    /// Run in real time against `pika serve` (synthetic network, real FPAA).
    Hil {
        #[arg(long, default_value = "127.0.0.1:7979")]
        addr: String,
        #[arg(long, default_value_t = 4)]
        layers: usize,
        #[arg(long, default_value_t = 60.0)]
        seconds: f64,
        #[arg(long, default_value_t = 1)]
        seed: u64,
        /// Let the service set each oscillator's CAB clock for the rhythm
        /// band (its sanctioned `band` operation). Without it, rhythms must
        /// fit the clocks the chips already have.
        #[arg(long)]
        allow_band: bool,
        #[arg(long, default_value_t = 15.0)]
        timeout_s: f64,
        #[arg(long)]
        decisions: Option<PathBuf>,
        /// Circuit provenance records (default: AARNN_FPAA_CIRCUIT_DIR or
        /// ~/.local/state/aarnn/fpaa-circuits). Always on for hardware.
        #[arg(long)]
        circuit_dir: Option<PathBuf>,
        /// SPICE simulator for the netlist check (default: ngspice when
        /// installed; "off" to skip).
        #[arg(long)]
        spice: Option<String>,
    },
}

fn main() -> ExitCode {
    match Cli::parse().cmd {
        Cmd::Catalogue => {
            let cfg = OrchestratorConfig::default();
            let c = Catalogue::builtin(cfg.amplitude_max, cfg.fpaa_reach_hz);
            println!(
                "{}",
                serde_json::to_string_pretty(&c.to_json()).unwrap_or_default()
            );
            ExitCode::SUCCESS
        }
        Cmd::Simulate {
            layers,
            seconds,
            seed,
            no_evolve,
            reject_probability,
            decisions,
            json,
            circuit_dir,
            spice,
        } => simulate(
            layers,
            seconds,
            seed,
            no_evolve,
            reject_probability,
            decisions,
            json,
            circuit_dir,
            spice,
        ),
        Cmd::Hil {
            addr,
            layers,
            seconds,
            seed,
            allow_band,
            timeout_s,
            decisions,
            circuit_dir,
            spice,
        } => hil(
            &addr,
            layers,
            seconds,
            seed,
            allow_band,
            timeout_s,
            decisions,
            circuit_dir,
            spice,
        ),
    }
}

fn open_log(path: &Option<PathBuf>) -> Result<Option<BufWriter<File>>, ExitCode> {
    match path {
        None => Ok(None),
        Some(p) => File::create(p)
            .map(|f| Some(BufWriter::new(f)))
            .map_err(|e| {
                eprintln!("cannot write {}: {e}", p.display());
                ExitCode::from(2)
            }),
    }
}

fn opt(v: Option<String>) -> String {
    v.unwrap_or_else(|| "-".into())
}

#[allow(clippy::too_many_arguments)]
fn simulate(
    layers: usize,
    seconds: f64,
    seed: u64,
    no_evolve: bool,
    reject_probability: f64,
    decisions: Option<PathBuf>,
    as_json: bool,
    circuit_dir: Option<PathBuf>,
    spice: Option<String>,
) -> ExitCode {
    if !(seconds > 0.0 && seconds.is_finite())
        || layers == 0
        || !(0.0..=1.0).contains(&reject_probability)
    {
        eprintln!("need --seconds > 0, --layers > 0 and 0 <= --reject-probability <= 1");
        return ExitCode::from(2);
    }
    let mut log = match open_log(&decisions) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let cfg = SimulationConfig {
        layers,
        seconds,
        seed,
        plan_every_ticks: 10,
        orchestrator: OrchestratorConfig {
            seed,
            evolve: !no_evolve,
            ..Default::default()
        },
    };
    let board = SimulatedBoard::new(SimulatedBoardConfig {
        seed,
        reject_probability,
        ..Default::default()
    });
    let report = run_simulation(&cfg, Box::new(board), |d| {
        if let Some(w) = log.as_mut() {
            let _ = writeln!(w, "{}", serde_json::to_string(d).unwrap_or_default());
        }
    });
    if let Some(mut w) = log
        && let Err(e) = w.flush()
    {
        eprintln!("decision log: {e}");
    }
    if let Some(dir) = &circuit_dir {
        match aarnn_fpaa_orchestrator::circuit::CircuitLog::new(dir.clone()) {
            Ok(clog) => {
                for record in &report.circuits {
                    let mut record = record.clone();
                    if let (Some(sim), Some(netlist)) = (&spice, &record.spice) {
                        record.spice_check = Some(aarnn_fpaa_orchestrator::circuit::ngspice_check(
                            netlist,
                            record.behaviour.measured_hz,
                            sim,
                            &dir.join(".spice-work"),
                            std::time::Duration::from_secs(60),
                        ));
                    }
                    if let Err(e) = clog.write(&record) {
                        eprintln!("circuit log: {e}");
                    }
                }
                eprintln!(
                    "{} circuit record(s) in {}",
                    report.circuits.len(),
                    dir.display()
                );
            }
            Err(e) => eprintln!("circuit log {}: {e}", dir.display()),
        }
    }
    if as_json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    println!(
        "seed {} | {:.0} s | evolve {} | {}",
        report.seed, report.seconds, report.evolve, report.board
    );
    for l in &report.layers {
        let n = &l.network;
        match &l.orchestrator {
            Some(s) => println!(
                "layer {} {:?} f0 {:.2} Hz zeta {:.2} | {:?} @{:.2} Hz | kernel {} slot {} driven {} {} | first {:.3} parent {} | gen {} acc {} rej {}",
                n.layer,
                n.archetype,
                n.f0_hz,
                n.zeta,
                s.demand.kind,
                s.demand.base_hz,
                s.kernel.id(),
                opt(s.slot.map(|s| format!("{}/{}", s.chip, s.cab))),
                opt(s.driven_hz.map(|f| format!("{f:.3} Hz"))),
                opt(s
                    .params
                    .as_ref()
                    .map(|p| format!("ratio {:.3} amp {:.3}", p[0].exp2(), p[1]))),
                s.first_fitness.unwrap_or(f64::NAN),
                opt(s.parent_fitness.map(|f| format!("{f:.3}"))),
                s.generations,
                s.accepted,
                s.rejected
            ),
            None => println!("layer {} {:?}: never assessed", n.layer, n.archetype),
        }
    }
    println!(
        "decisions {} ({}) | accepted {} rejected {} fallbacks {} | commands fpaa {} software {} clear {}",
        report.decisions,
        report.digest,
        report.accepted,
        report.rejected,
        report.fallbacks,
        report.commands_fpaa,
        report.commands_software,
        report.commands_clear
    );
    println!("window share {:?}", report.window_share);
    println!(
        "mean primary fitness: first third {:.4}, last third {:.4}",
        report.early_mean_primary, report.late_mean_primary
    );
    let traj: Vec<String> = report
        .trajectory
        .iter()
        .map(|p| format!("{:.0}s:{:.3}", p.t_s, p.mean_primary))
        .collect();
    println!("trajectory {}", traj.join(" "));
    ExitCode::SUCCESS
}

/// Whether the service has the `rhythm` operation, without changing the
/// board: a malformed rhythm request is refused by the parser either way,
/// and the refusal says whether the operation exists.
fn probe_rhythm(client: &mut PikaClient) -> Result<bool, String> {
    match client.request(&json!({"op": "rhythm"})) {
        Ok(_) => Ok(true),
        Err(ClientError::Refused(msg)) => Ok(!msg.contains("unknown variant")),
        Err(e) => Err(e.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn hil(
    addr: &str,
    layers: usize,
    seconds: f64,
    seed: u64,
    allow_band: bool,
    timeout_s: f64,
    decisions: Option<PathBuf>,
    circuit_dir: Option<PathBuf>,
    spice: Option<String>,
) -> ExitCode {
    if !(seconds > 0.0 && seconds.is_finite())
        || layers == 0
        || timeout_s.is_nan()
        || timeout_s <= 0.0
    {
        eprintln!("need --seconds > 0, --layers > 0, --timeout-s > 0");
        return ExitCode::from(2);
    }
    let timeout = Duration::from_secs_f64(timeout_s);
    let mut probe = PikaClient::new(addr, timeout);
    match probe.status() {
        Ok(v) if v.get("ready").and_then(|r| r.as_bool()) == Some(true) => {
            println!("pika serve at {addr}: ready {v}");
        }
        Ok(v) => {
            eprintln!("pika serve at {addr} is not ready ({v}); HIL not started");
            return ExitCode::from(3);
        }
        Err(e) => {
            eprintln!("pika serve at {addr}: {e}; HIL not started");
            return ExitCode::from(3);
        }
    }
    match probe_rhythm(&mut probe) {
        Ok(true) => {}
        Ok(false) => {
            eprintln!(
                "pika serve at {addr} has no rhythm operation (it predates aarnn_rust PR #70); HIL not started"
            );
            return ExitCode::from(4);
        }
        Err(e) => {
            eprintln!("probing rhythm support: {e}");
            return ExitCode::from(3);
        }
    }
    drop(probe);
    let mut log = match open_log(&decisions) {
        Ok(l) => l,
        Err(code) => return code,
    };
    let board: Box<dyn FpaaBoard> = Box::new(PikaServeBoard::new(addr, timeout, allow_band));
    println!("{}", board.describe());
    let cfg = OrchestratorConfig {
        seed,
        ..Default::default()
    };
    let circuit_dir = circuit_dir.or_else(aarnn_fpaa_orchestrator::circuit::default_dir);
    let spice = match spice.as_deref() {
        Some(v) if v.eq_ignore_ascii_case("off") => None,
        Some(v) => Some(v.to_string()),
        None => aarnn_fpaa_orchestrator::circuit::default_simulator(),
    };
    println!(
        "circuit provenance log: {} (SPICE check: {})",
        circuit_dir
            .as_ref()
            .map_or("memory only".to_string(), |d| d.display().to_string()),
        spice.as_deref().unwrap_or("off")
    );
    // Records are named by this host, and pushed to the hub when one is
    // named (AMES_HUB_URL, AMES_HUB_TOKEN_FILE).
    let host = aarnn_fpaa_orchestrator::gateway::local_hostname();
    let circuit_push = std::env::var("AMES_HUB_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .map(|url| {
            let mut p = aarnn_fpaa_orchestrator::CircuitPushConfig::new(url.trim());
            p.token_file = std::env::var_os("AMES_HUB_TOKEN_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
            p.host = Some(host.clone());
            p
        });
    let runtime = RuntimeConfig {
        circuit_dir,
        spice_simulator: spice,
        host: Some(host),
        circuit_push,
        ..RuntimeConfig::default()
    };
    let handle = match OrchestratorHandle::spawn(cfg, board, runtime) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("cannot start the worker: {e}");
            return ExitCode::from(2);
        }
    };
    let mut net = SyntheticNetwork::new(&SyntheticConfig {
        layers,
        seed,
        dt_ms: 1.0,
    });
    for i in net.info() {
        println!(
            "layer {} {:?} f0 {:.2} Hz zeta {:.2}",
            i.layer, i.archetype, i.f0_hz, i.zeta
        );
    }
    // Real time: one 1 ms tick per millisecond of wall time.
    let start = Instant::now();
    let ticks = (seconds * 1000.0) as u64;
    let mut fpaa_cmds = Vec::new();
    for tick in 0..ticks {
        let due = start + Duration::from_micros(tick * 1000);
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        handle.offer(net.step());
        let cmds = handle.drain_commands();
        for c in &cmds {
            if let Command::SetLayerRhythm {
                source: RhythmSource::Fpaa { .. },
                ..
            } = c
            {
                fpaa_cmds.push(c.clone());
            }
        }
        net.apply(cmds);
        if tick % 1000 == 0 {
            for d in handle.drain_decisions() {
                if let Some(w) = log.as_mut() {
                    let _ = writeln!(w, "{}", serde_json::to_string(&d).unwrap_or_default());
                }
                if matches!(
                    d.event,
                    DecisionEvent::Select
                        | DecisionEvent::Fallback
                        | DecisionEvent::Board
                        | DecisionEvent::Remeasure
                ) {
                    let who = if d.layer == u32::MAX {
                        "board".to_string()
                    } else {
                        d.layer.to_string()
                    };
                    println!(
                        "t {:.1}s layer {who} {:?} {} {}",
                        d.tick as f64 / 1000.0,
                        d.event,
                        d.kernel.map(|k| k.id()).unwrap_or("-"),
                        d.reason
                    );
                }
            }
        }
    }
    let stats = handle.stats();
    handle.shutdown();
    if let Some(mut w) = log
        && let Err(e) = w.flush()
    {
        eprintln!("decision log: {e}");
    }
    println!("runtime {stats:?}");
    println!("FPAA rhythm commands: {}", fpaa_cmds.len());
    for c in fpaa_cmds.iter().take(20) {
        if let Command::SetLayerRhythm {
            layer,
            source:
                RhythmSource::Fpaa {
                    chip,
                    requested_hz,
                    measured_hz,
                    ..
                },
            ..
        } = c
        {
            println!(
                "  layer {layer} chip {chip}: requested {requested_hz:.4} Hz measured {measured_hz:.4} Hz ({:+.3} %)",
                100.0 * (measured_hz / requested_hz - 1.0)
            );
        }
    }
    ExitCode::SUCCESS
}
