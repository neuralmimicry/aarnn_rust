// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Neuro Explorer tab: model library, circuit analytics, morphology viewer
//! and single-neuron simulation over AARNN networks and local files.
//!
//! The science lives in `crate::neuro_explorer`; this is the egui front
//! end. Nothing here runs on the UI thread except drawing: every scan,
//! load and simulation is a background job (its own thread, Rayon work on
//! the explorer's own pool). A live network is read through short read
//! locks, one weight chunk at a time, so it keeps stepping meanwhile.
//! Phase 2 (SONATA conversion, ion channels, synapses, campaigns, atlas,
//! Embody launch and co-view) is in `phase2`.

mod phase2;

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::neuro_explorer::analytics::{
    self, AnalyticsOptions, CircuitAnalytics, DrillDown, Grouping, Histogram, PathwayMatrix,
};
use crate::neuro_explorer::embody::{self, Embodiment, Engine};
use crate::neuro_explorer::form::{self, FieldKind, FormSchema};
use crate::neuro_explorer::library::{self, EntryKind, LibraryEntry, LibraryFilter, ScanOptions};
use crate::neuro_explorer::morph::{
    self, APICAL, AXON, BASAL, Morphology, MorphologyReport, NeuronTopology, TOPOLOGY_CLASSES,
    TopologyHints,
};
use crate::neuro_explorer::network::{self, MatrixKind, NodeTable};
use crate::neuro_explorer::single_neuron::{self as sn, CellSpec, SimResult};
use crate::neuro_explorer::{Task, run_isolated};
use crate::runner::{Runner, Snapshot};

// Palette (dark surface): categorical slots in fixed order, a one-hue
// sequential ramp for magnitude, blue/red around a grey midpoint for sign.
const SERIES: [Color32; 8] = [
    Color32::from_rgb(0x33, 0x8c, 0xed),
    Color32::from_rgb(0xe7, 0x66, 0x24),
    Color32::from_rgb(0x00, 0xa8, 0x88),
    Color32::from_rgb(0xd2, 0x8e, 0x05),
    Color32::from_rgb(0xe2, 0x4d, 0x8b),
    Color32::from_rgb(0x0a, 0xac, 0x23),
    Color32::from_rgb(0x98, 0x87, 0xef),
    Color32::from_rgb(0xeb, 0x62, 0x63),
];
const SEQ: [Color32; 7] = [
    Color32::from_rgb(0x0e, 0x3d, 0x7e),
    Color32::from_rgb(0x17, 0x57, 0xac),
    Color32::from_rgb(0x23, 0x70, 0xcd),
    Color32::from_rgb(0x33, 0x8c, 0xed),
    Color32::from_rgb(0x6a, 0xab, 0xf1),
    Color32::from_rgb(0x9d, 0xc8, 0xf7),
    Color32::from_rgb(0xcc, 0xe3, 0xfd),
];
const NEG: Color32 = Color32::from_rgb(0x33, 0x8c, 0xed);
const POS: Color32 = Color32::from_rgb(0xeb, 0x62, 0x63);
const MID: Color32 = Color32::from_rgb(0x38, 0x38, 0x38);
const EMPTY: Color32 = Color32::from_rgb(0x22, 0x22, 0x22);
const SIZ_MARK: Color32 = Color32::from_rgb(0xfb, 0xb3, 0x15);

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

fn sequential(t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0) * (SEQ.len() - 1) as f32;
    let i = (t.floor() as usize).min(SEQ.len() - 2);
    lerp(SEQ[i], SEQ[i + 1], t - i as f32)
}

fn diverging(t: f32) -> Color32 {
    if t < 0.0 {
        lerp(MID, NEG, -t)
    } else {
        lerp(MID, POS, t)
    }
}

fn section_colour(t: i32) -> (Color32, &'static str) {
    match t {
        AXON => (SERIES[0], "axon"),
        BASAL => (SERIES[1], "basal dendrite"),
        APICAL => (SERIES[2], "apical dendrite"),
        _ => (SERIES[4], "other neurite"),
    }
}

fn short(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(n.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn fmt_num(x: f64) -> String {
    let a = x.abs();
    if x == 0.0 {
        "0".into()
    } else if !(1e-3..1e5).contains(&a) {
        format!("{x:.3e}")
    } else if a >= 100.0 {
        format!("{x:.1}")
    } else {
        format!("{x:.3}")
    }
}

/// A background job: a thread whose result arrives over a channel.
struct Job<T> {
    label: String,
    rx: mpsc::Receiver<Result<T, String>>,
    cancel: Arc<AtomicBool>,
    started: Instant,
    /// Progress reported by the worker (jobs started with `spawn_task`).
    progress: Option<Task>,
}

impl<T: Send + 'static> Job<T> {
    fn spawn<F>(label: impl Into<String>, f: F) -> Self
    where
        F: FnOnce(&AtomicBool) -> Result<T, String> + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let c = cancel.clone();
        let label = label.into();
        let _ = std::thread::Builder::new()
            .name("neuro-explorer-job".into())
            .spawn(move || {
                let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(&c)))
                    .unwrap_or_else(|_| Err("the job panicked".into()));
                let _ = tx.send(r);
            });
        Job {
            label,
            rx,
            cancel,
            started: Instant::now(),
            progress: None,
        }
    }

    /// A job that reports progress (shown as a bar) and shares its cancel
    /// flag with the worker's [`Task`].
    fn spawn_task<F>(label: impl Into<String>, f: F) -> Self
    where
        F: FnOnce(&Task) -> Result<T, String> + Send + 'static,
    {
        let task = Task::new();
        let t = task.clone();
        let mut j = Job::spawn(label, move |_| f(&t));
        j.cancel = task.cancel.clone();
        j.progress = Some(task);
        j
    }

    fn poll(&self) -> Option<Result<T, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("the job stopped".into())),
        }
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Take a finished job's result (`None` while running).
fn finish<T: Send + 'static>(job: &mut Option<Job<T>>) -> Option<Result<T, String>> {
    let r = job.as_ref()?.poll()?;
    *job = None;
    Some(r)
}

fn job_row<T: Send + 'static>(ui: &mut egui::Ui, job: &mut Option<Job<T>>) {
    if let Some(j) = job.as_ref() {
        let p = j.progress.as_ref().map(Task::snapshot);
        ui.horizontal(|ui| {
            let secs = j.started.elapsed().as_secs_f32();
            match p.as_ref().and_then(|p| p.fraction().map(|f| (p, f))) {
                Some((p, f)) => {
                    let text = format!(
                        "{} · {} {}/{} {} · {secs:.1} s",
                        j.label,
                        p.stage,
                        p.done,
                        p.total,
                        short(&p.message, 40)
                    );
                    ui.add(egui::ProgressBar::new(f).desired_width(320.0).text(text));
                }
                None => {
                    ui.spinner();
                    let stage = p
                        .as_ref()
                        .filter(|p| !p.stage.is_empty())
                        .map(|p| format!(" · {} {}", p.stage, short(&p.message, 40)))
                        .unwrap_or_default();
                    ui.label(format!("{}{stage} · {secs:.1} s", j.label));
                }
            }
            if j.cancel.load(Ordering::Relaxed) {
                ui.label(egui::RichText::new("cancelling…").weak());
            } else if ui.small_button("Cancel").clicked() {
                j.cancel.store(true, Ordering::Relaxed);
            }
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tab {
    Library,
    Analytics,
    Morphology,
    SingleNeuron,
    Channels,
    Campaigns,
}

/// Where the weights of an analysed circuit come from.
#[derive(Clone)]
enum CircuitData {
    Live(Arc<RwLock<Runner>>),
    Snapshot(Arc<Snapshot>),
}

/// An analysed circuit.
struct CircuitView {
    label: String,
    data: CircuitData,
    table: Arc<NodeTable>,
    kinds: Vec<(MatrixKind, usize, usize)>,
    analytics: CircuitAnalytics,
    wall_ms: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Metric {
    Probability,
    Count,
    MeanWeight,
    InhibitoryShare,
}

impl Metric {
    const ALL: [Metric; 4] = [
        Metric::Probability,
        Metric::Count,
        Metric::MeanWeight,
        Metric::InhibitoryShare,
    ];

    fn label(self) -> &'static str {
        match self {
            Metric::Probability => "connection probability",
            Metric::Count => "connections",
            Metric::MeanWeight => "mean weight (signed)",
            Metric::InhibitoryShare => "inhibitory share",
        }
    }

    fn value(self, p: &PathwayMatrix, a: usize, b: usize) -> f64 {
        let i = a * p.n() + b;
        match self {
            Metric::Probability => p.probability(a, b),
            Metric::Count => p.connections[i] as f64,
            Metric::MeanWeight => p.mean_weight(a, b),
            Metric::InhibitoryShare => {
                if p.connections[i] == 0 {
                    0.0
                } else {
                    p.inhibitory[i] as f64 / p.connections[i] as f64
                }
            }
        }
    }
}

/// A loaded morphology.
struct MorphSlot {
    report: MorphologyReport,
    morphology: Arc<Morphology>,
    path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CellSource {
    Network,
    MorphA,
    MorphB,
    Canonical,
}

/// Results of a single-neuron run (one per scan coordinate).
struct SimRun {
    cell: String,
    runs: Vec<(String, SimResult)>,
}

/// Where the Embody window reads the network's labelled I/O.
#[derive(Clone)]
enum EmbodySource {
    Live,
    File(PathBuf),
    Table(Arc<NodeTable>),
    /// Chosen at import (SONATA circuits): only the body side is shown.
    Unknown,
}

/// The Embody window: the network, the chosen body and engine, and the
/// binding check.
struct EmbodyPanel {
    network: String,
    source: EmbodySource,
    net: Option<embody::NetworkIo>,
    net_job: Option<Job<embody::NetworkIo>>,
    body: Option<String>,
    engine: Engine,
    check: Option<embody::BindingCheck>,
    check_key: Option<(String, Engine)>,
    check_job: Option<Job<embody::BindingCheck>>,
}

/// State of the Neuro Explorer tab.
pub(super) struct NeuroExplorer {
    tab: Tab,
    status: Option<String>,
    // Library.
    lib_dir: String,
    lib_entries: Vec<LibraryEntry>,
    lib_filter: LibraryFilter,
    lib_selected: Option<String>,
    lib_job: Option<Job<Vec<LibraryEntry>>>,
    // Analytics.
    an_live: bool,
    an_file: String,
    an_opts: AnalyticsOptions,
    an_metric: Metric,
    an_auto: bool,
    an_every_s: f32,
    an_last: Option<Instant>,
    an_view: Option<CircuitView>,
    an_job: Option<Job<CircuitView>>,
    an_cell: Option<(usize, usize)>,
    drill: Option<DrillDown>,
    drill_job: Option<Job<DrillDown>>,
    // Morphology.
    morph: [Option<MorphSlot>; 2],
    morph_job: [Option<Job<MorphSlot>>; 2],
    morph_species: String,
    morph_canonical: NeuronTopology,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    // Single neuron.
    cell_source: CellSource,
    cell_global: usize,
    cell_model: String,
    cell_preset: String,
    form: FormSchema,
    form_values: Value,
    /// Proposed-change overlay: per-field changes from an assistant, each
    /// with its accept flag. Nothing is applied until the user accepts.
    proposal: Option<Vec<(form::FieldChange, bool)>>,
    proposal_text: String,
    // Embody: put a network in a body.
    embody: Option<EmbodyPanel>,
    embody_bodies: Option<Vec<Embodiment>>,
    embody_job: Option<Job<Vec<Embodiment>>>,
    sim_job: Option<Job<SimRun>>,
    sim: Option<SimRun>,
    sim_coord: usize,
    sim_sweep: Option<usize>,
    /// SONATA, ion channels, synapses, campaigns, atlas, launch.
    p2: phase2::Phase2,
}

/// Builds the simulated cell on a worker (it may read the live network).
type CellBuilder = Box<dyn FnOnce(&AtomicBool) -> Result<CellSpec, String> + Send>;

impl NeuroExplorer {
    /// The proposed-change hook for assistants (chat, MCP, agents): whole
    /// single-neuron form values are turned into per-field changes shown
    /// over the form. The user accepts or rejects each; nothing runs here.
    pub(super) fn propose_single_neuron(&mut self, proposed: &Value) {
        let changes = form::diff(&self.form, &self.form_values, proposed);
        self.proposal = if changes.is_empty() {
            None
        } else {
            Some(changes.into_iter().map(|c| (c, true)).collect())
        };
        self.tab = Tab::SingleNeuron;
    }

    fn open_embody(&mut self, network: String, source: EmbodySource) {
        let net = matches!(source, EmbodySource::Unknown).then(|| embody::NetworkIo {
            name: network.clone(),
            ..Default::default()
        });
        self.embody = Some(EmbodyPanel {
            network,
            source,
            net,
            net_job: None,
            body: None,
            engine: Engine::Mujoco,
            check: None,
            check_key: None,
            check_job: None,
        });
        if self.embody_bodies.is_none() && self.embody_job.is_none() {
            self.embody_job = Some(Job::spawn("reading the embodiment registry", |_| {
                Ok(embody::embodiments(&embody::embodiments_dir()))
            }));
        }
    }

    /// Start or collect the Embody window's background work: the network's
    /// labelled I/O and the binding check for the chosen body and engine.
    fn embody_jobs(&mut self, runner: &Arc<RwLock<Runner>>) {
        let Some(panel) = self.embody.as_mut() else {
            return;
        };
        if panel.net.is_none() && panel.net_job.is_none() {
            let name = panel.network.clone();
            match panel.source.clone() {
                EmbodySource::Live => {
                    let runner = runner.clone();
                    panel.net_job =
                        Some(Job::spawn("reading the network's I/O labels", move |_| {
                            let g = runner.blocking_read();
                            let t = network::node_table_from_runner(&g, None);
                            Ok(embody::network_io(&name, &t))
                        }));
                }
                EmbodySource::File(p) => {
                    panel.net_job =
                        Some(Job::spawn("reading the snapshot's I/O labels", move |_| {
                            let raw = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
                            let (snap, labels) =
                                network::decode_snapshot(&raw).map_err(|e| e.to_string())?;
                            let t = network::node_table_from_snapshot(&snap, labels.as_ref());
                            Ok(embody::network_io(&name, &t))
                        }));
                }
                EmbodySource::Table(t) => panel.net = Some(embody::network_io(&name, &t)),
                EmbodySource::Unknown => {}
            }
        }
        if let Some(r) = finish(&mut panel.net_job) {
            match r {
                Ok(n) => panel.net = Some(n),
                Err(e) => self.status = Some(format!("embody: {e}")),
            }
        }
        if let Some(r) = finish(&mut panel.check_job) {
            match r {
                Ok(c) => panel.check = Some(c),
                Err(e) => self.status = Some(format!("binding check: {e}")),
            }
        }
        let Some(bodies) = self.embody_bodies.as_deref() else {
            return;
        };
        let Some(body) = panel
            .body
            .as_deref()
            .and_then(|id| bodies.iter().find(|b| b.id == id))
            .or(bodies.first())
        else {
            return;
        };
        if !body.engines.iter().any(|e| e.engine == panel.engine) {
            panel.engine = Engine::Mujoco;
        }
        let key = (body.id.clone(), panel.engine);
        if panel.check_key.as_ref() != Some(&key)
            && panel.check_job.is_none()
            && let Some(net) = &panel.net
        {
            let (body, net, engine) = (body.clone(), net.clone(), panel.engine);
            // A converted SONATA circuit: which body channels have cells
            // behind them, from the report saved beside the snapshot.
            let converted = match &panel.source {
                EmbodySource::File(p) => Some(p.clone()),
                _ => None,
            };
            panel.check_key = Some(key);
            panel.check_job = Some(Job::spawn("checking the binding", move |_| {
                let mut c = embody::binding_check(&embody::embodiments_dir(), &body, engine, &net)?;
                if let Some(cb) = converted
                    .as_deref()
                    .and_then(crate::neuro_explorer::sonata_ops::cell_binding_of)
                {
                    cb.attach(&mut c);
                }
                Ok(c)
            }));
        }
    }

    fn embody_window(&mut self, ctx: &egui::Context, runner: &Arc<RwLock<Runner>>) {
        let Some(panel) = self.embody.as_mut() else {
            return;
        };
        let mut open = true;
        let bodies = self.embody_bodies.as_deref();
        let loading = self.embody_job.is_some();
        let p2 = &mut self.p2;
        let mut launch: Option<phase2::LaunchRequest> = None;
        egui::Window::new(format!("Embody: {}", short(&panel.network, 40)))
            .id(egui::Id::new("ne_embody"))
            .open(&mut open)
            .default_width(680.0)
            .show(ctx, |ui| {
                ui.label(
                    "Put this network in a body: its sensory cells take the body's sensors \
                     and its output cells drive the body's motors. Channels are bound by name.",
                );
                let Some(bodies) = bodies else {
                    ui.horizontal(|ui| {
                        if loading {
                            ui.spinner();
                        }
                        ui.label("Reading the embodiment registry…");
                    });
                    return;
                };
                if bodies.is_empty() {
                    ui.label(format!(
                        "No embodiment registry under {} (set AARNN_EMBODIMENTS_DIR).",
                        embody::embodiments_dir().display()
                    ));
                    return;
                }
                let chosen = panel.body.clone().unwrap_or_else(|| bodies[0].id.clone());
                let Some(body) = bodies.iter().find(|b| b.id == chosen) else {
                    return;
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label("Body");
                    egui::ComboBox::from_id_salt("ne_embody_body")
                        .selected_text(&chosen)
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for b in bodies {
                                let text = format!(
                                    "{}  ·  {} sensors / {} motors{}",
                                    b.id,
                                    b.sensory,
                                    b.output,
                                    if b.legacy {
                                        "  ·  trained profile"
                                    } else {
                                        ""
                                    }
                                );
                                if ui.selectable_label(b.id == chosen, text).clicked() {
                                    panel.body = Some(b.id.clone());
                                }
                            }
                        });
                    ui.label("Engine");
                    egui::ComboBox::from_id_salt("ne_embody_engine")
                        .selected_text(panel.engine.title())
                        .show_ui(ui, |ui| {
                            for e in &body.engines {
                                ui.selectable_value(&mut panel.engine, e.engine, &e.title);
                            }
                        });
                });
                match (&panel.net, &panel.source) {
                    (_, EmbodySource::Unknown) => {
                        ui.label(
                            "The circuit's inputs and outputs are chosen when it is imported; \
                             showing the body's channels and where each comes from.",
                        );
                    }
                    (Some(n), _) => {
                        let labelled = n
                            .sensory
                            .iter()
                            .chain(&n.outputs)
                            .filter(|l| l.is_some())
                            .count();
                        ui.label(format!(
                            "Network: {} sensory and {} output cells, {labelled} labelled",
                            n.sensory.len(),
                            n.outputs.len()
                        ));
                    }
                    (None, _) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Reading the network's I/O labels…");
                        });
                    }
                }
                ui.separator();
                let check = panel
                    .check
                    .as_ref()
                    .filter(|c| c.body == chosen && c.engine == panel.engine);
                match check {
                    None => {
                        if panel.check_job.is_some() {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Checking the binding…");
                            });
                        }
                    }
                    Some(c) => binding_ui(ui, c),
                }
                ui.separator();
                egui::CollapsingHeader::new("Engines for this body")
                    .id_salt("ne_embody_engines_h")
                    .show(ui, |ui| {
                        egui::Grid::new("ne_embody_engines")
                            .striped(true)
                            .num_columns(5)
                            .show(ui, |ui| {
                                ui.strong("Engine");
                                ui.strong("Asset");
                                ui.strong("Acceptance");
                                ui.strong("Notes");
                                ui.strong("Today's launcher (body's own network)");
                                ui.end_row();
                                for e in &body.engines {
                                    let mark = if e.available { "●" } else { "○" };
                                    ui.label(format!("{mark} {}", e.title));
                                    ui.label(e.asset.as_deref().unwrap_or("–"));
                                    ui.label(format!(
                                        "{}; portability {}",
                                        e.acceptance.as_deref().unwrap_or("not in matrix"),
                                        e.portability
                                    ));
                                    ui.label(&e.note);
                                    match &e.launcher {
                                        Some(cmd) if e.available => {
                                            if ui
                                                .small_button(short(cmd, 44))
                                                .on_hover_text("Copy the command")
                                                .clicked()
                                            {
                                                ui.ctx().copy_text(cmd.clone());
                                            }
                                        }
                                        _ => {
                                            ui.label("–");
                                        }
                                    }
                                    ui.end_row();
                                }
                            });
                    });
                let check = panel
                    .check
                    .as_ref()
                    .filter(|c| c.body == chosen && c.engine == panel.engine);
                launch = NeuroExplorer::launch_controls(
                    p2,
                    ui,
                    bodies,
                    &panel.network,
                    &panel.source,
                    body,
                    &mut panel.body,
                    &mut panel.engine,
                    check,
                    panel.net.as_ref(),
                );
            });
        if !open {
            self.embody = None;
        }
        if let Some(req) = launch {
            self.start_launch(req, runner);
        }
    }

    fn proposal_ui(&mut self, ui: &mut egui::Ui) {
        if let Some(s) = phase2::proposal_overlay(
            ui,
            "ne_proposal",
            &self.form,
            &mut self.form_values,
            &mut self.proposal,
            &mut self.proposal_text,
        ) {
            self.status = Some(s);
        }
    }
}

impl Default for NeuroExplorer {
    fn default() -> Self {
        let form = form::single_neuron_form();
        let form_values = form::default_values(&form);
        Self {
            tab: Tab::Library,
            status: None,
            lib_dir: library::default_library_dir().display().to_string(),
            lib_entries: Vec::new(),
            lib_filter: LibraryFilter::default(),
            lib_selected: None,
            lib_job: None,
            an_live: true,
            an_file: String::new(),
            an_opts: AnalyticsOptions::default(),
            an_metric: Metric::Probability,
            an_auto: false,
            an_every_s: 10.0,
            an_last: None,
            an_view: None,
            an_job: None,
            an_cell: None,
            drill: None,
            drill_job: None,
            morph: [None, None],
            morph_job: [None, None],
            morph_species: String::new(),
            morph_canonical: NeuronTopology::Unipolar,
            yaw: 0.6,
            pitch: 0.3,
            zoom: 1.0,
            cell_source: CellSource::Canonical,
            cell_global: 0,
            cell_model: "izh".into(),
            cell_preset: "RS".into(),
            form,
            form_values,
            proposal: None,
            proposal_text: String::new(),
            embody: None,
            embody_bodies: None,
            embody_job: None,
            sim_job: None,
            sim: None,
            sim_coord: 0,
            sim_sweep: None,
            p2: phase2::Phase2::default(),
        }
    }
}

impl super::App {
    /// Draw the Neuro Explorer tab into the central panel.
    pub(super) fn render_neuro_explorer(&mut self, ui: &mut egui::Ui) {
        let runner = self.runner.clone();
        let p2 = &mut self.neuro_explorer.p2;
        if p2.tool_tx.is_none() {
            p2.tool_tx = Some(self.tool_task_tx.clone());
        }
        p2.import_standalone = matches!(self.view_source, super::ViewSource::Standalone);
        p2.app_importing = self.pending_import.is_some();
        // Embody "the open network itself": the body reaches the running
        // network through the app's IPC socket, bound here on request.
        #[cfg(all(feature = "robot_io", unix))]
        {
            p2.ipc_path = Some(self.ipc_sock_path.clone());
            if std::mem::take(&mut p2.ipc_bind_request) && !self.ipc_connected {
                let (s, o) = match self.runner.try_read() {
                    Ok(r) => (r.net.num_sensory_neurons, r.net.num_output_neurons),
                    Err(_) => (
                        self.local_net.num_sensory_neurons,
                        self.local_net.num_output_neurons,
                    ),
                };
                let _ =
                    self.sim_tx
                        .send(super::SimControl::BindIpc(self.ipc_sock_path.clone(), s, o));
            }
        }
        self.neuro_explorer.ui(ui, &runner);
    }
}

fn hints(species: &str) -> TopologyHints {
    TopologyHints {
        species: (!species.trim().is_empty()).then(|| species.trim().to_string()),
        ..Default::default()
    }
}

impl NeuroExplorer {
    fn ui(&mut self, ui: &mut egui::Ui, runner: &Arc<RwLock<Runner>>) {
        self.poll_jobs(runner);
        ui.horizontal_wrapped(|ui| {
            for (t, name) in [
                (Tab::Library, "Model library"),
                (Tab::Analytics, "Circuit analytics"),
                (Tab::Morphology, "Morphology viewer"),
                (Tab::SingleNeuron, "Single-neuron simulation"),
                (Tab::Channels, "Ion channels"),
                (Tab::Campaigns, "Campaigns"),
            ] {
                if ui.selectable_label(self.tab == t, name).clicked() {
                    self.tab = t;
                }
            }
            if let Some(s) = &self.status {
                ui.separator();
                ui.label(egui::RichText::new(s).weak());
            }
        });
        ui.separator();
        match self.tab {
            Tab::Library => self.library_ui(ui, runner),
            Tab::Analytics => self.analytics_ui(ui, runner),
            Tab::Morphology => self.morphology_ui(ui),
            Tab::SingleNeuron => self.single_neuron_ui(ui, runner),
            Tab::Channels => self.channels_ui(ui),
            Tab::Campaigns => self.campaigns_ui(ui, runner),
        }
        self.embody_jobs(runner);
        self.embody_window(ui.ctx(), runner);
        self.sessions_ui(ui.ctx());
        let busy = self.lib_job.is_some()
            || self.embody_job.is_some()
            || self
                .embody
                .as_ref()
                .is_some_and(|p| p.net_job.is_some() || p.check_job.is_some())
            || self.an_job.is_some()
            || self.drill_job.is_some()
            || self.morph_job.iter().any(Option::is_some)
            || self.sim_job.is_some()
            || self.p2.busy();
        if busy {
            ui.ctx().request_repaint_after(Duration::from_millis(100));
        } else if self.an_auto && self.an_live {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }

    fn poll_jobs(&mut self, runner: &Arc<RwLock<Runner>>) {
        self.poll_phase2();
        if let Some(r) = finish(&mut self.lib_job) {
            match r {
                Ok(e) => {
                    self.status = Some(format!("library: {} entries", e.len()));
                    self.lib_entries = e;
                }
                Err(e) => self.status = Some(format!("library scan failed: {e}")),
            }
        }
        if let Some(r) = finish(&mut self.an_job) {
            match r {
                Ok(v) => {
                    self.status = Some(format!("analysed {} in {:.0} ms", v.label, v.wall_ms));
                    self.an_cell = None;
                    self.drill = None;
                    self.an_view = Some(v);
                }
                Err(e) => self.status = Some(format!("analytics: {e}")),
            }
            self.an_last = Some(Instant::now());
        }
        if let Some(r) = finish(&mut self.drill_job) {
            match r {
                Ok(d) => self.drill = Some(d),
                Err(e) => self.status = Some(format!("drill-down: {e}")),
            }
        }
        for k in 0..2 {
            if let Some(r) = finish(&mut self.morph_job[k]) {
                match r {
                    Ok(m) => self.morph[k] = Some(m),
                    Err(e) => self.status = Some(format!("morphology: {e}")),
                }
            }
        }
        if let Some(r) = finish(&mut self.embody_job) {
            match r {
                Ok(b) => self.embody_bodies = Some(b),
                Err(e) => self.status = Some(format!("embodiments: {e}")),
            }
        }
        if let Some(r) = finish(&mut self.sim_job) {
            match r {
                Ok(s) => {
                    self.sim_coord = 0;
                    self.sim_sweep = None;
                    self.sim = Some(s);
                }
                Err(e) => self.status = Some(format!("simulation: {e}")),
            }
        }
        if self.an_auto
            && self.an_live
            && self.an_job.is_none()
            && self.tab == Tab::Analytics
            && self
                .an_last
                .is_none_or(|t| t.elapsed().as_secs_f32() >= self.an_every_s)
        {
            self.start_analytics(runner);
        }
    }

    // ---------------------------------------------------------------- library

    fn library_ui(&mut self, ui: &mut egui::Ui, runner: &Arc<RwLock<Runner>>) {
        ui.horizontal(|ui| {
            ui.label("Library folder");
            ui.add(egui::TextEdit::singleline(&mut self.lib_dir).desired_width(360.0));
            if ui.button("Browse…").clicked()
                && let Some(p) = rfd::FileDialog::new().pick_folder()
            {
                self.lib_dir = p.display().to_string();
            }
            if ui
                .add_enabled(self.lib_job.is_none(), egui::Button::new("Scan"))
                .on_hover_text(
                    "Catalogue networks, SONATA circuits, morphologies, NMODL and NWB files",
                )
                .clicked()
            {
                self.start_library_scan(runner);
            }
        });
        job_row(ui, &mut self.lib_job);
        if self.lib_entries.is_empty() {
            ui.label(
                "Scan a folder to catalogue AARNN networks (snapshot .json), SONATA circuits, \
                 SWC/ASC/H5 morphologies, NMODL (.mod) mechanisms and NWB recordings. \
                 A <file>.provenance.json or provenance.json next to a file supplies its \
                 licence and attribution. The open network is listed too.",
            );
            return;
        }
        let facets = library::facets(&self.lib_entries);
        ui.horizontal_wrapped(|ui| {
            ui.label("Search");
            ui.add(egui::TextEdit::singleline(&mut self.lib_filter.text).desired_width(160.0));
            let kind_text = self.lib_filter.kind.map_or("any kind", EntryKind::label);
            egui::ComboBox::from_id_salt("ne_lib_kind")
                .selected_text(kind_text)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.lib_filter.kind, None, "any kind");
                    for k in EntryKind::ALL {
                        ui.selectable_value(&mut self.lib_filter.kind, Some(k), k.label());
                    }
                });
            facet_combo(
                ui,
                "ne_lib_species",
                "species",
                &facets.species,
                &mut self.lib_filter.species,
            );
            facet_combo(
                ui,
                "ne_lib_region",
                "region",
                &facets.regions,
                &mut self.lib_filter.region,
            );
            facet_combo(
                ui,
                "ne_lib_type",
                "cell type",
                &facets.cell_types,
                &mut self.lib_filter.cell_type,
            );
            facet_combo(
                ui,
                "ne_lib_topo",
                "topology",
                &facets.topology,
                &mut self.lib_filter.topology,
            );
        });
        ui.separator();
        let mut shown: Vec<LibraryEntry> = library::filter(&self.lib_entries, &self.lib_filter)
            .into_iter()
            .cloned()
            .collect();
        egui::Panel::left("ne_lib_list")
            .resizable(true)
            .default_size(420.0)
            .show_inside(ui, |ui| {
                if let Some(keys) = self.atlas_ui(ui) {
                    shown.retain(|e| crate::neuro_explorer::atlas::entry_in(e, &keys));
                }
                ui.label(format!(
                    "{} of {} entries",
                    shown.len(),
                    self.lib_entries.len()
                ));
                egui::ScrollArea::vertical()
                    .id_salt("ne_lib_scroll")
                    .show(ui, |ui| {
                        for e in &shown {
                            let sel = self.lib_selected.as_deref() == Some(e.id.as_str());
                            let kind = e.kind.map_or("?", EntryKind::label);
                            let mut text = format!("{}  ·  {kind}", short(&e.name, 48));
                            if let Some(s) = &e.species {
                                text.push_str(&format!("  ·  {}", short(s, 24)));
                            }
                            if let Some(n) = e.neurons {
                                text.push_str(&format!("  ·  {n} cells"));
                            }
                            if ui.selectable_label(sel, text).clicked() {
                                self.lib_selected = Some(e.id.clone());
                            }
                        }
                    });
            });
        let Some(e) = shown
            .iter()
            .find(|e| Some(e.id.as_str()) == self.lib_selected.as_deref())
            .cloned()
        else {
            ui.label("Select an entry for its provenance, licence and contents.");
            return;
        };
        egui::ScrollArea::vertical()
            .id_salt("ne_lib_detail")
            .show(ui, |ui| {
                self.library_detail(ui, &e);
            });
    }

    fn library_detail(&mut self, ui: &mut egui::Ui, e: &LibraryEntry) {
        ui.heading(&e.name);
        egui::Grid::new("ne_lib_grid")
            .num_columns(2)
            .striped(true)
            .show(ui, |ui| {
                let mut row = |k: &str, v: String| {
                    ui.label(k);
                    ui.label(v);
                    ui.end_row();
                };
                row("Kind", e.kind.map_or("?", EntryKind::label).to_string());
                row("Source", e.source.clone());
                if let Some(p) = &e.path {
                    row("Path", p.clone());
                }
                row("Size", format!("{:.1} MB", e.bytes as f64 / 1e6));
                if let Some(s) = &e.species {
                    row("Species", s.clone());
                }
                if let Some(n) = e.neurons {
                    row("Cells", n.to_string());
                }
                if let Some(n) = e.connections {
                    row("Connections", n.to_string());
                }
                row(
                    "Licence",
                    e.licence.clone().unwrap_or_else(|| "not recorded".into()),
                );
                row(
                    "Attribution",
                    e.attribution
                        .clone()
                        .unwrap_or_else(|| "not recorded".into()),
                );
                if let Some(err) = &e.error {
                    row("Error", err.clone());
                }
            });
        let root = PathBuf::from(&self.lib_dir);
        let abs = e.path.as_deref().and_then(|p| library::resolve(&root, p));
        ui.horizontal(|ui| match e.kind {
            Some(EntryKind::Network) => {
                if ui
                    .button("Embody…")
                    .on_hover_text("Put this network in a body: Webots, MuJoCo, Unreal, Unity, Isaac or the real hexapod")
                    .clicked()
                {
                    let source = if e.source == "live" {
                        EmbodySource::Live
                    } else {
                        abs.clone().map_or(EmbodySource::Unknown, EmbodySource::File)
                    };
                    self.open_embody(e.name.clone(), source);
                }
                if e.source == "live" {
                    if ui.button("Analyse the open network").clicked() {
                        self.an_live = true;
                        self.tab = Tab::Analytics;
                    }
                } else if let Some(p) = &abs
                    && ui.button("Analyse circuit").clicked()
                {
                    self.an_live = false;
                    self.an_file = p.display().to_string();
                    self.tab = Tab::Analytics;
                }
            }
            Some(EntryKind::Morphology) => {
                if let Some(p) = &abs {
                    if ui.button("View as A").clicked() {
                        self.load_morph_file(0, p.clone());
                        self.tab = Tab::Morphology;
                    }
                    if ui.button("View as B").clicked() {
                        self.load_morph_file(1, p.clone());
                        self.tab = Tab::Morphology;
                    }
                    if ui.button("Simulate").clicked() {
                        self.load_morph_file(0, p.clone());
                        self.cell_source = CellSource::MorphA;
                        self.tab = Tab::SingleNeuron;
                    }
                }
            }
            Some(EntryKind::SonataCircuit) => {
                if ui
                    .button("Embody…")
                    .on_hover_text("Put this circuit in a body (its inputs and outputs are chosen at import)")
                    .clicked()
                {
                    self.open_embody(e.name.clone(), EmbodySource::Unknown);
                }
            }
            _ => {}
        });
        if e.kind == Some(EntryKind::SonataCircuit)
            && let Some(p) = &abs
        {
            self.sonata_panel(ui, e, p);
        }
        let facet =
            |ui: &mut egui::Ui, title: &str, m: &std::collections::BTreeMap<String, u64>| {
                if m.is_empty() {
                    return;
                }
                egui::CollapsingHeader::new(format!("{title} ({})", m.len()))
                    .id_salt(("ne_facet", title))
                    .show(ui, |ui| bar_list(ui, m, 40));
            };
        facet(ui, "Regions", &e.regions);
        facet(ui, "Cell types", &e.cell_types);
        facet(ui, "E-types", &e.etypes);
        facet(ui, "Topology classes", &e.topology);
        if let Some(p) = &e.provenance {
            egui::CollapsingHeader::new("Provenance")
                .id_salt("ne_prov")
                .show(ui, |ui| {
                    ui.monospace(serde_json::to_string_pretty(p).unwrap_or_default());
                });
        }
        if !e.detail.is_null() {
            egui::CollapsingHeader::new("Details")
                .id_salt("ne_detail")
                .default_open(matches!(e.kind, Some(EntryKind::IonChannelModel)))
                .show(ui, |ui| {
                    ui.monospace(serde_json::to_string_pretty(&e.detail).unwrap_or_default());
                });
        }
    }

    fn start_library_scan(&mut self, runner: &Arc<RwLock<Runner>>) {
        let root = PathBuf::from(&self.lib_dir);
        let runner = runner.clone();
        self.lib_job = Some(Job::spawn("scanning library", move |_| {
            let mut out = Vec::new();
            {
                let g = runner.blocking_read();
                let table = network::node_table_from_runner(&g, None);
                if !table.is_empty() {
                    out.push(library::entry_for_network(
                        "Open network",
                        "live",
                        &table,
                        None,
                    ));
                }
            }
            if root.is_dir() {
                out.extend(library::scan_dir(&root, &ScanOptions::default()));
            } else if !root.as_os_str().is_empty() {
                return Err(format!("{} is not a folder", root.display()));
            }
            Ok(out)
        }));
    }

    // -------------------------------------------------------------- analytics

    fn analytics_ui(&mut self, ui: &mut egui::Ui, runner: &Arc<RwLock<Runner>>) {
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut self.an_live, true, "Open network (live)");
            ui.radio_value(&mut self.an_live, false, "Snapshot file");
            if !self.an_live {
                ui.add(egui::TextEdit::singleline(&mut self.an_file).desired_width(280.0));
                if ui.button("Browse…").clicked()
                    && let Some(p) = rfd::FileDialog::new()
                        .add_filter("AARNN snapshot", &["json"])
                        .pick_file()
                {
                    self.an_file = p.display().to_string();
                }
            }
            ui.separator();
            ui.label("Group by");
            egui::ComboBox::from_id_salt("ne_group")
                .selected_text(self.an_opts.grouping.label())
                .show_ui(ui, |ui| {
                    for g in Grouping::ALL {
                        ui.selectable_value(&mut self.an_opts.grouping, g, g.label());
                    }
                });
            ui.add(
                egui::DragValue::new(&mut self.an_opts.max_groups)
                    .range(2..=64)
                    .prefix("≤ ")
                    .suffix(" groups"),
            );
            if ui
                .add_enabled(self.an_job.is_none(), egui::Button::new("Analyse"))
                .clicked()
            {
                self.start_analytics(runner);
            }
            if self.an_live {
                ui.checkbox(&mut self.an_auto, "Refresh every");
                ui.add(
                    egui::DragValue::new(&mut self.an_every_s)
                        .range(2.0..=600.0)
                        .suffix(" s"),
                );
            }
        });
        job_row(ui, &mut self.an_job);
        let Some(view) = &self.an_view else {
            ui.label(
                "Node statistics by population, cell type, e-type, region, topology class or \
                 sign; pathway matrices; degree, weight and delay distributions; E/I balance. \
                 Click a matrix cell to list its connections.",
            );
            return;
        };
        let a = &view.analytics;
        let mut embody_request: Option<(String, EmbodySource)> = None;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&view.label);
            ui.label(format!(
                "· {} cells · {} chemical connections · {} electrical · step {} · {:.0} ms scan",
                a.nodes, a.connections, a.electrical_connections, a.step, view.wall_ms
            ));
            if let Some(d) = a.live_steps_during_scan {
                ui.label(
                    egui::RichText::new(format!("· network stepped {d} times during the scan"))
                        .color(SIZ_MARK),
                );
            }
            if let Some(s) = &view.table.meta.species {
                ui.label(format!("· {s}"));
            }
            if ui
                .small_button("Embody…")
                .on_hover_text("Put this network in a body")
                .clicked()
            {
                let source = match &view.data {
                    CircuitData::Live(_) => EmbodySource::Live,
                    CircuitData::Snapshot(_) => EmbodySource::File(PathBuf::from(&view.label)),
                };
                embody_request = Some((view.label.clone(), source));
            }
        });
        if let Some((name, source)) = embody_request.take() {
            self.open_embody(name, source);
        }
        let Some(view) = &self.an_view else {
            return;
        };
        let a = &view.analytics;
        let mut clicked = None;
        let mut sim_cell = None;
        egui::ScrollArea::vertical()
            .id_salt("ne_an_scroll")
            .show(ui, |ui| {
                ui.columns(2, |cols| {
                    let ui = &mut cols[0];
                    ui.horizontal(|ui| {
                        ui.label("Pathway matrix (rows: presynaptic group)");
                        egui::ComboBox::from_id_salt("ne_metric")
                            .selected_text(self.an_metric.label())
                            .show_ui(ui, |ui| {
                                for m in Metric::ALL {
                                    ui.selectable_value(&mut self.an_metric, m, m.label());
                                }
                            });
                    });
                    clicked = heatmap(ui, &a.pathways, self.an_metric, self.an_cell);
                    ui.add_space(6.0);
                    job_row(ui, &mut self.drill_job);
                    if let Some(d) = &self.drill {
                        ui.label(format!(
                            "{} → {}: {} connections (strongest {} shown)",
                            d.pre_group,
                            d.post_group,
                            d.total,
                            d.rows.len()
                        ));
                        egui::ScrollArea::vertical()
                            .id_salt("ne_drill")
                            .max_height(260.0)
                            .show(ui, |ui| {
                                egui::Grid::new("ne_drill_grid")
                                    .striped(true)
                                    .num_columns(5)
                                    .show(ui, |ui| {
                                        ui.strong("pre");
                                        ui.strong("post");
                                        ui.strong("weight");
                                        ui.strong("matrix");
                                        ui.strong("delay");
                                        ui.end_row();
                                        for r in &d.rows {
                                            if ui
                                                .link(short(&r.pre_label, 28))
                                                .on_hover_text("Simulate this cell")
                                                .clicked()
                                            {
                                                sim_cell = Some(r.pre);
                                            }
                                            if ui
                                                .link(short(&r.post_label, 28))
                                                .on_hover_text("Simulate this cell")
                                                .clicked()
                                            {
                                                sim_cell = Some(r.post);
                                            }
                                            ui.label(fmt_num(r.weight));
                                            ui.label(&r.matrix);
                                            ui.label(
                                                r.delay_ms
                                                    .map_or("–".into(), |d| format!("{d:.2} ms")),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                    ui.add_space(6.0);
                    ui.label("Groups");
                    egui::Grid::new("ne_groups")
                        .striped(true)
                        .num_columns(6)
                        .show(ui, |ui| {
                            for h in ["group", "cells", "exc", "inh", "silent", "mean in/out"] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for g in &a.groups {
                                ui.label(short(&g.name, 30));
                                ui.label(g.nodes.to_string());
                                ui.label(g.excitatory.to_string());
                                ui.label(g.inhibitory.to_string());
                                ui.label(g.silent.to_string());
                                ui.label(format!(
                                    "{:.1} / {:.1}",
                                    g.mean_in_degree, g.mean_out_degree
                                ));
                                ui.end_row();
                            }
                        });
                    ui.add_space(6.0);
                    ui.label("Weight matrices");
                    egui::Grid::new("ne_mats")
                        .striped(true)
                        .num_columns(4)
                        .show(ui, |ui| {
                            for h in ["matrix", "shape", "connections", "density · mean |w|"] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for m in &a.matrices {
                                ui.label(&m.label);
                                ui.label(format!("{}×{}", m.rows, m.cols));
                                ui.label(m.connections.to_string());
                                ui.label(format!(
                                    "{:.4} · {}",
                                    m.density,
                                    fmt_num(m.mean_abs_weight)
                                ));
                                ui.end_row();
                            }
                        });
                    let ui = &mut cols[1];
                    histogram_plot(ui, &a.in_degree, "In-degree", "connections", SERIES[0]);
                    histogram_plot(ui, &a.out_degree, "Out-degree", "connections", SERIES[0]);
                    histogram_plot(ui, &a.weights, "Weights", "w", SERIES[0]);
                    if let Some(d) = &a.delays_ms {
                        histogram_plot(ui, d, "Conduction delays", "ms", SERIES[0]);
                    }
                    ui.label(format!(
                    "E/I: {} excitatory (Σw {}) · {} inhibitory (Σ|w| {}) · {} cells receive input",
                    a.ei.excitatory_connections,
                    fmt_num(a.ei.excitatory_weight),
                    a.ei.inhibitory_connections,
                    fmt_num(a.ei.inhibitory_weight),
                    a.ei.cells_with_input
                ));
                    histogram_plot(
                        ui,
                        &a.ei.inhibitory_share,
                        "Inhibitory share of input per cell",
                        "share",
                        SERIES[0],
                    );
                    ui.label("Synapses per connection: 1 (an AARNN connection is one weight).");
                    for (facet, counts) in &a.node_counts {
                        egui::CollapsingHeader::new(format!("Cells by {facet} ({})", counts.len()))
                            .id_salt(("ne_counts", facet.as_str()))
                            .show(ui, |ui| bar_list(ui, counts, 30));
                    }
                });
            });
        if let Some(cell) = clicked {
            self.an_cell = Some(cell);
            self.start_drill(cell);
        }
        if let Some(g) = sim_cell {
            self.cell_global = g;
            self.cell_source = CellSource::Network;
            self.tab = Tab::SingleNeuron;
        }
    }

    fn start_analytics(&mut self, runner: &Arc<RwLock<Runner>>) {
        let opts = self.an_opts.clone();
        if self.an_live {
            let runner = runner.clone();
            self.an_job = Some(Job::spawn("analysing the open network", move |cancel| {
                let t0 = Instant::now();
                let (table, kinds, step0) = {
                    let g = runner.blocking_read();
                    (
                        network::node_table_from_runner(&g, None),
                        network::runner_matrix_kinds(&g),
                        g.t,
                    )
                };
                let r = runner.clone();
                let mut a = run_isolated(|| {
                    analytics::analyse_chunked(&table, &kinds, opts, cancel, |kind, f| {
                        let g = r.blocking_read();
                        if let Some(v) = network::runner_matrix(&g, kind) {
                            f(v);
                        }
                    })
                })
                .ok_or("cancelled")?;
                let step1 = runner.blocking_read().t;
                if step1 != step0 {
                    a.live_steps_during_scan = Some(step1.saturating_sub(step0) as u64);
                }
                Ok(CircuitView {
                    label: "open network".into(),
                    data: CircuitData::Live(runner),
                    table: Arc::new(table),
                    kinds,
                    analytics: a,
                    wall_ms: t0.elapsed().as_secs_f64() * 1e3,
                })
            }));
            return;
        }
        let path = PathBuf::from(self.an_file.trim());
        // Re-group a loaded snapshot without reading it again.
        let reuse = match &self.an_view {
            Some(CircuitView {
                data: CircuitData::Snapshot(s),
                label,
                table,
                ..
            }) if *label == path.display().to_string() => Some((s.clone(), table.clone())),
            _ => None,
        };
        self.an_job = Some(Job::spawn(
            format!(
                "analysing {}",
                path.file_name()
                    .map_or_else(String::new, |s| s.to_string_lossy().into_owned())
            ),
            move |cancel| {
                let t0 = Instant::now();
                let (snap, table) = match reuse {
                    Some(x) => x,
                    None => {
                        let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
                        if cancel.load(Ordering::Relaxed) {
                            return Err("cancelled".into());
                        }
                        let (snap, labels) =
                            network::decode_snapshot(&raw).map_err(|e| e.to_string())?;
                        drop(raw);
                        let table = network::node_table_from_snapshot(&snap, labels.as_ref());
                        (Arc::new(snap), Arc::new(table))
                    }
                };
                let mats = network::snapshot_matrices(&snap);
                let kinds: Vec<_> = mats
                    .iter()
                    .map(|(k, v)| (*k, v.nrows(), v.ncols()))
                    .collect();
                let a = run_isolated(|| {
                    analytics::analyse_chunked(&table, &kinds, opts, cancel, |kind, f| {
                        if let Some((_, v)) = mats.iter().find(|m| m.0 == kind) {
                            f(v.view());
                        }
                    })
                })
                .ok_or("cancelled")?;
                drop(mats);
                Ok(CircuitView {
                    label: path.display().to_string(),
                    data: CircuitData::Snapshot(snap),
                    table,
                    kinds,
                    analytics: a,
                    wall_ms: t0.elapsed().as_secs_f64() * 1e3,
                })
            },
        ));
    }

    fn start_drill(&mut self, (pre, post): (usize, usize)) {
        let Some(view) = &self.an_view else { return };
        let groups = view.analytics.pathways.groups.clone();
        let (Some(pg), Some(qg)) = (groups.get(pre).cloned(), groups.get(post).cloned()) else {
            return;
        };
        let table = view.table.clone();
        let kinds = view.kinds.clone();
        let data = view.data.clone();
        let opts = self.an_opts.clone();
        self.drill_job = Some(Job::spawn(format!("{pg} → {qg}"), move |cancel| {
            let r = match &data {
                CircuitData::Live(runner) => analytics::drill_down_chunked(
                    &table,
                    &kinds,
                    &opts,
                    &groups,
                    &pg,
                    &qg,
                    200,
                    cancel,
                    |kind, f| {
                        let g = runner.blocking_read();
                        if let Some(v) = network::runner_matrix(&g, kind) {
                            f(v);
                        }
                    },
                ),
                CircuitData::Snapshot(snap) => {
                    let mats = network::snapshot_matrices(snap);
                    analytics::drill_down_chunked(
                        &table,
                        &kinds,
                        &opts,
                        &groups,
                        &pg,
                        &qg,
                        200,
                        cancel,
                        |kind, f| {
                            if let Some((_, v)) = mats.iter().find(|m| m.0 == kind) {
                                f(v.view());
                            }
                        },
                    )
                }
            };
            r.ok_or_else(|| "cancelled".into())
        }));
    }

    // ------------------------------------------------------------- morphology

    fn load_morph_file(&mut self, slot: usize, path: PathBuf) {
        let species = self.morph_species.clone();
        self.morph_job[slot] = Some(Job::spawn(
            format!("loading {}", path.display()),
            move |_| {
                let (m, report) =
                    run_isolated(|| morph::analyse_file(&path, &hints(&species), 20_000))
                        .map_err(|e| e.to_string())?;
                Ok(MorphSlot {
                    report,
                    morphology: Arc::new(m),
                    path: Some(path),
                })
            },
        ));
    }

    fn load_canonical(&mut self, slot: usize, class: NeuronTopology) {
        let species = self.morph_species.clone();
        self.morph_job[slot] = Some(Job::spawn("building canonical cell", move |_| {
            let m = morph::canonical(class);
            let report = morph::analyse(
                &format!("canonical {}", class.name()),
                "canonical",
                "canonical",
                &m,
                &hints(&species),
                20_000,
            );
            Ok(MorphSlot {
                report,
                morphology: Arc::new(m),
                path: None,
            })
        }));
    }

    fn morphology_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label("Species hint");
            egui::ComboBox::from_id_salt("ne_species")
                .selected_text(if self.morph_species.is_empty() {
                    "from the file"
                } else {
                    self.morph_species.as_str()
                })
                .show_ui(ui, |ui| {
                    for s in [
                        "",
                        "Drosophila melanogaster",
                        "Mus musculus",
                        "Rattus norvegicus",
                        "Homo sapiens",
                        "Caenorhabditis elegans",
                    ] {
                        ui.selectable_value(
                            &mut self.morph_species,
                            s.to_string(),
                            if s.is_empty() { "from the file" } else { s },
                        );
                    }
                });
            for slot in 0..2 {
                ui.separator();
                let name = if slot == 0 { "A" } else { "B" };
                if ui.button(format!("Open {name}…")).clicked()
                    && let Some(p) = rfd::FileDialog::new()
                        .add_filter("Morphology", &["swc", "asc", "h5"])
                        .pick_file()
                {
                    self.load_morph_file(slot, p);
                }
                if ui.button(format!("Canonical {name}")).clicked() {
                    self.load_canonical(slot, self.morph_canonical);
                }
            }
            egui::ComboBox::from_id_salt("ne_canon")
                .selected_text(self.morph_canonical.name())
                .show_ui(ui, |ui| {
                    for c in TOPOLOGY_CLASSES {
                        if c != NeuronTopology::Unknown {
                            ui.selectable_value(&mut self.morph_canonical, c, c.name());
                        }
                    }
                });
            if ui.small_button("Reset view").clicked() {
                self.yaw = 0.6;
                self.pitch = 0.3;
                self.zoom = 1.0;
            }
        });
        for slot in 0..2 {
            job_row(ui, &mut self.morph_job[slot]);
        }
        if self.morph.iter().all(Option::is_none) {
            ui.label(
                "Open an SWC, Neurolucida ASC or HDF5 morphology, or build a canonical cell of a \
                 topology class. Drag to rotate, scroll to zoom. The spike initiation zone (SIZ) \
                 and the primary-neurite junction are marked; for a unipolar insect cell the soma \
                 hangs off the signal path, for a multipolar cell the SIZ sits at the soma.",
            );
            return;
        }
        let both = self.morph.iter().all(Option::is_some);
        let h = (ui.available_height() * 0.55).max(260.0);
        ui.columns(if both { 2 } else { 1 }, |cols| {
            let mut c = 0;
            for slot in 0..2 {
                if let Some(m) = &self.morph[slot] {
                    let ui = &mut cols[c];
                    c += 1;
                    let (yaw, pitch, zoom) =
                        morph_view(ui, &m.report, h, self.yaw, self.pitch, self.zoom, slot, &[]);
                    self.yaw = yaw;
                    self.pitch = pitch;
                    self.zoom = zoom;
                }
            }
        });
        egui::ScrollArea::vertical()
            .id_salt("ne_morph_scroll")
            .show(ui, |ui| {
                if let (Some(a), Some(b)) = (&self.morph[0], &self.morph[1]) {
                    egui::CollapsingHeader::new("Compare A and B")
                        .default_open(true)
                        .show(ui, |ui| {
                            egui::Grid::new("ne_cmp")
                                .striped(true)
                                .num_columns(5)
                                .show(ui, |ui| {
                                    for h in ["metric", "A", "B", "B/A", "unit"] {
                                        ui.strong(h);
                                    }
                                    ui.end_row();
                                    for r in morph::compare(&a.report, &b.report) {
                                        ui.label(&r.metric);
                                        ui.label(fmt_num(r.a));
                                        ui.label(fmt_num(r.b));
                                        ui.label(r.ratio.map_or("–".into(), |x| format!("{x:.2}")));
                                        ui.label(&r.unit);
                                        ui.end_row();
                                    }
                                });
                        });
                }
                ui.columns(if both { 2 } else { 1 }, |cols| {
                    let mut c = 0;
                    for slot in 0..2 {
                        if let Some(m) = &self.morph[slot] {
                            morph_metrics_ui(&mut cols[c], m, slot);
                            c += 1;
                        }
                    }
                });
            });
    }

    // ---------------------------------------------------------- single neuron

    fn single_neuron_ui(&mut self, ui: &mut egui::Ui, runner: &Arc<RwLock<Runner>>) {
        egui::Panel::left("ne_sn_form")
            .resizable(true)
            .default_size(380.0)
            .show_inside(ui, |ui| {
                egui::ScrollArea::vertical().id_salt("ne_sn_form_scroll").show(ui, |ui| {
                    ui.strong("Cell");
                    ui.horizontal_wrapped(|ui| {
                        ui.radio_value(&mut self.cell_source, CellSource::Network, "Network cell");
                        ui.radio_value(&mut self.cell_source, CellSource::MorphA, "Morphology A");
                        ui.radio_value(&mut self.cell_source, CellSource::MorphB, "Morphology B");
                        ui.radio_value(&mut self.cell_source, CellSource::Canonical, "Canonical");
                    });
                    match self.cell_source {
                        CellSource::Network => {
                            ui.horizontal(|ui| {
                                ui.label("Cell index");
                                ui.add(egui::DragValue::new(&mut self.cell_global));
                            });
                            let src = if self.an_view.as_ref().is_some_and(|v| matches!(v.data, CircuitData::Snapshot(_))) {
                                "the analysed snapshot"
                            } else {
                                "the open network"
                            };
                            if let Some(v) = &self.an_view
                                && let Some(n) = v.table.nodes.get(self.cell_global)
                            {
                                ui.label(format!("{} (from {src})", analytics::node_label(n)));
                            } else {
                                ui.label(format!("Global cell index in {src}; pick one from a pathway drill-down."));
                            }
                            ui.label(
                                egui::RichText::new(
                                    "The cell keeps its own biology and neuron model; its reconstruction is used when \
                                     the library folder holds it, otherwise the canonical cell of its topology class.",
                                )
                                .weak(),
                            );
                        }
                        CellSource::MorphA | CellSource::MorphB | CellSource::Canonical => {
                            if self.cell_source == CellSource::Canonical {
                                egui::ComboBox::from_id_salt("ne_sn_canon")
                                    .selected_text(self.morph_canonical.name())
                                    .show_ui(ui, |ui| {
                                        for c in TOPOLOGY_CLASSES {
                                            if c != NeuronTopology::Unknown {
                                                ui.selectable_value(&mut self.morph_canonical, c, c.name());
                                            }
                                        }
                                    });
                            }
                            ui.horizontal(|ui| {
                                ui.label("Model");
                                egui::ComboBox::from_id_salt("ne_sn_model")
                                    .selected_text(&self.cell_model)
                                    .show_ui(ui, |ui| {
                                        for m in ["izh", "lif", "aarnn"] {
                                            ui.selectable_value(&mut self.cell_model, m.to_string(), m);
                                        }
                                    });
                                ui.label("Izhikevich preset");
                                egui::ComboBox::from_id_salt("ne_sn_preset")
                                    .selected_text(&self.cell_preset)
                                    .show_ui(ui, |ui| {
                                        for p in ["RS", "IB", "CH", "FS", "LTS", "RZ", "TC"] {
                                            ui.selectable_value(&mut self.cell_preset, p.to_string(), p);
                                        }
                                    });
                            });
                        }
                    }
                    ui.separator();
                    self.proposal_ui(ui);
                    form_ui(ui, &self.form, &mut self.form_values);
                    ui.separator();
                    let n = form::coordinate_count(&self.form, &self.form_values);
                    ui.horizontal(|ui| {
                        let label = if n > 1 { format!("Run scan ({n} coordinates)") } else { "Run".into() };
                        if ui
                            .add_enabled(self.sim_job.is_none() && n <= form::MAX_COORDINATES, egui::Button::new(label))
                            .clicked()
                        {
                            self.start_sim(runner);
                        }
                        if ui.small_button("Defaults").clicked() {
                            self.form_values = form::default_values(&self.form);
                        }
                    });
                    if n > form::MAX_COORDINATES {
                        ui.colored_label(SIZ_MARK, format!("{n} coordinates; at most {}", form::MAX_COORDINATES));
                    }
                    job_row(ui, &mut self.sim_job);
                    self.synapse_preview_ui(ui);
                    if let Some(m) = self.selected_morphology()
                        && !m.sections.is_empty()
                    {
                        egui::CollapsingHeader::new("Recordable sections").show(ui, |ui| {
                            for (i, label) in sn::recordable_sections(&m, 40) {
                                ui.label(format!("{i}: {label}"));
                            }
                        });
                    }
                });
            });
        self.sim_results_ui(ui);
    }

    fn selected_morphology(&self) -> Option<Arc<Morphology>> {
        match self.cell_source {
            CellSource::MorphA => self.morph[0].as_ref().map(|m| m.morphology.clone()),
            CellSource::MorphB => self.morph[1].as_ref().map(|m| m.morphology.clone()),
            _ => None,
        }
    }

    /// The chosen cell as a builder run on a worker: reading a network
    /// cell takes short read locks there, never on the UI thread.
    fn cell_builder(&self, runner: &Arc<RwLock<Runner>>) -> Result<CellBuilder, String> {
        let species = self.morph_species.clone();
        let model = self.cell_model.clone();
        let preset = self.cell_preset.clone();
        let lib_root = PathBuf::from(&self.lib_dir);
        enum Src {
            Morph(Arc<Morphology>, String),
            Canonical(NeuronTopology),
            Live(Arc<RwLock<Runner>>, usize),
            Snap(Arc<Snapshot>, Arc<NodeTable>, usize),
        }
        let src = match self.cell_source {
            CellSource::MorphA | CellSource::MorphB => {
                let k = usize::from(self.cell_source == CellSource::MorphB);
                match &self.morph[k] {
                    Some(m) => Src::Morph(m.morphology.clone(), m.report.name.clone()),
                    None => return Err("load morphology A/B first (Morphology viewer)".into()),
                }
            }
            CellSource::Canonical => Src::Canonical(self.morph_canonical),
            CellSource::Network => match &self.an_view {
                Some(CircuitView {
                    data: CircuitData::Snapshot(s),
                    table,
                    ..
                }) => Src::Snap(s.clone(), table.clone(), self.cell_global),
                _ => Src::Live(runner.clone(), self.cell_global),
            },
        };
        Ok(Box::new(move |_cancel: &AtomicBool| {
            Ok(match src {
                Src::Morph(m, name) => CellSpec::from_morphology(
                    &name,
                    (*m).clone(),
                    "file",
                    &hints(&species),
                    &model,
                    &preset,
                ),
                Src::Canonical(class) => CellSpec::from_morphology(
                    &format!("canonical {}", class.name()),
                    morph::canonical(class),
                    "canonical",
                    &hints(&species),
                    &model,
                    &preset,
                ),
                Src::Live(runner, g) => {
                    let (table, bio, model, dt, lif) = {
                        let r = runner.blocking_read();
                        let table = network::node_table_from_runner(&r, None);
                        let (pop, i) = analytics::population_of(&table, g)
                            .ok_or_else(|| format!("cell {g} is not in the open network"))?;
                        let bio = sn::bio_for_runner_cell(&r, pop, i);
                        (
                            table,
                            bio,
                            sn::runner_model_name(&r),
                            r.lif.dt,
                            r.lif.clone(),
                        )
                    };
                    let m = reconstruction(&lib_root, &table, g);
                    CellSpec::from_network_cell(&table, g, bio, model, dt, lif, m)
                }
                Src::Snap(snap, table, g) => {
                    if g >= table.len() {
                        return Err(format!("cell {g} is not in the snapshot"));
                    }
                    let bio = sn::bio_for_node(&snap.net, &table, g);
                    let dt = if table.meta.step > 0 {
                        table.meta.t_ms / table.meta.step as f64
                    } else {
                        1.0
                    };
                    let m = reconstruction(&lib_root, &table, g);
                    CellSpec::from_network_cell(&table, g, bio, "aarnn", dt, Default::default(), m)
                }
            })
        }))
    }

    fn start_sim(&mut self, runner: &Arc<RwLock<Runner>>) {
        let runs = match form::expand_single_neuron(&self.form_values) {
            Ok(r) => r,
            Err(e) => {
                self.status = Some(format!("form: {e}"));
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
        self.sim_job = Some(Job::spawn(
            format!("simulating {} run(s)", runs.len()),
            move |cancel| {
                let cell = build(cancel)?;
                let mut out = Vec::new();
                for (label, req) in runs {
                    if cancel.load(Ordering::Relaxed) {
                        return Err("cancelled".into());
                    }
                    let r =
                        run_isolated(|| sn::simulate(&cell, &req, cancel)).ok_or("cancelled")?;
                    out.push((label, r));
                }
                Ok(SimRun {
                    cell: cell.name.clone(),
                    runs: out,
                })
            },
        ));
    }

    fn sim_results_ui(&mut self, ui: &mut egui::Ui) {
        let Some(sim) = &self.sim else {
            ui.label(
                "Pick a cell and a protocol. Soma and SIZ are always recorded; add dendritic \
                 sections to record there too. The depth tier follows the network's AARNN depth \
                 and the resource budget unless fixed. Simulations run on the explorer's own \
                 worker pool and never pause a running network.",
            );
            return;
        };
        if sim.runs.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.label("Scan coordinate");
                egui::ComboBox::from_id_salt("ne_sn_coord")
                    .selected_text(sim.runs.get(self.sim_coord).map_or("", |r| r.0.as_str()))
                    .show_ui(ui, |ui| {
                        for (i, (label, _)) in sim.runs.iter().enumerate() {
                            ui.selectable_value(&mut self.sim_coord, i, label);
                        }
                    });
            });
        }
        let Some((_, r)) = sim.runs.get(self.sim_coord) else {
            return;
        };
        let c = &r.cell;
        ui.horizontal_wrapped(|ui| {
            ui.strong(&sim.cell);
            ui.label(format!(
                "· {} ({:.0} %) · soma on path {} · {} · tier {} ({}) · dt {} ms · {} compartments · SIZ {:.0} µm from soma · {:.0} ms wall",
                c.topology,
                c.topology_confidence * 100.0,
                c.soma_on_path.map_or("?".into(), |b| b.to_string()),
                c.kernel,
                c.tier,
                c.tier_reason,
                c.dt_ms,
                c.compartments,
                c.siz_path_um,
                r.wall_ms
            ));
            if let Some(rh) = r.rheobase_na {
                ui.label(format!("· threshold current {rh:.3} nA"));
            }
        });
        for n in &r.notes {
            ui.label(egui::RichText::new(n).weak());
        }
        if let Some(p) = &r.synapses {
            phase2::synapse_summary_ui(ui, p);
        }
        let sites: Vec<String> = r
            .sweeps
            .first()
            .map(|s| s.traces.iter().map(|t| t.site.clone()).collect())
            .unwrap_or_default();
        let amps: Vec<f64> = r.sweeps.iter().filter_map(|s| s.amplitude_na).collect();
        let (lo, hi) = amps
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| {
                (a.min(*x), b.max(*x))
            });
        let colour = |k: usize| -> Color32 {
            if r.sweeps.len() == 1 {
                return SERIES[0];
            }
            match r.sweeps[k].amplitude_na {
                Some(a) if hi > lo => sequential(0.25 + 0.75 * ((a - lo) / (hi - lo)) as f32),
                _ => sequential(0.25 + 0.75 * k as f32 / (r.sweeps.len() - 1).max(1) as f32),
            }
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("Sweeps:");
            if ui
                .selectable_label(self.sim_sweep.is_none(), "all")
                .clicked()
            {
                self.sim_sweep = None;
            }
            for (k, s) in r.sweeps.iter().enumerate() {
                let text = egui::RichText::new(&s.label).color(colour(k));
                if ui
                    .selectable_label(self.sim_sweep == Some(k), text)
                    .clicked()
                {
                    self.sim_sweep = Some(k);
                }
            }
        });
        let pick: Vec<usize> = match self.sim_sweep {
            Some(k) if k < r.sweeps.len() => vec![k],
            _ => (0..r.sweeps.len()).collect(),
        };
        egui::ScrollArea::vertical()
            .id_salt("ne_sn_results")
            .show(ui, |ui| {
                for (si, site) in sites.iter().enumerate() {
                    let series: Vec<(&[f32], f64, Color32)> = pick
                        .iter()
                        .filter_map(|k| {
                            let s = &r.sweeps[*k];
                            s.traces
                                .get(si)
                                .map(|t| (t.values.as_slice(), t.dt_ms, colour(*k)))
                        })
                        .collect();
                    let unit = if site.starts_with("release") {
                        ""
                    } else {
                        "mV"
                    };
                    line_plot(ui, &format!("{site}"), unit, &series, 150.0, ("ne_tr", si));
                }
                let stim: Vec<(&[f32], f64, Color32)> = pick
                    .iter()
                    .map(|k| {
                        let s = &r.sweeps[*k];
                        (
                            s.stimulus_na.values.as_slice(),
                            s.stimulus_na.dt_ms,
                            colour(*k),
                        )
                    })
                    .collect();
                line_plot(ui, "Stimulus", "nA", &stim, 90.0, ("ne_stim", 0));
                if r.sweeps.len() > 1 && amps.len() == r.sweeps.len() {
                    fi_plot(ui, r);
                }
                egui::CollapsingHeader::new("Electrophysiology features")
                    .default_open(true)
                    .show(ui, |ui| features_table(ui, r));
            });
    }
}

/// A network cell's reconstruction from the library folder, if present.
fn reconstruction(root: &Path, table: &NodeTable, g: usize) -> Option<(Morphology, String)> {
    let name = table.nodes.get(g)?.morphology.clone()?;
    let path = library::find_morphology(root, &name)?;
    let m = morph::load_file(&path).ok()?;
    Some((m, "file".into()))
}

fn facet_combo(
    ui: &mut egui::Ui,
    id: &str,
    title: &str,
    values: &std::collections::BTreeMap<String, u64>,
    sel: &mut Option<String>,
) {
    if values.is_empty() {
        return;
    }
    let text = sel.clone().unwrap_or_else(|| format!("any {title}"));
    egui::ComboBox::from_id_salt(id)
        .selected_text(short(&text, 28))
        .show_ui(ui, |ui| {
            ui.selectable_value(sel, None, format!("any {title}"));
            for (v, n) in values {
                ui.selectable_value(sel, Some(v.clone()), format!("{} ({n})", short(v, 40)));
            }
        });
}

/// Horizontal bars of counts, largest first.
fn bar_list(ui: &mut egui::Ui, m: &std::collections::BTreeMap<String, u64>, limit: usize) {
    let mut v: Vec<(&String, &u64)> = m.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let max = v.first().map_or(1, |x| *x.1).max(1) as f32;
    for (name, n) in v.iter().take(limit) {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(140.0, 12.0), Sense::hover());
            let w = rect.width() * (**n as f32 / max);
            ui.painter().rect_filled(
                Rect::from_min_size(rect.min, Vec2::new(w.max(1.0), rect.height())),
                2.0,
                SERIES[0],
            );
            ui.label(format!("{} · {n}", short(name, 40)));
        });
    }
    if v.len() > limit {
        ui.label(format!("… {} more", v.len() - limit));
    }
}

/// Pathway heatmap; returns a clicked `(pre, post)` cell.
fn heatmap(
    ui: &mut egui::Ui,
    p: &PathwayMatrix,
    metric: Metric,
    selected: Option<(usize, usize)>,
) -> Option<(usize, usize)> {
    let n = p.n();
    if n == 0 {
        ui.label("no groups");
        return None;
    }
    let label_w = 150.0;
    let size = (ui.available_width() - label_w - 10.0).clamp(160.0, 640.0);
    let cell = size / n as f32;
    let (rect, resp) =
        ui.allocate_exact_size(Vec2::new(label_w + size, size + 30.0), Sense::click());
    let painter = ui.painter_at(rect);
    let grid = Rect::from_min_size(rect.min + Vec2::new(label_w, 18.0), Vec2::splat(size));
    let vals: Vec<f64> = (0..n * n).map(|i| metric.value(p, i / n, i % n)).collect();
    let max = vals.iter().fold(0.0f64, |m, v| m.max(v.abs())).max(1e-12);
    let text = ui.visuals().text_color();
    let weak = ui.visuals().weak_text_color();
    for a in 0..n {
        for b in 0..n {
            let v = vals[a * n + b];
            let r = Rect::from_min_size(
                grid.min + Vec2::new(b as f32 * cell, a as f32 * cell),
                Vec2::splat(cell),
            )
            .shrink(if cell > 8.0 { 1.0 } else { 0.0 });
            let c = if p.connections[a * n + b] == 0 {
                EMPTY
            } else if metric == Metric::MeanWeight {
                diverging((v / max) as f32)
            } else {
                sequential((v / max) as f32)
            };
            painter.rect_filled(r, 1.0, c);
        }
        if cell >= 9.0 {
            painter.text(
                Pos2::new(grid.min.x - 4.0, grid.min.y + (a as f32 + 0.5) * cell),
                egui::Align2::RIGHT_CENTER,
                format!("{} {}", a + 1, short(&p.groups[a], 18)),
                egui::FontId::proportional(10.0),
                text,
            );
        }
    }
    if cell >= 9.0 {
        for b in 0..n {
            painter.text(
                Pos2::new(grid.min.x + (b as f32 + 0.5) * cell, grid.min.y - 3.0),
                egui::Align2::CENTER_BOTTOM,
                format!("{}", b + 1),
                egui::FontId::proportional(10.0),
                weak,
            );
        }
    }
    if let Some((a, b)) = selected
        && a < n
        && b < n
    {
        let r = Rect::from_min_size(
            grid.min + Vec2::new(b as f32 * cell, a as f32 * cell),
            Vec2::splat(cell),
        );
        painter.rect_stroke(r, 0.0, Stroke::new(2.0, text), egui::StrokeKind::Inside);
    }
    painter.text(
        Pos2::new(grid.min.x, grid.max.y + 4.0),
        egui::Align2::LEFT_TOP,
        format!("{} · scale max {}", metric.label(), fmt_num(max)),
        egui::FontId::proportional(10.0),
        weak,
    );
    let hit = |pos: Pos2| -> Option<(usize, usize)> {
        if !grid.contains(pos) {
            return None;
        }
        let b = ((pos.x - grid.min.x) / cell) as usize;
        let a = ((pos.y - grid.min.y) / cell) as usize;
        (a < n && b < n).then_some((a, b))
    };
    let hovered = resp.hover_pos().and_then(hit);
    let clicked = if resp.clicked() {
        resp.interact_pointer_pos().and_then(hit)
    } else {
        None
    };
    if let Some((a, b)) = hovered {
        let i = a * n + b;
        resp.on_hover_text(format!(
            "{} → {}\nconnections {} of {} possible (p = {:.4})\nmean weight {}\nexcitatory {} · inhibitory {}",
            p.groups[a],
            p.groups[b],
            p.connections[i],
            p.possible[i],
            p.probability(a, b),
            fmt_num(p.mean_weight(a, b)),
            p.excitatory[i],
            p.inhibitory[i]
        ));
    }
    clicked
}

/// Bar histogram with hover readout.
fn histogram_plot(ui: &mut egui::Ui, h: &Histogram, title: &str, unit: &str, colour: Color32) {
    ui.label(format!(
        "{title} · n = {} · mean {}",
        h.total,
        fmt_num(h.mean)
    ));
    if h.counts.is_empty() || h.total == 0 {
        return;
    }
    let w = ui.available_width().min(520.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 90.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let plot = Rect::from_min_max(rect.min, rect.max - Vec2::new(0.0, 14.0));
    let max = h.counts.iter().copied().max().unwrap_or(1).max(1) as f32;
    let bw = plot.width() / h.counts.len() as f32;
    for (k, c) in h.counts.iter().enumerate() {
        let bh = plot.height() * (*c as f32 / max);
        let r = Rect::from_min_max(
            Pos2::new(plot.min.x + k as f32 * bw + 1.0, plot.max.y - bh),
            Pos2::new(plot.min.x + (k + 1) as f32 * bw - 1.0, plot.max.y),
        );
        if *c > 0 {
            painter.rect_filled(r, 2.0, colour);
        }
    }
    let weak = ui.visuals().weak_text_color();
    painter.line_segment(
        [plot.left_bottom(), plot.right_bottom()],
        Stroke::new(1.0, weak),
    );
    painter.text(
        rect.left_bottom(),
        egui::Align2::LEFT_BOTTOM,
        fmt_num(h.lo),
        egui::FontId::proportional(10.0),
        weak,
    );
    painter.text(
        rect.right_bottom(),
        egui::Align2::RIGHT_BOTTOM,
        format!("{} {unit}", fmt_num(h.hi)),
        egui::FontId::proportional(10.0),
        weak,
    );
    if let Some(pos) = resp.hover_pos() {
        let k = (((pos.x - plot.min.x) / bw) as usize).min(h.counts.len() - 1);
        let a = h.lo + k as f64 * h.bin_width();
        resp.on_hover_text(format!(
            "{} – {} {unit}: {}",
            fmt_num(a),
            fmt_num(a + h.bin_width()),
            h.counts[k]
        ));
    }
}

/// Time series with min/max decimation per pixel column and a crosshair.
fn line_plot(
    ui: &mut egui::Ui,
    title: &str,
    unit: &str,
    series: &[(&[f32], f64, Color32)],
    height: f32,
    id: (&str, usize),
) {
    ui.label(title);
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::hover());
    let _ = id;
    let painter = ui.painter_at(rect);
    let plot = Rect::from_min_max(
        rect.min + Vec2::new(46.0, 2.0),
        rect.max - Vec2::new(4.0, 14.0),
    );
    let t_max = series
        .iter()
        .map(|(v, dt, _)| v.len() as f64 * dt)
        .fold(0.0f64, f64::max)
        .max(1e-6);
    let (mut lo, mut hi) = (f32::INFINITY, f32::NEG_INFINITY);
    for (v, _, _) in series {
        for x in v.iter() {
            if x.is_finite() {
                lo = lo.min(*x);
                hi = hi.max(*x);
            }
        }
    }
    if !lo.is_finite() {
        return;
    }
    if hi - lo < 1e-6 {
        hi = lo + 1.0;
    }
    let pad = (hi - lo) * 0.05;
    let (lo, hi) = (lo - pad, hi + pad);
    let weak = ui.visuals().weak_text_color();
    let y = |v: f32| plot.max.y - (v - lo) / (hi - lo) * plot.height();
    painter.line_segment(
        [plot.left_bottom(), plot.right_bottom()],
        Stroke::new(1.0, weak),
    );
    painter.line_segment(
        [plot.left_top(), plot.left_bottom()],
        Stroke::new(1.0, weak),
    );
    let font = egui::FontId::proportional(10.0);
    painter.text(
        Pos2::new(plot.min.x - 4.0, plot.min.y),
        egui::Align2::RIGHT_TOP,
        format!("{hi:.1}"),
        font.clone(),
        weak,
    );
    painter.text(
        Pos2::new(plot.min.x - 4.0, plot.max.y),
        egui::Align2::RIGHT_BOTTOM,
        format!("{lo:.1} {unit}"),
        font.clone(),
        weak,
    );
    painter.text(
        Pos2::new(plot.max.x, rect.max.y),
        egui::Align2::RIGHT_BOTTOM,
        format!("{t_max:.0} ms"),
        font.clone(),
        weak,
    );
    let cols = plot.width().max(1.0) as usize;
    for (v, dt, colour) in series {
        if v.is_empty() {
            continue;
        }
        let mut pts = Vec::with_capacity(cols * 2);
        let per_col = (v.len() as f64 * dt / t_max) / cols as f64;
        for c in 0..cols {
            let a = ((c as f64 * per_col).floor() as usize).min(v.len());
            let b = (((c + 1) as f64 * per_col).ceil() as usize)
                .clamp(a + 1, v.len().max(a + 1))
                .min(v.len());
            if a >= b {
                break;
            }
            let (mut mn, mut mx) = (f32::INFINITY, f32::NEG_INFINITY);
            for x in &v[a..b] {
                mn = mn.min(*x);
                mx = mx.max(*x);
            }
            let px = plot.min.x + c as f32;
            pts.push(Pos2::new(px, y(mn)));
            if mx != mn {
                pts.push(Pos2::new(px, y(mx)));
            }
        }
        painter.add(egui::Shape::line(pts, Stroke::new(1.5, *colour)));
    }
    if let Some(pos) = resp.hover_pos()
        && plot.contains(pos)
    {
        painter.line_segment(
            [Pos2::new(pos.x, plot.min.y), Pos2::new(pos.x, plot.max.y)],
            Stroke::new(1.0, weak),
        );
        let t = (pos.x - plot.min.x) as f64 / plot.width() as f64 * t_max;
        let mut text = format!("t = {t:.1} ms");
        for (v, dt, _) in series.iter().take(6) {
            let i = ((t / dt) as usize).min(v.len().saturating_sub(1));
            if let Some(x) = v.get(i) {
                text.push_str(&format!("\n{x:.2} {unit}"));
            }
        }
        resp.on_hover_text(text);
    }
}

/// Firing frequency against amplitude (one point per sweep).
fn fi_plot(ui: &mut egui::Ui, r: &SimResult) {
    let pts: Vec<(f64, f64)> = r
        .sweeps
        .iter()
        .filter_map(|s| {
            let a = s.amplitude_na?;
            Some((
                a,
                s.features
                    .efel
                    .get("mean_frequency")
                    .copied()
                    .unwrap_or(0.0),
            ))
        })
        .collect();
    if pts.len() < 2 {
        return;
    }
    ui.label("Firing frequency vs amplitude (f–I)");
    let w = ui.available_width().min(420.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 140.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let plot = Rect::from_min_max(
        rect.min + Vec2::new(40.0, 4.0),
        rect.max - Vec2::new(6.0, 14.0),
    );
    let (xl, xh) = pts
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), p| {
            (a.min(p.0), b.max(p.0))
        });
    let yh = pts.iter().map(|p| p.1).fold(0.0f64, f64::max).max(1.0);
    let xs = |x: f64| plot.min.x + ((x - xl) / (xh - xl).max(1e-9)) as f32 * plot.width();
    let ys = |y: f64| plot.max.y - (y / yh) as f32 * plot.height();
    let weak = ui.visuals().weak_text_color();
    painter.line_segment(
        [plot.left_bottom(), plot.right_bottom()],
        Stroke::new(1.0, weak),
    );
    painter.line_segment(
        [plot.left_top(), plot.left_bottom()],
        Stroke::new(1.0, weak),
    );
    let line: Vec<Pos2> = pts.iter().map(|p| Pos2::new(xs(p.0), ys(p.1))).collect();
    painter.add(egui::Shape::line(line.clone(), Stroke::new(2.0, SERIES[0])));
    for p in &line {
        painter.circle_filled(*p, 4.0, SERIES[0]);
    }
    let font = egui::FontId::proportional(10.0);
    painter.text(
        plot.left_top() - Vec2::new(4.0, 0.0),
        egui::Align2::RIGHT_TOP,
        format!("{yh:.0} Hz"),
        font.clone(),
        weak,
    );
    painter.text(
        rect.left_bottom() + Vec2::new(40.0, 0.0),
        egui::Align2::LEFT_BOTTOM,
        format!("{xl:.3}"),
        font.clone(),
        weak,
    );
    painter.text(
        rect.right_bottom(),
        egui::Align2::RIGHT_BOTTOM,
        format!("{xh:.3} nA"),
        font,
        weak,
    );
    if let Some(pos) = resp.hover_pos()
        && let Some((k, _)) = line
            .iter()
            .enumerate()
            .map(|(k, p)| (k, (p.x - pos.x).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
    {
        resp.on_hover_text(format!("{:.3} nA: {:.1} Hz", pts[k].0, pts[k].1));
    }
}

fn features_table(ui: &mut egui::Ui, r: &SimResult) {
    let mut names: Vec<&String> = r
        .sweeps
        .iter()
        .flat_map(|s| s.features.efel.keys())
        .collect();
    names.sort();
    names.dedup();
    egui::ScrollArea::horizontal()
        .id_salt("ne_feat_scroll")
        .show(ui, |ui| {
            egui::Grid::new("ne_feat").striped(true).show(ui, |ui| {
                ui.strong("feature");
                for s in &r.sweeps {
                    ui.strong(short(&s.label, 18));
                }
                ui.end_row();
                for n in names {
                    ui.label(n.as_str());
                    for s in &r.sweeps {
                        ui.label(s.features.efel.get(n).map_or("–".into(), |x| fmt_num(*x)));
                    }
                    ui.end_row();
                }
                ui.label("soma/SIZ spike amplitude");
                for s in &r.sweeps {
                    ui.label(
                        s.features
                            .soma_siz_amplitude_ratio
                            .map_or("–".into(), |x| format!("{x:.3}")),
                    );
                }
                ui.end_row();
            });
        });
}

/// 3D morphology view; returns the updated `(yaw, pitch, zoom)`.
fn morph_view(
    ui: &mut egui::Ui,
    r: &MorphologyReport,
    height: f32,
    yaw: f32,
    pitch: f32,
    zoom: f32,
    slot: usize,
    markers: &[([f32; 3], Color32)],
) -> (f32, f32, f32) {
    let inf = &r.inference;
    ui.label(format!(
        "{} {} · {} ({:.0} %) · soma on path {} · {} stems",
        if slot == 0 { "A:" } else { "B:" },
        r.name,
        inf.class.name(),
        inf.confidence * 100.0,
        inf.soma_on_path.map_or("?".into(), |b| b.to_string()),
        inf.stems
    ));
    let w = ui.available_width().max(200.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, height), Sense::click_and_drag());
    let (mut yaw, mut pitch, mut zoom) = (yaw, pitch, zoom);
    if resp.dragged() {
        let d = resp.drag_delta();
        yaw += d.x * 0.01;
        pitch = (pitch + d.y * 0.01).clamp(-1.55, 1.55);
    }
    if resp.hovered() {
        let s = ui.input(|i| i.smooth_scroll_delta.y);
        if s != 0.0 {
            zoom = (zoom * (1.0 + s * 0.002)).clamp(0.1, 40.0);
        }
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 4.0, Color32::from_rgb(0x19, 0x19, 0x19));
    let rd = &r.render;
    let centre = rect.center();
    let scale = zoom * rect.width().min(rect.height()) * 0.45 / rd.extent.max(1e-3);
    let (sy, cy) = yaw.sin_cos();
    let (sp, cp) = pitch.sin_cos();
    let o = rd.soma_centre;
    let proj = |p: [f32; 3]| -> Pos2 {
        let (x, y, z) = (p[0] - o[0], p[1] - o[1], p[2] - o[2]);
        let x1 = x * cy - z * sy;
        let z1 = x * sy + z * cy;
        let y2 = y * cp - z1 * sp;
        Pos2::new(centre.x + x1 * scale, centre.y - y2 * scale)
    };
    for s in &rd.segments {
        let (c, _) = section_colour(s.section_type);
        let wdt = ((s.da + s.db) * 0.5 * scale).clamp(0.6, 6.0);
        painter.line_segment([proj(s.a), proj(s.b)], Stroke::new(wdt, c));
    }
    if rd.soma_present {
        painter.circle_filled(
            proj(o),
            (rd.soma_radius * scale).max(3.0),
            Color32::from_gray(0xd0),
        );
    }
    for (p, c) in markers {
        painter.circle_filled(proj(*p), 2.5, *c);
    }
    let font = egui::FontId::proportional(11.0);
    if let Some(j) = rd.junction {
        let p = proj(j);
        painter.circle_stroke(p, 5.0, Stroke::new(2.0, SERIES[6]));
        painter.text(
            p + Vec2::new(7.0, 0.0),
            egui::Align2::LEFT_CENTER,
            "junction",
            font.clone(),
            SERIES[6],
        );
    }
    if let Some(sz) = rd.siz {
        let p = proj(sz);
        painter.circle_stroke(p, 7.0, Stroke::new(2.5, SIZ_MARK));
        painter.text(
            p + Vec2::new(9.0, 0.0),
            egui::Align2::LEFT_CENTER,
            "SIZ",
            font.clone(),
            SIZ_MARK,
        );
    }
    // Legend (identity never by colour alone: each swatch is labelled).
    let mut y = rect.min.y + 8.0;
    let mut seen = Vec::new();
    for s in &rd.segments {
        if !seen.contains(&s.section_type) {
            seen.push(s.section_type);
        }
    }
    seen.sort();
    for t in seen {
        let (c, name) = section_colour(t);
        painter.line_segment(
            [
                Pos2::new(rect.min.x + 8.0, y),
                Pos2::new(rect.min.x + 24.0, y),
            ],
            Stroke::new(3.0, c),
        );
        painter.text(
            Pos2::new(rect.min.x + 28.0, y),
            egui::Align2::LEFT_CENTER,
            name,
            font.clone(),
            Color32::from_gray(0xd0),
        );
        y += 14.0;
    }
    if rd.decimated {
        painter.text(
            rect.right_bottom() - Vec2::new(6.0, 4.0),
            egui::Align2::RIGHT_BOTTOM,
            "decimated for display",
            font,
            Color32::from_gray(0x90),
        );
    }
    (yaw, pitch, zoom)
}

fn morph_metrics_ui(ui: &mut egui::Ui, m: &MorphSlot, slot: usize) {
    let r = &m.report;
    let mt = &r.metrics;
    let tag = if slot == 0 { "A" } else { "B" };
    egui::CollapsingHeader::new(format!("{tag}: topology and soma"))
        .id_salt(("ne_mt_topo", slot))
        .default_open(true)
        .show(ui, |ui| {
            let inf = &r.inference;
            egui::Grid::new(("ne_mt_topo_g", slot))
                .num_columns(2)
                .striped(true)
                .show(ui, |ui| {
                    let mut row = |k: &str, v: String| {
                        ui.label(k);
                        ui.label(v);
                        ui.end_row();
                    };
                    row(
                        "Class",
                        format!("{} ({:.0} %)", inf.class.name(), inf.confidence * 100.0),
                    );
                    row(
                        "Soma on signal path",
                        inf.soma_on_path.map_or("unknown".into(), |b| b.to_string()),
                    );
                    row("Stems", format!("{} {:?}", inf.stems, inf.stems_by_type));
                    if let Some(s) = &inf.initiation_site {
                        row(
                            "SIZ path distance",
                            format!("{:.1} µm ({})", s.path_distance_um, s.basis),
                        );
                        row(
                            "Junction path distance",
                            format!("{:.1} µm", s.junction_distance_um),
                        );
                    }
                    row(
                        "Soma to tree centroid",
                        format!("{:.1} µm", mt.soma_relation.soma_to_tree_centroid_um),
                    );
                    row(
                        "Soma radius",
                        format!("{:.2} µm ({})", mt.soma.radius_um, mt.soma.kind),
                    );
                    if let Some(p) = &m.path {
                        row("File", p.display().to_string());
                    }
                    if mt.diameters_missing {
                        row("Note", "no diameters in the file".into());
                    }
                });
            for e in &inf.evidence {
                ui.label(egui::RichText::new(format!("• {e}")).weak());
            }
        });
    egui::CollapsingHeader::new(format!(
        "{tag}: morphometrics ({} measurements)",
        r.measurements.len()
    ))
    .id_salt(("ne_mt_meas", slot))
    .default_open(true)
    .show(ui, |ui| {
        let mut domains: Vec<&str> = Vec::new();
        for k in &r.measurements {
            if !domains.contains(&k.structural_domain.as_str()) {
                domains.push(&k.structural_domain);
            }
        }
        for d in domains {
            egui::CollapsingHeader::new(d)
                .id_salt(("ne_mt_dom", slot, d))
                .default_open(d != "neuron_morphology")
                .show(ui, |ui| {
                    egui::Grid::new(("ne_mt_dom_g", slot, d))
                        .striped(true)
                        .num_columns(3)
                        .show(ui, |ui| {
                            for k in r.measurements.iter().filter(|k| k.structural_domain == d) {
                                ui.label(&k.pref_label);
                                let unit =
                                    k.measurement_items.first().map_or("", |i| i.unit.as_str());
                                let unit = if unit == "dimensionless" { "" } else { unit };
                                match (k.item("raw"), k.item("mean")) {
                                    (Some(v), _) => ui.label(fmt_num(v)),
                                    (None, Some(mean)) => ui.label(format!(
                                        "{} ± {} [{} – {}]",
                                        fmt_num(mean),
                                        fmt_num(k.item("standard_deviation").unwrap_or(0.0)),
                                        fmt_num(k.item("minimum").unwrap_or(0.0)),
                                        fmt_num(k.item("maximum").unwrap_or(0.0))
                                    )),
                                    _ => ui.label("–"),
                                };
                                ui.label(unit);
                                ui.end_row();
                            }
                        });
                });
        }
    });
    if !mt.sholl_crossings.is_empty() {
        let h = Histogram {
            lo: 0.0,
            hi: mt.sholl_step_um * mt.sholl_crossings.len() as f64,
            counts: mt.sholl_crossings.iter().map(|c| u64::from(*c)).collect(),
            total: mt.sholl_crossings.iter().map(|c| u64::from(*c)).sum(),
            mean: 0.0,
        };
        histogram_plot(
            ui,
            &h,
            &format!(
                "{tag}: Sholl crossings per {:.0} µm shell",
                mt.sholl_step_um
            ),
            "µm",
            SERIES[0],
        );
    }
    if mt.branch_order_counts.len() > 1 {
        let counts: Vec<u64> = mt
            .branch_order_counts
            .iter()
            .skip(1)
            .map(|c| *c as u64)
            .collect();
        let h = Histogram {
            lo: 0.5,
            hi: counts.len() as f64 + 0.5,
            total: counts.iter().sum(),
            mean: 0.0,
            counts,
        };
        histogram_plot(
            ui,
            &h,
            &format!("{tag}: sections by branch order"),
            "order",
            SERIES[0],
        );
    }
}

/// Generic form renderer over a schema and its JSON values.
fn form_ui(ui: &mut egui::Ui, schema: &FormSchema, values: &mut Value) {
    let mut blocks: Vec<&form::FormBlock> = schema.blocks.iter().collect();
    blocks.sort_by_key(|b| b.group_order);
    let mut group = String::new();
    for b in blocks {
        if b.group != group {
            group = b.group.clone();
            ui.strong(&group);
        }
        egui::CollapsingHeader::new(&b.title)
            .id_salt(("ne_form", b.key.as_str()))
            .default_open(true)
            .show(ui, |ui| {
                if !b.description.is_empty() {
                    ui.label(egui::RichText::new(&b.description).weak());
                }
                if !values[&b.key].is_object() {
                    values[&b.key] = Value::Object(Default::default());
                }
                let mut fields: Vec<&form::FormField> = b.fields.iter().collect();
                if !b.variants.is_empty() {
                    let cur = values[&b.key]["variant"].as_str().unwrap_or("").to_string();
                    let chosen = b
                        .variants
                        .iter()
                        .find(|v| v.key == cur)
                        .unwrap_or(&b.variants[0]);
                    let mut sel = chosen.key.clone();
                    egui::ComboBox::from_id_salt(("ne_form_var", b.key.as_str()))
                        .selected_text(&chosen.title)
                        .show_ui(ui, |ui| {
                            for v in &b.variants {
                                ui.selectable_value(&mut sel, v.key.clone(), &v.title);
                            }
                        });
                    values[&b.key]["variant"] = Value::String(sel.clone());
                    if let Some(v) = b.variants.iter().find(|v| v.key == sel) {
                        if !v.description.is_empty() {
                            ui.label(egui::RichText::new(&v.description).weak());
                        }
                        fields.extend(v.fields.iter());
                    }
                }
                egui::Grid::new(("ne_form_grid", b.key.as_str()))
                    .num_columns(2)
                    .show(ui, |ui| {
                        for f in fields {
                            let v = &mut values[&b.key][&f.key];
                            if v.is_null() {
                                *v = f.default.clone();
                            }
                            let label = match &f.unit {
                                Some(u) => format!("{} ({u})", f.title),
                                None => f.title.clone(),
                            };
                            let resp = ui.label(label);
                            if !f.description.is_empty() {
                                resp.on_hover_text(&f.description);
                            }
                            field_ui(ui, b.key.as_str(), f, v);
                            ui.end_row();
                        }
                    });
            });
    }
}

fn field_ui(ui: &mut egui::Ui, block: &str, f: &form::FormField, v: &mut Value) {
    let id = egui::Id::new(("ne_field", block, f.key.as_str()));
    match f.kind {
        FieldKind::Bool => {
            let mut b = v.as_bool().unwrap_or(false);
            if ui.checkbox(&mut b, "").changed() {
                *v = Value::Bool(b);
            }
        }
        FieldKind::Enum => {
            let cur = v.as_str().unwrap_or("").to_string();
            let mut sel = cur.clone();
            let text = f
                .options
                .iter()
                .find(|o| o.0 == cur)
                .map_or(cur.clone(), |o| o.1.clone());
            egui::ComboBox::from_id_salt(id)
                .selected_text(short(&text, 34))
                .show_ui(ui, |ui| {
                    for (k, label) in &f.options {
                        ui.selectable_value(&mut sel, k.clone(), label);
                    }
                });
            if sel != cur {
                *v = Value::String(sel);
            }
        }
        FieldKind::Text => {
            let mut s = v.as_str().unwrap_or("").to_string();
            if ui.text_edit_singleline(&mut s).changed() {
                *v = Value::String(s);
            }
        }
        FieldKind::Number | FieldKind::Integer | FieldKind::NumberList => {
            // A value, or a comma-separated list (a scan axis when the
            // field is scannable, one list parameter otherwise).
            let list_ok = f.scannable || f.kind == FieldKind::NumberList;
            let text_id = id.with("text");
            let current = match &*v {
                Value::Array(a) => a
                    .iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                Value::Null => String::new(),
                x => x.to_string(),
            };
            let mut text = ui
                .data_mut(|d| d.get_temp::<String>(text_id))
                .unwrap_or(current.clone());
            let resp = ui.add(egui::TextEdit::singleline(&mut text).desired_width(130.0));
            if resp.changed() {
                ui.data_mut(|d| d.insert_temp(text_id, text.clone()));
                let parts: Vec<f64> = text
                    .split([',', ' ', ';'])
                    .filter(|s| !s.trim().is_empty())
                    .filter_map(|s| s.trim().parse::<f64>().ok())
                    .collect();
                let as_json = |x: f64| {
                    if f.kind == FieldKind::Integer {
                        Value::from(x.round() as i64)
                    } else {
                        serde_json::Number::from_f64(x).map_or(Value::Null, Value::Number)
                    }
                };
                *v = match parts.len() {
                    0 if f.kind == FieldKind::NumberList => Value::Array(Vec::new()),
                    0 => f.default.clone(),
                    1 if f.kind != FieldKind::NumberList => as_json(parts[0]),
                    _ if list_ok => Value::Array(parts.into_iter().map(as_json).collect()),
                    _ => as_json(parts[0]),
                };
            } else if !resp.has_focus() {
                ui.data_mut(|d| d.remove::<String>(text_id));
            }
            if let Value::Array(a) = &*v
                && f.scannable
                && a.len() > 1
            {
                resp.on_hover_text(format!("scan axis: {} values", a.len()));
            }
        }
    }
}

/// The binding check: summary, problems, clock/digests/transfer, coverage
/// by provenance and every channel.
fn binding_ui(ui: &mut egui::Ui, c: &embody::BindingCheck) {
    let colour = if c.bindable { SERIES[2] } else { SIZ_MARK };
    ui.colored_label(colour, &c.summary);
    for p in &c.problems {
        ui.colored_label(SERIES[7], format!("• {p}"));
    }
    egui::Grid::new("ne_binding_facts")
        .num_columns(2)
        .striped(true)
        .show(ui, |ui| {
            ui.label("Clock");
            ui.label(&c.clock_note);
            ui.end_row();
            ui.label("Digests");
            ui.label(format!(
                "model {} · IO {} · {}",
                short(&c.model_digest, 12),
                short(&c.io_digest, 12),
                c.digest_note
            ));
            ui.end_row();
            ui.label("Controller transfer");
            ui.label(c.controller_transfer.as_deref().unwrap_or("not recorded"));
            ui.end_row();
            if let Some(cb) = &c.cell_binding {
                ui.label("Cells behind channels");
                ui.vertical(|ui| {
                    ui.label(format!(
                        "sensors {}/{} · motors {}/{} (SONATA conversion for {})",
                        cb.inputs_matched, cb.inputs, cb.outputs_matched, cb.outputs, cb.profile
                    ));
                    if !cb.unmatched_inputs.is_empty() {
                        ui.label(
                            egui::RichText::new(format!(
                                "silent sensor channels: {}",
                                cb.unmatched_inputs.join(", ")
                            ))
                            .weak(),
                        );
                    }
                    if !cb.unmatched_outputs.is_empty() {
                        ui.colored_label(
                            SIZ_MARK,
                            format!("undriven motors: {}", cb.unmatched_outputs.join(", ")),
                        );
                    }
                    if cb.virtual_cells_unbound > 0 {
                        ui.label(
                            egui::RichText::new(format!(
                                "{} input cells bound to no channel left the network",
                                cb.virtual_cells_unbound
                            ))
                            .weak(),
                        );
                    }
                });
                ui.end_row();
            }
            ui.label("Acceptance (this engine)");
            ui.label(
                c.acceptance
                    .as_deref()
                    .unwrap_or("not in the acceptance matrix"),
            );
            ui.end_row();
            ui.label("Portability");
            ui.label(&c.portability);
            ui.end_row();
        });
    egui::Grid::new("ne_binding_cov")
        .num_columns(8)
        .striped(true)
        .show(ui, |ui| {
            for h in [
                "",
                "matched",
                "by position",
                "body unbound",
                "network unmatched",
                "real",
                "estimated",
                "unavailable",
            ] {
                ui.strong(h);
            }
            ui.end_row();
            for (name, v) in [
                ("Sensors", &c.sensor_coverage),
                ("Motors", &c.motor_coverage),
            ] {
                ui.label(name);
                for x in [
                    v.matched,
                    v.positional,
                    v.unmatched_body,
                    v.unmatched_network,
                    v.real,
                    v.estimated,
                    v.unavailable,
                ] {
                    ui.label(x.to_string());
                }
                ui.end_row();
            }
        });
    egui::CollapsingHeader::new(format!("Channels ({})", c.sensors.len() + c.motors.len()))
        .id_salt("ne_binding_channels")
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    egui::Grid::new("ne_binding_rows")
                        .num_columns(6)
                        .striped(true)
                        .show(ui, |ui| {
                            for h in [
                                "Body channel",
                                "Network cell",
                                "Kind",
                                "Binding",
                                "Source",
                                "Note",
                            ] {
                                ui.strong(h);
                            }
                            ui.end_row();
                            for ch in c.sensors.iter().chain(&c.motors) {
                                ui.label(ch.body.as_deref().unwrap_or("–"));
                                ui.label(
                                    ch.network.as_deref().map_or("–".into(), |s| short(s, 28)),
                                );
                                ui.label(&ch.kind);
                                ui.label(match ch.matched {
                                    embody::ChannelMatch::Label => "label",
                                    embody::ChannelMatch::Position => "position (unverified)",
                                    embody::ChannelMatch::UnmatchedBody => "body unbound",
                                    embody::ChannelMatch::UnmatchedNetwork => "network unmatched",
                                });
                                let (text, col) = match ch.source {
                                    embody::ChannelSource::Real => ("real", SERIES[2]),
                                    embody::ChannelSource::Estimated => ("estimated", SIZ_MARK),
                                    embody::ChannelSource::Unavailable => {
                                        ("unavailable", SERIES[7])
                                    }
                                };
                                ui.colored_label(col, text);
                                ui.label(&ch.note);
                                ui.end_row();
                            }
                        });
                });
        });
}
