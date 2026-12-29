// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Phase 2 of the desktop Neuro Explorer: SONATA conversion with progress
//! and cancel, the fidelity ladder, streamed edge statistics, stored
//! morphologies, the ion-channel explorer, synapse placement, simulation
//! campaigns, the atlas, and Embody launch with a live co-view.
//!
//! As in the rest of the tab, nothing here does work on the UI thread:
//! every read, conversion, campaign and launch is a background job, and a
//! running launch is watched through a poller thread.

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use serde_json::{Value, json};
use tokio::sync::RwLock;

use aarnn_sonata::CircuitStore;
use aarnn_sonata::fidelity::LevelCost;
use aarnn_sonata::scan::EdgeStats;

use super::{
    CellSource, EmbodySource, Job, MorphSlot, NeuroExplorer, POS, SERIES, SIZ_MARK, Tab, finish,
    fmt_num, form_ui, hints, job_row, morph_view, short,
};
use crate::neuro_explorer::atlas::{self, Atlas};
use crate::neuro_explorer::campaign::{self, CampaignResult, ScanMode};
use crate::neuro_explorer::channels::{self, ChannelReport, Severity};
use crate::neuro_explorer::embody::{
    self, BindingCheck, CellBinding, Embodiment, Engine, NetworkIo,
};
use crate::neuro_explorer::form::{self, FormSchema};
use crate::neuro_explorer::launch::{self, Brain, Frame, Phase, Session, Status};
use crate::neuro_explorer::library::{EntryKind, LibraryEntry};
use crate::neuro_explorer::morph::{self, MorphologyReport};
use crate::neuro_explorer::run_isolated;
use crate::neuro_explorer::sonata_ops::{
    self, ConvertOptions, EdgePopulation, Fidelity, Ladder, MorphRow, RowCounts,
};
use crate::neuro_explorer::synaptome::{self, PlacementReport};
use crate::runner::Runner;

/// Proposed changes to a form, each with its accept flag.
pub(super) type Proposal = Option<Vec<(form::FieldChange, bool)>>;

/// Per-field changes from proposed form values (`None` when nothing
/// changes).
pub(super) fn propose(schema: &FormSchema, current: &Value, proposed: &Value) -> Proposal {
    let changes = form::diff(schema, current, proposed);
    (!changes.is_empty()).then(|| changes.into_iter().map(|c| (c, true)).collect())
}

/// The propose-with-diff overlay for any form: a paste box for values from
/// an assistant, and the proposed changes with accept/reject. Nothing is
/// applied until the user accepts. Returns a status line, if any.
pub(super) fn proposal_overlay(
    ui: &mut egui::Ui,
    id: &str,
    schema: &FormSchema,
    values: &mut Value,
    proposal: &mut Proposal,
    text: &mut String,
) -> Option<String> {
    let mut status = None;
    egui::CollapsingHeader::new("Proposal (paste form values from an assistant)")
        .id_salt((id, "paste"))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(text)
                    .desired_rows(3)
                    .desired_width(f32::INFINITY)
                    .code_editor(),
            );
            if ui.small_button("Show as proposed changes").clicked() {
                match serde_json::from_str::<Value>(text) {
                    Ok(v) => {
                        let v = v.get("form").cloned().unwrap_or(v);
                        *proposal = propose(schema, values, &v);
                        if proposal.is_none() {
                            status = Some("the proposal changes nothing".into());
                        }
                    }
                    Err(e) => status = Some(format!("not JSON: {e}")),
                }
            }
        });
    let Some(changes) = proposal.as_mut() else {
        return status;
    };
    let mut done: Option<bool> = None;
    egui::Frame::group(ui.style())
        .stroke(Stroke::new(1.5, SIZ_MARK))
        .show(ui, |ui| {
            ui.strong(format!("Proposed changes ({})", changes.len()));
            egui::Grid::new((id, "grid")).striped(true).show(ui, |ui| {
                ui.label("");
                ui.label("Field");
                ui.label("Now");
                ui.label("Proposed");
                ui.end_row();
                for (c, keep) in changes.iter_mut() {
                    ui.checkbox(keep, "");
                    ui.label(&c.title);
                    ui.label(short(&c.from.to_string(), 28));
                    ui.label(egui::RichText::new(short(&c.to.to_string(), 28)).color(SIZ_MARK));
                    ui.end_row();
                }
            });
            ui.horizontal(|ui| {
                if ui.button("Accept selected").clicked() {
                    done = Some(true);
                }
                if ui.button("Reject all").clicked() {
                    done = Some(false);
                }
            });
        });
    if let Some(accept) = done {
        if accept {
            let kept: Vec<form::FieldChange> = changes
                .iter()
                .filter(|(_, k)| *k)
                .map(|(c, _)| c.clone())
                .collect();
            *values = form::apply_changes(values, &kept);
        }
        *proposal = None;
    }
    status
}

/// A finished conversion (the snapshot itself is on disk, not in memory).
pub(super) struct ConvertDone {
    circuit: PathBuf,
    summary: String,
    digest: Value,
    saved: PathBuf,
    body: Option<String>,
}

/// A circuit's cells read without edges: stored morphologies and channels.
pub(super) struct CellsLoaded {
    circuit: PathBuf,
    store: Arc<CircuitStore>,
    rows: Vec<MorphRow>,
    channels: ChannelReport,
}

/// A launch being watched: status, the trace frames and the co-view.
pub(super) struct SessionView {
    session: Arc<Session>,
    rx: mpsc::Receiver<Vec<Frame>>,
    stop_poll: Arc<AtomicBool>,
    frames: VecDeque<Frame>,
    status: Status,
    status_at: Instant,
    follow: bool,
    at: usize,
    open: bool,
    sensor_names: Vec<String>,
    motor_names: Vec<String>,
}

const COVIEW_FRAMES: usize = 4000;

impl SessionView {
    fn new(session: Arc<Session>, sensor_names: Vec<String>, motor_names: Vec<String>) -> Self {
        let (tx, rx) = mpsc::channel();
        let stop_poll = Arc::new(AtomicBool::new(false));
        let weak: Weak<Session> = Arc::downgrade(&session);
        let stop = stop_poll.clone();
        // The trace is read off the UI thread; the poller holds only a weak
        // reference, so a closed view never keeps a session alive.
        let _ = std::thread::Builder::new()
            .name("embody-coview".into())
            .spawn(move || {
                let mut last: Option<u64> = None;
                let mut idle_after_finish = 0;
                while !stop.load(Ordering::Relaxed) {
                    let Some(s) = weak.upgrade() else { break };
                    let frames = s.frames(last, 2000);
                    let finished = s.finished();
                    drop(s);
                    if let Some(f) = frames.last() {
                        last = Some(f.step);
                        idle_after_finish = 0;
                        if tx.send(frames).is_err() {
                            break;
                        }
                    } else if finished {
                        idle_after_finish += 1;
                        if idle_after_finish > 20 {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            });
        let status = session.status();
        SessionView {
            session,
            rx,
            stop_poll,
            frames: VecDeque::new(),
            status,
            status_at: Instant::now(),
            follow: true,
            at: 0,
            open: true,
            sensor_names,
            motor_names,
        }
    }

    fn poll(&mut self) {
        while let Ok(batch) = self.rx.try_recv() {
            for f in batch {
                if self.frames.len() >= COVIEW_FRAMES {
                    self.frames.pop_front();
                    self.at = self.at.saturating_sub(1);
                }
                self.frames.push_back(f);
            }
        }
        if self.status_at.elapsed() >= Duration::from_millis(250) {
            self.status = self.session.status();
            self.status_at = Instant::now();
        }
        if self.follow {
            self.at = self.frames.len().saturating_sub(1);
        }
    }
}

impl Drop for SessionView {
    fn drop(&mut self) {
        self.stop_poll.store(true, Ordering::Relaxed);
    }
}

/// Estimated step time and memory of a fidelity level, coloured by
/// whether it fits this machine's real-time budget.
fn level_cost_label(ui: &mut egui::Ui, c: &LevelCost) {
    let text = format!(
        "≈ {} ms/step · {}",
        if c.step_ms >= 100.0 {
            format!("{:.0}", c.step_ms)
        } else {
            format!("{:.2}", c.step_ms)
        },
        bytes_text(c.memory_bytes)
    );
    let colour = if c.fits {
        Color32::from_rgb(90, 170, 90)
    } else {
        Color32::from_rgb(210, 140, 60)
    };
    ui.label(egui::RichText::new(text).small().color(colour))
        .on_hover_text(if c.fits {
            "fits this machine's real-time budget"
        } else {
            "over this machine's real-time budget (step time or memory)"
        });
}

fn bytes_text(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.1} GB", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} MB", b / 1e6)
    } else {
        format!("{:.0} kB", b / 1e3)
    }
}

/// An import handed to the app, followed until it is applied.
struct ImportWatch {
    name: String,
    started: Instant,
    /// When the snapshot reached the app.
    sent: Option<Instant>,
    /// The app reported the import as running at least once.
    seen: bool,
}

/// What the Embody window asks for when the user launches.
pub(super) struct LaunchRequest {
    network: String,
    source: EmbodySource,
    body: Embodiment,
    engine: Engine,
    check: BindingCheck,
    net: NetworkIo,
    opts: launch::Options,
    shared_live: bool,
}

/// Phase-2 state of the Neuro Explorer tab.
pub(super) struct Phase2 {
    // SONATA circuits.
    ladder: Option<Ladder>,
    /// (circuit, max cells, node set given) the ladder's costs are for.
    ladder_key: Option<(PathBuf, usize, bool)>,
    son_counts: Option<(PathBuf, RowCounts)>,
    son_counts_job: Option<Job<(PathBuf, RowCounts)>>,
    son_for: Option<PathBuf>,
    son_auto: bool,
    son_depth: u8,
    son_morph: u8,
    son_node_set: String,
    son_max_cells: usize,
    son_morphologies: bool,
    son_body: String,
    son_species: String,
    son_job: Option<Job<ConvertDone>>,
    son_done: Option<ConvertDone>,
    edge_pops: Option<(PathBuf, Vec<EdgePopulation>)>,
    edge_pops_job: Option<Job<(PathBuf, Vec<EdgePopulation>)>>,
    edge_columns: String,
    edge_stats: Vec<EdgeStats>,
    edge_job: Option<Job<EdgeStats>>,
    cells: Option<CellsLoaded>,
    cells_job: Option<Job<CellsLoaded>>,
    import_job: Option<Job<()>>,
    import_confirm: bool,
    import_watch: Option<ImportWatch>,
    // Ion channels.
    ch: Option<(String, ChannelReport)>,
    ch_job: Option<Job<(String, ChannelReport)>>,
    ch_model: Option<String>,
    ch_filter: String,
    ch_file: String,
    // Campaigns.
    camp_form: FormSchema,
    camp_values: Value,
    camp_proposal: Proposal,
    camp_text: String,
    camp_job: Option<Job<CampaignResult>>,
    camp: Option<CampaignResult>,
    camp_x: usize,
    camp_by: Option<usize>,
    camp_metric: String,
    // Atlas.
    atlas: Option<Atlas>,
    atlas_job: Option<Job<Atlas>>,
    atlas_key: Option<(String, usize)>,
    atlas_sel: Option<usize>,
    atlas_keys: Option<BTreeSet<String>>,
    atlas_empty: bool,
    // Synapse placement preview.
    syn_preview: Option<(MorphologyReport, PlacementReport)>,
    syn_job: Option<Job<(MorphologyReport, PlacementReport)>>,
    syn_view: (f32, f32, f32),
    // Embody launch.
    emb_form: Option<FormSchema>,
    emb_values: Value,
    emb_proposal: Proposal,
    emb_text: String,
    shared_live: bool,
    launch_job: Option<Job<SessionView>>,
    sessions: Vec<SessionView>,
    // Hand-offs to the application (set by `render_neuro_explorer`).
    pub(super) ipc_path: Option<String>,
    pub(super) ipc_bind_request: bool,
    /// The app shows its standalone network (imports run on the
    /// simulation thread there; a managed network's import would run on
    /// the interface thread, so the explorer does not start one).
    pub(super) import_standalone: bool,
    /// The app is applying an import (its simulation thread holds it).
    pub(super) app_importing: bool,
    pub(super) tool_tx: Option<std::sync::mpsc::Sender<super::super::ToolTaskResult>>,
}

impl Default for Phase2 {
    fn default() -> Self {
        let camp_form = campaign::campaign_form();
        let camp_values = form::default_values(&camp_form);
        Phase2 {
            ladder: None,
            ladder_key: None,
            son_counts: None,
            son_counts_job: None,
            son_for: None,
            son_auto: true,
            son_depth: 1,
            son_morph: 0,
            son_node_set: String::new(),
            son_max_cells: 0,
            son_morphologies: true,
            son_body: String::new(),
            son_species: String::new(),
            son_job: None,
            son_done: None,
            edge_pops: None,
            edge_pops_job: None,
            edge_columns: "syn_weight, delay".into(),
            edge_stats: Vec::new(),
            edge_job: None,
            cells: None,
            cells_job: None,
            import_job: None,
            import_confirm: false,
            import_watch: None,
            ch: None,
            ch_job: None,
            ch_model: None,
            ch_filter: String::new(),
            ch_file: String::new(),
            camp_form,
            camp_values,
            camp_proposal: None,
            camp_text: String::new(),
            camp_job: None,
            camp: None,
            camp_x: 0,
            camp_by: None,
            camp_metric: "mean_frequency_hz".into(),
            atlas: None,
            atlas_job: None,
            atlas_key: None,
            atlas_sel: None,
            atlas_keys: None,
            atlas_empty: false,
            syn_preview: None,
            syn_job: None,
            syn_view: (0.6, 0.3, 1.0),
            emb_form: None,
            emb_values: Value::Null,
            emb_proposal: None,
            emb_text: String::new(),
            shared_live: false,
            launch_job: None,
            sessions: Vec::new(),
            ipc_path: None,
            ipc_bind_request: false,
            import_standalone: false,
            app_importing: false,
            tool_tx: None,
        }
    }
}

impl Drop for Phase2 {
    fn drop(&mut self) {
        // Launched processes lead their own process groups: stop them before
        // the application exits, or they would outlive it.
        for v in &self.sessions {
            v.session.stop();
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        while Instant::now() < deadline && self.sessions.iter().any(|v| !v.session.finished()) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Phase2 {
    pub(super) fn busy(&self) -> bool {
        self.son_job.is_some()
            || self.edge_pops_job.is_some()
            || self.edge_job.is_some()
            || self.cells_job.is_some()
            || self.import_job.is_some()
            || self.import_watch.is_some()
            || self.ch_job.is_some()
            || self.camp_job.is_some()
            || self.atlas_job.is_some()
            || self.syn_job.is_some()
            || self.launch_job.is_some()
            || self
                .sessions
                .iter()
                .any(|s| s.open && !matches!(s.status.phase, Phase::Finished | Phase::Failed))
    }
}

fn severity_colour(s: Severity) -> Color32 {
    match s {
        Severity::Missing => POS,
        Severity::Warning => SIZ_MARK,
        Severity::Info => Color32::from_gray(0xa0),
    }
}

fn engine_from(s: &str) -> Option<Engine> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn engine_key(e: Engine) -> String {
    serde_json::to_value(e)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

impl NeuroExplorer {
    /// The proposed-change hook for the campaign form.
    pub(super) fn propose_campaign(&mut self, proposed: &Value) {
        let p2 = &mut self.p2;
        p2.camp_proposal = propose(&p2.camp_form, &p2.camp_values, proposed);
        self.tab = Tab::Campaigns;
    }

    /// The proposed-change hook for the Embody form (body, engine, run).
    pub(super) fn propose_embody(&mut self, proposed: &Value) {
        let p2 = &mut self.p2;
        if let Some(schema) = &p2.emb_form {
            p2.emb_proposal = propose(schema, &p2.emb_values, proposed);
        }
    }

    /// Collect phase-2 job results.
    pub(super) fn poll_phase2(&mut self) {
        let p2 = &mut self.p2;
        if let Some(r) = finish(&mut p2.son_counts_job) {
            match r {
                Ok(v) => p2.son_counts = Some(v),
                Err(e) => self.status = Some(format!("SONATA size: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.son_job) {
            match r {
                Ok(d) => {
                    self.status = Some(format!("converted: {}", d.summary));
                    p2.son_done = Some(d);
                }
                Err(e) => self.status = Some(format!("SONATA: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.edge_pops_job) {
            match r {
                Ok(v) => p2.edge_pops = Some(v),
                Err(e) => self.status = Some(format!("edge populations: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.edge_job) {
            match r {
                Ok(s) => {
                    p2.edge_stats.retain(|x| x.population != s.population);
                    p2.edge_stats.push(s);
                }
                Err(e) => self.status = Some(format!("edge statistics: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.cells_job) {
            match r {
                Ok(c) => {
                    self.status = Some(format!(
                        "{} stored morphologies, {} channel mechanisms",
                        c.rows.len(),
                        c.channels.mechanisms.len()
                    ));
                    p2.ch = Some((
                        format!("SONATA circuit {}", c.circuit.display()),
                        c.channels.clone(),
                    ));
                    p2.ch_model = None;
                    p2.cells = Some(c);
                }
                Err(e) => self.status = Some(format!("cells: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.import_job) {
            match r {
                Ok(()) => {
                    if let Some(w) = &mut p2.import_watch {
                        w.sent = Some(Instant::now());
                    }
                }
                Err(e) => {
                    p2.import_watch = None;
                    self.status = Some(format!("import: {e}"));
                }
            }
        }
        // The app applies the import on its simulation thread; follow it
        // until it finishes (the app's status bar has the result).
        if let Some(w) = &mut p2.import_watch {
            if p2.app_importing {
                w.seen = true;
            }
            if let Some(sent) = w.sent {
                let done = (w.seen && !p2.app_importing)
                    || (!w.seen && sent.elapsed() > Duration::from_secs(3));
                if done {
                    self.status = Some(format!(
                        "{}: the app finished the import after {:.0} s (its status bar has the result)",
                        w.name,
                        w.started.elapsed().as_secs_f64()
                    ));
                    p2.import_watch = None;
                }
            }
        }
        if let Some(r) = finish(&mut p2.ch_job) {
            match r {
                Ok(v) => {
                    p2.ch = Some(v);
                    p2.ch_model = None;
                }
                Err(e) => self.status = Some(format!("ion channels: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.camp_job) {
            match r {
                Ok(c) => {
                    self.status = Some(format!(
                        "campaign {}: {} coordinates in {:.1} s{}",
                        c.name,
                        c.rows.len(),
                        c.wall_ms / 1e3,
                        if c.cancelled { " (cancelled)" } else { "" }
                    ));
                    p2.camp_x = 0;
                    p2.camp_by = (c.axes.len() > 1).then_some(1);
                    p2.camp_metric = c.metric.clone();
                    p2.camp = Some(c);
                }
                Err(e) => self.status = Some(format!("campaign: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.atlas_job) {
            match r {
                Ok(a) => {
                    p2.atlas = Some(a);
                    p2.atlas_sel = None;
                    p2.atlas_keys = None;
                }
                Err(e) => self.status = Some(format!("atlas: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.syn_job) {
            match r {
                Ok(v) => p2.syn_preview = Some(v),
                Err(e) => self.status = Some(format!("synapses: {e}")),
            }
        }
        if let Some(r) = finish(&mut p2.launch_job) {
            match r {
                Ok(v) => {
                    self.status = Some(format!("launched {}", v.session.id));
                    p2.sessions.push(v);
                }
                Err(e) => self.status = Some(format!("launch: {e}")),
            }
        }
        for s in &mut p2.sessions {
            s.poll();
        }
        p2.sessions.retain(|s| s.open || !s.session.finished());
    }

    // ------------------------------------------------------------- SONATA

    /// The SONATA panel of a library entry: convert (fidelity, node set,
    /// body), streamed connectivity, stored morphologies and channels.
    pub(super) fn sonata_panel(&mut self, ui: &mut egui::Ui, e: &LibraryEntry, config: &Path) {
        if self.p2.son_for.as_deref() != Some(config) {
            let p2 = &mut self.p2;
            p2.son_for = Some(config.to_path_buf());
            p2.edge_pops = None;
            p2.edge_stats.clear();
            p2.son_species = e.species.clone().unwrap_or_default();
            p2.son_counts = None;
            let cfg = config.to_path_buf();
            p2.son_counts_job = Some(Job::spawn("sizing the circuit", move |_| {
                sonata_ops::row_counts(&cfg, &[]).map(|n| (cfg, n))
            }));
        }
        if self.embody_bodies.is_none() && self.embody_job.is_none() {
            self.embody_job = Some(Job::spawn("reading the embodiment registry", |_| {
                Ok(embody::embodiments(&embody::embodiments_dir()))
            }));
        }
        let mut action: Option<&'static str> = None;
        egui::CollapsingHeader::new("Convert to an AARNN network")
            .id_salt("ne_son_convert")
            .default_open(true)
            .show(ui, |ui| {
                let p2 = &mut self.p2;
                // The ladder's costs follow the circuit and the cell cap
                // (pure arithmetic once the row counts are in).
                if let Some((_, n)) = p2.son_counts.as_ref().filter(|(c, _)| c == config) {
                    let key = (
                        config.to_path_buf(),
                        p2.son_max_cells,
                        !p2.son_node_set.trim().is_empty(),
                    );
                    if p2.ladder_key.as_ref() != Some(&key) {
                        let opts = ConvertOptions {
                            max_cells: (p2.son_max_cells > 0).then_some(p2.son_max_cells),
                            node_set: (!p2.son_node_set.trim().is_empty())
                                .then(|| p2.son_node_set.trim().to_string()),
                            ..ConvertOptions::default()
                        };
                        let (size, basis) = sonata_ops::circuit_size(n, &opts);
                        p2.ladder = Some(sonata_ops::ladder_for(Some(size), Some(basis)));
                        p2.ladder_key = Some(key);
                    }
                } else if p2.ladder_key.is_some() {
                    p2.ladder = None;
                    p2.ladder_key = None;
                }
                let ladder = p2.ladder.get_or_insert_with(sonata_ops::ladder);
                ui.checkbox(
                    &mut p2.son_auto,
                    "Fidelity: automatic, from this machine's resources",
                )
                .on_hover_text(format!(
                    "{} cores, {:.1} GB, {:.1} ms per step target{}",
                    ladder.budget.cores,
                    ladder.budget.memory_bytes as f64 / 1e9,
                    ladder.budget.target_step_ms,
                    if ladder.budget.gpu { ", GPU free" } else { "" }
                ));
                if let Some(a) = &ladder.auto {
                    ui.label(format!(
                        "Auto picks depth {} at morphological level {}: {}",
                        a.depth, a.morph, a.reason
                    ));
                }
                if let Some(b) = &ladder.size_basis {
                    ui.label(egui::RichText::new(b).weak().small());
                } else if p2.son_counts_job.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("estimating each level's cost…");
                    });
                }
                // Costs shown against the pair auto would run, or the
                // chosen one.
                let (cur_depth, cur_morph) = match (&ladder.auto, p2.son_auto) {
                    (Some(a), true) => (a.depth, a.morph),
                    _ => (p2.son_depth, p2.son_morph),
                };
                ui.add_enabled_ui(!p2.son_auto, |ui| {
                    ui.label("Dynamics depth");
                    for l in &ladder.depth {
                        ui.horizontal(|ui| {
                            let text = format!("{} · {}", l.level, l.name);
                            let r = ui.add_enabled(
                                l.executable,
                                egui::RadioButton::new(p2.son_depth == l.level, text),
                            );
                            if r.clicked() {
                                p2.son_depth = l.level;
                            }
                            if !l.executable {
                                ui.label(egui::RichText::new(l.status).color(SIZ_MARK));
                            } else if let Some(c) = ladder.cost(l.level, cur_morph) {
                                level_cost_label(ui, c);
                            }
                            r.on_hover_text(l.description);
                        });
                    }
                    ui.label("Morphological level");
                    for l in &ladder.morph {
                        ui.horizontal(|ui| {
                            let text = format!("{} · {}", l.level, l.name);
                            let r = ui.add_enabled(
                                l.executable,
                                egui::RadioButton::new(p2.son_morph == l.level, text),
                            );
                            if r.clicked() {
                                p2.son_morph = l.level;
                            }
                            if !l.executable {
                                ui.label(egui::RichText::new(l.status).weak());
                            }
                            if let Some(c) =
                                ladder.cost(cur_depth.min(ladder.depth_executable_max), l.level)
                            {
                                level_cost_label(ui, c);
                            }
                            r.on_hover_text(l.description);
                        });
                    }
                });
                egui::Grid::new("ne_son_opts")
                    .num_columns(2)
                    .show(ui, |ui| {
                        ui.label("Node set");
                        ui.add(
                            egui::TextEdit::singleline(&mut p2.son_node_set)
                                .hint_text("all simulated cells")
                                .desired_width(200.0),
                        );
                        ui.end_row();
                        ui.label("Most cells");
                        ui.add(egui::DragValue::new(&mut p2.son_max_cells).range(0..=10_000_000))
                            .on_hover_text("0 = no cap");
                        ui.end_row();
                        ui.label("Morphologies");
                        ui.checkbox(&mut p2.son_morphologies, "read reconstructions");
                        ui.end_row();
                        ui.label("Species");
                        ui.add(
                            egui::TextEdit::singleline(&mut p2.son_species).desired_width(200.0),
                        );
                        ui.end_row();
                        ui.label("Body");
                        egui::ComboBox::from_id_salt("ne_son_body")
                        .selected_text(if p2.son_body.is_empty() {
                            "none (circuit's own node sets)"
                        } else {
                            p2.son_body.as_str()
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut p2.son_body, String::new(), "none");
                            for b in self.embody_bodies.as_deref().unwrap_or_default() {
                                ui.selectable_value(&mut p2.son_body, b.id.clone(), &b.id);
                            }
                        })
                        .response
                        .on_hover_text(
                            "The body's ordered sensors and motors become the network's input and \
                             output layers, labelled with the body's own channel names, so Embody \
                             binds them by name",
                        );
                        ui.end_row();
                    });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(p2.son_job.is_none(), egui::Button::new("Convert"))
                        .on_hover_text("Runs in the background; the running network keeps stepping")
                        .clicked()
                    {
                        action = Some("convert");
                    }
                });
                job_row(ui, &mut p2.son_job);
                if let Some(d) = p2.son_done.as_ref().filter(|d| d.circuit == config) {
                    ui.label(&d.summary);
                    ui.label(egui::RichText::new(format!("saved as {}", d.saved.display())).weak());
                    if let Some(cb) = CellBinding::from_report(&d.digest["body_binding"]) {
                        let colour = if cb.outputs_matched == 0 && cb.outputs > 0 {
                            SIZ_MARK
                        } else {
                            Color32::from_rgb(90, 170, 90)
                        };
                        ui.colored_label(colour, format!("Body {}: {}", cb.profile, cb.summary));
                        for (what, list) in [
                            ("silent sensor channels", &cb.unmatched_inputs),
                            ("undriven motors", &cb.unmatched_outputs),
                        ] {
                            if !list.is_empty() {
                                ui.label(
                                    egui::RichText::new(format!(
                                        "{what}: {}",
                                        short(&list.join(", "), 240)
                                    ))
                                    .weak(),
                                );
                            }
                        }
                    }
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Analyse").clicked() {
                            action = Some("analyse");
                        }
                        if ui.button("Embody…").clicked() {
                            action = Some("embody");
                        }
                        let can_import = p2.import_job.is_none()
                            && p2.import_watch.is_none()
                            && p2.tool_tx.is_some()
                            && p2.import_standalone;
                        if ui
                            .add_enabled(can_import, egui::Button::new("Import into the app…"))
                            .on_hover_text(
                                "Replace the open network with this one. The load runs on the \
                                 simulation thread: this window and other networks keep running",
                            )
                            .on_disabled_hover_text(if p2.import_standalone {
                                "an import is already running"
                            } else {
                                "switch the app to its standalone network to import here: a \
                                 managed network's import would hold the interface thread"
                            })
                            .clicked()
                        {
                            p2.import_confirm = true;
                        }
                        if ui.button("Ion channels").clicked() {
                            action = Some("channels_converted");
                        }
                    });
                    if p2.import_confirm {
                        ui.group(|ui| {
                            ui.label(format!(
                                "Replace the open network with this conversion ({})? The open \
                                 network pauses while it loads: about {} of snapshot, which can \
                                 take minutes for a large circuit. Other networks keep running.",
                                short(&d.summary, 80),
                                d.digest["bytes"]
                                    .as_u64()
                                    .map(|b| format!("{:.1} MB", b as f64 / 1e6))
                                    .unwrap_or_else(|| "?".into())
                            ));
                            ui.horizontal(|ui| {
                                if ui.button("Replace").clicked() {
                                    p2.import_confirm = false;
                                    action = Some("import");
                                }
                                if ui.button("Cancel").clicked() {
                                    p2.import_confirm = false;
                                }
                            });
                        });
                    }
                    job_row(ui, &mut p2.import_job);
                    if let Some(w) = &p2.import_watch {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(format!(
                                "{} {} · {:.0} s",
                                if w.sent.is_some() {
                                    "loading into the open network"
                                } else {
                                    "reading"
                                },
                                w.name,
                                w.started.elapsed().as_secs_f64()
                            ));
                        });
                        ui.ctx().request_repaint_after(Duration::from_millis(500));
                    }
                    egui::CollapsingHeader::new("Conversion report")
                        .id_salt("ne_son_report")
                        .show(ui, |ui| {
                            ui.monospace(
                                serde_json::to_string_pretty(&d.digest).unwrap_or_default(),
                            );
                        });
                }
            });
        egui::CollapsingHeader::new("Connectivity, streamed at bounded memory")
            .id_salt("ne_son_edges")
            .show(ui, |ui| {
                let p2 = &mut self.p2;
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            p2.edge_pops_job.is_none(),
                            egui::Button::new("List edge populations"),
                        )
                        .clicked()
                    {
                        action = Some("edge_pops");
                    }
                    ui.label("Columns");
                    ui.add(egui::TextEdit::singleline(&mut p2.edge_columns).desired_width(180.0));
                });
                job_row(ui, &mut p2.edge_pops_job);
                job_row(ui, &mut p2.edge_job);
                let mut stream: Option<String> = None;
                if let Some((_, pops)) = p2.edge_pops.as_ref().filter(|(c, _)| c == config) {
                    egui::Grid::new("ne_son_pops")
                        .striped(true)
                        .num_columns(4)
                        .show(ui, |ui| {
                            ui.strong("Population");
                            ui.strong("Source → target");
                            ui.strong("Rows");
                            ui.strong("");
                            ui.end_row();
                            for p in pops {
                                ui.label(&p.name);
                                ui.label(format!(
                                    "{} → {}",
                                    p.source.as_deref().unwrap_or("?"),
                                    p.target.as_deref().unwrap_or("?")
                                ));
                                ui.label(p.rows.to_string());
                                if ui
                                    .add_enabled(
                                        p2.edge_job.is_none(),
                                        egui::Button::new("Stream statistics"),
                                    )
                                    .clicked()
                                {
                                    stream = Some(p.name.clone());
                                }
                                ui.end_row();
                            }
                        });
                }
                if let Some(pop) = stream {
                    let columns: Vec<String> = p2
                        .edge_columns
                        .split([',', ' '])
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect();
                    let cfg = config.to_path_buf();
                    p2.edge_job = Some(Job::spawn_task(format!("streaming {pop}"), move |task| {
                        sonata_ops::edge_stats(&cfg, Some(&pop), &columns, task)
                    }));
                }
                for s in &p2.edge_stats {
                    edge_stats_ui(ui, s);
                }
            });
        egui::CollapsingHeader::new("Cells: stored morphologies and ion channels")
            .id_salt("ne_son_cells")
            .show(ui, |ui| {
                if ui
                    .add_enabled(
                        self.p2.cells_job.is_none(),
                        egui::Button::new("Read cells (no edges)"),
                    )
                    .clicked()
                {
                    action = Some("cells");
                }
                job_row(ui, &mut self.p2.cells_job);
                let mut open: Option<(usize, String)> = None;
                if let Some(c) = self.p2.cells.as_ref().filter(|c| c.circuit == config) {
                    ui.label(format!(
                        "{} stored morphologies · {} channel mechanisms · {} cell models",
                        c.rows.len(),
                        c.channels.mechanisms.len(),
                        c.channels.models.len()
                    ));
                    if ui.small_button("Open the ion-channel explorer").clicked() {
                        self.tab = Tab::Channels;
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("ne_son_morphs")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            egui::Grid::new("ne_son_morph_grid")
                                .striped(true)
                                .num_columns(7)
                                .show(ui, |ui| {
                                    for h in [
                                        "Morphology",
                                        "Format",
                                        "Topology",
                                        "Sections",
                                        "Max path µm",
                                        "Soma r µm",
                                        "",
                                    ] {
                                        ui.strong(h);
                                    }
                                    ui.end_row();
                                    for r in &c.rows {
                                        ui.label(short(&r.name, 36));
                                        ui.label(&r.format);
                                        ui.label(r.topology.as_deref().unwrap_or("?"));
                                        ui.label(r.metrics.sections.to_string());
                                        ui.label(fmt_num(r.metrics.max_path_distance_um));
                                        ui.label(fmt_num(r.metrics.soma_radius_um));
                                        ui.horizontal(|ui| {
                                            if ui
                                                .small_button("A")
                                                .on_hover_text("View as A")
                                                .clicked()
                                            {
                                                open = Some((0, r.name.clone()));
                                            }
                                            if ui
                                                .small_button("B")
                                                .on_hover_text("View as B")
                                                .clicked()
                                            {
                                                open = Some((1, r.name.clone()));
                                            }
                                        });
                                        ui.end_row();
                                    }
                                });
                        });
                }
                if let Some((slot, name)) = open {
                    self.open_stored_morphology(slot, &name);
                }
            });
        match action {
            Some("convert") => self.start_convert(config.to_path_buf()),
            Some("analyse") => {
                if let Some(d) = &self.p2.son_done {
                    self.an_live = false;
                    self.an_file = d.saved.display().to_string();
                    self.tab = Tab::Analytics;
                }
            }
            Some("embody") => {
                if let Some(d) = &self.p2.son_done {
                    let (name, path, body) = (
                        format!("{} (converted)", e.name),
                        d.saved.clone(),
                        d.body.clone(),
                    );
                    self.open_embody(name, EmbodySource::File(path));
                    if let Some(p) = self.embody.as_mut() {
                        p.body = body;
                    }
                }
            }
            Some("import") => {
                if let (Some(d), Some(tx)) = (&self.p2.son_done, self.p2.tool_tx.clone()) {
                    let path = d.saved.clone();
                    let summary = d.summary.clone();
                    self.p2.import_watch = Some(ImportWatch {
                        name: e.name.clone(),
                        started: Instant::now(),
                        sent: None,
                        seen: false,
                    });
                    self.p2.import_job =
                        Some(Job::spawn("reading the converted network", move |_| {
                            let json = std::fs::read_to_string(&path)
                                .map_err(|e| format!("{}: {e}", path.display()))?;
                            tx.send(super::super::ToolTaskResult::ToolImport {
                                kind: super::super::ImportKind::Sonata,
                                path,
                                json: Some(json),
                                stdout: summary,
                                stderr: String::new(),
                                error: None,
                            })
                            .map_err(|_| "the application is closing".to_string())
                        }));
                }
            }
            Some("channels_converted") => {
                if let Some(d) = &self.p2.son_done {
                    self.load_channels_file(d.saved.clone());
                    self.tab = Tab::Channels;
                }
            }
            Some("edge_pops") => {
                let cfg = config.to_path_buf();
                self.p2.edge_pops_job = Some(Job::spawn("reading edge populations", move |_| {
                    Ok((cfg.clone(), sonata_ops::edge_populations(&cfg)?))
                }));
            }
            Some("cells") => {
                let cfg = config.to_path_buf();
                self.p2.cells_job = Some(Job::spawn_task("reading cells", move |task| {
                    let store = sonata_ops::load_cells(&cfg, None, task)?;
                    let rows = sonata_ops::morph_rows(&store);
                    let channels = channels::report(&sonata_ops::channel_index(&store));
                    Ok(CellsLoaded {
                        circuit: cfg,
                        store: Arc::new(store),
                        rows,
                        channels,
                    })
                }));
            }
            _ => {}
        }
    }

    fn start_convert(&mut self, config: PathBuf) {
        let p2 = &mut self.p2;
        let opts = ConvertOptions {
            fidelity: if p2.son_auto {
                Fidelity::Auto
            } else {
                Fidelity::Fixed {
                    depth: p2.son_depth,
                    morph: p2.son_morph,
                }
            },
            node_set: Some(p2.son_node_set.trim().to_string()).filter(|s| !s.is_empty()),
            populations: Vec::new(),
            max_cells: (p2.son_max_cells > 0).then_some(p2.son_max_cells),
            morphologies: p2.son_morphologies,
            body: Some(p2.son_body.clone()).filter(|s| !s.is_empty()),
            species: Some(p2.son_species.trim().to_string()).filter(|s| !s.is_empty()),
        };
        if let Err(e) = opts.fidelity.validate() {
            self.status = Some(e);
            return;
        }
        let lib_root = PathBuf::from(&self.lib_dir);
        let label = format!(
            "converting {}",
            config
                .parent()
                .and_then(Path::file_name)
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default()
        );
        p2.son_done = None;
        p2.son_job = Some(Job::spawn_task(label, move |task| {
            let c = sonata_ops::convert(&config, None, &opts, &embody::embodiments_dir(), task)?;
            task.report("saving", 0, 0, "");
            let saved = sonata_ops::save_converted(
                Some(&lib_root),
                &config,
                &opts,
                &c.snapshot_json,
                Some(&c.report),
            )?;
            Ok(ConvertDone {
                digest: c.digest(),
                summary: c.summary,
                circuit: config,
                saved,
                body: opts.body,
            })
        }));
    }

    fn open_stored_morphology(&mut self, slot: usize, name: &str) {
        let Some(c) = &self.p2.cells else { return };
        let store = c.store.clone();
        let name = name.to_string();
        let species = self.morph_species.clone();
        self.morph_job[slot] = Some(Job::spawn(format!("opening {name}"), move |_| {
            let m = sonata_ops::stored_morphology(&store, &name)
                .ok_or_else(|| format!("{name} is not stored in the circuit"))?;
            let report = run_isolated(|| {
                morph::analyse(
                    &name,
                    "sonata",
                    "SONATA circuit",
                    &m,
                    &hints(&species),
                    20_000,
                )
            });
            Ok(MorphSlot {
                report,
                morphology: Arc::new(m),
                path: None,
            })
        }));
        self.tab = Tab::Morphology;
    }

    // -------------------------------------------------------- ion channels

    fn load_channels_file(&mut self, path: PathBuf) {
        self.p2.ch_job = Some(Job::spawn(
            "reading the network's ion channels",
            move |_| {
                let ix = sonata_ops::channels_of_snapshot(&path)?;
                Ok((format!("network {}", path.display()), channels::report(&ix)))
            },
        ));
    }

    pub(super) fn channels_ui(&mut self, ui: &mut egui::Ui) {
        ui.label(
            "Ion-channel mechanisms of a circuit: which mechanisms each cell model inserts in \
             which section lists, their NMODL parameters and units, the ions they read and write, \
             and what is missing.",
        );
        ui.horizontal_wrapped(|ui| {
            ui.label("Network file");
            ui.add(egui::TextEdit::singleline(&mut self.p2.ch_file).desired_width(320.0));
            if ui.button("Browse…").clicked()
                && let Some(p) = rfd::FileDialog::new().add_filter("network", &["json"]).pick_file()
            {
                self.p2.ch_file = p.display().to_string();
            }
            if ui
                .add_enabled(self.p2.ch_job.is_none() && !self.p2.ch_file.trim().is_empty(), egui::Button::new("Load"))
                .clicked()
            {
                self.load_channels_file(PathBuf::from(self.p2.ch_file.trim()));
            }
            ui.separator();
            let mods: Vec<PathBuf> = {
                let root = PathBuf::from(&self.lib_dir);
                self.lib_entries
                    .iter()
                    .filter(|e| e.kind == Some(EntryKind::IonChannelModel))
                    .filter_map(|e| e.path.as_deref().and_then(|p| crate::neuro_explorer::library::resolve(&root, p)))
                    .collect()
            };
            if ui
                .add_enabled(self.p2.ch_job.is_none() && !mods.is_empty(), egui::Button::new(format!("Index the library's {} NMODL files", mods.len())))
                .on_hover_text("Scan the library first; SONATA circuits: Model library → the circuit → Read cells")
                .clicked()
            {
                self.p2.ch_job = Some(Job::spawn("indexing NMODL files", move |cancel| {
                    let mut files = Vec::new();
                    for p in mods {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("cancelled".into());
                        }
                        if std::fs::metadata(&p).is_ok_and(|m| m.len() <= 4 << 20)
                            && let Ok(t) = std::fs::read_to_string(&p)
                        {
                            files.push((p.display().to_string(), t));
                        }
                    }
                    let n = files.len();
                    Ok((format!("{n} NMODL files in the library"), channels::report(&channels::index_of_mod_files(&files))))
                }));
            }
        });
        job_row(ui, &mut self.p2.ch_job);
        let p2 = &mut self.p2;
        let Some((source, rep)) = &p2.ch else {
            ui.label(
                "Load a converted network, index the library's .mod files, or read a SONATA \
                 circuit's cells from the Model library.",
            );
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(source);
            ui.label(format!(
                "· {} mechanisms · {} cell models · {} cells with channels",
                rep.mechanisms.len(),
                rep.models.len(),
                rep.cells_with_channels
            ));
        });
        ui.label(egui::RichText::new(&rep.execution).color(SIZ_MARK));
        if !rep.conditions.is_empty() {
            ui.label(
                rep.conditions
                    .iter()
                    .map(|(k, v, u)| format!("{k} = {} {u}", fmt_num(*v)))
                    .collect::<Vec<_>>()
                    .join(" · "),
            );
        }
        if !rep.warnings.is_empty() {
            egui::CollapsingHeader::new(format!("Warnings ({})", rep.warnings.len()))
                .id_salt("ne_ch_warn")
                .default_open(true)
                .show(ui, |ui| {
                    for w in &rep.warnings {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                egui::RichText::new(format!("{:?}", w.severity).to_lowercase())
                                    .color(severity_colour(w.severity)),
                            );
                            ui.strong(&w.subject);
                            ui.label(&w.text);
                        });
                    }
                });
        }
        ui.separator();
        egui::Panel::left("ne_ch_models")
            .resizable(true)
            .default_size(260.0)
            .show_inside(ui, |ui| {
                ui.strong("Cell models");
                egui::ScrollArea::vertical()
                    .id_salt("ne_ch_model_list")
                    .show(ui, |ui| {
                        for m in &rep.models {
                            let sel = p2.ch_model.as_deref() == Some(m.key.as_str());
                            let text = format!(
                                "{} · {} cells{}",
                                short(m.template.as_deref().unwrap_or(&m.key), 30),
                                m.cells,
                                if m.missing.is_empty() {
                                    ""
                                } else {
                                    " · missing"
                                }
                            );
                            if ui.selectable_label(sel, text).clicked() {
                                p2.ch_model = Some(m.key.clone());
                            }
                        }
                    });
            });
        egui::ScrollArea::vertical()
            .id_salt("ne_ch_detail")
            .show(ui, |ui| {
                if let Some(m) = p2
                    .ch_model
                    .as_deref()
                    .and_then(|k| rep.models.iter().find(|m| m.key == k))
                {
                    ui.heading(m.template.as_deref().unwrap_or(&m.key));
                    ui.label(format!(
                        "format {} · {} cells ({}){}{}",
                        m.format,
                        m.cells,
                        m.cells_by_population
                            .iter()
                            .map(|(p, n)| format!("{p}: {n}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                        m.celsius.map_or(String::new(), |c| format!(" · {c} °C")),
                        m.v_init
                            .map_or(String::new(), |v| format!(" · v_init {v} mV")),
                    ));
                    if !m.ions.is_empty() {
                        ui.label(
                            m.ions
                                .iter()
                                .map(|(ion, (r, w))| {
                                    format!(
                                        "{ion}: read by {}, written by {}",
                                        r.join("/"),
                                        w.join("/")
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join(" · "),
                        );
                    }
                    for x in &m.missing {
                        ui.colored_label(POS, format!("missing: {x}"));
                    }
                    egui::Grid::new("ne_ch_sections")
                        .striped(true)
                        .num_columns(3)
                        .show(ui, |ui| {
                            ui.strong("Section list");
                            ui.strong("Mechanisms");
                            ui.strong("Parameters");
                            ui.end_row();
                            for s in &m.section_lists {
                                ui.label(&s.section_list);
                                ui.label(s.mechanisms.join(", "));
                                ui.vertical(|ui| {
                                    for p in s.parameters.iter().chain(&s.reversal) {
                                        let v = p
                                            .value
                                            .map(fmt_num)
                                            .or_else(|| p.expression.clone())
                                            .unwrap_or_default();
                                        ui.label(format!(
                                            "{} = {v} {}",
                                            p.name,
                                            p.unit.as_deref().unwrap_or("")
                                        ));
                                    }
                                });
                                ui.end_row();
                            }
                        });
                    ui.separator();
                }
                ui.horizontal(|ui| {
                    ui.strong("Mechanisms");
                    ui.add(
                        egui::TextEdit::singleline(&mut p2.ch_filter)
                            .hint_text("filter")
                            .desired_width(160.0),
                    );
                });
                let filter = p2.ch_filter.to_lowercase();
                for mech in rep.mechanisms.iter().filter(|m| {
                    filter.is_empty()
                        || m.name.to_lowercase().contains(&filter)
                        || m.used_by.iter().any(|u| u.to_lowercase().contains(&filter))
                }) {
                    egui::CollapsingHeader::new(format!(
                        "{} · {} · {} cells{}",
                        mech.name,
                        mech.kind,
                        mech.cells,
                        if mech.verbatim { " · VERBATIM" } else { "" }
                    ))
                    .id_salt(("ne_ch_mech", &mech.name))
                    .show(ui, |ui| {
                        if let Some(t) = &mech.title {
                            ui.label(egui::RichText::new(t).italics());
                        }
                        ui.label(format!("file {}", mech.file));
                        if !mech.ions.is_empty() {
                            ui.label(
                                mech.ions
                                    .iter()
                                    .map(|i| {
                                        format!(
                                            "{}: reads {} writes {}{}",
                                            i.ion,
                                            if i.read.is_empty() {
                                                "–".into()
                                            } else {
                                                i.read.join(",")
                                            },
                                            if i.write.is_empty() {
                                                "–".into()
                                            } else {
                                                i.write.join(",")
                                            },
                                            i.valence.map_or(String::new(), |v| format!(
                                                " (valence {v})"
                                            ))
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" · "),
                            );
                        }
                        if !mech.nonspecific_currents.is_empty() {
                            ui.label(format!(
                                "nonspecific currents: {}",
                                mech.nonspecific_currents.join(", ")
                            ));
                        }
                        if !mech.parameters.is_empty() {
                            egui::Grid::new(("ne_ch_params", &mech.name))
                                .striped(true)
                                .show(ui, |ui| {
                                    for p in &mech.parameters {
                                        ui.label(&p.name);
                                        ui.label(p.value.map(fmt_num).unwrap_or_default());
                                        ui.label(p.unit.as_deref().unwrap_or(""));
                                        ui.end_row();
                                    }
                                });
                        }
                        if !mech.range.is_empty() {
                            ui.label(format!("RANGE {}", mech.range.join(", ")));
                        }
                        if !mech.used_by.is_empty() {
                            ui.label(format!("used by {}", mech.used_by.join(", ")));
                        }
                        if !mech.blocks.is_empty() {
                            ui.label(
                                egui::RichText::new(format!("blocks: {}", mech.blocks.join(" ")))
                                    .weak(),
                            );
                        }
                    });
                }
            });
    }

    // ----------------------------------------------------------- campaigns

    pub(super) fn campaigns_ui(&mut self, ui: &mut egui::Ui, runner: &Arc<RwLock<Runner>>) {
        egui::Panel::left("ne_camp_form")
            .resizable(true)
            .default_size(380.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("ne_camp_form_scroll").show(ui, |ui| {
                    ui.label(format!(
                        "Cell: {} (choose it on the Single-neuron tab). Lists in numeric fields \
                         (comma separated) become scan axes.",
                        match self.cell_source {
                            CellSource::Network => format!("network cell {}", self.cell_global),
                            CellSource::MorphA => "morphology A".into(),
                            CellSource::MorphB => "morphology B".into(),
                            CellSource::Canonical => format!("canonical {}", self.morph_canonical.name()),
                        }
                    ));
                    let p2 = &mut self.p2;
                    if let Some(s) = proposal_overlay(
                        ui,
                        "ne_camp_proposal",
                        &p2.camp_form,
                        &mut p2.camp_values,
                        &mut p2.camp_proposal,
                        &mut p2.camp_text,
                    ) {
                        self.status = Some(s);
                    }
                    form_ui(ui, &p2.camp_form, &mut p2.camp_values);
                    ui.separator();
                    let mode = p2.camp_values["campaign"]["mode"]
                        .as_str()
                        .and_then(ScanMode::from_name)
                        .unwrap_or_default();
                    let n = match mode {
                        ScanMode::Grid => form::coordinate_count(&p2.camp_form, &p2.camp_values),
                        ScanMode::Coupled => campaign::axes(&p2.camp_form, &p2.camp_values)
                            .iter()
                            .map(|a| a.values.len())
                            .max()
                            .unwrap_or(1),
                    };
                    let mut run = false;
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(
                                p2.camp_job.is_none() && n <= campaign::MAX_COORDINATES,
                                egui::Button::new(format!("Run campaign ({n} coordinates)")),
                            )
                            .clicked()
                        {
                            run = true;
                        }
                        if ui.small_button("Defaults").clicked() {
                            p2.camp_values = form::default_values(&p2.camp_form);
                        }
                    });
                    if n > campaign::MAX_COORDINATES {
                        ui.colored_label(SIZ_MARK, format!("{n} coordinates; at most {}", campaign::MAX_COORDINATES));
                    }
                    job_row(ui, &mut p2.camp_job);
                    if run {
                        self.start_campaign(runner);
                    }
                });
            });
        self.campaign_results_ui(ui);
    }

    fn start_campaign(&mut self, runner: &Arc<RwLock<Runner>>) {
        let p2 = &self.p2;
        let values = &p2.camp_values;
        let mode = values["campaign"]["mode"]
            .as_str()
            .and_then(ScanMode::from_name)
            .unwrap_or_default();
        let name = values["campaign"]["name"]
            .as_str()
            .unwrap_or("campaign")
            .to_string();
        let metric = values["campaign"]["metric"]
            .as_str()
            .unwrap_or("mean_frequency_hz")
            .to_string();
        let (axes, coords) =
            match campaign::expand(&p2.camp_form, values, mode, campaign::MAX_COORDINATES) {
                Ok(v) => v,
                Err(e) => {
                    self.status = Some(format!("campaign: {e}"));
                    return;
                }
            };
        let build = match self.cell_builder(runner) {
            Ok(b) => b,
            Err(e) => {
                self.status = Some(e);
                return;
            }
        };
        let label = format!("campaign {name}: {} coordinates", coords.len());
        self.p2.camp_job = Some(Job::spawn_task(label, move |task| {
            let cell = build(task.cancel.as_ref())?;
            Ok(campaign::run(
                &name, &cell, axes, coords, mode, &metric, None, task,
            ))
        }));
    }

    fn campaign_results_ui(&mut self, ui: &mut egui::Ui) {
        let p2 = &mut self.p2;
        let Some(c) = &p2.camp else {
            ui.label(
                "A campaign runs the single-neuron protocol at every coordinate of its scan \
                 axes, in the background on the explorer's own worker pool, and plots one \
                 feature against the axes. Cancelling keeps the coordinates already run.",
            );
            return;
        };
        let mut open_coord: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&c.name);
            ui.label(format!(
                "· {} · {} coordinates · {:?} · {:.1} s{}",
                c.cell,
                c.rows.len(),
                c.mode,
                c.wall_ms / 1e3,
                if c.cancelled { " · cancelled" } else { "" }
            ));
            if ui.small_button("Export CSV…").clicked()
                && let Some(p) = rfd::FileDialog::new()
                    .set_file_name(format!("{}.csv", c.name))
                    .save_file()
            {
                let text = campaign::csv(c);
                let _ = std::thread::Builder::new()
                    .name("neuro-explorer-csv".into())
                    .spawn(move || std::fs::write(p, text));
            }
        });
        if c.axes.is_empty() {
            ui.label("No scan axes: one coordinate.");
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Feature");
            egui::ComboBox::from_id_salt("ne_camp_metric")
                .selected_text(
                    campaign::METRICS
                        .iter()
                        .find(|(k, _)| *k == p2.camp_metric)
                        .map_or(p2.camp_metric.as_str(), |(_, t)| t),
                )
                .show_ui(ui, |ui| {
                    for (k, t) in campaign::METRICS {
                        ui.selectable_value(&mut p2.camp_metric, k.to_string(), t);
                    }
                });
            if !c.axes.is_empty() {
                ui.label("against");
                egui::ComboBox::from_id_salt("ne_camp_x")
                    .selected_text(c.axes.get(p2.camp_x).map(|a| a.label()).unwrap_or_default())
                    .show_ui(ui, |ui| {
                        for (i, a) in c.axes.iter().enumerate() {
                            ui.selectable_value(&mut p2.camp_x, i, a.label());
                        }
                    });
                if c.axes.len() > 1 && c.mode == ScanMode::Grid {
                    ui.label("one line per");
                    egui::ComboBox::from_id_salt("ne_camp_by")
                        .selected_text(
                            p2.camp_by
                                .and_then(|b| c.axes.get(b))
                                .map_or("none".into(), |a| a.label()),
                        )
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut p2.camp_by, None, "none");
                            for (i, a) in c.axes.iter().enumerate() {
                                ui.selectable_value(&mut p2.camp_by, Some(i), a.label());
                            }
                        });
                }
            }
        });
        let metric_title = campaign::METRICS
            .iter()
            .find(|(k, _)| *k == p2.camp_metric)
            .map_or(p2.camp_metric.clone(), |(_, t)| t.to_string());
        if !c.axes.is_empty() {
            let series = campaign::summary(
                c,
                &p2.camp_metric,
                p2.camp_x.min(c.axes.len() - 1),
                p2.camp_by,
            );
            xy_plot(
                ui,
                &metric_title,
                &c.axes[p2.camp_x.min(c.axes.len() - 1)].label(),
                &series,
                240.0,
            );
        }
        egui::ScrollArea::vertical()
            .id_salt("ne_camp_rows")
            .show(ui, |ui| {
                egui::Grid::new("ne_camp_grid")
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("#");
                        ui.strong("Coordinate");
                        ui.strong(&metric_title);
                        ui.strong("Sweeps");
                        ui.strong("");
                        ui.end_row();
                        for r in &c.rows {
                            ui.label(r.index.to_string());
                            ui.label(short(&r.label, 60));
                            match (&r.error, r.metrics.get(&p2.camp_metric)) {
                                (Some(e), _) => {
                                    ui.colored_label(POS, short(e, 40));
                                }
                                (None, Some(v)) => {
                                    ui.label(fmt_num(*v));
                                }
                                (None, None) => {
                                    ui.label("–");
                                }
                            }
                            ui.label(r.sweeps.to_string());
                            if ui
                                .small_button("Open")
                                .on_hover_text("Open this coordinate in the single-neuron form")
                                .clicked()
                            {
                                open_coord = Some(r.index);
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(i) = open_coord {
            let mode = c.mode;
            match campaign::expand(
                &p2.camp_form,
                &p2.camp_values,
                mode,
                campaign::MAX_COORDINATES,
            ) {
                Ok((_, coords)) if i < coords.len() => {
                    let mut v = coords[i].values.clone();
                    if let Some(o) = v.as_object_mut() {
                        o.remove("campaign");
                    }
                    self.form_values = v;
                    self.tab = Tab::SingleNeuron;
                }
                Ok(_) => self.status = Some("the campaign form changed since this run".into()),
                Err(e) => self.status = Some(format!("campaign: {e}")),
            }
        }
    }

    // --------------------------------------------------------------- atlas

    /// The atlas tree over the library; returns the region keys to filter
    /// the list by, when a region is selected.
    pub(super) fn atlas_ui(&mut self, ui: &mut egui::Ui) -> Option<BTreeSet<String>> {
        let key = (self.lib_dir.clone(), self.lib_entries.len());
        if self.p2.atlas_key.as_ref() != Some(&key)
            && self.p2.atlas_job.is_none()
            && !self.lib_entries.is_empty()
        {
            self.p2.atlas_key = Some(key);
            let entries = self.lib_entries.clone();
            let root = PathBuf::from(&self.lib_dir);
            self.p2.atlas_job = Some(Job::spawn("building the atlas", move |_| {
                let refs: Vec<&LibraryEntry> = entries.iter().collect();
                Ok(atlas::build(&refs, atlas::load_hierarchy(&root)))
            }));
        }
        let p2 = &mut self.p2;
        egui::CollapsingHeader::new("Atlas")
            .id_salt("ne_atlas")
            .show(ui, |ui| {
                job_row(ui, &mut p2.atlas_job);
                let Some(a) = &p2.atlas else {
                    ui.label("Scan a library to build its region tree.");
                    return;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(format!("regions from {}", a.source)).weak());
                    ui.checkbox(&mut p2.atlas_empty, "show empty regions");
                    if p2.atlas_sel.is_some() && ui.small_button("Clear").clicked() {
                        p2.atlas_sel = None;
                        p2.atlas_keys = None;
                    }
                });
                let mut pick = None;
                egui::ScrollArea::vertical()
                    .id_salt("ne_atlas_tree")
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for &r in &a.roots {
                            atlas_node_ui(ui, a, r, p2.atlas_sel, p2.atlas_empty, &mut pick);
                        }
                    });
                if !a.unplaced.is_empty() {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} region names not in the hierarchy",
                            a.unplaced.len()
                        ))
                        .weak(),
                    );
                }
                if let Some(i) = pick {
                    p2.atlas_sel = Some(i);
                    p2.atlas_keys = Some(atlas::subtree_keys(a, i));
                }
            });
        p2.atlas_keys.clone()
    }

    // ------------------------------------------------------------ synapses

    /// Synapse placement preview under the single-neuron form.
    pub(super) fn synapse_preview_ui(&mut self, ui: &mut egui::Ui) {
        let spec = match form::synapse_spec(&self.form_values) {
            Ok(s) => s,
            Err(e) => {
                ui.colored_label(POS, e);
                return;
            }
        };
        let Some(spec) = spec else {
            return;
        };
        let morph = match self.cell_source {
            CellSource::MorphA | CellSource::MorphB => {
                let k = usize::from(self.cell_source == CellSource::MorphB);
                self.morph[k]
                    .as_ref()
                    .map(|m| (m.morphology.clone(), m.report.name.clone()))
            }
            CellSource::Canonical => {
                let class = self.morph_canonical;
                Some((
                    Arc::new(morph::canonical(class)),
                    format!("canonical {}", class.name()),
                ))
            }
            CellSource::Network => None,
        };
        egui::CollapsingHeader::new("Synapse placement")
            .id_salt("ne_syn_preview")
            .default_open(true)
            .show(ui, |ui| {
                let Some((m, name)) = morph else {
                    ui.label("Placement is shown on a morphology or canonical cell; network cells place at run time.");
                    return;
                };
                if ui
                    .add_enabled(self.p2.syn_job.is_none(), egui::Button::new("Place on the cell"))
                    .clicked()
                {
                    let species = self.morph_species.clone();
                    self.p2.syn_job = Some(Job::spawn("placing synapses", move |_| {
                        let placed = synaptome::place(&m, &spec);
                        let report = morph::analyse(&name, "cell", "preview", &m, &hints(&species), 20_000);
                        Ok((report, placed))
                    }));
                }
                job_row(ui, &mut self.p2.syn_job);
                let p2 = &mut self.p2;
                if let Some((report, placed)) = &p2.syn_preview {
                    synapse_summary_ui(ui, placed);
                    let markers: Vec<([f32; 3], Color32)> = placed
                        .synapses
                        .iter()
                        .map(|s| {
                            (
                                [s.xyz[0] as f32, s.xyz[1] as f32, s.xyz[2] as f32],
                                SERIES[(s.group + 3) % SERIES.len()],
                            )
                        })
                        .collect();
                    let (y, p, z) = p2.syn_view;
                    p2.syn_view = morph_view(ui, report, 260.0, y, p, z, 0, &markers);
                }
            });
    }

    // -------------------------------------------------------------- launch

    /// Launch controls inside the Embody window. Returns a request when the
    /// user launches.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn launch_controls(
        p2: &mut Phase2,
        ui: &mut egui::Ui,
        bodies: &[Embodiment],
        network: &str,
        source: &EmbodySource,
        body: &Embodiment,
        body_sel: &mut Option<String>,
        engine: &mut Engine,
        check: Option<&BindingCheck>,
        net: Option<&NetworkIo>,
    ) -> Option<LaunchRequest> {
        if p2.emb_form.is_none() {
            let schema = launch::embody_form(bodies);
            p2.emb_values = form::default_values(&schema);
            p2.emb_form = Some(schema);
        }
        let schema = p2.emb_form.as_ref()?;
        // The window's body and engine pickers are the truth; the form
        // mirrors them, and an accepted proposal moves them.
        p2.emb_values["embody"]["body"] = json!(body.id);
        p2.emb_values["embody"]["engine"] = json!(engine_key(*engine));
        ui.separator();
        ui.strong("Launch");
        if let Some(r) = launch::refusal(*engine) {
            ui.add_enabled(false, egui::Button::new("Launch with this network"));
            ui.colored_label(SIZ_MARK, r);
            return None;
        }
        let _ = proposal_overlay(
            ui,
            "ne_emb_proposal",
            schema,
            &mut p2.emb_values,
            &mut p2.emb_proposal,
            &mut p2.emb_text,
        );
        form_ui(ui, schema, &mut p2.emb_values);
        if let Some(b) = p2.emb_values["embody"]["body"].as_str()
            && b != body.id
            && bodies.iter().any(|x| x.id == b)
        {
            *body_sel = Some(b.to_string());
        }
        if let Some(e) = p2.emb_values["embody"]["engine"]
            .as_str()
            .and_then(engine_from)
            && e != *engine
        {
            *engine = e;
        }
        if matches!(source, EmbodySource::Live) {
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut p2.shared_live, false, "a copy of the open network");
                ui.add_enabled_ui(p2.ipc_path.is_some(), |ui| {
                    ui.radio_value(&mut p2.shared_live, true, "the open network itself (IPC)")
                        .on_hover_text("The body talks to the running network through the app's IPC socket; it learns while the body moves")
                        .on_disabled_hover_text("Needs a build with robot I/O (feature robot_io)");
                });
            });
        }
        let ready = check.is_some_and(|c| c.bindable && c.problems.is_empty()) && net.is_some();
        let why = match (source, check, net) {
            (EmbodySource::Unknown, _, _) => {
                Some("convert the circuit first (with a body), then Embody the converted network")
            }
            (EmbodySource::Table(_), _, _) => {
                Some("open Embody from the library entry or the open network")
            }
            (_, None, _) | (_, _, None) => Some("waiting for the binding check"),
            (_, Some(c), _) if !c.bindable || !c.problems.is_empty() => {
                Some("the binding check does not pass")
            }
            _ => None,
        };
        let mut req = None;
        ui.horizontal_wrapped(|ui| {
            let b = ui
                .add_enabled(
                    ready && why.is_none() && p2.launch_job.is_none(),
                    egui::Button::new(format!("Launch in {}", engine.title())),
                )
                .on_hover_text(
                    "Starts the brain server and the simulated body with this network; a co-view \
                     window follows the robot and the brain frame by frame",
                );
            if let Some(w) = why {
                ui.label(egui::RichText::new(w).weak());
            }
            if b.clicked()
                && let (Some(c), Some(n)) = (check, net)
            {
                req = Some(LaunchRequest {
                    network: network.to_string(),
                    source: source.clone(),
                    body: body.clone(),
                    engine: *engine,
                    check: c.clone(),
                    net: n.clone(),
                    opts: launch::options_from(&p2.emb_values),
                    shared_live: p2.shared_live && p2.ipc_path.is_some(),
                });
            }
        });
        if let Some(c) = check {
            ui.label(egui::RichText::new(format!("Portability: {}", c.portability)).weak());
        }
        job_row(ui, &mut p2.launch_job);
        req
    }

    pub(super) fn start_launch(&mut self, req: LaunchRequest, runner: &Arc<RwLock<Runner>>) {
        let runner = runner.clone();
        let ipc = self.p2.ipc_path.clone();
        if req.shared_live {
            self.p2.ipc_bind_request = true;
        }
        let label = format!("launching {} in {}", req.body.id, req.engine.title());
        self.p2.launch_job = Some(Job::spawn(label, move |cancel| {
            let emb_dir = embody::embodiments_dir();
            let id = launch::new_id();
            let dir = launch::session_dir(&id);
            std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let brain = match (&req.source, req.shared_live, ipc) {
                (EmbodySource::Live, true, Some(sock)) => {
                    // The app binds its IPC socket on request; wait for it.
                    let sock = PathBuf::from(sock);
                    let t0 = Instant::now();
                    while !sock.exists() {
                        if cancel.load(Ordering::Relaxed) || t0.elapsed() > Duration::from_secs(15)
                        {
                            return Err(format!(
                                "the app's IPC socket {} is not bound",
                                sock.display()
                            ));
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Brain::Ipc(sock)
                }
                (EmbodySource::Live, _, _) => {
                    // A copy of the open network: one read lock while the
                    // snapshot is taken, then written outside the lock.
                    let json = runner
                        .blocking_read()
                        .export_network_json()
                        .map_err(|e| e.to_string())?;
                    let p = dir.join("network.json");
                    std::fs::write(&p, json).map_err(|e| format!("{}: {e}", p.display()))?;
                    Brain::Snapshot(p)
                }
                (EmbodySource::File(p), _, _) => Brain::Snapshot(p.clone()),
                _ => return Err("this network has no file to launch".into()),
            };
            let tools = launch::tools(&launch::repo_of(&emb_dir));
            let plan = launch::plan(
                &emb_dir, &dir, &req.body, req.engine, &req.check, &req.net, brain, req.opts,
                &tools,
            )?;
            let _ = &req.network;
            let session = Session::start(id, plan)?;
            let names = |v: &[Option<String>]| -> Vec<String> {
                v.iter()
                    .enumerate()
                    .map(|(i, l)| l.clone().unwrap_or_else(|| format!("#{i}")))
                    .collect()
            };
            Ok(SessionView::new(
                session,
                names(&req.net.sensory),
                names(&req.net.outputs),
            ))
        }));
    }

    /// Co-view windows of running and finished launches.
    pub(super) fn sessions_ui(&mut self, ctx: &egui::Context) {
        for (k, v) in self.p2.sessions.iter_mut().enumerate() {
            if !v.open {
                continue;
            }
            let mut open = true;
            let st = &v.status;
            egui::Window::new(format!(
                "Co-view: {} · {} · {}",
                st.body,
                st.engine.title(),
                short(&st.network, 32)
            ))
            .id(egui::Id::new(("ne_coview", &v.session.id)))
            .open(&mut open)
            .default_width(900.0)
            .default_pos(Pos2::new(80.0 + 24.0 * k as f32, 80.0 + 24.0 * k as f32))
            .show(ctx, |ui| coview_ui(ui, v));
            if !open {
                v.session.stop();
                v.open = false;
            }
        }
    }
}

fn atlas_node_ui(
    ui: &mut egui::Ui,
    a: &Atlas,
    i: usize,
    sel: Option<usize>,
    show_empty: bool,
    pick: &mut Option<usize>,
) {
    let n = &a.nodes[i];
    if n.entries == 0 && !show_empty {
        return;
    }
    let text = format!(
        "{}{} · {} entries{}",
        n.name,
        n.acronym
            .as_deref()
            .map_or(String::new(), |a| format!(" ({a})")),
        n.entries,
        if n.cells > 0 {
            format!(" · {} cells", n.cells)
        } else {
            String::new()
        }
    );
    let visible: Vec<usize> = n
        .children
        .iter()
        .copied()
        .filter(|c| show_empty || a.nodes[*c].entries > 0)
        .collect();
    if visible.is_empty() {
        if ui.selectable_label(sel == Some(i), text).clicked() {
            *pick = Some(i);
        }
        return;
    }
    let id = ui.make_persistent_id(("ne_atlas_node", &n.id));
    egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), id, n.depth == 0)
        .show_header(ui, |ui| {
            if ui.selectable_label(sel == Some(i), text).clicked() {
                *pick = Some(i);
            }
        })
        .body(|ui| {
            for c in visible {
                atlas_node_ui(ui, a, c, sel, show_empty, pick);
            }
        });
}

/// Placed synapses per group, and any notes.
pub(super) fn synapse_summary_ui(ui: &mut egui::Ui, p: &PlacementReport) {
    ui.horizontal_wrapped(|ui| {
        ui.label(format!("{} synapses:", p.synapses.len()));
        for (i, (name, kind, asked, placed)) in p.groups.iter().enumerate() {
            ui.label(
                egui::RichText::new(format!("{name} ({kind:?}) {placed}/{asked}"))
                    .color(SERIES[(i + 3) % SERIES.len()]),
            );
        }
    });
    for n in &p.notes {
        ui.label(egui::RichText::new(n).weak());
    }
}

fn edge_stats_ui(ui: &mut egui::Ui, s: &EdgeStats) {
    egui::CollapsingHeader::new(format!(
        "{} · {} rows · {:.1} s",
        s.population, s.rows, s.seconds
    ))
    .id_salt(("ne_edge_stats", &s.population))
    .default_open(true)
    .show(ui, |ui| {
        egui::Grid::new(("ne_edge_grid", &s.population))
            .num_columns(2)
            .show(ui, |ui| {
                let mut row = |k: &str, v: String| {
                    ui.label(k);
                    ui.label(v);
                    ui.end_row();
                };
                row(
                    "Source → target",
                    format!(
                        "{} → {}",
                        s.source.as_deref().unwrap_or("?"),
                        s.target.as_deref().unwrap_or("?")
                    ),
                );
                row("Synapses", s.synapses.to_string());
                row(
                    "Connections",
                    format!("{:.0} ({})", s.connections, s.connections_basis),
                );
                row(
                    "Excitatory / inhibitory rows",
                    format!("{} / {}", s.excitatory_rows, s.inhibitory_rows),
                );
                for (name, m) in &s.columns {
                    row(
                        name,
                        format!(
                            "n {} · mean {} · min {} · max {}",
                            m.n,
                            m.mean().map_or("–".into(), fmt_num),
                            fmt_num(m.min),
                            fmt_num(m.max)
                        ),
                    );
                }
                if !s.syn_type_ids.is_empty() {
                    row(
                        "Synapse types",
                        s.syn_type_ids
                            .iter()
                            .map(|(t, n)| format!("{t}: {n}"))
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                let top = |v: &[(u64, u64)]| {
                    v.iter()
                        .take(5)
                        .map(|(id, n)| format!("{id} ({n})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                row("Highest in-degree", top(&s.top_in_degree));
                row("Highest out-degree", top(&s.top_out_degree));
            });
    });
}

/// An x-y line plot of series (points joined in x order), labelled.
fn xy_plot(
    ui: &mut egui::Ui,
    title: &str,
    x_title: &str,
    series: &[campaign::Series],
    height: f32,
) {
    ui.label(format!("{title} against {x_title}"));
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(0x19, 0x19, 0x19));
    let plot = Rect::from_min_max(
        rect.min + Vec2::new(52.0, 8.0),
        rect.max - Vec2::new(150.0, 18.0),
    );
    let pts = series.iter().flat_map(|s| s.points.iter());
    let (mut x0, mut x1, mut y0, mut y1) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    for p in pts {
        if p[0].is_finite() && p[1].is_finite() {
            x0 = x0.min(p[0]);
            x1 = x1.max(p[0]);
            y0 = y0.min(p[1]);
            y1 = y1.max(p[1]);
        }
    }
    let font = egui::FontId::proportional(11.0);
    let grey = Color32::from_gray(0xa0);
    if !x0.is_finite() {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "no values",
            font,
            grey,
        );
        return;
    }
    if x1 <= x0 {
        x1 = x0 + 1.0;
    }
    if y1 <= y0 {
        y1 = y0 + 1.0;
    }
    let pad = (y1 - y0) * 0.05;
    let (y0, y1) = (y0 - pad, y1 + pad);
    let map = |x: f64, y: f64| {
        Pos2::new(
            plot.min.x + ((x - x0) / (x1 - x0)) as f32 * plot.width(),
            plot.max.y - ((y - y0) / (y1 - y0)) as f32 * plot.height(),
        )
    };
    painter.line_segment(
        [plot.left_bottom(), plot.right_bottom()],
        Stroke::new(1.0, grey),
    );
    painter.line_segment(
        [plot.left_bottom(), plot.left_top()],
        Stroke::new(1.0, grey),
    );
    for (t, x) in [(fmt_num(x0), x0), (fmt_num(x1), x1)] {
        painter.text(
            map(x, y0) + Vec2::new(0.0, 3.0),
            egui::Align2::CENTER_TOP,
            t,
            font.clone(),
            grey,
        );
    }
    for (t, y) in [(fmt_num(y0), y0), (fmt_num(y1), y1)] {
        painter.text(
            map(x0, y) - Vec2::new(4.0, 0.0),
            egui::Align2::RIGHT_CENTER,
            t,
            font.clone(),
            grey,
        );
    }
    let mut hover: Option<String> = None;
    let pointer = resp.hover_pos();
    for (i, s) in series.iter().enumerate() {
        let c = SERIES[i % SERIES.len()];
        let mut p: Vec<[f64; 2]> = s.points.clone();
        p.sort_by(|a, b| a[0].total_cmp(&b[0]));
        let line: Vec<Pos2> = p.iter().map(|q| map(q[0], q[1])).collect();
        if line.len() > 1 {
            painter.add(egui::Shape::line(line.clone(), Stroke::new(2.0, c)));
        }
        for (q, sp) in p.iter().zip(&line) {
            painter.circle_filled(*sp, 3.0, c);
            if let Some(m) = pointer
                && m.distance(*sp) < 6.0
            {
                hover = Some(format!(
                    "{}: x {} · y {}",
                    s.label,
                    fmt_num(q[0]),
                    fmt_num(q[1])
                ));
            }
        }
        // Direct labels at the right edge (identity never by colour alone).
        if let Some(last) = line.last() {
            painter.text(
                Pos2::new(plot.max.x + 6.0, last.y),
                egui::Align2::LEFT_CENTER,
                short(&s.label, 22),
                font.clone(),
                c,
            );
        }
    }
    if let Some(h) = hover {
        resp.on_hover_text(h);
    }
}

/// The co-view: robot and brain at the same trace frame.
fn coview_ui(ui: &mut egui::Ui, v: &mut SessionView) {
    let st = v.status.clone();
    ui.horizontal_wrapped(|ui| {
        let colour = match st.phase {
            Phase::Running => SERIES[2],
            Phase::Failed => POS,
            Phase::Finished => Color32::from_gray(0xa0),
            _ => SIZ_MARK,
        };
        ui.colored_label(colour, format!("{:?}", st.phase).to_lowercase());
        ui.label(&st.message);
        ui.label(format!(
            "· {} frames · step {}",
            st.frames_seen,
            st.last_step.map_or("–".into(), |s| s.to_string())
        ));
        if !matches!(st.phase, Phase::Finished | Phase::Failed) && ui.button("Stop").clicked() {
            v.session.stop();
        }
    });
    ui.label(egui::RichText::new(format!("Portability: {}", st.portability)).weak());
    for n in &st.notes {
        ui.label(egui::RichText::new(n).weak());
    }
    if v.frames.is_empty() {
        ui.label(
            "Waiting for the first traced frame (the trace is written in blocks; a \
             viewer-mode run shows the robot in the engine's own window meanwhile).",
        );
    } else {
        ui.horizontal(|ui| {
            ui.checkbox(&mut v.follow, "follow live");
            let max = v.frames.len() - 1;
            let mut at = v.at.min(max);
            if ui
                .add(egui::Slider::new(&mut at, 0..=max).show_value(false))
                .changed()
            {
                v.follow = false;
            }
            v.at = at;
            let f = &v.frames[at];
            ui.label(format!("step {} · t {:.3} s", f.step, f.time_s));
        });
        let at = v.at.min(v.frames.len() - 1);
        ui.columns(2, |cols| {
            robot_view(&mut cols[0], &v.frames, at);
            brain_view(&mut cols[1], &v.frames, at, &v.sensor_names, &v.motor_names);
        });
    }
    egui::CollapsingHeader::new("Log")
        .id_salt(("ne_coview_log", &st.id))
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("ne_coview_log_scroll", &st.id))
                .max_height(160.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for l in st.log.iter().rev().take(200).rev() {
                        ui.monospace(l);
                    }
                });
        });
}

/// Top (x-y) and side (x-z) views of the body at frame `at`, with the root
/// body's recent path.
fn robot_view(ui: &mut egui::Ui, frames: &VecDeque<Frame>, at: usize) {
    ui.strong("Robot");
    let f = &frames[at];
    let trail: Vec<[f64; 3]> = frames
        .iter()
        .take(at + 1)
        .rev()
        .take(600)
        .filter_map(|f| f.bodies.first().copied())
        .collect();
    let w = ui.available_width().max(160.0);
    for (title, ax) in [("top (x, y)", 1usize), ("side (x, z)", 2usize)] {
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 170.0), Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_rgb(0x19, 0x19, 0x19));
        let pts: Vec<[f64; 2]> = f
            .bodies
            .iter()
            .chain(trail.iter())
            .map(|p| [p[0], p[ax]])
            .collect();
        let (mut x0, mut x1, mut y0, mut y1) = (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        );
        for p in &pts {
            x0 = x0.min(p[0]);
            x1 = x1.max(p[0]);
            y0 = y0.min(p[1]);
            y1 = y1.max(p[1]);
        }
        if ax == 2 {
            y0 = y0.min(0.0);
        }
        let span = (x1 - x0).max(y1 - y0).max(0.2) * 1.15;
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let s = (rect.width().min(rect.height()) - 16.0) as f64 / span;
        let map = |x: f64, y: f64| {
            Pos2::new(
                rect.center().x + ((x - cx) * s) as f32,
                rect.center().y - ((y - cy) * s) as f32,
            )
        };
        let grey = Color32::from_gray(0x70);
        if ax == 2 {
            painter.line_segment(
                [
                    Pos2::new(rect.min.x, map(0.0, 0.0).y),
                    Pos2::new(rect.max.x, map(0.0, 0.0).y),
                ],
                Stroke::new(1.0, grey),
            );
        }
        if trail.len() > 1 {
            let line: Vec<Pos2> = trail.iter().map(|p| map(p[0], p[ax])).collect();
            painter.add(egui::Shape::line(line, Stroke::new(1.5, SERIES[0])));
        }
        for (i, b) in f.bodies.iter().enumerate() {
            let c = if i == 0 {
                SIZ_MARK
            } else {
                Color32::from_gray(0xd0)
            };
            painter.circle_filled(map(b[0], b[ax]), if i == 0 { 4.5 } else { 2.5 }, c);
        }
        painter.text(
            rect.min + Vec2::new(6.0, 4.0),
            egui::Align2::LEFT_TOP,
            format!("{title} · {:.2} m across", span),
            egui::FontId::proportional(11.0),
            Color32::from_gray(0xa0),
        );
    }
}

/// Sensor inputs and motor outputs at frame `at`, and motor activity over
/// the kept frames with the same frame marked.
fn brain_view(
    ui: &mut egui::Ui,
    frames: &VecDeque<Frame>,
    at: usize,
    sensor_names: &[String],
    motor_names: &[String],
) {
    ui.strong("Brain");
    let f = &frames[at];
    if let Some(s) = f.applied_spikes {
        ui.label(format!("{s} spikes applied this frame"));
    }
    let bars = |ui: &mut egui::Ui, title: &str, vals: &[f64], names: &[String], colour: Color32| {
        ui.label(format!("{title} ({})", vals.len()));
        let max = vals.iter().fold(0.0f64, |m, v| m.max(v.abs())).max(1e-9);
        egui::ScrollArea::vertical()
            .id_salt(("ne_coview_bars", title))
            .max_height(150.0)
            .show(ui, |ui| {
                for (i, v) in vals.iter().enumerate() {
                    let (rect, resp) = ui
                        .allocate_exact_size(Vec2::new(ui.available_width(), 11.0), Sense::hover());
                    let p = ui.painter_at(rect);
                    let lw = 110.0f32.min(rect.width() * 0.4);
                    let name = names.get(i).map_or_else(|| format!("#{i}"), |n| n.clone());
                    p.text(
                        rect.left_center(),
                        egui::Align2::LEFT_CENTER,
                        short(&name, 16),
                        egui::FontId::proportional(9.5),
                        Color32::from_gray(0xb0),
                    );
                    let bw = ((v.abs() / max) as f32) * (rect.width() - lw - 4.0);
                    p.rect_filled(
                        Rect::from_min_size(
                            Pos2::new(rect.min.x + lw, rect.min.y + 1.0),
                            Vec2::new(bw.max(1.0), 9.0),
                        ),
                        1.0,
                        if *v < 0.0 { SERIES[1] } else { colour },
                    );
                    resp.on_hover_text(format!("{name}: {}", fmt_num(*v)));
                }
            });
    };
    bars(ui, "Sensors in", &f.sensors, sensor_names, SERIES[0]);
    bars(ui, "Motors out", &f.motors, motor_names, SERIES[2]);
    // Motor activity over the kept frames, the shown frame marked.
    let w = ui.available_width().max(160.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 70.0), Sense::hover());
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(0x19, 0x19, 0x19));
    let n = frames.len();
    let act: Vec<f64> = frames
        .iter()
        .map(|f| {
            if f.motors.is_empty() {
                0.0
            } else {
                f.motors.iter().map(|m| m.abs()).sum::<f64>() / f.motors.len() as f64
            }
        })
        .collect();
    let hi = act.iter().fold(0.0f64, |m, v| m.max(*v)).max(1e-9);
    let x = |i: usize| rect.min.x + 4.0 + (i as f32 / (n.max(2) - 1) as f32) * (rect.width() - 8.0);
    let y = |v: f64| rect.max.y - 4.0 - (v / hi) as f32 * (rect.height() - 8.0);
    let line: Vec<Pos2> = act
        .iter()
        .enumerate()
        .map(|(i, v)| Pos2::new(x(i), y(*v)))
        .collect();
    if line.len() > 1 {
        painter.add(egui::Shape::line(line, Stroke::new(1.5, SERIES[2])));
    }
    painter.line_segment(
        [Pos2::new(x(at), rect.min.y), Pos2::new(x(at), rect.max.y)],
        Stroke::new(1.5, SIZ_MARK),
    );
    painter.text(
        rect.min + Vec2::new(6.0, 4.0),
        egui::Align2::LEFT_TOP,
        "mean motor output over the kept frames",
        egui::FontId::proportional(11.0),
        Color32::from_gray(0xa0),
    );
}
