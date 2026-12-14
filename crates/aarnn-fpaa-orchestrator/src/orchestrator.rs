// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The decision loop. Per layer: assess what it needs, select a kernel,
//! command it, let it settle, evaluate a window, evolve the kernel's
//! parameters, reselect now and then. Everything it decides is recorded as
//! [`Decision`]s (the replay source) and every effect on the network is a
//! logical-time-tagged [`Command`].

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::board::{BoardError, BoardLink, FpaaBoard, FpaaSlot};
use crate::catalogue::{
    Catalogue, HardwareShare, KernelId, RHYTHM_AMPLITUDE, RHYTHM_LOG2_RATIO, RHYTHM_PHASE,
};
use crate::evolution::{
    EliteArchive, EsConfig, EsState, Fitness, Judgement, Lineage, LineageEntry,
};
use crate::rng::Rng;
use crate::selection::{
    self, Bandit, Context, Demand, DemandConfig, DemandKind, Selection, SelectionInput, SlotTable,
};
use crate::telemetry::{ActivityFrame, Health, LayerStats, LayerTelemetry, TelemetryConfig};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OrchestratorConfig {
    pub seed: u64,
    pub telemetry: TelemetryConfig,
    pub demand: DemandConfig,
    pub es: EsConfig,
    /// Logical time a change is given before its window is judged.
    pub settle_ms: f64,
    /// Commands take effect this many ticks after the decision, so the
    /// Runner can apply them at a tick boundary it has not passed.
    pub latency_margin_ticks: u64,
    /// Drive amplitude range is (0.02 .. 1) x this, in the Runner's drive
    /// units.
    pub amplitude_max: f64,
    /// Primary fitness pays this per unit of relative amplitude (drive
    /// economy), so the strongest drive is not chosen by default.
    pub drive_penalty: f64,
    pub fpaa_slots: Vec<FpaaSlot>,
    pub one_rhythm_per_chip: bool,
    /// Demanded rhythms the FPAA kernel may serve.
    pub fpaa_reach_hz: (f64, f64),
    /// Band each FPAA oscillator is prepared for; FPAA targets are clamped
    /// into it.
    pub fpaa_band_hz: (f64, f64),
    pub fidelity_tolerance_pct: f64,
    pub prior_sd: f64,
    pub switch_margin: f64,
    /// Evaluations of one kernel before it is reconsidered.
    pub reselect_after: u32,
    pub remeasure_ms: f64,
    pub status_every_ms: f64,
    pub chip_backoff_ms: f64,
    /// Evolve kernel parameters (false: select only, keep start params).
    pub evolve: bool,
    pub max_layers: usize,
    /// Decisions kept in memory (oldest dropped and counted beyond this).
    pub decision_cap: usize,
    /// Keep a provenance record (FPAA bytes, PCB netlist, AARNN portion)
    /// of every viable, validated, functional circuit that beats the best
    /// logged for its context ([`crate::circuit`]).
    pub log_circuits: bool,
}

impl Default for OrchestratorConfig {
    fn default() -> Self {
        Self {
            seed: 1,
            telemetry: TelemetryConfig::default(),
            demand: DemandConfig {
                coherent_threshold: 0.15,
                default_target_hz: 8.0,
            },
            es: EsConfig::default(),
            settle_ms: 300.0,
            latency_margin_ticks: 5,
            amplitude_max: 1.0,
            drive_penalty: 0.1,
            fpaa_slots: (0..4).map(|chip| FpaaSlot { chip, cab: 1 }).collect(),
            one_rhythm_per_chip: true,
            fpaa_reach_hz: (2.0, 100.0),
            fpaa_band_hz: (1.0, 100.0),
            fidelity_tolerance_pct: 2.0,
            prior_sd: 0.5,
            switch_margin: 0.02,
            reselect_after: 6,
            remeasure_ms: 10_000.0,
            status_every_ms: 1000.0,
            chip_backoff_ms: 5000.0,
            evolve: true,
            max_layers: 1024,
            decision_cap: 200_000,
            log_circuits: true,
        }
    }
}

/// Where a rhythm comes from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "substrate")]
pub enum RhythmSource {
    Software,
    /// An analogue oscillator. `freq_hz` of the command is `measured_hz`:
    /// what the chip really produces, not what was asked of it.
    Fpaa {
        chip: usize,
        cab: u8,
        requested_hz: f64,
        measured_hz: f64,
        uncertainty_hz: f64,
    },
}

/// An effect on the network. Each command fully specifies the layer's
/// rhythm, so a newer command for a layer supersedes an older one.
///
/// Runner semantics: apply at the first tick boundary at or after
/// `effective_tick` and log the tick actually used. From then on add
/// `amplitude * sin(2*pi*freq_hz*(t_ms - t_eff_ms)/1000 + phase_rad)` to the
/// layer's drive, where `t_eff_ms` is the logical time of the tick the
/// command was applied at. `staleness_ticks` is how old (in logical ticks)
/// the hardware measurement behind `freq_hz` is at `effective_tick`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "command")]
pub enum Command {
    SetLayerRhythm {
        layer: u32,
        amplitude: f64,
        freq_hz: f64,
        phase_rad: f64,
        source: RhythmSource,
        effective_tick: u64,
        staleness_ticks: u64,
    },
    ClearLayerRhythm {
        layer: u32,
        effective_tick: u64,
    },
}

impl Command {
    pub fn layer(&self) -> u32 {
        match self {
            Self::SetLayerRhythm { layer, .. } | Self::ClearLayerRhythm { layer, .. } => *layer,
        }
    }

    pub fn effective_tick(&self) -> u64 {
        match self {
            Self::SetLayerRhythm { effective_tick, .. }
            | Self::ClearLayerRhythm { effective_tick, .. } => *effective_tick,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionEvent {
    /// A layer was first assessed.
    Assess,
    /// A kernel was (re)selected.
    Select,
    /// A window was judged.
    Evaluate,
    /// A mutant was commanded.
    Mutate,
    Accept,
    Reject,
    /// The hardware failed; the layer moved to software.
    Fallback,
    /// A safety action (saturated layer under drive).
    Safety,
    /// An FPAA rhythm was re-measured and the network told.
    Remeasure,
    /// A layer stopped reporting; its rhythm was cleared.
    Retire,
    /// Board availability changed.
    Board,
    /// A validated, improving FPAA circuit was recorded for provenance.
    CircuitLogged,
}

impl DecisionEvent {
    /// The serialised name (snake case).
    pub fn name(self) -> &'static str {
        match self {
            Self::Assess => "assess",
            Self::Select => "select",
            Self::Evaluate => "evaluate",
            Self::Mutate => "mutate",
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Fallback => "fallback",
            Self::Safety => "safety",
            Self::Remeasure => "remeasure",
            Self::Retire => "retire",
            Self::Board => "board",
            Self::CircuitLogged => "circuit_logged",
        }
    }
}

/// One recorded decision (the replay source). Layer `u32::MAX` is the
/// board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub tick: u64,
    pub layer: u32,
    pub event: DecisionEvent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demand: Option<Demand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<LayerStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<Selection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<KernelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<f64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fitness: Option<Fitness>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<Command>,
    pub reason: String,
}

impl Decision {
    fn new(tick: u64, layer: u32, event: DecisionEvent, reason: impl Into<String>) -> Self {
        Self {
            tick,
            layer,
            event,
            demand: None,
            context: None,
            stats: None,
            selection: None,
            kernel: None,
            params: None,
            fitness: None,
            command: None,
            reason: reason.into(),
        }
    }
}

/// FNV-1a 64 over the JSON lines of `decisions`: equal digests mean the
/// same decisions in the same order.
pub fn decision_digest<'a>(decisions: impl IntoIterator<Item = &'a Decision>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for d in decisions {
        let line = serde_json::to_string(d).unwrap_or_default();
        for b in line.bytes().chain(std::iter::once(b'\n')) {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("fnv1a64:{h:016x}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UnderTest {
    Baseline,
    Parent,
    Mutant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Settling { until: u64 },
    Evaluating { end: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Active {
    freq_hz: f64,
    requested_hz: f64,
    source: RhythmSource,
    /// The CAB configuration behind an FPAA rhythm, when the board said.
    config: Option<crate::board::CabConfig>,
}

#[derive(Debug, Clone)]
struct LayerControl {
    demand: Demand,
    context: Context,
    kernel: KernelId,
    slot: Option<FpaaSlot>,
    es: Option<EsState>,
    phase: Phase,
    under_test: UnderTest,
    evals_since_select: u32,
    active: Option<Active>,
    last_measure_tick: u64,
    first_fitness: Option<f64>,
    evaluations: u64,
    /// The layer wants the FPAA rhythm (its demand is in the FPAA's reach)
    /// but no oscillator could serve it: none free, the board unusable, a
    /// lease refused, or a hardware failure. Not set when selection simply
    /// preferred software.
    fpaa_miss: bool,
}

/// What this node's network wants from FPAAs right now: the body of a
/// demand report (`crate::demand`), and the source of the hardware share
/// of each kernel function.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DemandSnapshot {
    pub tick: u64,
    pub layers_total: u32,
    pub layers_fpaa_served: u32,
    pub layers_wanting_fpaa_unserved: u32,
    /// Hardware kernel -> layer instances wanting it (served or not).
    pub kernels_wanted: BTreeMap<String, u32>,
    /// Hardware kernel -> instances served by hardware out of all instances
    /// of its function on this node.
    pub hardware_share: BTreeMap<String, HardwareShare>,
    /// The boards behind the orchestrator's board, with round trips.
    pub links: Vec<BoardLink>,
}

/// Per-layer summary for reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerSummary {
    pub layer: u32,
    pub demand: Demand,
    pub kernel: KernelId,
    pub slot: Option<FpaaSlot>,
    pub params: Option<Vec<f64>>,
    pub driven_hz: Option<f64>,
    pub parent_fitness: Option<f64>,
    pub first_fitness: Option<f64>,
    pub evaluations: u64,
    pub generations: u32,
    pub accepted: u32,
    pub rejected: u32,
    pub sigma: Option<f64>,
}

pub struct Orchestrator {
    cfg: OrchestratorConfig,
    board: Box<dyn FpaaBoard>,
    rng: Rng,
    catalogue: Catalogue,
    telemetry: BTreeMap<u32, LayerTelemetry>,
    last_seen: BTreeMap<u32, u64>,
    layers: BTreeMap<u32, LayerControl>,
    bandit: Bandit,
    archive: EliteArchive,
    slots: SlotTable,
    lineage: Lineage,
    decisions: Vec<Decision>,
    pub decisions_dropped: u64,
    dt_ms: f64,
    now: u64,
    next_status_tick: u64,
    board_usable: Result<(), String>,
    ignored_layers: u64,
    last_primary: Option<String>,
    /// Best undriven reward seen per context (what a circuit must beat).
    baseline_reward: BTreeMap<Context, f64>,
    /// Best reward of a logged circuit per context, and that circuit's id.
    best_logged: BTreeMap<Context, f64>,
    best_logged_id: BTreeMap<Context, String>,
    circuits: Vec<crate::circuit::CircuitRecord>,
    pub circuits_dropped: u64,
}

impl Orchestrator {
    pub fn new(cfg: OrchestratorConfig, board: Box<dyn FpaaBoard>) -> Self {
        let catalogue = Catalogue::builtin(cfg.amplitude_max, cfg.fpaa_reach_hz);
        let slots = SlotTable::new(cfg.fpaa_slots.clone(), cfg.one_rhythm_per_chip);
        Self {
            rng: Rng::derive(cfg.seed, 0x0C4E),
            catalogue,
            board,
            telemetry: BTreeMap::new(),
            last_seen: BTreeMap::new(),
            layers: BTreeMap::new(),
            bandit: Bandit::default(),
            archive: EliteArchive::default(),
            slots,
            lineage: Lineage::new(100_000),
            decisions: Vec::new(),
            decisions_dropped: 0,
            dt_ms: 0.0,
            now: 0,
            next_status_tick: 0,
            board_usable: Err("board status not read yet".into()),
            ignored_layers: 0,
            last_primary: None,
            baseline_reward: BTreeMap::new(),
            best_logged: BTreeMap::new(),
            best_logged_id: BTreeMap::new(),
            circuits: Vec::new(),
            circuits_dropped: 0,
            cfg,
        }
    }

    pub fn config(&self) -> &OrchestratorConfig {
        &self.cfg
    }

    pub fn catalogue(&self) -> &Catalogue {
        &self.catalogue
    }

    pub fn decisions(&self) -> &[Decision] {
        &self.decisions
    }

    pub fn take_decisions(&mut self) -> Vec<Decision> {
        std::mem::take(&mut self.decisions)
    }

    pub fn lineage(&self) -> impl Iterator<Item = &LineageEntry> {
        self.lineage.entries()
    }

    pub fn archive_len(&self) -> usize {
        self.archive.len()
    }

    pub fn board_description(&self) -> String {
        self.board.describe()
    }

    fn record(&mut self, d: Decision) {
        if self.decisions.len() >= self.cfg.decision_cap {
            self.decisions.remove(0);
            self.decisions_dropped += 1;
        }
        self.decisions.push(d);
    }

    fn ticks(&self, ms: f64) -> u64 {
        if self.dt_ms > 0.0 {
            (ms / self.dt_ms).ceil().max(1.0) as u64
        } else {
            1
        }
    }

    /// Take in one frame of activity.
    pub fn observe(&mut self, frame: &ActivityFrame) {
        if !(frame.dt_ms > 0.0 && frame.dt_ms.is_finite()) {
            return;
        }
        self.dt_ms = frame.dt_ms;
        self.now = self.now.max(frame.tick);
        for lf in &frame.layers {
            if !self.telemetry.contains_key(&lf.layer)
                && self.telemetry.len() >= self.cfg.max_layers
            {
                self.ignored_layers += 1;
                continue;
            }
            self.telemetry
                .entry(lf.layer)
                .or_insert_with(|| LayerTelemetry::new(lf.layer))
                .push(
                    frame.t_ms,
                    frame.dt_ms,
                    lf,
                    frame.task_score,
                    self.cfg.telemetry.window_ms,
                );
            self.last_seen.insert(lf.layer, frame.tick);
        }
    }

    /// Decide what to change at logical tick `now`. Hardware calls (FPAA
    /// writes and measurements) happen here; the returned commands are
    /// ordered by layer.
    pub fn plan(&mut self, now: u64) -> Vec<Command> {
        self.now = self.now.max(now);
        if self.dt_ms <= 0.0 {
            return Vec::new();
        }
        self.refresh_board();
        let mut out = Vec::new();
        let layers: Vec<u32> = self.telemetry.keys().copied().collect();
        let window_ticks = self.ticks(self.cfg.telemetry.window_ms);
        for layer in layers {
            let seen = self.last_seen.get(&layer).copied().unwrap_or(0);
            if self.now.saturating_sub(seen) > window_ticks {
                if let Some(c) = self.retire(layer) {
                    out.push(c);
                }
                continue;
            }
            if let Some(c) = self.step_layer(layer) {
                out.push(c);
            }
        }
        out
    }

    fn refresh_board(&mut self) {
        if self.now < self.next_status_tick {
            return;
        }
        self.next_status_tick = self.now + self.ticks(self.cfg.status_every_ms);
        let usable = match self.board.status() {
            Ok(s) => {
                if s.primary.is_some() {
                    self.last_primary = s.primary.clone();
                }
                s.usable()
            }
            Err(e) => Err(e.to_string()),
        };
        if usable != self.board_usable {
            let mut d = Decision::new(
                self.now,
                u32::MAX,
                DecisionEvent::Board,
                match &usable {
                    Ok(()) => format!("{}: usable", self.board.describe()),
                    Err(r) => format!("{}: {r}", self.board.describe()),
                },
            );
            d.kernel = Some(KernelId::FpaaRhythm);
            self.record(d);
            self.board_usable = usable.clone();
            self.catalogue.set_fpaa_available(usable.clone());
        }
        // After the status call: a pool discovers and numbers its boards
        // there.
        self.refresh_inventory();
        if self.board_usable.is_err() {
            // Move every hardware rhythm to software.
            let fpaa_layers: Vec<u32> = self
                .layers
                .iter()
                .filter(|(_, c)| c.kernel == KernelId::FpaaRhythm)
                .map(|(l, _)| *l)
                .collect();
            for layer in fpaa_layers {
                let reason = self.board_usable.clone().err().unwrap_or_default();
                self.fallback_to_software(layer, &reason);
            }
        }
    }

    /// Take in the board's offered slots when they changed (a pool's boards
    /// joined, left or were re-ranked). Layers whose slot is gone move to
    /// software; a change of the slot set is recorded.
    fn refresh_inventory(&mut self) {
        let Some(offers) = self.board.inventory() else {
            return;
        };
        let before: Vec<FpaaSlot> = self.slots.slots().to_vec();
        let displaced = self.slots.update(&offers);
        let after: Vec<FpaaSlot> = self.slots.slots().to_vec();
        if before == after {
            return;
        }
        let mut boards: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for slot in &after {
            // Ranks follow measured round trips, so they stay out of the
            // log (the decisions must not depend on network jitter).
            let key = match self.board.locate(slot.chip) {
                Some(l) => format!("{} on {}", l.board_id, l.host),
                None => self.board.describe(),
            };
            boards.entry(key).or_default().push(slot.chip);
        }
        let map: Vec<String> = boards
            .iter()
            .map(|(board, chips)| format!("chips {chips:?}: {board}"))
            .collect();
        let mut d = Decision::new(
            self.now,
            u32::MAX,
            DecisionEvent::Board,
            format!(
                "inventory: {} slots ({} before); {}",
                after.len(),
                before.len(),
                if map.is_empty() {
                    "none".to_string()
                } else {
                    map.join("; ")
                }
            ),
        );
        d.kernel = Some(KernelId::FpaaRhythm);
        self.record(d);
        for layer in displaced {
            self.fallback_to_software(layer, "its FPAA board left the pool");
        }
    }

    /// Free the layer's FPAA slot, and tell the board (a remote board gives
    /// its lease back).
    fn release_slot(&mut self, layer: u32) {
        if let Some(slot) = self.slots.slot_of(layer) {
            self.slots.release(layer);
            self.board.release(slot);
        }
    }

    /// Back a chip off after a failed write or measurement; the slots on it
    /// are freed (and their leases given back).
    fn fail_chip(&mut self, chip: usize) {
        let owners = self.slots.owners_on_chip(chip);
        self.slots
            .fail_chip(chip, self.now, self.ticks(self.cfg.chip_backoff_ms));
        for (slot, _) in owners {
            self.board.release(slot);
        }
    }

    /// Ticks a measurement `age_ms` old spans.
    fn age_ticks(&self, age_ms: f64) -> u64 {
        if age_ms > 0.0 && age_ms.is_finite() && self.dt_ms > 0.0 {
            (age_ms / self.dt_ms).ceil() as u64
        } else {
            0
        }
    }

    /// The layer wants the FPAA rhythm: something to drive, inside the
    /// FPAA's reach.
    fn fpaa_eligible(&self, demand: &Demand) -> bool {
        let (lo, hi) = self.cfg.fpaa_reach_hz;
        demand.kind != DemandKind::Calm && demand.base_hz >= lo && demand.base_hz <= hi
    }

    /// What the network wants from FPAAs now (see [`DemandSnapshot`]).
    pub fn demand_snapshot(&self) -> DemandSnapshot {
        let mut served = 0u32;
        let mut unserved = 0u32;
        let mut software_rhythm = 0u32;
        for c in self.layers.values() {
            match c.kernel {
                KernelId::FpaaRhythm if c.slot.is_some() => served += 1,
                KernelId::SoftwareRhythm => software_rhythm += 1,
                _ => {}
            }
            if c.fpaa_miss && c.kernel != KernelId::FpaaRhythm && self.fpaa_eligible(&c.demand) {
                unserved += 1;
            }
        }
        let fpaa = KernelId::FpaaRhythm.id().to_string();
        let mut kernels_wanted = BTreeMap::new();
        kernels_wanted.insert(fpaa.clone(), served + unserved);
        let mut hardware_share = BTreeMap::new();
        hardware_share.insert(fpaa, HardwareShare::new(served, served + software_rhythm));
        DemandSnapshot {
            tick: self.now,
            layers_total: self.layers.len() as u32,
            layers_fpaa_served: served,
            layers_wanting_fpaa_unserved: unserved,
            kernels_wanted,
            hardware_share,
            links: self.board.links(),
        }
    }

    fn retire(&mut self, layer: u32) -> Option<Command> {
        self.telemetry.remove(&layer);
        self.last_seen.remove(&layer);
        self.release_slot(layer);
        let control = self.layers.remove(&layer)?;
        let cmd = control.active.map(|_| Command::ClearLayerRhythm {
            layer,
            effective_tick: self.now + self.cfg.latency_margin_ticks,
        });
        let mut d = Decision::new(
            self.now,
            layer,
            DecisionEvent::Retire,
            "layer stopped reporting",
        );
        d.command = cmd.clone();
        self.record(d);
        cmd
    }

    fn step_layer(&mut self, layer: u32) -> Option<Command> {
        if !self.layers.contains_key(&layer) {
            return self.first_assessment(layer);
        }
        let control = self.layers.get(&layer)?;
        let mut cmd = None;
        match control.phase {
            Phase::Settling { until } => {
                if self.now >= until {
                    let end = self.now + self.ticks(self.cfg.telemetry.window_ms);
                    if let Some(c) = self.layers.get_mut(&layer) {
                        c.phase = Phase::Evaluating { end };
                    }
                }
            }
            Phase::Evaluating { end } => {
                if self.now >= end {
                    cmd = self.end_of_window(layer);
                }
            }
        }
        if cmd.is_none() {
            cmd = self.maybe_remeasure(layer);
        }
        cmd
    }

    fn first_assessment(&mut self, layer: u32) -> Option<Command> {
        let stats = self.telemetry.get(&layer)?.stats(&self.cfg.telemetry)?;
        let demand = selection::assess(&stats, &self.cfg.demand);
        let context = Context::of(&demand, stats.cells);
        // The warm-up window was undriven: it is a baseline measurement.
        let fitness = self.fitness(&stats, layer, None, 0.0);
        self.bandit
            .observe(context, KernelId::NoDrive, fitness.reward());
        let mut d = Decision::new(self.now, layer, DecisionEvent::Assess, "first full window");
        d.demand = Some(demand);
        d.context = Some(context);
        d.stats = Some(stats);
        d.fitness = Some(fitness);
        self.record(d);
        self.layers.insert(
            layer,
            LayerControl {
                demand,
                context,
                kernel: KernelId::NoDrive,
                slot: None,
                es: None,
                phase: Phase::Settling { until: self.now },
                under_test: UnderTest::Baseline,
                evals_since_select: 0,
                active: None,
                last_measure_tick: self.now,
                first_fitness: None,
                evaluations: 0,
                fpaa_miss: false,
            },
        );
        self.reselect(layer, "first selection")
    }

    /// Primary fitness of a window (see the crate README).
    fn fitness(
        &self,
        stats: &LayerStats,
        layer: u32,
        driven_hz: Option<f64>,
        amplitude: f64,
    ) -> Fitness {
        let rel_amp = if self.cfg.amplitude_max > 0.0 {
            amplitude / self.cfg.amplitude_max
        } else {
            0.0
        };
        let primary = match stats.task_slope {
            Some(slope) => slope,
            None => {
                let coherence = match driven_hz {
                    Some(f) => self
                        .telemetry
                        .get(&layer)
                        .map(|t| t.concentration_at(f))
                        .unwrap_or(0.0),
                    None => stats.concentration,
                };
                coherence - self.cfg.drive_penalty * rel_amp
            }
        };
        Fitness {
            health: stats.health,
            primary,
            cost: rel_amp,
        }
    }

    fn end_of_window(&mut self, layer: u32) -> Option<Command> {
        let Some(stats) = self
            .telemetry
            .get(&layer)
            .and_then(|t| t.stats(&self.cfg.telemetry))
        else {
            // The window was cut (sampling changed): evaluate again.
            let end = self.now + self.ticks(self.cfg.telemetry.window_ms);
            if let Some(c) = self.layers.get_mut(&layer) {
                c.phase = Phase::Evaluating { end };
            }
            return None;
        };
        let control = self.layers.get(&layer)?.clone();
        let params = control.es.as_ref().map(|es| match control.under_test {
            UnderTest::Mutant => es.mutant.clone().unwrap_or_else(|| es.parent.clone()),
            _ => es.parent.clone(),
        });
        let amplitude = params.as_ref().map(|p| p[RHYTHM_AMPLITUDE]).unwrap_or(0.0);
        let fitness = self.fitness(&stats, layer, control.active.map(|a| a.freq_hz), amplitude);
        self.bandit
            .observe(control.context, control.kernel, fitness.reward());
        let mut d = Decision::new(
            self.now,
            layer,
            DecisionEvent::Evaluate,
            format!("{:?} window", control.under_test).to_lowercase(),
        );
        d.kernel = Some(control.kernel);
        d.params = params.clone();
        d.fitness = Some(fitness);
        d.stats = Some(stats.clone());
        self.record(d);

        let es_cfg = self.cfg.es;
        let evolve = self.cfg.evolve;
        let mut cmd = None;
        let mut next = UnderTest::Parent;
        {
            let c = self.layers.get_mut(&layer)?;
            c.evals_since_select += 1;
            c.evaluations += 1;
            if c.first_fitness.is_none() {
                c.first_fitness = Some(fitness.primary);
            }
        }
        match control.under_test {
            UnderTest::Baseline => {
                // Undriven: refresh what the layer needs.
                let demand = selection::assess(&stats, &self.cfg.demand);
                let context = Context::of(&demand, stats.cells);
                if let Some(c) = self.layers.get_mut(&layer) {
                    c.demand = demand;
                    c.context = context;
                }
                let reward = fitness.reward();
                self.baseline_reward
                    .entry(context)
                    .and_modify(|b| *b = b.max(reward))
                    .or_insert(reward);
                next = UnderTest::Baseline;
            }
            UnderTest::Parent => {
                let mut safety = None;
                let mut safety_reason = "";
                if let Some(c) = self.layers.get_mut(&layer)
                    && let Some(es) = c.es.as_mut()
                {
                    es.record_parent(&fitness);
                    let amplitude = es.parent[RHYTHM_AMPLITUDE];
                    if stats.health == Health::Saturated {
                        // Drive is overdriving the layer: halve it now
                        // rather than wait for evolution to find out.
                        es.parent[RHYTHM_AMPLITUDE] =
                            (amplitude * 0.5).max(0.02 * self.cfg.amplitude_max);
                        es.parent_fitness = Default::default();
                        es.parent_health = None;
                        safety = Some(es.parent.clone());
                        safety_reason = "saturated under drive: amplitude halved";
                    } else if stats.health == Health::Silent && amplitude < self.cfg.amplitude_max {
                        // The layer fell silent under too weak a drive (the
                        // drive penalty walked it below the waking threshold,
                        // or the network changed): double it now. Below the
                        // threshold every amplitude scores "silent", so
                        // evolution alone would not find the way back.
                        es.parent[RHYTHM_AMPLITUDE] = (amplitude * 2.0).min(self.cfg.amplitude_max);
                        es.parent_fitness = Default::default();
                        es.parent_health = None;
                        safety = Some(es.parent.clone());
                        safety_reason = "silent under drive: amplitude doubled";
                    } else {
                        let mean = es.parent_fitness.mean;
                        let p = es.parent.clone();
                        self.archive.offer(c.context, c.kernel, &p, mean);
                    }
                }
                if safety.is_none() {
                    self.maybe_log_circuit(layer, &fitness, "validated_parent");
                }
                if let Some(p) = safety {
                    cmd = self.command_rhythm(layer, &p);
                    let mut d =
                        Decision::new(self.now, layer, DecisionEvent::Safety, safety_reason);
                    d.params = Some(p);
                    d.command = cmd.clone();
                    self.record(d);
                    next = UnderTest::Parent;
                } else if evolve {
                    next = UnderTest::Mutant;
                }
            }
            UnderTest::Mutant => {
                let (judgement, entry) = {
                    let c = self.layers.get_mut(&layer)?;
                    let kernel = c.kernel;
                    let context = c.context;
                    let es = c.es.as_mut()?;
                    let parent_before = es.parent.clone();
                    let parent_mean = es.parent_fitness.mean;
                    let mutant = es.mutant.clone().unwrap_or_default();
                    let j = es.judge(&fitness, &es_cfg);
                    if j == Judgement::Accepted {
                        let p = es.parent.clone();
                        self.archive.offer(context, kernel, &p, fitness.primary);
                    }
                    (
                        j,
                        LineageEntry {
                            tick: self.now,
                            layer,
                            kernel,
                            generation: es.generation,
                            parent: parent_before,
                            mutant,
                            parent_mean,
                            mutant_fitness: fitness,
                            judgement: j,
                            sigma: es.sigma,
                        },
                    )
                };
                let parent = entry.parent.clone();
                let mutant = entry.mutant.clone();
                self.lineage.push(entry);
                let mut d = Decision::new(
                    self.now,
                    layer,
                    if judgement == Judgement::Accepted {
                        DecisionEvent::Accept
                    } else {
                        DecisionEvent::Reject
                    },
                    "mutant judged against parent",
                );
                d.kernel = Some(control.kernel);
                d.fitness = Some(fitness);
                if judgement == Judgement::Accepted {
                    d.params = Some(mutant);
                    next = UnderTest::Mutant;
                    self.maybe_log_circuit(layer, &fitness, "accepted_mutant");
                } else {
                    // Back to the parent, and measure it again.
                    cmd = self.command_rhythm(layer, &parent);
                    d.params = Some(parent);
                    d.command = cmd.clone();
                    next = UnderTest::Parent;
                }
                self.record(d);
                if !evolve {
                    next = UnderTest::Parent;
                }
            }
        }

        let reselect_due = self
            .layers
            .get(&layer)
            .is_some_and(|c| c.evals_since_select >= self.cfg.reselect_after);
        if reselect_due && cmd.is_none() {
            if let Some(c) = self.layers.get_mut(&layer) {
                c.under_test = if c.es.is_some() {
                    if let Some(es) = c.es.as_mut() {
                        es.mutant = None;
                    }
                    UnderTest::Parent
                } else {
                    UnderTest::Baseline
                };
            }
            return self.reselect(layer, "periodic reselection");
        }
        if next == UnderTest::Mutant && cmd.is_none() {
            let ranges = self
                .catalogue
                .get(control.kernel)
                .map(|k| k.params.clone())
                .unwrap_or_default();
            let mutant = {
                let c = self.layers.get_mut(&layer)?;
                let es = c.es.as_mut()?;
                es.propose(&ranges, &mut self.rng)
            };
            cmd = self.command_rhythm(layer, &mutant);
            let mut d = Decision::new(self.now, layer, DecisionEvent::Mutate, "evolution step");
            d.kernel = self.layers.get(&layer).map(|c| c.kernel);
            d.params = Some(mutant);
            d.command = cmd.clone();
            self.record(d);
        }
        let changed = cmd.is_some();
        let settle = self.ticks(self.cfg.settle_ms);
        let window = self.ticks(self.cfg.telemetry.window_ms);
        if let Some(c) = self.layers.get_mut(&layer) {
            // A fallback inside command_rhythm may have changed the kernel;
            // keep the plan consistent with what is now under test.
            c.under_test = if c.es.is_some() {
                next
            } else {
                UnderTest::Baseline
            };
            c.phase = if changed {
                Phase::Settling {
                    until: self.now + settle,
                }
            } else {
                Phase::Evaluating {
                    end: self.now + window,
                }
            };
        }
        cmd
    }

    fn reselect(&mut self, layer: u32, why: &str) -> Option<Command> {
        let control = self.layers.get(&layer)?.clone();
        let input = SelectionInput {
            catalogue: &self.catalogue,
            demand: control.demand,
            context: control.context,
            bandit: &self.bandit,
            slots: &self.slots,
            layer,
            now: self.now,
            current: (control.evaluations > 0 || control.active.is_some())
                .then_some(control.kernel),
            fpaa_reach_hz: self.cfg.fpaa_reach_hz,
            fidelity_tolerance_pct: self.cfg.fidelity_tolerance_pct,
            prior_sd: self.cfg.prior_sd,
            noise_floor: self.cfg.es.noise_floor,
            switch_margin: self.cfg.switch_margin,
            hardware_board: self.board.is_hardware(),
        };
        let sel = selection::select(&input, &mut self.rng);
        let chosen = sel.chosen;
        // FPAA wanted but not servable for capacity or availability (not
        // because selection preferred software).
        let fpaa_rejected = sel.candidates.iter().any(|c| {
            c.kernel == KernelId::FpaaRhythm
                && matches!(c.verdict, selection::Verdict::Rejected { .. })
        });
        let fpaa_down = !self
            .catalogue
            .get(KernelId::FpaaRhythm)
            .is_some_and(|k| k.status.available());
        let no_slot =
            self.slots.slot_of(layer).is_none() && self.slots.free_slot(self.now).is_none();
        let capacity_miss =
            self.fpaa_eligible(&control.demand) && fpaa_rejected && (fpaa_down || no_slot);
        let mut d = Decision::new(self.now, layer, DecisionEvent::Select, why);
        d.demand = Some(control.demand);
        d.context = Some(control.context);
        d.kernel = Some(chosen);
        d.selection = Some(sel.clone());

        let same = chosen == control.kernel && control.active.is_some() == chosen.is_rhythm();
        let mut cmd = None;
        if same {
            if let Some(c) = self.layers.get_mut(&layer) {
                c.evals_since_select = 0;
                c.fpaa_miss = capacity_miss && c.kernel != KernelId::FpaaRhythm;
            }
        } else {
            // Release hardware the layer no longer needs.
            if control.kernel == KernelId::FpaaRhythm && chosen != KernelId::FpaaRhythm {
                self.release_slot(layer);
            }
            let start = if chosen.is_rhythm() {
                let ranges = self
                    .catalogue
                    .get(chosen)
                    .map(|k| k.params.clone())
                    .unwrap_or_default();
                let p = control
                    .es
                    .as_ref()
                    .map(|es| es.parent.clone())
                    .or_else(|| {
                        self.archive
                            .starting_point(control.context, chosen)
                            .map(|(p, _)| p)
                    })
                    .unwrap_or_else(|| {
                        let mut p: Vec<f64> = ranges.iter().map(|r| r.default).collect();
                        // A silent layer gives no gradient below its waking
                        // threshold (every weaker drive scores "silent"), so a
                        // wake demand starts at full strength and the drive
                        // penalty walks it down to the least that keeps the
                        // layer healthy.
                        if control.context.kind == crate::selection::DemandKind::Drive
                            && let (Some(v), Some(r)) =
                                (p.get_mut(RHYTHM_AMPLITUDE), ranges.get(RHYTHM_AMPLITUDE))
                        {
                            *v = r.max;
                        }
                        p
                    });
                Some(p)
            } else {
                None
            };
            let old_slot = self.slots.slot_of(layer);
            let slot = if chosen == KernelId::FpaaRhythm {
                sel.slot.filter(|s| self.slots.assign(*s, layer, self.now))
            } else {
                None
            };
            if let (Some(old), Some(new)) = (old_slot, slot)
                && old != new
            {
                self.board.release(old);
            }
            let assign_failed = chosen == KernelId::FpaaRhythm && slot.is_none();
            let chosen = if assign_failed {
                KernelId::SoftwareRhythm
            } else {
                chosen
            };
            if let Some(c) = self.layers.get_mut(&layer) {
                c.kernel = chosen;
                c.slot = slot;
                c.evals_since_select = 0;
                c.fpaa_miss = chosen != KernelId::FpaaRhythm && (capacity_miss || assign_failed);
                c.es = start.clone().map(|p| {
                    // Keep the step size when only the substrate changes.
                    let mut es = EsState::new(p, &self.cfg.es);
                    if let Some(old) = &control.es {
                        es.sigma = old.sigma;
                    }
                    es
                });
                c.under_test = if start.is_some() {
                    UnderTest::Parent
                } else {
                    UnderTest::Baseline
                };
            }
            cmd = match start {
                Some(p) => self.command_rhythm(layer, &p),
                None => {
                    let had = control.active.is_some();
                    if let Some(c) = self.layers.get_mut(&layer) {
                        c.active = None;
                    }
                    had.then(|| Command::ClearLayerRhythm {
                        layer,
                        effective_tick: self.now + self.cfg.latency_margin_ticks,
                    })
                }
            };
            d.params = self
                .layers
                .get(&layer)
                .and_then(|c| c.es.as_ref().map(|es| es.parent.clone()));
            // The kernel actually in force (an FPAA choice without a slot,
            // or a failed write, ends in software).
            d.kernel = self.layers.get(&layer).map(|c| c.kernel);
        }
        d.command = cmd.clone();
        self.record(d);
        let settle = self.ticks(self.cfg.settle_ms);
        let window = self.ticks(self.cfg.telemetry.window_ms);
        if let Some(c) = self.layers.get_mut(&layer) {
            c.phase = if cmd.is_some() {
                Phase::Settling {
                    until: self.now + settle,
                }
            } else {
                Phase::Evaluating {
                    end: self.now + window,
                }
            };
        }
        cmd
    }

    /// Target frequency of a rhythm with these parameters for this layer.
    fn target_hz(&self, control: &LayerControl, params: &[f64]) -> f64 {
        let raw = control.demand.base_hz * params[RHYTHM_LOG2_RATIO].exp2();
        let nyquist = if self.dt_ms > 0.0 {
            0.45 * 1000.0 / self.dt_ms
        } else {
            f64::INFINITY
        };
        match control.kernel {
            KernelId::FpaaRhythm => raw.clamp(self.cfg.fpaa_band_hz.0, self.cfg.fpaa_band_hz.1),
            _ => raw.clamp(0.1, nyquist.min(self.cfg.telemetry.f_max_hz.max(1.0) * 2.0)),
        }
    }

    /// Command the layer's rhythm to `params`. For an FPAA rhythm this
    /// writes the oscillator and measures it; on a hardware error the layer
    /// falls back to the software rhythm with the same parameters.
    fn command_rhythm(&mut self, layer: u32, params: &[f64]) -> Option<Command> {
        let control = self.layers.get(&layer)?.clone();
        if !control.kernel.is_rhythm() || params.len() <= RHYTHM_PHASE {
            return None;
        }
        let requested = self.target_hz(&control, params);
        let effective_tick = self.now + self.cfg.latency_margin_ticks;
        let mut config = None;
        let mut age_ms = 0.0;
        let source = if control.kernel == KernelId::FpaaRhythm {
            let slot = control.slot?;
            match self.fpaa_write_and_measure(slot, requested) {
                Ok((src, cab_config, age)) => {
                    config = cab_config;
                    age_ms = age;
                    src
                }
                Err(e) => {
                    self.fail_chip(slot.chip);
                    self.fallback_to_software(layer, &e.to_string());
                    return self.command_rhythm(layer, params);
                }
            }
        } else {
            RhythmSource::Software
        };
        let freq_hz = match source {
            RhythmSource::Fpaa { measured_hz, .. } => measured_hz,
            RhythmSource::Software => requested,
        };
        if let Some(c) = self.layers.get_mut(&layer) {
            c.active = Some(Active {
                freq_hz,
                requested_hz: requested,
                source,
                config,
            });
            if matches!(source, RhythmSource::Fpaa { .. }) {
                c.last_measure_tick = self.now;
            }
        }
        Some(Command::SetLayerRhythm {
            layer,
            amplitude: params[RHYTHM_AMPLITUDE],
            freq_hz,
            phase_rad: params[RHYTHM_PHASE],
            source,
            effective_tick,
            // The measurement was taken at logical tick `now`, and a remote
            // one was already `age_ms` old when it arrived.
            staleness_ticks: effective_tick - self.now + self.age_ticks(age_ms),
        })
    }

    fn fpaa_write_and_measure(
        &mut self,
        slot: FpaaSlot,
        hz: f64,
    ) -> Result<(RhythmSource, Option<crate::board::CabConfig>, f64), BoardError> {
        self.board
            .prepare(slot, self.cfg.fpaa_band_hz.0, self.cfg.fpaa_band_hz.1)?;
        let applied = self.board.set_rhythm(slot, hz)?;
        let m = self.board.measure(slot, hz)?;
        self.slots.chip_ok(slot.chip);
        Ok((
            RhythmSource::Fpaa {
                chip: slot.chip,
                cab: slot.cab,
                requested_hz: hz,
                measured_hz: m.hz,
                uncertainty_hz: m.uncertainty_hz,
            },
            applied.config,
            m.age_ms,
        ))
    }

    /// Records a circuit for provenance when it is viable (the board took
    /// it and reported its configuration), validated (measured within the
    /// fidelity tolerance), functional (the layer was healthy) and more
    /// optimal (its reward beats the best logged in its context, or the
    /// undriven baseline, by the switch margin).
    fn maybe_log_circuit(&mut self, layer: u32, fitness: &Fitness, event: &str) {
        use crate::circuit;
        if !self.cfg.log_circuits || !fitness.health.ok() {
            return;
        }
        let Some(c) = self.layers.get(&layer) else {
            return;
        };
        if c.kernel != KernelId::FpaaRhythm {
            return;
        }
        let Some(active) = c.active else {
            return;
        };
        let RhythmSource::Fpaa {
            chip,
            cab,
            requested_hz,
            measured_hz,
            uncertainty_hz,
        } = active.source
        else {
            return;
        };
        let Some(config) = active.config else {
            return;
        };
        let error_pct = 100.0 * (measured_hz / requested_hz - 1.0);
        if error_pct.is_nan() || error_pct.abs() > self.cfg.fidelity_tolerance_pct {
            return;
        }
        let reward = fitness.reward();
        let previous_best = self.best_logged.get(&c.context).copied();
        let baseline = self.baseline_reward.get(&c.context).copied();
        let Some(bar) = previous_best.or(baseline) else {
            // Nothing measured to be more optimal than.
            return;
        };
        let margin = self.cfg.switch_margin;
        if reward <= bar + margin {
            return;
        }
        let context = c.context;
        let demand = c.demand;
        let params =
            c.es.as_ref()
                .map(|es| es.parent.clone())
                .unwrap_or_default();
        self.best_logged.insert(context, reward);
        // A pool numbers chips across boards: the record names the board
        // and that board's own chip, so it can be rebuilt there.
        let location = self.board.locate(chip);
        let local_chip = location.as_ref().map_or(chip, |l| l.local_chip);
        let id = match &location {
            Some(l) => format!(
                "{}-{}",
                circuit::id_safe(&l.board_id),
                crate::circuit::config_id(local_chip, cab, &config)
            ),
            None => crate::circuit::config_id(chip, cab, &config),
        };
        if self.best_logged_id.get(&context) == Some(&id) {
            // The same circuit scoring higher (the network adapted around
            // it) raises the bar; only a different circuit is a new record.
            return;
        }
        self.best_logged_id.insert(context, id.clone());

        let demand_name = serde_json::to_value(demand.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| format!("{:?}", demand.kind).to_lowercase());
        let kernel_name = serde_json::to_value(KernelId::FpaaRhythm)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "fpaa_rhythm".into());
        let hardware = location
            .as_ref()
            .map_or_else(|| self.board.is_hardware(), |l| l.hardware);
        let on_board = location
            .as_ref()
            .map(|l| format!(" on board {} ({})", l.board_id, l.host))
            .unwrap_or_default();
        let chip = local_chip;
        let f_cab = config.f_cab_hz;
        let title = format!(
            "{measured_hz:.4} Hz quadrature sine oscillator, AN231E04 chip {chip} CAB {cab}{on_board}, \
             for AARNN layer {layer} ({demand_name})"
        );
        let spice = f_cab.and_then(|f| circuit::oscillator_circuit(&config, f, &title));
        let description = format!(
            "Switched-capacitor two-integrator quadrature sine oscillator in CAB {cab} of FPAA \
             chip {chip} (codes {:?}, f_CAB {}), {} at {measured_hz:.4} Hz +/- \
             {uncertainty_hz:.4} Hz for a requested {requested_hz:.4} Hz ({error_pct:+.3} %). \
             It drives AARNN hidden layer {layer} through the layer-rhythm field events \
             (amplitude {:.4}, phase {:.3} rad) and raised the layer's window reward to \
             {reward:.4} from {bar:.4} ({event}). {}",
            config.caps,
            f_cab.map_or("unknown".to_string(), |f| format!("{f:.3} Hz")),
            if hardware {
                "measured on the chip"
            } else {
                "SIMULATED board value"
            },
            params.get(RHYTHM_AMPLITUDE).copied().unwrap_or(f64::NAN),
            params.get(RHYTHM_PHASE).copied().unwrap_or(0.0),
            if spice.is_some() {
                "The PCB equivalent (SPICE) keeps every capacitor ratio and the CAB clock, so it \
                 runs at the same frequency."
            } else {
                "No PCB netlist: the board did not report the CAB clock."
            }
        );
        let record = circuit::CircuitRecord {
            schema: circuit::SCHEMA,
            id,
            substrate: if hardware {
                circuit::Substrate::FpaaHardware
            } else {
                circuit::Substrate::FpaaSimulated
            },
            board: location
                .as_ref()
                .map_or_else(|| self.board.describe(), |l| l.description.clone()),
            logged_unix_s: 0.0,
            title,
            description,
            fpaa: {
                let primary = location
                    .as_ref()
                    .and_then(|l| l.primary.clone())
                    .or_else(|| self.last_primary.clone());
                let mut r = circuit::reproduction(chip, cab, &config, primary);
                r.board_id = location.as_ref().map(|l| l.board_id.clone());
                r.host = location.as_ref().map(|l| l.host.clone());
                r
            },
            behaviour: circuit::Behaviour {
                requested_hz,
                predicted_hz: f_cab.and_then(|f| circuit::predicted_hz(&config.caps, f)),
                measured_hz,
                uncertainty_hz,
                error_vs_requested_pct: error_pct,
                tolerance_pct: self.cfg.fidelity_tolerance_pct,
            },
            aarnn: circuit::AarnnPortion {
                layer,
                kernel: kernel_name,
                portion: circuit::portion_for(&demand_name, layer),
                runner_interface: format!(
                    "src/field_events.rs LayerRhythm of hidden layer {layer} (field kinds \
                     LayerRhythmFrequencyHz = measured frequency, LayerRhythmAmplitude, \
                     LayerRhythmPhase), added to the layer's membranes in the Runner's input \
                     phase as amplitude * sin(2 pi f t + phase) * dt"
                ),
                demand: demand_name,
                context: format!("{context:?}"),
                amplitude: params.get(RHYTHM_AMPLITUDE).copied().unwrap_or(f64::NAN),
                phase_rad: params.get(RHYTHM_PHASE).copied().unwrap_or(0.0),
                log2_ratio: params.get(RHYTHM_LOG2_RATIO).copied().unwrap_or(0.0),
            },
            evidence: circuit::Evidence {
                event: event.into(),
                tick: self.now,
                fitness: *fitness,
                reward,
                previous_best,
                baseline_reward: baseline,
                margin,
            },
            spice,
            spice_check: None,
            // The runtime gives the record its global id and origin when
            // it is written (the decision log keeps this local id).
            origin: None,
            interwoven: None,
        };
        let mut d = Decision::new(
            self.now,
            layer,
            DecisionEvent::CircuitLogged,
            format!("{}: {}", record.id, record.title),
        );
        d.kernel = Some(KernelId::FpaaRhythm);
        d.fitness = Some(*fitness);
        self.record(d);
        if self.circuits.len() >= 1024 {
            self.circuits.remove(0);
            self.circuits_dropped += 1;
        }
        self.circuits.push(record);
    }

    /// Circuit records made since the last call, oldest first.
    pub fn drain_circuits(&mut self) -> Vec<crate::circuit::CircuitRecord> {
        std::mem::take(&mut self.circuits)
    }

    fn fallback_to_software(&mut self, layer: u32, reason: &str) {
        self.release_slot(layer);
        if let Some(c) = self.layers.get_mut(&layer) {
            if c.kernel != KernelId::FpaaRhythm {
                return;
            }
            c.kernel = KernelId::SoftwareRhythm;
            c.slot = None;
            c.evals_since_select = 0;
            c.fpaa_miss = true;
        }
        let mut d = Decision::new(
            self.now,
            layer,
            DecisionEvent::Fallback,
            format!("FPAA rhythm moved to software: {reason}"),
        );
        d.kernel = Some(KernelId::SoftwareRhythm);
        self.record(d);
    }

    fn maybe_remeasure(&mut self, layer: u32) -> Option<Command> {
        let control = self.layers.get(&layer)?.clone();
        let active = control.active?;
        let RhythmSource::Fpaa {
            chip,
            cab,
            measured_hz,
            ..
        } = active.source
        else {
            return None;
        };
        if self.now < control.last_measure_tick + self.ticks(self.cfg.remeasure_ms) {
            return None;
        }
        if let Some(c) = self.layers.get_mut(&layer) {
            c.last_measure_tick = self.now;
        }
        let m = match self
            .board
            .measure(FpaaSlot { chip, cab }, active.requested_hz)
        {
            Ok(m) => m,
            Err(e) => {
                self.fail_chip(chip);
                self.fallback_to_software(layer, &e.to_string());
                let params = control.es.as_ref()?.parent.clone();
                return self.command_rhythm(layer, &params);
            }
        };
        if (m.hz - measured_hz).abs() <= 2.0 * m.uncertainty_hz {
            return None;
        }
        let es = control.es.as_ref()?;
        let params = match control.under_test {
            UnderTest::Mutant => es.mutant.clone().unwrap_or_else(|| es.parent.clone()),
            _ => es.parent.clone(),
        };
        let effective_tick = self.now + self.cfg.latency_margin_ticks;
        let source = RhythmSource::Fpaa {
            chip,
            cab,
            requested_hz: active.requested_hz,
            measured_hz: m.hz,
            uncertainty_hz: m.uncertainty_hz,
        };
        if let Some(c) = self.layers.get_mut(&layer) {
            c.active = Some(Active {
                freq_hz: m.hz,
                requested_hz: active.requested_hz,
                source,
                config: active.config,
            });
        }
        let cmd = Command::SetLayerRhythm {
            layer,
            amplitude: params[RHYTHM_AMPLITUDE],
            freq_hz: m.hz,
            phase_rad: params[RHYTHM_PHASE],
            source,
            effective_tick,
            staleness_ticks: effective_tick - self.now + self.age_ticks(m.age_ms),
        };
        let mut d = Decision::new(
            self.now,
            layer,
            DecisionEvent::Remeasure,
            format!("oscillator moved {measured_hz:.4} -> {:.4} Hz", m.hz),
        );
        d.command = Some(cmd.clone());
        self.record(d);
        Some(cmd)
    }

    /// Current state of every layer.
    pub fn summaries(&self) -> Vec<LayerSummary> {
        self.layers
            .iter()
            .map(|(layer, c)| LayerSummary {
                layer: *layer,
                demand: c.demand,
                kernel: c.kernel,
                slot: c.slot,
                params: c.es.as_ref().map(|es| es.parent.clone()),
                driven_hz: c.active.map(|a| a.freq_hz),
                parent_fitness: c
                    .es
                    .as_ref()
                    .filter(|es| es.parent_fitness.n > 0)
                    .map(|es| es.parent_fitness.mean),
                first_fitness: c.first_fitness,
                evaluations: c.evaluations,
                generations: c.es.as_ref().map(|es| es.generation).unwrap_or(0),
                accepted: c.es.as_ref().map(|es| es.accepted).unwrap_or(0),
                rejected: c.es.as_ref().map(|es| es.rejected).unwrap_or(0),
                sigma: c.es.as_ref().map(|es| es.sigma),
            })
            .collect()
    }

    pub fn ignored_layers(&self) -> u64 {
        self.ignored_layers
    }

    /// Whether `kind` is being served on this layer, for tests.
    pub fn demand_of(&self, layer: u32) -> Option<DemandKind> {
        self.layers.get(&layer).map(|c| c.demand.kind)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::{SimulatedBoard, SimulatedBoardConfig};
    use crate::telemetry::LayerFrame;
    use std::f64::consts::TAU;

    fn quiet_board(seed: u64) -> Box<SimulatedBoard> {
        Box::new(SimulatedBoard::new(SimulatedBoardConfig {
            seed,
            reject_probability: 0.0,
            ..Default::default()
        }))
    }

    /// Feed `ms` of a layer oscillating at `f` Hz and plan every 10 ticks.
    fn run(o: &mut Orchestrator, from: u64, ms: u64, f: f64, cmds: &mut Vec<Command>) -> u64 {
        let mut rng = Rng::new(from + 1);
        for tick in from..from + ms {
            let t = tick as f64;
            let r = 20.0 * (1.0 + 0.8 * (TAU * f * t / 1000.0).sin());
            let spikes = rng.poisson(200.0 * r / 1000.0);
            o.observe(&ActivityFrame {
                tick,
                t_ms: t,
                dt_ms: 1.0,
                step_ns: None,
                task_score: None,
                layers: vec![LayerFrame {
                    layer: 0,
                    cells: 200,
                    spikes,
                }],
            });
            if tick % 10 == 0 {
                cmds.extend(o.plan(tick));
            }
        }
        from + ms
    }

    #[test]
    fn commands_carry_measured_frequency_and_logical_timing() {
        let cfg = OrchestratorConfig {
            seed: 3,
            ..Default::default()
        };
        let mut o = Orchestrator::new(cfg.clone(), quiet_board(3));
        let mut cmds = Vec::new();
        run(&mut o, 0, 40_000, 10.0, &mut cmds);
        assert!(!cmds.is_empty());
        let mut saw_fpaa = false;
        for c in &cmds {
            if let Command::SetLayerRhythm {
                freq_hz,
                source,
                effective_tick,
                staleness_ticks,
                ..
            } = c
            {
                assert!(*staleness_ticks >= cfg.latency_margin_ticks);
                assert!(*effective_tick >= cfg.latency_margin_ticks);
                if let RhythmSource::Fpaa {
                    requested_hz,
                    measured_hz,
                    ..
                } = source
                {
                    saw_fpaa = true;
                    assert_eq!(
                        freq_hz, measured_hz,
                        "the network gets the measured frequency"
                    );
                    assert_ne!(freq_hz, requested_hz);
                    assert!((measured_hz / requested_hz - 1.0).abs() < 0.03);
                }
            }
        }
        assert!(saw_fpaa, "the FPAA rhythm was never tried in 40 s");
        // Every command takes effect after the tick it was decided at.
        let selects: Vec<&Decision> = o
            .decisions()
            .iter()
            .filter(|d| d.command.is_some())
            .collect();
        for d in selects {
            assert!(
                d.command.as_ref().unwrap().effective_tick() >= d.tick + cfg.latency_margin_ticks
            );
        }
    }

    #[test]
    fn board_not_ready_keeps_rhythms_in_software() {
        let mut board = SimulatedBoard::new(SimulatedBoardConfig {
            seed: 1,
            reject_probability: 0.0,
            ..Default::default()
        });
        board.set_needs_heal(true);
        let mut o = Orchestrator::new(OrchestratorConfig::default(), Box::new(board));
        let mut cmds = Vec::new();
        run(&mut o, 0, 30_000, 10.0, &mut cmds);
        assert!(cmds.iter().all(|c| !matches!(
            c,
            Command::SetLayerRhythm {
                source: RhythmSource::Fpaa { .. },
                ..
            }
        )));
        let sel = o
            .decisions()
            .iter()
            .find(|d| d.event == DecisionEvent::Select)
            .unwrap();
        let fpaa = sel
            .selection
            .as_ref()
            .unwrap()
            .candidates
            .iter()
            .find(|c| c.kernel == KernelId::FpaaRhythm)
            .unwrap();
        assert!(matches!(
            &fpaa.verdict,
            selection::Verdict::Rejected { reason } if reason.contains("heal")
        ));
    }

    #[test]
    fn hardware_failure_falls_back_to_software() {
        let board = SimulatedBoard::new(SimulatedBoardConfig {
            seed: 2,
            reject_probability: 1.0,
            ..Default::default()
        });
        let mut o = Orchestrator::new(
            OrchestratorConfig {
                seed: 2,
                ..Default::default()
            },
            Box::new(board),
        );
        let mut cmds = Vec::new();
        run(&mut o, 0, 60_000, 10.0, &mut cmds);
        let fallbacks = o
            .decisions()
            .iter()
            .filter(|d| d.event == DecisionEvent::Fallback)
            .count();
        assert!(
            fallbacks > 0,
            "an always-rejecting board must cause a fallback"
        );
        assert!(cmds.iter().all(|c| !matches!(
            c,
            Command::SetLayerRhythm {
                source: RhythmSource::Fpaa { .. },
                ..
            }
        )));
    }

    #[test]
    fn driven_layer_that_falls_silent_gets_its_drive_doubled() {
        let mut o = Orchestrator::new(OrchestratorConfig::default(), quiet_board(9));
        let mut cmds = Vec::new();
        // Healthy and rhythmic long enough to be driven.
        let t = run(&mut o, 0, 20_000, 10.0, &mut cmds);
        let driven_amplitude = cmds.iter().rev().find_map(|c| match c {
            Command::SetLayerRhythm { amplitude, .. } => Some(*amplitude),
            _ => None,
        });
        let before = driven_amplitude.expect("a rhythmic layer is driven within 20 s");
        let n_before = cmds.len();
        // Now the layer goes silent while driven.
        for tick in t..t + 12_000 {
            o.observe(&ActivityFrame {
                tick,
                t_ms: tick as f64,
                dt_ms: 1.0,
                step_ns: None,
                task_score: None,
                layers: vec![LayerFrame {
                    layer: 0,
                    cells: 200,
                    spikes: 0,
                }],
            });
            if tick % 10 == 0 {
                cmds.extend(o.plan(tick));
            }
        }
        let safety = o
            .decisions()
            .iter()
            .filter(|d| d.event == DecisionEvent::Safety)
            .any(|d| d.reason.contains("silent under drive"));
        let raised = cmds[n_before..].iter().any(|c| match c {
            Command::SetLayerRhythm { amplitude, .. } => *amplitude > before,
            _ => false,
        });
        eprintln!("driven at {before}; safety doubling {safety}; stronger drive {raised}");
        assert!(
            safety || raised,
            "a silent driven layer got neither a safety doubling nor a stronger drive"
        );
    }

    #[test]
    fn silent_layer_is_first_driven_at_full_amplitude() {
        let cfg = OrchestratorConfig {
            amplitude_max: 3.5,
            ..OrchestratorConfig::default()
        };
        let mut o = Orchestrator::new(cfg, quiet_board(5));
        let mut cmds = Vec::new();
        for tick in 0..30_000u64 {
            o.observe(&ActivityFrame {
                tick,
                t_ms: tick as f64,
                dt_ms: 1.0,
                step_ns: None,
                task_score: None,
                layers: vec![LayerFrame {
                    layer: 0,
                    cells: 50,
                    spikes: 0,
                }],
            });
            if tick % 10 == 0 {
                cmds.extend(o.plan(tick));
            }
        }
        let first = cmds.iter().find_map(|c| match c {
            Command::SetLayerRhythm { amplitude, .. } => Some(*amplitude),
            _ => None,
        });
        let log: Vec<String> = o
            .decisions()
            .iter()
            .map(|d| format!("{} {:?} {:?} {}", d.tick, d.event, d.kernel, d.reason))
            .collect();
        assert_eq!(first, Some(3.5), "commands: {cmds:?}\n{}", log.join("\n"));
    }

    #[test]
    fn silent_layer_is_retired_with_a_clear() {
        let mut o = Orchestrator::new(OrchestratorConfig::default(), quiet_board(4));
        let mut cmds = Vec::new();
        let t = run(&mut o, 0, 20_000, 10.0, &mut cmds);
        let driven = o.summaries()[0].driven_hz.is_some();
        // No more frames for layer 0: only time passes.
        for tick in t..t + 3_000 {
            o.observe(&ActivityFrame {
                tick,
                t_ms: tick as f64,
                dt_ms: 1.0,
                step_ns: None,
                task_score: None,
                layers: vec![],
            });
            if tick % 10 == 0 {
                cmds.extend(o.plan(tick));
            }
        }
        assert!(o.summaries().is_empty());
        assert!(
            o.decisions()
                .iter()
                .any(|d| d.event == DecisionEvent::Retire)
        );
        if driven {
            assert!(matches!(
                cmds.last(),
                Some(Command::ClearLayerRhythm { layer: 0, .. })
            ));
        }
    }

    #[test]
    fn decisions_round_trip_as_json_lines() {
        let mut o = Orchestrator::new(OrchestratorConfig::default(), quiet_board(5));
        let mut cmds = Vec::new();
        run(&mut o, 0, 15_000, 10.0, &mut cmds);
        assert!(o.decisions().len() > 3);
        let lines: Vec<String> = o
            .decisions()
            .iter()
            .map(|d| serde_json::to_string(d).unwrap())
            .collect();
        let back: Vec<Decision> = lines
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(back, o.decisions());
        assert_eq!(decision_digest(&back), decision_digest(o.decisions()));
        for c in &cmds {
            let j = serde_json::to_string(c).unwrap();
            assert_eq!(&serde_json::from_str::<Command>(&j).unwrap(), c);
        }
    }
}
