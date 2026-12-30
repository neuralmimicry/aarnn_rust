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
//!   with the Pi.Ka's measured error model), `pika[:HOST:PORT]` (a local
//!   `pika serve`, default 127.0.0.1:7979) or `pool[:ARGS]` (every FPAA this
//!   node can reach, local or remote, through `fpaa-gateway`s: ARGS is a hub
//!   URL, or `;`-separated `hub=URL`, `gateways=URL[#CHIPS],...` and
//!   `local=ADDR`; see `crates/aarnn-fpaa-orchestrator/src/pool.rs`).
//! - Pool mode: `AARNN_FPAA_GATEWAYS` (more gateways, comma-separated),
//!   `AARNN_FPAA_TOKEN_FILE` (bearer token with `fpaa:use`),
//!   `AMES_HUB_URL` / `AMES_HUB_TOKEN_FILE` (board registry, and where
//!   demand is reported), `AARNN_FPAA_STALENESS_QUANTUM_MS` (default 5),
//!   `AARNN_FPAA_SHARE=1` (shared leases: join a running FPAA circuit that
//!   other layers or nodes use when its value is within
//!   `AARNN_FPAA_SHARE_TOLERANCE_PCT`, default 2, of the value wanted).
//! - Node identity: `AARNN_FPAA_NODE_ID` (else `NM_NODE_ID`,
//!   `AARNN_NODE_ID`, the id a distributed node gave
//!   [`set_process_identity`], or host-pid), `AARNN_FPAA_HOST` (else this
//!   host's name), `AARNN_FPAA_BRAIN_ID` (else `NM_BRAIN_ID`, the node's
//!   brain id, or `default`).
//! - Demand reports to the AMES hub (modes `pika`, `pool` and `software`,
//!   when a hub URL is known): `AARNN_FPAA_DEMAND=off` disables them,
//!   `AARNN_FPAA_DEMAND_INTERVAL_S` (default 30), `AARNN_FPAA_WANT` (`all`
//!   (default), `none`, or a comma list of the seven analogue kernels this
//!   node counts as wanted, one instance per hidden layer; kernels the
//!   network config routes to the FPAA always count).
//! - Circuit records (modes `pika` and `pool`, when a hub URL is known) are
//!   named `<node>-<configuration>-<hash>` and pushed to the hub through a
//!   persistent retry queue; the records already on disk are sent at
//!   start-up. `AARNN_FPAA_CIRCUIT_PUSH=off` keeps them local,
//!   `AARNN_FPAA_CIRCUIT_BACKFILL=off` skips the start-up backfill.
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
    imp::attach_from_env(runner, None)
}

/// [`attach_from_env`] for one network of a process that steps several:
/// its demand reports name `network` (a valid id) instead of the process's
/// brain id, so the AMES hub keeps one report per network rather than
/// letting each network's report replace the others'.
pub fn attach_from_env_for(runner: &mut Runner, network: &str) -> Option<String> {
    imp::attach_from_env(runner, Some(network))
}

static PROCESS_IDENTITY: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();

/// Name this process in FPAA leases and demand reports when the
/// environment does not (`AARNN_FPAA_NODE_ID`/`NM_NODE_ID`/`AARNN_NODE_ID`,
/// `AARNN_FPAA_BRAIN_ID`/`NM_BRAIN_ID`): a distributed node passes its node
/// id and brain id once at start-up, so its leases name the same node as its
/// placement. The first call wins.
pub fn set_process_identity(node_id: &str, brain_id: &str) {
    let _ = PROCESS_IDENTITY.set((node_id.trim().to_string(), brain_id.trim().to_string()));
}

#[cfg_attr(not(feature = "fpaa-orchestrator"), allow(dead_code))]
fn process_identity() -> Option<&'static (String, String)> {
    PROCESS_IDENTITY.get()
}

/// Whether the environment asks for an FPAA orchestrator or a replay
/// (`AARNN_FPAA_ORCHESTRATOR` other than `off`, or `AARNN_FPAA_REPLAY`).
/// Read once per process: a stepping loop may ask every tick.
pub fn configured() -> bool {
    static CONFIGURED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CONFIGURED.get_or_init(|| {
        let set = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .is_some_and(|v| !v.is_empty() && !v.eq_ignore_ascii_case("off"))
        };
        set("AARNN_FPAA_ORCHESTRATOR") || set("AARNN_FPAA_REPLAY")
    })
}

#[cfg(not(feature = "fpaa-orchestrator"))]
mod imp {
    use super::Runner;

    pub fn attach_from_env(_runner: &mut Runner, _network: Option<&str>) -> Option<String> {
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
    AppliedFieldRecord, NodeIdentity, OrchestratorFieldSource, ReplayFieldSource, amplitude_max,
    node_identity, runtime_config, software_kernel_instances, software_kernel_instances_for,
    source_from_spec, source_from_spec_for,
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
        summary: orch::DecisionSummary,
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
                summary: orch::DecisionSummary::new(),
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
                // A layer with no cells here (empty, or computed by another
                // node) is left out: the orchestrator would read it as
                // silent and drive it.
                layers: spikes
                    .iter()
                    .zip(cells)
                    .enumerate()
                    .filter(|&(_, (_, &cells))| cells > 0)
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

        /// Drains the orchestrator's decisions (which it otherwise keeps,
        /// up to `RuntimeConfig::decision_buffer`, until drained) into the
        /// running summary and returns it as one JSON line.
        fn report(&mut self) -> Option<String> {
            let decisions = self.drain_decisions();
            self.summary.absorb(&decisions);
            serde_json::to_string(&self.summary.report(self.stats())).ok()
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

    fn env(name: &str) -> Option<String> {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    }

    /// Who this node is, for leases and demand reports. It reuses the
    /// distributed runtime's node id (`NM_NODE_ID` / `AARNN_NODE_ID`) so
    /// FPAA leases and placement name the same node.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct NodeIdentity {
        pub node_id: String,
        pub host: String,
        pub brain_id: String,
    }

    impl NodeIdentity {
        /// The identity one network of a multi-network process reports
        /// demand under: the same node, with `network` (when it is a valid
        /// id) in place of the process's brain id.
        pub fn for_network(mut self, network: Option<&str>) -> Self {
            if let Some(network) = network
                .map(str::trim)
                .filter(|n| orch::gateway::valid_name(n, 128))
            {
                self.brain_id = network.to_string();
            }
            self
        }
    }

    pub fn node_identity() -> NodeIdentity {
        let local = orch::gateway::local_hostname();
        let host = env("AARNN_FPAA_HOST")
            .map(|h| orch::gateway::short_host(&h))
            .unwrap_or_else(|| local.clone());
        let process = super::process_identity();
        let node_id = env("AARNN_FPAA_NODE_ID")
            .or_else(|| env("NM_NODE_ID"))
            .or_else(|| env("AARNN_NODE_ID"))
            .or_else(|| process.map(|(node, _)| node.clone()))
            .filter(|n| orch::gateway::valid_name(n, 128))
            .unwrap_or_else(|| fallback_node_id(&host, &local, std::process::id()));
        let brain_id = env("AARNN_FPAA_BRAIN_ID")
            .or_else(|| env("NM_BRAIN_ID"))
            .or_else(|| {
                process
                    .map(|(_, brain)| brain.clone())
                    .filter(|b| !b.is_empty())
            })
            .unwrap_or_else(|| "default".into());
        NodeIdentity {
            node_id,
            host,
            brain_id,
        }
    }

    /// A node id when nothing names the process: `<host>-<pid>`, or, when
    /// the process's own hostname differs from the host it runs on (a
    /// container, where every pod's first process is pid 1),
    /// `<host>-<hostname>`, so two pods on one host stay two nodes.
    pub(crate) fn fallback_node_id(host: &str, local: &str, pid: u32) -> String {
        let id = if local != host && local != "localhost" {
            format!("{host}-{local}")
        } else {
            format!("{host}-{pid}")
        };
        if orch::gateway::valid_name(&id, 128) {
            id
        } else {
            format!("{host}-{pid}")
        }
    }

    /// The analogue kernels (FPAA designs nobody can build yet) this node
    /// runs in software, one instance per hidden layer: the demand that
    /// tells the estate which kernel to decode or build next.
    /// `AARNN_FPAA_WANT` = `all` (default), `none`, or a comma list; kernels
    /// the network config routes to the FPAA always count.
    pub fn software_kernel_instances(runner: &Runner) -> BTreeMap<String, u32> {
        software_kernel_instances_for(runner, env("AARNN_FPAA_WANT").as_deref())
    }

    /// [`software_kernel_instances`] for an explicit `AARNN_FPAA_WANT`.
    pub fn software_kernel_instances_for(
        runner: &Runner,
        want: Option<&str>,
    ) -> BTreeMap<String, u32> {
        use crate::config::FpaaKernelRoute;
        use crate::fpaa::FpaaKernel;
        let layers = runner.net.num_hidden_layers.min(u32::MAX as usize) as u32;
        let wanted = want.unwrap_or("all").trim().to_string();
        let listed: Vec<String> = match wanted.to_ascii_lowercase().as_str() {
            "all" => FpaaKernel::ALL.iter().map(|k| k.id().to_string()).collect(),
            "none" | "off" => Vec::new(),
            list => list
                .split(',')
                .map(|k| k.trim().to_string())
                .filter(|k| FpaaKernel::parse_id(k).is_some())
                .collect(),
        };
        FpaaKernel::ALL
            .iter()
            .filter(|k| {
                listed.iter().any(|l| l == k.id())
                    || matches!(k.route(&runner.net.fpaa.routing), FpaaKernelRoute::Fpaa)
            })
            .map(|k| (k.id().to_string(), layers))
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    /// Demand reporting for this node, when a hub is known and reporting is
    /// not switched off.
    fn demand_config(
        runner: &Runner,
        hub: Option<String>,
        ident: &NodeIdentity,
    ) -> Option<orch::DemandReportConfig> {
        if env("AARNN_FPAA_DEMAND").is_some_and(|v| v.eq_ignore_ascii_case("off") || v == "0") {
            return None;
        }
        let hub = hub.or_else(|| env("AMES_HUB_URL"))?;
        Some(orch::DemandReportConfig {
            hub_url: hub,
            token_file: env("AMES_HUB_TOKEN_FILE").map(std::path::PathBuf::from),
            node_id: ident.node_id.clone(),
            host: ident.host.clone(),
            brain_id: ident.brain_id.clone(),
            interval_s: env("AARNN_FPAA_DEMAND_INTERVAL_S")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 1.0)
                .unwrap_or(30.0),
            software_kernel_instances: software_kernel_instances(runner),
        })
    }

    /// Pushing circuit records to the hub, when a hub is known and pushing
    /// is not switched off (`AARNN_FPAA_CIRCUIT_PUSH=off`). The records
    /// already on disk are sent at start-up unless
    /// `AARNN_FPAA_CIRCUIT_BACKFILL=off`.
    fn circuit_push_config(
        hub: Option<String>,
        ident: &NodeIdentity,
    ) -> Option<orch::CircuitPushConfig> {
        let off = |name: &str| env(name).is_some_and(|v| v.eq_ignore_ascii_case("off") || v == "0");
        if off("AARNN_FPAA_CIRCUIT_PUSH") {
            return None;
        }
        let hub = hub.or_else(|| env("AMES_HUB_URL"))?;
        let mut cfg = orch::CircuitPushConfig::new(hub);
        cfg.token_file = env("AMES_HUB_TOKEN_FILE").map(std::path::PathBuf::from);
        cfg.host = Some(ident.host.clone());
        cfg.backfill = !off("AARNN_FPAA_CIRCUIT_BACKFILL");
        Some(cfg)
    }

    fn pool_board(
        arg: &str,
        ident: &NodeIdentity,
    ) -> Result<(orch::FpaaPool, Option<String>), String> {
        let spec = orch::PoolSpec::parse(arg)?;
        let mut pc = orch::PoolConfig::new(ident.node_id.clone(), ident.host.clone());
        pc.hub_url = spec.hub.clone().or_else(|| env("AMES_HUB_URL"));
        pc.hub_token_file = env("AMES_HUB_TOKEN_FILE").map(std::path::PathBuf::from);
        pc.gateways = spec.gateways;
        if let Some(list) = env("AARNN_FPAA_GATEWAYS") {
            pc.gateways.extend(
                orch::pool::parse_gateway_list(&list)
                    .map_err(|e| format!("AARNN_FPAA_GATEWAYS: {e}"))?,
            );
        }
        if let Some(addr) = spec.local {
            pc.local_pika = Some(orch::pool::LocalPika {
                addr,
                allow_band: env("AARNN_FPAA_ALLOW_BAND")
                    .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")),
                slots: orch::OrchestratorConfig::default().fpaa_slots,
            });
        }
        if let Some(path) = env("AARNN_FPAA_TOKEN_FILE") {
            let token = std::fs::read_to_string(&path)
                .map_err(|e| format!("AARNN_FPAA_TOKEN_FILE {path}: {e}"))?;
            pc.client.token = Some(token.trim().to_string()).filter(|t| !t.is_empty());
        }
        if let Some(q) = env("AARNN_FPAA_STALENESS_QUANTUM_MS")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|q| q.is_finite() && *q >= 0.0)
        {
            pc.client.staleness_quantum_ms = q;
        }
        if env("AARNN_FPAA_SHARE").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
            pc.mode = orch::lease::LeaseMode::Shared;
        }
        if let Some(t) = env("AARNN_FPAA_SHARE_TOLERANCE_PCT")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|t| t.is_finite() && *t > 0.0 && *t <= 50.0)
        {
            pc.tolerance_pct = t;
        }
        if pc.hub_url.is_none() && pc.gateways.is_empty() && pc.local_pika.is_none() {
            return Err(
                "pool mode needs a hub (pool:URL or AMES_HUB_URL), gateways or local=ADDR".into(),
            );
        }
        let hub = pc.hub_url.clone();
        Ok((orch::FpaaPool::new(pc), hub))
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

    pub fn attach_from_env(runner: &mut Runner, network: Option<&str>) -> Option<String> {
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
        let log = std::env::var("AARNN_FPAA_ORCHESTRATOR_LOG")
            .ok()
            .filter(|p| !p.trim().is_empty());
        match source_from_spec_for(runner, spec, log.as_deref().map(Path::new), network) {
            Ok((source, note)) => {
                runner.attach_layer_field_source(Box::new(source));
                Some(note)
            }
            Err(error) => {
                eprintln!("[fpaa] AARNN_FPAA_ORCHESTRATOR={spec:?}: {error}");
                None
            }
        }
    }

    /// The orchestrator a spec names (`software[:SEED]`, `sim[:SEED]`,
    /// `pika[:ADDR]` or `pool[:ARGS]`, as `AARNN_FPAA_ORCHESTRATOR` takes
    /// them; the other `AARNN_FPAA_*`/`AMES_*` variables are read here),
    /// started and wrapped as a field source for `runner`, with a one-line
    /// note of what was attached. `log` receives every applied event.
    pub fn source_from_spec(
        runner: &Runner,
        spec: &str,
        log: Option<&Path>,
    ) -> Result<(OrchestratorFieldSource, String), String> {
        source_from_spec_for(runner, spec, log, None)
    }

    /// [`source_from_spec`] for one network of a process that steps several
    /// (see [`super::attach_from_env_for`]).
    pub fn source_from_spec_for(
        runner: &Runner,
        spec: &str,
        log: Option<&Path>,
        network: Option<&str>,
    ) -> Result<(OrchestratorFieldSource, String), String> {
        let (kind, arg) = spec.split_once(':').unwrap_or((spec, ""));
        let kind_lc = kind.to_ascii_lowercase();
        let mut cfg = orch::OrchestratorConfig::default();
        cfg.amplitude_max = amplitude_max(runner);
        let ident = node_identity().for_network(network);
        let mut hub: Option<String> = None;
        let board: Box<dyn orch::FpaaBoard> = match kind_lc.as_str() {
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
            "pool" => {
                let (pool, pool_hub) = pool_board(arg, &ident)?;
                // The pool numbers its boards' chips and offers them.
                cfg.fpaa_slots.clear();
                hub = pool_hub;
                Box::new(pool)
            }
            other => {
                return Err(format!(
                    "{other:?} not understood \
                     (off | software[:SEED] | sim[:SEED] | pika[:ADDR] | pool[:ARGS])"
                ));
            }
        };
        let mut runtime = runtime_config(runner);
        // Records are named by this node, so their ids are unique across
        // the estate.
        runtime.node_id = Some(ident.node_id.clone());
        runtime.host = Some(ident.host.clone());
        // Circuits configured on real hardware are pushed to the hub (a
        // pool may hold hardware); a simulated board's stay local.
        if kind_lc == "pika" || kind_lc == "pool" {
            runtime.circuit_push = circuit_push_config(hub.clone(), &ident);
        }
        // A simulated board's demand is not the estate's business; a real
        // board's, a pool's and a node without FPAAs (software) are.
        if kind_lc != "sim" {
            runtime.demand = demand_config(runner, hub, &ident);
        }
        let demand_note = runtime
            .demand
            .as_ref()
            .map(|d| format!(", demand to {} as node {}", d.hub_url, d.node_id))
            .unwrap_or_default();
        // Circuits configured on real hardware are always recorded (a pool
        // may hold hardware); a simulated board's only when a directory is
        // named.
        let hardware_capable = kind_lc == "pika" || kind_lc == "pool";
        runtime.circuit_dir = if hardware_capable {
            orch::circuit::default_dir()
        } else {
            std::env::var_os("AARNN_FPAA_CIRCUIT_DIR")
                .filter(|v| !v.is_empty())
                .map(std::path::PathBuf::from)
        };
        runtime.spice_simulator = orch::circuit::default_simulator();
        if hardware_capable {
            // A hardware measurement blocks the worker for about a second
            // (plus the network for a remote board); a simulation running
            // faster than real time must not drop frames meanwhile (they
            // carry the spectra).
            runtime.frame_queue = runtime.frame_queue.max(65_536);
        }
        let circuit_note = runtime
            .circuit_dir
            .as_ref()
            .map(|d| format!(", circuit records in {}", d.display()))
            .unwrap_or_default()
            + &runtime
                .circuit_push
                .as_ref()
                .map(|p| format!(" pushed to {}", p.hub_url))
                .unwrap_or_default();
        let handle = orch::OrchestratorHandle::spawn(cfg, board, runtime)
            .map_err(|error| format!("orchestrator thread failed to start: {error}"))?;
        let source = OrchestratorFieldSource::new(handle, log)
            .map_err(|error| format!("replay log unusable: {error}"))?;
        let note = format!(
            "[fpaa] orchestrator attached ({spec}){}{circuit_note}{demand_note}",
            log.map(|p| format!(", replay log {}", p.display()))
                .unwrap_or_default()
        );
        Ok((source, note))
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
        // The summary drains the decisions behind those events.
        let report: serde_json::Value =
            serde_json::from_str(&live.layer_field_source_report().unwrap()).unwrap();
        assert!(
            report["events"]["select"].as_u64().unwrap_or(0) >= 1,
            "{report}"
        );
        assert!(report["stats"]["plans"].as_u64().unwrap() > 0, "{report}");
        assert!(!report["layers"].as_array().unwrap().is_empty(), "{report}");
        let again: serde_json::Value =
            serde_json::from_str(&live.layer_field_source_report().unwrap()).unwrap();
        assert_eq!(again["layers"], report["layers"], "layer state persists");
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
    fn a_container_names_itself_by_its_own_hostname_not_pid_1() {
        use super::imp::fallback_node_id;
        // Two pods on cpu-f both run as pid 1: their hostnames keep them apart.
        assert_eq!(
            fallback_node_id("cpu-f", "aarnn-web-ui-76d4bfdd98-bscdq", 1),
            "cpu-f-aarnn-web-ui-76d4bfdd98-bscdq"
        );
        assert_eq!(fallback_node_id("cpu-f", "cpu-f", 4242), "cpu-f-4242");
        assert_eq!(fallback_node_id("cpu-f", "localhost", 7), "cpu-f-7");
        let long = "p".repeat(200);
        assert_eq!(fallback_node_id("cpu-f", &long, 9), "cpu-f-9");
    }

    #[test]
    fn each_network_reports_demand_under_its_own_id() {
        let node = NodeIdentity {
            node_id: "native-cpu-d".into(),
            host: "cpu-d".into(),
            brain_id: "tenant-aarnn".into(),
        };
        let shared = node.clone().for_network(Some("neuralmimicry-shared-snn"));
        assert_eq!(shared.node_id, "native-cpu-d", "same node");
        assert_eq!(shared.host, "cpu-d");
        assert_eq!(shared.brain_id, "neuralmimicry-shared-snn");
        assert_eq!(node.clone().for_network(None), node);
        assert_eq!(node.clone().for_network(Some("not/valid")), node);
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
    fn analogue_kernel_demand_follows_the_runner_and_the_want_list() {
        let mut r = runner();
        r.net.num_hidden_layers = 3;
        let all = software_kernel_instances_for(&r, None);
        assert_eq!(all.len(), 7, "every analogue kernel by default");
        assert!(all.values().all(|&n| n == 3));
        assert!(software_kernel_instances_for(&r, Some("none")).is_empty());
        // A kernel the config routes to the FPAA is wanted regardless.
        r.net.fpaa.routing.active_dendrite = crate::config::FpaaKernelRoute::Fpaa;
        let routed = software_kernel_instances_for(&r, Some("none"));
        assert_eq!(routed.keys().collect::<Vec<_>>(), vec!["active_dendrite"]);
        let listed = software_kernel_instances_for(&r, Some("synaptic_filter, bogus"));
        assert_eq!(listed.len(), 2);
        assert!(listed.contains_key("synaptic_filter"));
        let id = node_identity();
        assert!(!id.node_id.is_empty() && !id.host.is_empty());
    }

    #[test]
    fn a_node_names_its_leases_with_its_own_ids() {
        // A distributed node gives its --node-id and --brain-id once; with
        // no AARNN_FPAA_*/NM_* override its leases and demand use them, not
        // host-pid and "default".
        set_process_identity("native-test-node", "test-brain");
        let id = node_identity();
        let unset = |names: &[&str]| names.iter().all(|n| std::env::var(n).is_err());
        if unset(&["AARNN_FPAA_NODE_ID", "NM_NODE_ID", "AARNN_NODE_ID"]) {
            assert_eq!(id.node_id, "native-test-node");
        }
        if unset(&["AARNN_FPAA_BRAIN_ID", "NM_BRAIN_ID"]) {
            assert_eq!(id.brain_id, "test-brain");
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
