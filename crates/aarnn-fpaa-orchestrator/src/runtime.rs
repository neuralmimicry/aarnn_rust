// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Runs the orchestrator beside a network without ever blocking it. The
//! Runner offers frames (`try_send` into a bounded queue; a full queue
//! drops the frame and counts it) and drains commands at tick boundaries.
//! Hardware calls happen only on the worker thread. A panic or board
//! error on the worker never reaches the caller: the worker stops, and
//! every layer it was driving gets a clear command.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::board::FpaaBoard;
use crate::orchestrator::{Command, Decision, Orchestrator, OrchestratorConfig};
use crate::telemetry::ActivityFrame;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RuntimeConfig {
    /// Frames buffered between the Runner and the worker.
    pub frame_queue: usize,
    /// Plan once per this many ticks.
    pub plan_every_ticks: u64,
    /// Decisions kept for `drain_decisions` (oldest dropped and counted).
    pub decision_buffer: usize,
    /// Where circuit provenance records are written ([`crate::circuit`]);
    /// `None` keeps them in memory only (`drain_circuits`).
    pub circuit_dir: Option<std::path::PathBuf>,
    /// SPICE simulator used to check each record's netlist (for example
    /// `ngspice`); `None` skips the check.
    pub spice_simulator: Option<String>,
    /// Report this node's FPAA demand to the AMES hub
    /// ([`crate::demand`]); `None` reports nothing.
    #[serde(default)]
    pub demand: Option<crate::demand::DemandReportConfig>,
    /// This node's id and host: they name its circuit records, so ids are
    /// unique across the estate ([`crate::circuit::assign_global_id`]).
    /// `None` for both keeps the orchestrator's local ids.
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    /// Push circuit records to the AMES hub ([`crate::hub_sync`]); `None`
    /// keeps them local.
    #[serde(default)]
    pub circuit_push: Option<crate::hub_sync::CircuitPushConfig>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            frame_queue: 8192,
            plan_every_ticks: 10,
            decision_buffer: 16_384,
            circuit_dir: None,
            spice_simulator: None,
            demand: None,
            node_id: None,
            host: None,
            circuit_push: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeStats {
    pub frames_offered: u64,
    pub frames_dropped: u64,
    pub plans: u64,
    pub commands_emitted: u64,
    /// Commands replaced by a newer one for the same layer before the
    /// Runner drained them (each command fully specifies the layer).
    pub commands_superseded: u64,
    pub decisions_dropped: u64,
    pub worker_alive: bool,
    pub last_error: Option<String>,
    /// Circuit provenance records made, and the last one written.
    #[serde(default)]
    pub circuits_logged: u64,
    #[serde(default)]
    pub last_circuit: Option<String>,
    /// Frames the worker has taken in (a test or a lock-step driver waits
    /// for this to reach `frames_offered - frames_dropped`).
    #[serde(default)]
    pub frames_processed: u64,
    /// Demand reports the hub accepted, and those that failed (never
    /// fatal).
    #[serde(default)]
    pub demand_reports_sent: u64,
    #[serde(default)]
    pub demand_report_errors: u64,
    #[serde(default)]
    pub demand_last_error: Option<String>,
    /// Circuit records the hub stored, already had, refused as invalid;
    /// failed attempts (sent again later); records waiting; announcements
    /// dropped by a full queue (found again by the next directory scan).
    #[serde(default)]
    pub circuits_pushed: u64,
    #[serde(default)]
    pub circuits_push_duplicates: u64,
    #[serde(default)]
    pub circuits_push_rejected: u64,
    #[serde(default)]
    pub circuits_push_errors: u64,
    #[serde(default)]
    pub circuits_push_pending: u64,
    #[serde(default)]
    pub circuits_push_dropped: u64,
    #[serde(default)]
    pub circuits_push_last_error: Option<String>,
}

#[derive(Default)]
struct Shared {
    commands: Mutex<BTreeMap<u32, Command>>,
    decisions: Mutex<VecDeque<Decision>>,
    circuits: Mutex<VecDeque<crate::circuit::CircuitRecord>>,
    stats: Mutex<RuntimeStats>,
    frames_offered: AtomicU64,
    frames_dropped: AtomicU64,
    frames_processed: AtomicU64,
    stop: AtomicBool,
    /// The latest demand snapshot (refreshed after every plan).
    demand: Arc<Mutex<Option<crate::orchestrator::DemandSnapshot>>>,
    demand_stats: Arc<crate::demand::DemandStats>,
    push_stats: Arc<crate::hub_sync::PushStats>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A poisoned lock only means a holder panicked; the data (queues and
    // counters) is still coherent.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Handle to an orchestrator running on its own thread.
pub struct OrchestratorHandle {
    frames: Option<SyncSender<ActivityFrame>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    _reporter: Option<crate::demand::DemandReporter>,
    _pusher: Option<crate::hub_sync::CircuitPusher>,
}

impl OrchestratorHandle {
    /// Start the worker. The board is moved to it and used only there.
    pub fn spawn(
        cfg: OrchestratorConfig,
        board: Box<dyn FpaaBoard>,
        runtime: RuntimeConfig,
    ) -> std::io::Result<Self> {
        let (tx, rx) = sync_channel::<ActivityFrame>(runtime.frame_queue.max(1));
        let shared = Arc::new(Shared::default());
        lock(&shared.stats).worker_alive = true;
        let reporter = match runtime.demand.clone() {
            Some(d) => Some(crate::demand::DemandReporter::spawn(
                d,
                Arc::clone(&shared.demand),
                Arc::clone(&shared.demand_stats),
            )?),
            None => None,
        };
        let pusher = match runtime.circuit_push.clone() {
            Some(p) => Some(crate::hub_sync::CircuitPusher::spawn(
                p,
                runtime.circuit_dir.clone(),
                Arc::clone(&shared.push_stats),
            )?),
            None => None,
        };
        let push = pusher.as_ref().map(crate::hub_sync::CircuitPusher::sender);
        let worker_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("fpaa-orchestrator".into())
            .spawn(move || worker(cfg, board, runtime, rx, worker_shared, push))?;
        Ok(Self {
            frames: Some(tx),
            shared,
            thread: Some(thread),
            _reporter: reporter,
            _pusher: pusher,
        })
    }

    /// Offer one frame; never blocks. False when the frame was dropped
    /// (queue full or worker stopped).
    pub fn offer(&self, frame: ActivityFrame) -> bool {
        self.shared.frames_offered.fetch_add(1, Ordering::Relaxed);
        let Some(tx) = &self.frames else {
            self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
            return false;
        };
        match tx.try_send(frame) {
            Ok(()) => true,
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.shared.frames_dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    /// Commands ready for the Runner, ordered by effective tick then layer;
    /// never blocks for longer than a queue lock.
    pub fn drain_commands(&self) -> Vec<Command> {
        let mut map = lock(&self.shared.commands);
        let mut out: Vec<Command> = std::mem::take(&mut *map).into_values().collect();
        out.sort_by_key(|c| (c.effective_tick(), c.layer()));
        out
    }

    pub fn drain_decisions(&self) -> Vec<Decision> {
        lock(&self.shared.decisions).drain(..).collect()
    }

    /// Circuit provenance records made since the last call (the most
    /// recent 256 are kept; files are written as they are made).
    pub fn drain_circuits(&self) -> Vec<crate::circuit::CircuitRecord> {
        lock(&self.shared.circuits).drain(..).collect()
    }

    pub fn stats(&self) -> RuntimeStats {
        let mut s = lock(&self.shared.stats).clone();
        s.frames_offered = self.shared.frames_offered.load(Ordering::Relaxed);
        s.frames_dropped = self.shared.frames_dropped.load(Ordering::Relaxed);
        s.frames_processed = self.shared.frames_processed.load(Ordering::Acquire);
        let d = &self.shared.demand_stats;
        s.demand_reports_sent = d.sent.load(Ordering::Relaxed);
        s.demand_report_errors = d.failed.load(Ordering::Relaxed);
        s.demand_last_error = lock(&d.last_error).clone();
        let p = &self.shared.push_stats;
        s.circuits_pushed = p.pushed.load(Ordering::Relaxed);
        s.circuits_push_duplicates = p.duplicates.load(Ordering::Relaxed);
        s.circuits_push_rejected = p.rejected.load(Ordering::Relaxed);
        s.circuits_push_errors = p.errors.load(Ordering::Relaxed);
        s.circuits_push_pending = p.pending.load(Ordering::Relaxed);
        s.circuits_push_dropped = p.dropped.load(Ordering::Relaxed);
        s.circuits_push_last_error = lock(&p.last_error).clone();
        s
    }

    /// What the network wants from FPAAs, as of the last plan.
    pub fn demand_snapshot(&self) -> Option<crate::orchestrator::DemandSnapshot> {
        lock(&self.shared.demand).clone()
    }

    /// Stop the worker and wait for it (at most one board call).
    pub fn shutdown(mut self) {
        self.stop_and_join();
    }

    fn stop_and_join(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.frames = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for OrchestratorHandle {
    fn drop(&mut self) {
        self.stop_and_join();
    }
}

fn publish(shared: &Shared, commands: Vec<Command>, active: &mut BTreeSet<u32>) {
    if commands.is_empty() {
        return;
    }
    let mut superseded = 0;
    let n = commands.len() as u64;
    {
        let mut map = lock(&shared.commands);
        for c in commands {
            match &c {
                Command::SetLayerRhythm { layer, .. } => {
                    active.insert(*layer);
                }
                Command::ClearLayerRhythm { layer, .. } => {
                    active.remove(layer);
                }
            }
            if map.insert(c.layer(), c).is_some() {
                superseded += 1;
            }
        }
    }
    let mut s = lock(&shared.stats);
    s.commands_emitted += n;
    s.commands_superseded += superseded;
}

fn publish_decisions(shared: &Shared, decisions: Vec<Decision>, cap: usize) {
    if decisions.is_empty() {
        return;
    }
    let mut dropped = 0;
    {
        let mut q = lock(&shared.decisions);
        for d in decisions {
            if q.len() >= cap.max(1) {
                q.pop_front();
                dropped += 1;
            }
            q.push_back(d);
        }
    }
    if dropped > 0 {
        lock(&shared.stats).decisions_dropped += dropped;
    }
}

/// Completes and stores circuit records on the worker thread: the wall
/// time, the SPICE check (a short simulator run), the global id and the
/// files, then offers each to the hub pusher (never blocking). A failure is
/// reported in the stats and never stops the orchestrator.
fn write_circuits(
    shared: &Arc<Shared>,
    runtime: &RuntimeConfig,
    circuits: Vec<crate::circuit::CircuitRecord>,
    push: Option<&crate::hub_sync::PushSender>,
) {
    let log = runtime
        .circuit_dir
        .as_ref()
        .map(|dir| crate::circuit::CircuitLog::new(dir.clone()));
    for mut record in circuits {
        record.logged_unix_s = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        if let (Some(sim), Some(spice)) = (&runtime.spice_simulator, &record.spice) {
            let work = runtime
                .circuit_dir
                .clone()
                .unwrap_or_else(std::env::temp_dir)
                .join(".spice-work");
            record.spice_check = Some(crate::circuit::ngspice_check(
                spice,
                record.behaviour.measured_hz,
                sim,
                &work,
                Duration::from_secs(60),
            ));
        }
        // Last, so the id's body hash covers the finished record.
        crate::circuit::assign_global_id(
            &mut record,
            runtime.node_id.as_deref(),
            runtime.host.as_deref(),
        );
        let written = match &log {
            Some(Ok(log)) => log.write(&record).map(Some),
            Some(Err(e)) => Err(std::io::Error::new(e.kind(), e.to_string())),
            None => Ok(None),
        };
        if let Some(push) = push {
            match &written {
                Ok(Some(path)) => {
                    push.offer_file(path);
                }
                Ok(None) => {
                    push.offer_record(&record);
                }
                // Not on disk: send it from memory.
                Err(_) => {
                    push.offer_record(&record);
                }
            }
        }
        let mut stats = lock(&shared.stats);
        match written {
            Ok(where_) => {
                stats.circuits_logged += 1;
                stats.last_circuit =
                    Some(where_.map_or_else(|| record.id.clone(), |p| p.display().to_string()));
            }
            Err(e) => stats.last_error = Some(format!("circuit log: {e}")),
        }
        drop(stats);
        let mut kept = lock(&shared.circuits);
        if kept.len() >= 256 {
            kept.pop_front();
        }
        kept.push_back(record);
    }
}

fn worker(
    cfg: OrchestratorConfig,
    board: Box<dyn FpaaBoard>,
    runtime: RuntimeConfig,
    rx: Receiver<ActivityFrame>,
    shared: Arc<Shared>,
    push: Option<crate::hub_sync::PushSender>,
) {
    let margin = cfg.latency_margin_ticks;
    let mut orch = Orchestrator::new(cfg, board);
    let mut active: BTreeSet<u32> = BTreeSet::new();
    let mut last_tick = 0u64;
    let mut next_plan = 0u64;
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        loop {
            if shared.stop.load(Ordering::Relaxed) {
                break;
            }
            let frame = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(f) => f,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            // Plan at every boundary the frames cross, even when catching
            // up on a backlog: the decisions then depend only on the
            // frames, never on how the threads were scheduled.
            orch.observe(&frame);
            last_tick = last_tick.max(frame.tick);
            if last_tick >= next_plan {
                next_plan = last_tick + runtime.plan_every_ticks.max(1);
                let commands = orch.plan(last_tick);
                publish(&shared, commands, &mut active);
                publish_decisions(&shared, orch.take_decisions(), runtime.decision_buffer);
                lock(&shared.stats).plans += 1;
                *lock(&shared.demand) = Some(orch.demand_snapshot());
                let circuits = orch.drain_circuits();
                if !circuits.is_empty() {
                    write_circuits(&shared, &runtime, circuits, push.as_ref());
                }
            }
            // After the plan's output is published, so a lock-step driver
            // that waits for this sees the commands of every plan its
            // frames crossed.
            shared.frames_processed.fetch_add(1, Ordering::Release);
        }
    }));
    if let Err(panic) = outcome {
        let msg = panic
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| panic.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "worker panicked".into());
        // Do not leave the network driven by a dead controller.
        let clears: Vec<Command> = active
            .iter()
            .map(|&layer| Command::ClearLayerRhythm {
                layer,
                effective_tick: last_tick + margin,
            })
            .collect();
        let mut none = BTreeSet::new();
        publish(&shared, clears, &mut none);
        lock(&shared.stats).last_error = Some(format!("orchestrator stopped: {msg}"));
    }
    lock(&shared.stats).worker_alive = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{
        BoardError, BoardStatus, FpaaSlot, Measurement, RhythmApplied, SimulatedBoard,
        SimulatedBoardConfig,
    };
    use crate::synthetic::{SyntheticConfig, SyntheticNetwork};

    /// Tests pace the producer so the worker sees whole windows; a real
    /// Runner never waits (it just counts the drop).
    fn offer_paced(h: &OrchestratorHandle, frame: ActivityFrame) -> bool {
        for _ in 0..2000 {
            if h.offer(frame.clone()) {
                return true;
            }
            if !h.stats().worker_alive {
                return false;
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        false
    }

    fn wait_until(mut f: impl FnMut() -> bool) -> bool {
        for _ in 0..400 {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn full_queue_drops_and_counts_without_blocking() {
        // A board whose status call blocks keeps the worker busy.
        struct SlowBoard;
        impl FpaaBoard for SlowBoard {
            fn status(&mut self) -> Result<BoardStatus, BoardError> {
                std::thread::sleep(Duration::from_millis(300));
                Err(BoardError::Unreachable("slow".into()))
            }
            fn prepare(&mut self, _: FpaaSlot, _: f64, _: f64) -> Result<(), BoardError> {
                Ok(())
            }
            fn set_rhythm(&mut self, _: FpaaSlot, _: f64) -> Result<RhythmApplied, BoardError> {
                Err(BoardError::Unreachable("slow".into()))
            }
            fn measure(&mut self, _: FpaaSlot, _: f64) -> Result<Measurement, BoardError> {
                Err(BoardError::Unreachable("slow".into()))
            }
            fn describe(&self) -> String {
                "slow".into()
            }
        }
        let h = OrchestratorHandle::spawn(
            OrchestratorConfig::default(),
            Box::new(SlowBoard),
            RuntimeConfig {
                frame_queue: 4,
                plan_every_ticks: 1,
                decision_buffer: 16,
                ..RuntimeConfig::default()
            },
        )
        .unwrap();
        let t0 = std::time::Instant::now();
        let mut accepted = 0;
        for tick in 0..200u64 {
            if h.offer(ActivityFrame {
                tick,
                t_ms: tick as f64,
                dt_ms: 1.0,
                step_ns: None,
                task_score: None,
                layers: vec![],
            }) {
                accepted += 1;
            }
        }
        assert!(
            t0.elapsed() < Duration::from_millis(250),
            "offer must not block"
        );
        let s = h.stats();
        assert_eq!(s.frames_offered, 200);
        assert_eq!(s.frames_dropped, 200 - accepted);
        assert!(s.frames_dropped > 0);
        h.shutdown();
    }

    #[test]
    fn runs_beside_a_network_and_shuts_down() {
        let mut net = SyntheticNetwork::new(&SyntheticConfig {
            layers: 2,
            seed: 4,
            ..Default::default()
        });
        let board = SimulatedBoard::new(SimulatedBoardConfig::default());
        let h = OrchestratorHandle::spawn(
            OrchestratorConfig::default(),
            Box::new(board),
            RuntimeConfig::default(),
        )
        .unwrap();
        let mut applied = 0;
        for _ in 0..12_000 {
            let frame = net.step();
            offer_paced(&h, frame);
            let cmds = h.drain_commands();
            applied += cmds.len();
            net.apply(cmds);
        }
        assert!(wait_until(|| h.stats().plans > 10), "{:?}", h.stats());
        // Drain what the worker decided after the last frame.
        let _ = wait_until(|| !h.drain_decisions().is_empty() || applied > 0);
        let s = h.stats();
        assert!(s.worker_alive);
        assert!(s.commands_emitted > 0, "{s:?}");
        drop(h);
    }

    #[test]
    fn worker_panic_clears_driven_layers_and_is_contained() {
        // A board that panics on its second rhythm write.
        struct PanicBoard(u32);
        impl FpaaBoard for PanicBoard {
            fn status(&mut self) -> Result<BoardStatus, BoardError> {
                Ok(BoardStatus {
                    ready: true,
                    needs_heal: false,
                    primary: None,
                })
            }
            fn prepare(&mut self, _: FpaaSlot, _: f64, _: f64) -> Result<(), BoardError> {
                Ok(())
            }
            fn set_rhythm(&mut self, _: FpaaSlot, hz: f64) -> Result<RhythmApplied, BoardError> {
                self.0 += 1;
                assert!(self.0 < 2, "simulated driver bug");
                Ok(RhythmApplied {
                    requested_hz: hz,
                    expected_hz: hz,
                    write_us: None,
                    config: None,
                })
            }
            fn measure(&mut self, _: FpaaSlot, hz: f64) -> Result<Measurement, BoardError> {
                Ok(Measurement {
                    hz,
                    uncertainty_hz: 0.0,
                    age_ms: 0.0,
                })
            }
            fn describe(&self) -> String {
                "panics".into()
            }
        }
        let mut net = SyntheticNetwork::new(&SyntheticConfig {
            layers: 4,
            seed: 9,
            ..Default::default()
        });
        let h = OrchestratorHandle::spawn(
            OrchestratorConfig::default(),
            Box::new(PanicBoard(0)),
            RuntimeConfig::default(),
        )
        .unwrap();
        let mut all = Vec::new();
        for _ in 0..120_000 {
            if !offer_paced(&h, net.step()) {
                break;
            }
            let cmds = h.drain_commands();
            all.extend(cmds.clone());
            net.apply(cmds);
            if !h.stats().worker_alive {
                break;
            }
        }
        assert!(
            wait_until(|| !h.stats().worker_alive),
            "the FPAA was never used twice"
        );
        all.extend(h.drain_commands());
        let s = h.stats();
        assert!(
            s.last_error
                .as_deref()
                .unwrap_or("")
                .contains("simulated driver bug")
        );
        // Every layer that was ever driven ends cleared.
        let mut state: BTreeMap<u32, bool> = BTreeMap::new();
        for c in &all {
            state.insert(c.layer(), matches!(c, Command::SetLayerRhythm { .. }));
        }
        assert!(state.values().all(|driven| !driven), "{state:?}");
        // The caller is unaffected: offering to a stopped worker returns at
        // once with the frame counted as dropped.
        let before = h.stats().frames_dropped;
        let t0 = std::time::Instant::now();
        for _ in 0..100 {
            let _ = h.offer(net.step());
        }
        assert!(t0.elapsed() < Duration::from_millis(100));
        assert!(h.stats().frames_dropped >= before);
    }
}
