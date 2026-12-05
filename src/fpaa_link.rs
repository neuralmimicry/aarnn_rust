// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Link between a directly stepped [`Runner`] and the FPAA orchestrator
//! (`crates/aarnn-fpaa-orchestrator`, feature `fpaa-orchestrator`).
//!
//! The orchestrator runs on its own thread. Each committed tick's per-layer
//! spike counts are offered to it without blocking, and its commands come
//! back as layer-rhythm field events applied at a tick boundary. A command
//! whose planned tick has already passed is applied at the next boundary,
//! never in the past. Every applied event is appended to the replay log
//! with the tick it was really applied at; [`ReplayFieldSource`] admits that
//! log again without the orchestrator or the hardware (spec INV-002/INV-008).
//!
//! Environment (read by [`attach_from_env`]):
//! - `AARNN_FPAA_ORCHESTRATOR`: `off` (default), `software[:SEED]` (rhythm
//!   kernels computed by the runner only), `sim[:SEED]` (a simulated board
//!   with the Pi.Ka's measured error model) or `pika[:HOST:PORT]` (a local
//!   `pika serve`, default 127.0.0.1:7979).
//! - `AARNN_FPAA_ORCHESTRATOR_LOG`: append applied events here (JSONL).
//! - `AARNN_FPAA_REPLAY`: replay a log instead of running the orchestrator.
//! - `AARNN_FPAA_AMPLITUDE_MAX`: largest rhythm drive (membrane units per
//!   ms). The default, 0.7 x threshold gap / membrane time constant (LIF:
//!   from the runner's parameters; Izhikevich/AARNN: 25 mV / 5 ms), is a
//!   subthreshold drive on its own.
//! - `AARNN_FPAA_ALLOW_BAND=1`: let the orchestrator move a chip's CAB clock
//!   band through `pika serve` (otherwise rhythms must fit the clock set).
//! - `AARNN_FPAA_CIRCUIT_DIR`: where circuit provenance records go (every
//!   validated, improving FPAA circuit: reproduction bytes, PCB SPICE
//!   netlist and connections, AARNN kernel portion). Always on for `pika`
//!   (default `~/.local/state/aarnn/fpaa-circuits`); for `sim` only when set.
//! - `AARNN_FPAA_SPICE`: simulator for the netlist check (default `ngspice`
//!   when installed; `off` to skip).
//!
//! The orchestrator gives a command's phase relative to the tick it takes
//! effect; the runner's [`crate::field_events::LayerRhythm`] uses absolute
//! logical time, so the link converts the phase with the applied tick's
//! logical time and the runner keeps no epoch state.

use crate::runner::{LayerFieldSource, Runner};

/// Attach the orchestrator or a replay to `runner` as configured by the
/// environment. Returns a one-line description of what was attached.
pub fn attach_from_env(runner: &mut Runner) -> Option<String> {
    imp::attach_from_env(runner)
}

#[cfg(not(feature = "fpaa-orchestrator"))]
mod imp {
    use super::Runner;

    pub fn attach_from_env(_runner: &mut Runner) -> Option<String> {
        let wanted = std::env::var("AARNN_FPAA_ORCHESTRATOR")
            .ok()
            .filter(|v| !v.trim().is_empty() && !v.eq_ignore_ascii_case("off"))
            .or_else(|| std::env::var("AARNN_FPAA_REPLAY").ok());
        if wanted.is_some() {
            eprintln!(
                "[fpaa] AARNN_FPAA_ORCHESTRATOR/AARNN_FPAA_REPLAY set, but this build has no \
                 `fpaa-orchestrator` feature; running without it"
            );
        }
        None
    }
}

#[cfg(feature = "fpaa-orchestrator")]
pub use imp::{
    AppliedFieldRecord, OrchestratorFieldSource, ReplayFieldSource, amplitude_max, runtime_config,
};

#[cfg(feature = "fpaa-orchestrator")]
mod imp {
    use super::{LayerFieldSource, Runner};
    use crate::deterministic::{EventId, LogicalTag};
    use crate::field_events::{FieldCadence, FieldEvent, FieldKind, FieldReduction, FieldScope};
    use aarnn_fpaa_orchestrator as orch;
    use serde::{Deserialize, Serialize};
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, BufWriter, Write};
    use std::path::Path;
    use std::sync::Mutex;

    /// Event ids from this link: bit 62 set, bit 63 clear. The controller's
    /// input sequence uses low ids and recurring field events set bit 63.
    const EVENT_NAMESPACE: u64 = 1 << 62;

    /// One field event as the runner applied it (a replay log line).
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct AppliedFieldRecord {
        /// Tick before whose biological work the event was applied.
        pub tick: u64,
        /// Tick the orchestrator planned; later than `tick` never happens,
        /// earlier means the command arrived late.
        pub planned_tick: u64,
        pub event: FieldEvent,
        /// Where the rhythm came from (software, or an FPAA CAB with the
        /// requested and measured frequency and its uncertainty).
        pub source: serde_json::Value,
    }

    pub struct OrchestratorFieldSource {
        handle: Mutex<orch::OrchestratorHandle>,
        pending: BTreeMap<u64, Vec<orch::Command>>,
        next_id: u64,
        log: Option<BufWriter<std::fs::File>>,
        log_failed: bool,
    }

    impl OrchestratorFieldSource {
        pub fn new(handle: orch::OrchestratorHandle, log: Option<&Path>) -> std::io::Result<Self> {
            let log = match log {
                Some(path) => Some(BufWriter::new(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)?,
                )),
                None => None,
            };
            Ok(Self {
                handle: Mutex::new(handle),
                pending: BTreeMap::new(),
                next_id: 0,
                log,
                log_failed: false,
            })
        }

        /// Decisions made since the last call (selection, evolution,
        /// fallbacks), oldest first.
        pub fn drain_decisions(&self) -> Vec<orch::Decision> {
            self.handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .drain_decisions()
        }

        pub fn stats(&self) -> orch::RuntimeStats {
            self.handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .stats()
        }

        fn event(
            &mut self,
            tick: u64,
            layer: u32,
            kind: FieldKind,
            value: f64,
        ) -> Option<FieldEvent> {
            self.next_id = self.next_id.wrapping_add(1) & (EVENT_NAMESPACE - 1);
            let id = EventId::new(EVENT_NAMESPACE | self.next_id.max(1)).ok()?;
            let mut event = FieldEvent::new(
                id,
                LogicalTag::new(tick, 0),
                FieldScope::Layer(layer),
                FieldCadence::Once,
                FieldReduction::Replace,
                kind,
                value,
            )
            .ok()?;
            event.staleness_ticks = 0;
            Some(event)
        }

        fn events_for(&mut self, command: &orch::Command, tick: u64, t_ms: f64) -> Vec<FieldEvent> {
            match command {
                orch::Command::SetLayerRhythm {
                    layer,
                    amplitude,
                    freq_hz,
                    phase_rad,
                    staleness_ticks,
                    ..
                } => {
                    // Phase at the applied tick -> phase at logical time 0.
                    let phase = (phase_rad - std::f64::consts::TAU * freq_hz * (t_ms / 1000.0))
                        .rem_euclid(std::f64::consts::TAU);
                    let mut out = Vec::with_capacity(3);
                    for (kind, value) in [
                        (FieldKind::LayerRhythmFrequencyHz, *freq_hz),
                        (FieldKind::LayerRhythmPhase, phase),
                        (FieldKind::LayerRhythmAmplitude, *amplitude),
                    ] {
                        if let Some(mut event) = self.event(tick, *layer, kind, value) {
                            event.staleness_ticks = *staleness_ticks;
                            out.push(event);
                        }
                    }
                    out
                }
                orch::Command::ClearLayerRhythm { layer, .. } => self
                    .event(tick, *layer, FieldKind::LayerRhythmAmplitude, 0.0)
                    .into_iter()
                    .collect(),
            }
        }

        fn record(&mut self, record: &AppliedFieldRecord) {
            let Some(log) = self.log.as_mut() else {
                return;
            };
            let written = serde_json::to_writer(&mut *log, record)
                .map_err(std::io::Error::other)
                .and_then(|()| log.write_all(b"\n"))
                .and_then(|()| log.flush());
            if let Err(error) = written {
                if !self.log_failed {
                    eprintln!("[fpaa] replay log write failed: {error}; replay will be incomplete");
                }
                self.log_failed = true;
            }
        }
    }

    impl LayerFieldSource for OrchestratorFieldSource {
        fn due_events(&mut self, tick: u64, t_ms: f64) -> Vec<FieldEvent> {
            let fresh = self
                .handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .drain_commands();
            for command in fresh {
                self.pending
                    .entry(command.effective_tick())
                    .or_default()
                    .push(command);
            }
            let later = self.pending.split_off(&(tick.saturating_add(1)));
            let due = std::mem::replace(&mut self.pending, later);
            let mut events = Vec::new();
            for (planned_tick, commands) in due {
                for command in commands {
                    let source = match &command {
                        orch::Command::SetLayerRhythm { source, .. } => {
                            serde_json::to_value(source).unwrap_or(serde_json::Value::Null)
                        }
                        orch::Command::ClearLayerRhythm { .. } => serde_json::Value::Null,
                    };
                    for event in self.events_for(&command, tick, t_ms) {
                        self.record(&AppliedFieldRecord {
                            tick,
                            planned_tick,
                            event: event.clone(),
                            source: source.clone(),
                        });
                        events.push(event);
                    }
                }
            }
            events
        }

        fn observe(&mut self, tick: u64, t_ms: f64, dt_ms: f64, spikes: &[u32], cells: &[u32]) {
            let frame = orch::ActivityFrame {
                tick,
                t_ms,
                dt_ms,
                step_ns: None,
                task_score: None,
                layers: spikes
                    .iter()
                    .zip(cells)
                    .enumerate()
                    .map(|(layer, (&spikes, &cells))| orch::LayerFrame {
                        layer: layer as u32,
                        cells,
                        spikes,
                    })
                    .collect(),
            };
            self.handle
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .offer(frame);
        }
    }

    /// Admits a replay log: the same events at the same ticks, no hardware.
    pub struct ReplayFieldSource {
        by_tick: BTreeMap<u64, Vec<FieldEvent>>,
    }

    impl ReplayFieldSource {
        pub fn from_log(path: &Path) -> std::io::Result<Self> {
            let mut by_tick: BTreeMap<u64, Vec<FieldEvent>> = BTreeMap::new();
            let reader = BufReader::new(std::fs::File::open(path)?);
            for (index, line) in reader.lines().enumerate() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                let record: AppliedFieldRecord = serde_json::from_str(&line).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("replay log line {}: {error}", index + 1),
                    )
                })?;
                record.event.validate().map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("replay log line {}: {error}", index + 1),
                    )
                })?;
                by_tick.entry(record.tick).or_default().push(record.event);
            }
            Ok(Self { by_tick })
        }

        pub fn remaining(&self) -> usize {
            self.by_tick.values().map(Vec::len).sum()
        }
    }

    impl LayerFieldSource for ReplayFieldSource {
        fn due_events(&mut self, tick: u64, _t_ms: f64) -> Vec<FieldEvent> {
            let later = self.by_tick.split_off(&(tick.saturating_add(1)));
            std::mem::replace(&mut self.by_tick, later)
                .into_values()
                .flatten()
                .collect()
        }

        fn observe(&mut self, _: u64, _: f64, _: f64, _: &[u32], _: &[u32]) {}
    }

    /// Worker settings for a runner: plan every 50 ms of logical time.
    /// Judging windows are hundreds of ms long, so planning more often only
    /// takes CPU from the runner's own workers.
    pub fn runtime_config(runner: &Runner) -> orch::RuntimeConfig {
        let dt = runner.lif.dt.max(1e-3);
        orch::RuntimeConfig {
            plan_every_ticks: ((50.0 / dt).round() as u64).max(1),
            ..orch::RuntimeConfig::default()
        }
    }

    /// Largest drive the orchestrator may command, in the runner's membrane
    /// units per ms.
    pub fn amplitude_max(runner: &Runner) -> f64 {
        if let Some(value) = std::env::var("AARNN_FPAA_AMPLITUDE_MAX")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
        {
            return value.min(crate::field_events::MAX_LAYER_RHYTHM_AMPLITUDE);
        }
        let (gap, tau) = match runner.neuron_model {
            // Izhikevich-type cells (AARNN): membrane in mV, reset about
            // 25 mV below where the quadratic term takes over, and an
            // effective time constant of about 5 ms around rest
            // (|d(dv/dt)/dv| = |0.08 v + 5| = 0.2 per ms at -65 mV).
            crate::sim::NeuronModel::Izh(_) | crate::sim::NeuronModel::Aarnn => (25.0, 5.0),
            _ => {
                let lif = &runner.lif;
                ((lif.v_th - lif.v_reset).abs(), lif.tau_m.max(1e-3))
            }
        };
        (0.7 * gap / tau).clamp(1e-4, crate::field_events::MAX_LAYER_RHYTHM_AMPLITUDE)
    }

    pub fn attach_from_env(runner: &mut Runner) -> Option<String> {
        if let Ok(path) = std::env::var("AARNN_FPAA_REPLAY") {
            if !path.trim().is_empty() {
                return match ReplayFieldSource::from_log(Path::new(&path)) {
                    Ok(source) => {
                        let note = format!(
                            "[fpaa] replaying {} field events from {path}",
                            source.remaining()
                        );
                        runner.attach_layer_field_source(Box::new(source));
                        Some(note)
                    }
                    Err(error) => {
                        eprintln!("[fpaa] replay log {path} unusable: {error}; running without it");
                        None
                    }
                };
            }
        }
        let spec = std::env::var("AARNN_FPAA_ORCHESTRATOR").ok()?;
        let spec = spec.trim();
        if spec.is_empty() || spec.eq_ignore_ascii_case("off") {
            return None;
        }
        let (kind, arg) = spec.split_once(':').unwrap_or((spec, ""));
        let mut cfg = orch::OrchestratorConfig::default();
        cfg.amplitude_max = amplitude_max(runner);
        let board: Box<dyn orch::FpaaBoard> = match kind.to_ascii_lowercase().as_str() {
            "sim" | "software" => {
                if let Ok(seed) = arg.parse::<u64>() {
                    cfg.seed = seed;
                }
                if kind.eq_ignore_ascii_case("software") {
                    // No FPAA slots: only the runner-computed rhythm kernel.
                    cfg.fpaa_slots.clear();
                }
                Box::new(orch::SimulatedBoard::new(orch::SimulatedBoardConfig {
                    seed: cfg.seed,
                    ..Default::default()
                }))
            }
            "pika" => {
                let addr = if arg.is_empty() {
                    "127.0.0.1:7979"
                } else {
                    arg
                };
                let allow_band = std::env::var("AARNN_FPAA_ALLOW_BAND")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
                Box::new(orch::PikaServeBoard::new(
                    addr,
                    std::time::Duration::from_secs(15),
                    allow_band,
                ))
            }
            other => {
                eprintln!(
                    "[fpaa] AARNN_FPAA_ORCHESTRATOR={other:?} not understood \
                     (off | software[:SEED] | sim[:SEED] | pika[:ADDR])"
                );
                return None;
            }
        };
        let mut runtime = runtime_config(runner);
        // Circuits configured on real hardware are always recorded; a
        // simulated board's only when a directory is named.
        runtime.circuit_dir = if kind.eq_ignore_ascii_case("pika") {
            orch::circuit::default_dir()
        } else {
            std::env::var_os("AARNN_FPAA_CIRCUIT_DIR")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        };
        runtime.spice_simulator = orch::circuit::default_simulator();
        if kind.eq_ignore_ascii_case("pika") {
            // A hardware measurement blocks the worker for about a second;
            // a simulation running faster than real time must not drop
            // frames meanwhile (they carry the spectra).
            runtime.frame_queue = runtime.frame_queue.max(65_536);
        }
        let circuit_note = runtime
            .circuit_dir
            .as_ref()
            .map(|d| format!(", circuit records in {}", d.display()))
            .unwrap_or_default();
        let handle = match orch::OrchestratorHandle::spawn(cfg, board, runtime) {
            Ok(handle) => handle,
            Err(error) => {
                eprintln!("[fpaa] orchestrator thread failed to start: {error}");
                return None;
            }
        };
        let log = std::env::var("AARNN_FPAA_ORCHESTRATOR_LOG")
            .ok()
            .filter(|p| !p.trim().is_empty());
        match OrchestratorFieldSource::new(handle, log.as_deref().map(Path::new)) {
            Ok(source) => {
                runner.attach_layer_field_source(Box::new(source));
                Some(format!(
                    "[fpaa] orchestrator attached ({spec}){}{circuit_note}",
                    log.map(|p| format!(", replay log {p}")).unwrap_or_default()
                ))
            }
            Err(error) => {
                eprintln!("[fpaa] replay log unusable: {error}; running without the orchestrator");
                None
            }
        }
    }
}

#[cfg(all(test, feature = "fpaa-orchestrator"))]
mod tests {
    use super::*;
    use crate::config::{LIFParams, NetworkConfig, STDPParams};
    use crate::sim::{Learning, NeuronModel};
    use aarnn_fpaa_orchestrator as orch;

    fn runner() -> Runner {
        let mut net = NetworkConfig::default();
        net.growth_enabled = false;
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            net,
            NeuronModel::Lif,
            Learning::Stdp,
        );
        runner.rng.seed(7);
        runner
    }

    fn spikes(out: &crate::runner::StepOut) -> Vec<u32> {
        out.spk_h
            .iter()
            .map(|layer| layer.iter().filter(|&&s| s != 0).count() as u32)
            .collect()
    }

    #[test]
    fn live_orchestrator_events_are_logged_and_replay_reproduces_the_run() {
        let dir = std::env::temp_dir().join(format!(
            "aarnn-fpaa-link-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("applied.jsonl");

        // Live: simulated board, deterministic orchestrator, real thread.
        let mut live = runner();
        let mut cfg = orch::OrchestratorConfig::default();
        cfg.amplitude_max = amplitude_max(&live);
        let board = orch::SimulatedBoard::new(orch::SimulatedBoardConfig::default());
        let handle =
            orch::OrchestratorHandle::spawn(cfg, Box::new(board), orch::RuntimeConfig::default())
                .unwrap();
        live.attach_layer_field_source(Box::new(
            OrchestratorFieldSource::new(handle, Some(&log)).unwrap(),
        ));
        let mut live_spikes = Vec::new();
        for step in 0..20_000 {
            live_spikes.push(spikes(&live.step(None)));
            if step % 200 == 0 {
                let applied = std::fs::read_to_string(&log)
                    .map(|s| s.lines().count())
                    .unwrap_or(0);
                if applied >= 3 && step >= 4_000 {
                    break;
                }
                // Give the worker thread a moment; ticks are much faster.
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        let ticks = live_spikes.len();
        drop(live.detach_layer_field_source());
        let text = std::fs::read_to_string(&log).unwrap();
        let records: Vec<AppliedFieldRecord> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            records.len() >= 3,
            "orchestrator applied {} events in {ticks} ticks",
            records.len()
        );
        for record in &records {
            assert!(record.tick >= record.planned_tick || record.tick + 1 > record.planned_tick);
            assert!(record.event.kind.is_layer_rhythm());
            record.event.validate().unwrap();
        }
        let final_live = live.layer_rhythms.clone();

        // Replay: no orchestrator, no board, same events at the same ticks.
        let mut replay = runner();
        let source = ReplayFieldSource::from_log(&log).unwrap();
        assert_eq!(source.remaining(), records.len());
        replay.attach_layer_field_source(Box::new(source));
        let replay_spikes: Vec<Vec<u32>> = (0..ticks).map(|_| spikes(&replay.step(None))).collect();
        assert_eq!(replay.layer_rhythms, final_live);
        assert_eq!(
            replay_spikes, live_spikes,
            "replay diverged from the live run"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn phase_is_converted_to_absolute_logical_time() {
        // Drive = sin(2π f (t - t_eff) + φ) must equal the runner's absolute
        // form sin(2π f t + φ_abs) at every t.
        let f = 7.5_f64;
        let phi = 1.1_f64;
        let t_eff_ms = 1234.0_f64;
        let abs = (phi - std::f64::consts::TAU * f * (t_eff_ms / 1000.0))
            .rem_euclid(std::f64::consts::TAU);
        for t in [t_eff_ms, t_eff_ms + 13.0, t_eff_ms + 977.5] {
            let rel = (std::f64::consts::TAU * f * ((t - t_eff_ms) / 1000.0) + phi).sin();
            let absolute = (std::f64::consts::TAU * f * (t / 1000.0) + abs).sin();
            assert!((rel - absolute).abs() < 1e-9);
        }
    }

    #[test]
    fn default_amplitude_is_subthreshold_for_lif() {
        let r = runner();
        let a = amplitude_max(&r);
        // 0.7 * (1.0 - 0.0) / 20 ms with the default LIF parameters.
        assert!((a - 0.035).abs() < 1e-12, "{a}");
    }
}
