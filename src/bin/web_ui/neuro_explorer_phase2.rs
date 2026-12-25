// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Neuro Explorer phase 2 on the web: SONATA conversion and streamed edge
//! statistics as background jobs with progress and cancel, the fidelity
//! ladder, stored morphologies, the ion-channel explorer, synapse
//! placement, simulation campaigns, the atlas, and Embody launch of
//! simulated bodies with a frame feed for the co-view.
//!
//! Every file is read inside the model library (`AARNN_MODEL_LIBRARY`),
//! confined after canonicalisation; long work runs on blocking workers and
//! never under the engine lock. Requests reference library files by path
//! rather than carrying them inline, so bodies stay small.

use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use aarnn_rust::neuro_explorer::campaign::{self, ScanMode};
use aarnn_rust::neuro_explorer::launch::{self, Brain, Session};
use aarnn_rust::neuro_explorer::library::{self, EntryKind};
use aarnn_rust::neuro_explorer::sonata_ops::{self, ConvertOptions};
use aarnn_rust::neuro_explorer::{
    Task, atlas, channels, embody, form, morph, run_isolated, synaptome,
};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};

use super::neuro_explorer::{
    CellRequest, RENDER_SEGMENTS, SourceSpec, WEB_MAX_BUDGET, bad_request, blocking,
    cell_morphology, cell_spec, error, hints, invalidate_library, library_entries, library_root,
    load_circuit,
};
use super::{AppState, AuthUser};

/// Background jobs running at once in this process.
const JOB_SLOTS: usize = 2;
/// Jobs remembered (finished ones are dropped oldest first).
const JOBS_KEPT: usize = 32;
/// How long a finished job's result is kept.
const JOB_TTL: Duration = Duration::from_secs(30 * 60);
/// Coordinates one web campaign may run.
const WEB_MAX_CAMPAIGN: usize = 256;
/// Stored-morphology rows a cells result carries.
const MAX_MORPH_ROWS: usize = 2000;
/// Embody sessions running at once from the web.
const SESSION_SLOTS: usize = 2;
/// Physics steps a web launch may ask for (2 ms each: 20 minutes).
const WEB_MAX_STEPS: u64 = 600_000;
/// Trace frames one poll returns at most.
const MAX_FRAMES: usize = 500;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/neuro/jobs", get(job_list))
        .route("/neuro/jobs/{id}", get(job_get))
        .route("/neuro/jobs/{id}/cancel", post(job_cancel))
        .route("/neuro/sonata/fidelity", get(fidelity))
        .route("/neuro/sonata/convert", post(sonata_convert))
        .route("/neuro/sonata/edges", post(sonata_edges))
        .route("/neuro/sonata/edge-stats", post(sonata_edge_stats))
        .route("/neuro/sonata/cells", post(sonata_cells))
        .route("/neuro/sonata/morphology", post(sonata_morphology))
        .route("/neuro/channels", post(channels_report))
        .route("/neuro/synapses/place", post(synapses_place))
        .route("/neuro/forms/campaign", get(campaign_form))
        .route("/neuro/forms/campaign/diff", post(campaign_form_diff))
        .route("/neuro/campaigns", post(campaign_start))
        .route("/neuro/atlas", get(atlas_tree))
        .route("/neuro/forms/embody", get(embody_form))
        .route("/neuro/forms/embody/diff", post(embody_form_diff))
        .route("/neuro/embody/launch", post(embody_launch))
        .route("/neuro/embody/sessions", get(session_list))
        .route("/neuro/embody/sessions/{id}", get(session_get))
        .route("/neuro/embody/sessions/{id}/stop", post(session_stop))
}

// --------------------------------------------------------------------- jobs

struct WebJob {
    id: String,
    kind: &'static str,
    label: String,
    owner: String,
    task: Task,
    started: Instant,
    finished: Mutex<Option<Instant>>,
    result: Mutex<Option<Result<Value, String>>>,
}

impl WebJob {
    fn done(&self) -> bool {
        self.result.lock().is_ok_and(|r| r.is_some())
    }

    fn view(&self, with_result: bool) -> Value {
        let (error, result) = match self.result.lock().ok().and_then(|r| r.clone()) {
            Some(Ok(v)) => (None, with_result.then_some(v)),
            Some(Err(e)) => (Some(e), None),
            None => (None, None),
        };
        let finished = self.finished.lock().ok().and_then(|f| *f);
        json!({
            "id": self.id,
            "kind": self.kind,
            "label": self.label,
            "progress": self.task.snapshot(),
            "running": finished.is_none(),
            "cancelled": self.task.cancelled(),
            "elapsed_s": finished.unwrap_or_else(Instant::now).duration_since(self.started).as_secs_f64(),
            "error": error,
            "result": result,
        })
    }
}

fn jobs() -> &'static Mutex<Vec<Arc<WebJob>>> {
    static JOBS: OnceLock<Mutex<Vec<Arc<WebJob>>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(Vec::new()))
}

fn new_id() -> String {
    format!(
        "{:x}{:08x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        fastrand::u32(..)
    )
}

/// Start a background job owned by `user`; returns its id at once. At most
/// [`JOB_SLOTS`] run at a time.
fn start_job<F>(user: &AuthUser, kind: &'static str, label: String, f: F) -> Response
where
    F: FnOnce(&Task) -> Result<Value, String> + Send + 'static,
{
    let job = {
        let Ok(mut g) = jobs().lock() else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "job registry unavailable",
            );
        };
        g.retain(|j| {
            j.finished
                .lock()
                .ok()
                .and_then(|f| *f)
                .is_none_or(|t| t.elapsed() < JOB_TTL)
        });
        if g.iter().filter(|j| !j.done()).count() >= JOB_SLOTS {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "the explorer's background workers are busy; try again shortly",
            );
        }
        while g.len() >= JOBS_KEPT {
            match g.iter().position(|j| j.done()) {
                Some(i) => {
                    g.remove(i);
                }
                None => break,
            }
        }
        let job = Arc::new(WebJob {
            id: new_id(),
            kind,
            label,
            owner: user.username.clone(),
            task: Task::new(),
            started: Instant::now(),
            finished: Mutex::new(None),
            result: Mutex::new(None),
        });
        g.push(job.clone());
        job
    };
    let id = job.id.clone();
    tokio::task::spawn_blocking(move || {
        let r = std::panic::catch_unwind(AssertUnwindSafe(|| f(&job.task)))
            .unwrap_or_else(|_| Err("the job failed".into()));
        if let Ok(mut f) = job.finished.lock() {
            *f = Some(Instant::now());
        }
        if let Ok(mut slot) = job.result.lock() {
            *slot = Some(r);
        }
    });
    (StatusCode::ACCEPTED, Json(json!({ "job": id }))).into_response()
}

fn find_job(user: &AuthUser, id: &str) -> Result<Arc<WebJob>, Response> {
    jobs()
        .lock()
        .ok()
        .and_then(|g| {
            g.iter()
                .find(|j| j.id == id && j.owner == user.username)
                .cloned()
        })
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such job"))
}

async fn job_list(Extension(user): Extension<AuthUser>) -> Response {
    let list: Vec<Value> = jobs()
        .lock()
        .map(|g| {
            g.iter()
                .filter(|j| j.owner == user.username)
                .map(|j| j.view(false))
                .collect()
        })
        .unwrap_or_default();
    Json(json!({ "jobs": list, "slots": JOB_SLOTS })).into_response()
}

async fn job_get(Extension(user): Extension<AuthUser>, UrlPath(id): UrlPath<String>) -> Response {
    match find_job(&user, &id) {
        Ok(j) => Json(j.view(true)).into_response(),
        Err(r) => r,
    }
}

async fn job_cancel(
    Extension(user): Extension<AuthUser>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match find_job(&user, &id) {
        Ok(j) => {
            j.task.request_cancel();
            Json(j.view(false)).into_response()
        }
        Err(r) => r,
    }
}

// ------------------------------------------------------------------- SONATA

/// A circuit configuration in the library, canonical and confined (with
/// every file it names) to the library.
fn library_config(path: &str) -> Result<(PathBuf, PathBuf), Response> {
    let root = library_root();
    let abs =
        library::resolve(&root, path).ok_or_else(|| bad_request("path outside the library"))?;
    let config = sonata_ops::confined_config(&root, &abs).map_err(bad_request)?;
    Ok((root, config))
}

fn rel_to_library(p: &Path) -> String {
    let root = std::fs::canonicalize(library_root()).unwrap_or_else(|_| library_root());
    let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    p.strip_prefix(&root)
        .map(|r| r.display().to_string())
        .unwrap_or_default()
}

#[derive(Deserialize)]
struct FidelityQuery {
    /// Circuit configuration (library-relative): adds each level's
    /// estimated step time and memory (`fidelity::estimate`) and auto
    /// mode's pick, from the files' row counts.
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    max_cells: Option<usize>,
    #[serde(default)]
    node_set: Option<String>,
}

async fn fidelity(Query(q): Query<FidelityQuery>) -> Response {
    let config = match q.path.as_deref().filter(|p| !p.is_empty()) {
        Some(p) => match library_config(p) {
            Ok((_, c)) => Some(c),
            Err(r) => return r,
        },
        None => None,
    };
    let opts = ConvertOptions {
        max_cells: q.max_cells.filter(|n| *n > 0),
        node_set: q.node_set.filter(|n| !n.trim().is_empty()),
        ..ConvertOptions::default()
    };
    match blocking(move || match config {
        Some(c) => sonata_ops::estimate_ladder(&c, &opts),
        None => Ok(sonata_ops::ladder()),
    })
    .await
    {
        Ok(l) => Json(l).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct ConvertRequest {
    /// Circuit configuration, relative to the library.
    path: String,
    #[serde(default)]
    options: ConvertOptions,
}

/// Convert a circuit to a native network in the background; the network is
/// saved under the library's `converted/` folder and referenced by path.
async fn sonata_convert(
    Extension(user): Extension<AuthUser>,
    Json(req): Json<ConvertRequest>,
) -> Response {
    if let Err(e) = req.options.fidelity.validate() {
        return bad_request(e);
    }
    let (root, config) = match library_config(&req.path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let opts = req.options;
    start_job(
        &user,
        "sonata_convert",
        format!("converting {}", req.path),
        move |task| {
            let c = sonata_ops::convert(
                &config,
                Some(&root),
                &opts,
                &embody::embodiments_dir(),
                task,
            )?;
            task.report("saving", 0, 0, "");
            let saved = sonata_ops::save_converted(
                Some(&root),
                &config,
                &opts,
                &c.snapshot_json,
                Some(&c.report),
            )?;
            invalidate_library();
            let rel = rel_to_library(&saved);
            if rel.is_empty() {
                return Err("the converted network could not be stored in the library".into());
            }
            Ok(json!({
                "summary": c.summary,
                "digest": c.digest(),
                "path": rel,
                "body": opts.body,
            }))
        },
    )
}

#[derive(Deserialize)]
struct CircuitRequest {
    path: String,
}

async fn sonata_edges(Json(req): Json<CircuitRequest>) -> Response {
    let (_, config) = match library_config(&req.path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match blocking(move || sonata_ops::edge_populations(&config)).await {
        Ok(p) => Json(json!({ "populations": p })).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct EdgeStatsRequest {
    path: String,
    #[serde(default)]
    population: Option<String>,
    #[serde(default)]
    columns: Vec<String>,
}

async fn sonata_edge_stats(
    Extension(user): Extension<AuthUser>,
    Json(req): Json<EdgeStatsRequest>,
) -> Response {
    let (_, config) = match library_config(&req.path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let columns: Vec<String> = req.columns.into_iter().take(16).collect();
    let pop = req.population;
    let label = format!("streaming {}", pop.as_deref().unwrap_or("edges"));
    start_job(&user, "edge_stats", label, move |task| {
        let s = sonata_ops::edge_stats(&config, pop.as_deref(), &columns, task)?;
        serde_json::to_value(s).map_err(|e| e.to_string())
    })
}

/// The last circuit read without edges, for opening its stored morphologies.
fn store_cache() -> &'static Mutex<Option<(PathBuf, Arc<aarnn_sonata::CircuitStore>)>> {
    static CACHE: OnceLock<Mutex<Option<(PathBuf, Arc<aarnn_sonata::CircuitStore>)>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn cells_of(
    root: &Path,
    config: &Path,
    task: &Task,
) -> Result<Arc<aarnn_sonata::CircuitStore>, String> {
    if let Ok(g) = store_cache().lock()
        && let Some((p, s)) = g.as_ref()
        && p == config
    {
        return Ok(s.clone());
    }
    let store = Arc::new(sonata_ops::load_cells(config, Some(root), task)?);
    if let Ok(mut g) = store_cache().lock() {
        *g = Some((config.to_path_buf(), store.clone()));
    }
    Ok(store)
}

async fn sonata_cells(
    Extension(user): Extension<AuthUser>,
    Json(req): Json<CircuitRequest>,
) -> Response {
    let (root, config) = match library_config(&req.path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    start_job(
        &user,
        "sonata_cells",
        format!("reading cells of {}", req.path),
        move |task| {
            let store = cells_of(&root, &config, task)?;
            let mut rows = sonata_ops::morph_rows(&store);
            let total = rows.len();
            rows.truncate(MAX_MORPH_ROWS);
            let report = channels::report(&sonata_ops::channel_index(&store));
            Ok(json!({ "morphologies": rows, "morphologies_total": total, "channels": report }))
        },
    )
}

#[derive(Deserialize)]
struct StoredMorphologyRequest {
    path: String,
    name: String,
    #[serde(default)]
    species: Option<String>,
}

async fn sonata_morphology(Json(req): Json<StoredMorphologyRequest>) -> Response {
    let (root, config) = match library_config(&req.path) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let r = blocking(move || {
        let store = cells_of(&root, &config, &Task::new())?;
        let m = sonata_ops::stored_morphology(&store, &req.name)
            .ok_or_else(|| format!("{} is not stored in the circuit", req.name))?;
        Ok(run_isolated(|| {
            morph::analyse(
                &req.name,
                "sonata",
                "SONATA circuit",
                &m,
                &hints(req.species.as_deref()),
                RENDER_SEGMENTS,
            )
        }))
    })
    .await;
    match r {
        Ok(rep) => Json(rep).into_response(),
        Err(r) => r,
    }
}

// ------------------------------------------------------------ ion channels

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ChannelSource {
    /// A network carrying an ion-channel index (converted SONATA circuits).
    Network { source: SourceSpec },
    /// Every NMODL file in the library.
    ModFiles,
}

#[derive(Deserialize)]
struct ChannelsRequest {
    source: ChannelSource,
}

async fn channels_report(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<ChannelsRequest>,
) -> Response {
    let r = match req.source {
        ChannelSource::Network { source } => {
            let loaded = match load_circuit(&state, &user, &source).await {
                Ok(l) => l,
                Err(r) => return r,
            };
            blocking(move || {
                let labels = loaded.snap.connectome_labels.clone().unwrap_or(Value::Null);
                let (ix, _) = sonata_ops::channels_from_labels(&labels).ok_or(
                    "this network carries no ion-channel index (convert a SONATA circuit that has its components)",
                )?;
                Ok((loaded.label.clone(), channels::report(&ix)))
            })
            .await
        }
        ChannelSource::ModFiles => {
            let entries = match library_entries(false).await {
                Ok(e) => e,
                Err(r) => return r,
            };
            blocking(move || {
                let root = library_root();
                let mut files = Vec::new();
                let mut total = 0u64;
                for e in entries
                    .iter()
                    .filter(|e| e.kind == Some(EntryKind::IonChannelModel))
                {
                    let Some(p) = e.path.as_deref().and_then(|p| library::resolve(&root, p)) else {
                        continue;
                    };
                    let len = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(u64::MAX);
                    if len > 4 << 20 || total + len > 64 << 20 {
                        continue;
                    }
                    if let Ok(t) = std::fs::read_to_string(&p) {
                        total += len;
                        files.push((e.path.clone().unwrap_or_default(), t));
                    }
                }
                let n = files.len();
                Ok((
                    format!("{n} NMODL files in the library"),
                    channels::report(&channels::index_of_mod_files(&files)),
                ))
            })
            .await
        }
    };
    match r {
        Ok((source, report)) => Json(json!({ "source": source, "report": report })).into_response(),
        Err(r) => r,
    }
}

// ----------------------------------------------------------------- synapses

#[derive(Deserialize)]
struct PlaceRequest {
    cell: CellRequest,
    /// Single-neuron form values (their `synapses` block is placed).
    form: Value,
    #[serde(default)]
    species: Option<String>,
}

async fn synapses_place(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<PlaceRequest>,
) -> Response {
    let spec = match form::synapse_spec(&req.form) {
        Ok(Some(s)) => s,
        Ok(None) => return bad_request("the form places no synapses"),
        Err(e) => return bad_request(e),
    };
    let (name, m, origin, _) = match cell_morphology(&state, &user, &req.cell).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let species = req.species;
    let r = blocking(move || {
        let placed = synaptome::place(&m, &spec);
        let report = run_isolated(|| {
            morph::analyse(
                &name,
                &origin,
                &origin,
                &m,
                &hints(species.as_deref()),
                RENDER_SEGMENTS,
            )
        });
        Ok(json!({ "morphology": report, "placement": placed }))
    })
    .await;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

// ---------------------------------------------------------------- campaigns

#[derive(Deserialize)]
struct FormDiffRequest {
    current: Value,
    proposed: Value,
}

async fn campaign_form() -> Response {
    let schema = campaign::campaign_form();
    let defaults = form::default_values(&schema);
    Json(json!({
        "schema": schema,
        "defaults": defaults,
        "metrics": campaign::METRICS.iter().map(|(k, t)| json!({"key": k, "title": t})).collect::<Vec<_>>(),
        "max_coordinates": WEB_MAX_CAMPAIGN,
    }))
    .into_response()
}

/// The propose-with-diff hook for the campaign form.
async fn campaign_form_diff(Json(req): Json<FormDiffRequest>) -> Response {
    let schema = campaign::campaign_form();
    let changes = form::diff(&schema, &req.current, &req.proposed);
    let mode = req.proposed["campaign"]["mode"]
        .as_str()
        .and_then(ScanMode::from_name)
        .unwrap_or_default();
    let (coordinates, problem) =
        match campaign::expand(&schema, &req.proposed, mode, WEB_MAX_CAMPAIGN) {
            Ok((_, c)) => (c.len(), None),
            Err(e) => (0, Some(e)),
        };
    Json(json!({
        "changes": changes,
        "coordinates": coordinates,
        "max_coordinates": WEB_MAX_CAMPAIGN,
        "error": problem,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct CampaignRequest {
    cell: CellRequest,
    form: Value,
    #[serde(default)]
    species: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    preset: Option<String>,
}

async fn campaign_start(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<CampaignRequest>,
) -> Response {
    let schema = campaign::campaign_form();
    let c = &req.form["campaign"];
    let mode = c["mode"]
        .as_str()
        .and_then(ScanMode::from_name)
        .unwrap_or_default();
    let name = c["name"]
        .as_str()
        .unwrap_or("campaign")
        .chars()
        .take(80)
        .collect::<String>();
    let metric = c["metric"]
        .as_str()
        .unwrap_or("mean_frequency_hz")
        .to_string();
    let (axes, coords) = match campaign::expand(&schema, &req.form, mode, WEB_MAX_CAMPAIGN) {
        Ok(v) => v,
        Err(e) => return bad_request(e),
    };
    let cell = match cell_spec(&state, &user, &req.cell, req.species, req.model, req.preset).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let label = format!("campaign {name}: {} coordinates", coords.len());
    start_job(&user, "campaign", label, move |task| {
        let r = campaign::run(
            &name,
            &cell,
            axes,
            coords,
            mode,
            &metric,
            Some(WEB_MAX_BUDGET),
            task,
        );
        serde_json::to_value(r).map_err(|e| e.to_string())
    })
}

// -------------------------------------------------------------------- atlas

#[derive(Deserialize)]
struct AtlasQuery {
    /// A region id: the response lists the library entries under it.
    #[serde(default)]
    node: Option<String>,
}

async fn atlas_tree(Query(q): Query<AtlasQuery>) -> Response {
    let entries = match library_entries(false).await {
        Ok(e) => e,
        Err(r) => return r,
    };
    let r = blocking(move || {
        let refs: Vec<&library::LibraryEntry> = entries.iter().collect();
        let a = atlas::build(&refs, atlas::load_hierarchy(&library_root()));
        let inside: Option<Vec<String>> = q.node.as_deref().map(|id| match atlas::find(&a, id) {
            Some(i) => {
                let keys = atlas::subtree_keys(&a, i);
                entries
                    .iter()
                    .filter(|e| atlas::entry_in(e, &keys))
                    .map(|e| e.id.clone())
                    .collect()
            }
            None => Vec::new(),
        });
        Ok(json!({ "atlas": a, "entries": inside }))
    })
    .await;
    match r {
        Ok(v) => Json(v).into_response(),
        Err(r) => r,
    }
}

// ------------------------------------------------------------------- embody

async fn bodies() -> Result<Vec<embody::Embodiment>, Response> {
    blocking(|| Ok(embody::embodiments(&embody::embodiments_dir()))).await
}

async fn embody_form() -> Response {
    let b = match bodies().await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let schema = launch::embody_form(&b);
    let defaults = form::default_values(&schema);
    Json(json!({
        "schema": schema,
        "defaults": defaults,
        "max_steps": WEB_MAX_STEPS,
        "web_mode": "lockstep",
    }))
    .into_response()
}

/// The propose-with-diff hook for the Embody form.
async fn embody_form_diff(Json(req): Json<FormDiffRequest>) -> Response {
    let b = match bodies().await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let schema = launch::embody_form(&b);
    let changes = form::diff(&schema, &req.current, &req.proposed);
    let problem = form::validate(&schema, &req.proposed).err();
    Json(json!({ "changes": changes, "error": problem })).into_response()
}

struct WebSession {
    owner: String,
    session: Arc<Session>,
}

fn sessions() -> &'static Mutex<Vec<WebSession>> {
    static S: OnceLock<Mutex<Vec<WebSession>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Vec::new()))
}

#[derive(Deserialize)]
struct LaunchRequest {
    source: SourceSpec,
    /// Embody form values (body, engine, mode, steps, trace_every).
    form: Value,
}

/// Launch a network into a simulated body. The web runs the body headless
/// in lock-step with a step budget; the real hexapod is refused (armed
/// only on the robot, D2). Portability between engines stays untested.
async fn embody_launch(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<LaunchRequest>,
) -> Response {
    let e = &req.form["embody"];
    let Some(engine) = e["engine"].as_str().and_then(embody::Engine::from_key) else {
        return bad_request("unknown engine");
    };
    if let Some(r) = launch::refusal(engine) {
        return error(StatusCode::FORBIDDEN, format!("{}: {r}", engine.title()));
    }
    let body_id = e["body"].as_str().unwrap_or("").to_string();
    let mut opts = launch::options_from(&req.form);
    opts.mode = launch::Mode::Lockstep;
    if opts.steps == 0 || opts.steps > WEB_MAX_STEPS {
        return bad_request(format!(
            "a web launch runs headless in lock-step: set 1-{WEB_MAX_STEPS} physics steps"
        ));
    }
    {
        let Ok(mut g) = sessions().lock() else {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "session registry unavailable",
            );
        };
        g.retain(|s| !s.session.finished() || s.session.status().started_unix + 3600 > unix_now());
        if g.iter().filter(|s| !s.session.finished()).count() >= SESSION_SLOTS {
            return error(
                StatusCode::TOO_MANY_REQUESTS,
                "two bodies are already running; stop one first",
            );
        }
    }
    let loaded = match load_circuit(&state, &user, &req.source).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let net = embody::network_io(&loaded.label, &loaded.table);
    let library_file = match &req.source {
        SourceSpec::Library { path } => library::resolve(&library_root(), path),
        SourceSpec::Workspace { .. } => None,
    };
    let source = req.source.clone();
    let snapshot_json = match (&library_file, &source) {
        (
            None,
            SourceSpec::Workspace {
                workspace_id,
                owner,
            },
        ) => {
            let owner = match super::resolve_runtime_workspace_owner(&user, owner.as_deref()) {
                Ok(o) => o,
                Err(r) => return r,
            };
            match state
                .runtime
                .workspace_saved_snapshot(&owner, workspace_id, None)
                .await
            {
                Ok(Some(s)) if !s.snapshot_json.trim().is_empty() => Some(s.snapshot_json),
                _ => {
                    return error(
                        StatusCode::NOT_FOUND,
                        "the workspace has no saved snapshot yet",
                    );
                }
            }
        }
        _ => None,
    };
    let owner = user.username.clone();
    let r = blocking(move || {
        let dir_emb = embody::embodiments_dir();
        let body = embody::embodiments(&dir_emb)
            .into_iter()
            .find(|b| b.id == body_id)
            .ok_or_else(|| format!("unknown body {body_id:?}"))?;
        let check = embody::binding_check(&dir_emb, &body, engine, &net)?;
        let id = launch::new_id();
        let dir = launch::session_dir(&id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("session folder: {e}"))?;
        let file = match (library_file, snapshot_json) {
            (Some(p), _) => p,
            (None, Some(json)) => {
                let p = dir.join("network.json");
                std::fs::write(&p, json).map_err(|e| format!("session folder: {e}"))?;
                p
            }
            (None, None) => return Err("the network has no file to launch".into()),
        };
        let tools = launch::tools(&launch::repo_of(&dir_emb));
        let plan = launch::plan(
            &dir_emb,
            &dir,
            &body,
            engine,
            &check,
            &net,
            Brain::Snapshot(file),
            opts,
            &tools,
        )?;
        Session::start(id, plan)
    })
    .await;
    match r {
        Ok(session) => {
            let status = session.status();
            if let Ok(mut g) = sessions().lock() {
                g.push(WebSession { owner, session });
            }
            (StatusCode::ACCEPTED, Json(json!({ "session": status }))).into_response()
        }
        Err(r) => r,
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn find_session(user: &AuthUser, id: &str) -> Result<Arc<Session>, Response> {
    sessions()
        .lock()
        .ok()
        .and_then(|g| {
            g.iter()
                .find(|s| s.session.id == id && s.owner == user.username)
                .map(|s| s.session.clone())
        })
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such session"))
}

async fn session_list(Extension(user): Extension<AuthUser>) -> Response {
    let list: Vec<Value> = sessions()
        .lock()
        .map(|g| {
            g.iter()
                .filter(|s| s.owner == user.username)
                .map(|s| {
                    let mut st = serde_json::to_value(s.session.status()).unwrap_or(Value::Null);
                    if let Some(o) = st.as_object_mut() {
                        o.remove("log");
                    }
                    st
                })
                .collect()
        })
        .unwrap_or_default();
    Json(json!({ "sessions": list, "slots": SESSION_SLOTS })).into_response()
}

#[derive(Deserialize)]
struct FramesQuery {
    #[serde(default)]
    after: Option<u64>,
    #[serde(default)]
    max: Option<usize>,
}

/// A session's status and its trace frames after step `after`: robot and
/// brain at the same step, for the lock-step co-view.
async fn session_get(
    Extension(user): Extension<AuthUser>,
    UrlPath(id): UrlPath<String>,
    Query(q): Query<FramesQuery>,
) -> Response {
    let s = match find_session(&user, &id) {
        Ok(s) => s,
        Err(r) => return r,
    };
    let max = q.max.unwrap_or(200).clamp(1, MAX_FRAMES);
    let r = blocking(move || Ok((s.status(), s.frames(q.after, max)))).await;
    match r {
        Ok((status, frames)) => Json(json!({ "status": status, "frames": frames })).into_response(),
        Err(r) => r,
    }
}

async fn session_stop(
    Extension(user): Extension<AuthUser>,
    UrlPath(id): UrlPath<String>,
) -> Response {
    match find_session(&user, &id) {
        Ok(s) => {
            s.stop();
            Json(json!({ "ok": true })).into_response()
        }
        Err(r) => r,
    }
}
