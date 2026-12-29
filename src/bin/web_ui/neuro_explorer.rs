// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `/api/neuro/*`: the web side of the Neuro Explorer (model library,
//! circuit analytics, morphology viewer, single-neuron simulation).
//!
//! Every handler does its work in `spawn_blocking`, with Rayon work on the
//! explorer's own pool, so request threads and running networks are never
//! held up. Workspace networks are read from their last saved snapshot
//! (no engine lock is taken); a decoded circuit is cached briefly so
//! re-grouping and drill-downs do not decode it again. Simulations are
//! limited to a few at a time per process and to a bounded scan.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aarnn_rust::neuro_explorer::analytics::{self, AnalyticsOptions};
use aarnn_rust::neuro_explorer::embody;
use aarnn_rust::neuro_explorer::library::{self, LibraryEntry, LibraryFilter, ScanOptions};
use aarnn_rust::neuro_explorer::morph::{self, Morphology, NeuronTopology, TopologyHints};
use aarnn_rust::neuro_explorer::network::{self, NodeTable};
use aarnn_rust::neuro_explorer::single_neuron::{self as sn, CellSpec, SimResult};
use aarnn_rust::neuro_explorer::{form, run_isolated};
use aarnn_rust::runner::Snapshot;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{AppState, AuthUser, resolve_runtime_workspace_owner};

/// Scan coordinates one web request may run.
const WEB_MAX_COORDINATES: usize = 32;
/// Compute budget per run (compartment-steps) a web request may ask for.
pub(super) const WEB_MAX_BUDGET: f64 = 2.0e9;
/// Simulations running at once in this process.
const SIM_SLOTS: usize = 2;
/// Segments sent for a 3D morphology view.
pub(super) const RENDER_SEGMENTS: usize = 12_000;
/// Largest uploaded text file.
const MAX_UPLOAD_BYTES: usize = 16 << 20;

pub(super) fn routes() -> Router<Arc<AppState>> {
    // Routes that carry a model file's text in their JSON body take the data
    // body limit: the API default (2 MiB) is below MAX_UPLOAD_BYTES.
    let file_limit = DefaultBodyLimit::max(super::data_body_limit());
    Router::new()
        .route("/neuro/library", get(library_list))
        .route("/neuro/library/scan", post(library_scan))
        .route(
            "/neuro/library/upload",
            post(library_upload).layer(file_limit),
        )
        .route("/neuro/forms/single-neuron", get(single_neuron_form))
        .route(
            "/neuro/forms/single-neuron/diff",
            post(single_neuron_form_diff),
        )
        .route("/neuro/analytics", post(circuit_analytics))
        .route("/neuro/analytics/drill", post(circuit_drill))
        .route("/neuro/morphology", post(morphology).layer(file_limit))
        .route(
            "/neuro/morphology/compare",
            post(morphology_compare).layer(file_limit),
        )
        .route("/neuro/simulate", post(simulate))
        .route("/neuro/embodiments", get(embodiments))
        .route("/neuro/embody/check", post(embody_check))
}

pub(super) fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

pub(super) fn bad_request(message: impl Into<String>) -> Response {
    error(StatusCode::BAD_REQUEST, message)
}

pub(super) async fn blocking<T, F>(f: F) -> Result<T, Response>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => Err(error(StatusCode::UNPROCESSABLE_ENTITY, e)),
        Err(e) => Err(error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("worker failed: {e}"),
        )),
    }
}

pub(super) fn library_root() -> PathBuf {
    library::default_library_dir()
}

// ------------------------------------------------------------------ library

struct LibraryCache {
    root: PathBuf,
    at: Instant,
    entries: Arc<Vec<LibraryEntry>>,
}

fn library_cache() -> &'static Mutex<Option<LibraryCache>> {
    static CACHE: OnceLock<Mutex<Option<LibraryCache>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

pub(super) async fn library_entries(force: bool) -> Result<Arc<Vec<LibraryEntry>>, Response> {
    let root = library_root();
    if !force
        && let Ok(guard) = library_cache().lock()
        && let Some(c) = guard.as_ref()
        && c.root == root
        && c.at.elapsed() < Duration::from_secs(60)
    {
        return Ok(c.entries.clone());
    }
    let scan_root = root.clone();
    let entries = blocking(move || {
        if !scan_root.is_dir() {
            return Ok(Vec::new());
        }
        Ok(run_isolated(|| {
            library::scan_dir(&scan_root, &ScanOptions::default())
        }))
    })
    .await?;
    let entries = Arc::new(entries);
    if let Ok(mut guard) = library_cache().lock() {
        *guard = Some(LibraryCache {
            root,
            at: Instant::now(),
            entries: entries.clone(),
        });
    }
    Ok(entries)
}

/// Forget the cached library listing (after files were added).
pub(super) fn invalidate_library() {
    if let Ok(mut guard) = library_cache().lock() {
        *guard = None;
    }
}

fn library_body(entries: &[LibraryEntry], filter: &LibraryFilter) -> Value {
    let shown: Vec<&LibraryEntry> = library::filter(entries, filter);
    json!({
        "root": library_root().display().to_string(),
        "total": entries.len(),
        "facets": library::facets(entries),
        "entries": shown,
    })
}

async fn library_list(Query(filter): Query<LibraryFilter>) -> Response {
    match library_entries(false).await {
        Ok(e) => Json(library_body(&e, &filter)).into_response(),
        Err(r) => r,
    }
}

async fn library_scan() -> Response {
    match library_entries(true).await {
        Ok(e) => Json(library_body(&e, &LibraryFilter::default())).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct UploadRequest {
    name: String,
    content: String,
}

fn safe_component(s: &str) -> String {
    let t: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    t.trim_matches('.').chars().take(96).collect()
}

/// Store a text model file (SWC/ASC morphology, NMODL mechanism, or a
/// provenance sidecar) under `uploads/<user>/` of the library.
async fn library_upload(
    Extension(user): Extension<AuthUser>,
    Json(req): Json<UploadRequest>,
) -> Response {
    if req.content.len() > MAX_UPLOAD_BYTES {
        return error(StatusCode::PAYLOAD_TOO_LARGE, "file too large");
    }
    let name = safe_component(&req.name);
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if name.is_empty() || !matches!(ext.as_str(), "swc" | "asc" | "mod" | "json") {
        return bad_request("name must end in .swc, .asc, .mod or .json");
    }
    if ext == "json" && !name.ends_with("provenance.json") {
        return bad_request("only provenance sidecars (*.provenance.json) may be uploaded as JSON");
    }
    if matches!(ext.as_str(), "swc" | "asc")
        && let Err(e) = morph::parse_text(&ext, &req.content)
    {
        return bad_request(format!("not a readable morphology: {e}"));
    }
    let dir = library_root()
        .join("uploads")
        .join(safe_component(&user.username));
    let path = dir.join(&name);
    let content = req.content;
    let written = blocking(move || {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let tmp = dir.join(format!(".{name}.part"));
        std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(path)
    })
    .await;
    match written {
        Ok(p) => {
            if let Ok(mut guard) = library_cache().lock() {
                *guard = None;
            }
            let rel = p
                .strip_prefix(library_root())
                .map(|r| r.display().to_string())
                .unwrap_or_default();
            Json(json!({ "ok": true, "path": rel })).into_response()
        }
        Err(r) => r,
    }
}

// --------------------------------------------------------------- circuits

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum SourceSpec {
    /// The last saved snapshot of a runtime workspace.
    Workspace {
        workspace_id: String,
        owner: Option<String>,
    },
    /// A network snapshot in the model library.
    Library { path: String },
}

pub(super) struct Loaded {
    pub(super) label: String,
    pub(super) saved_at_ms: Option<u64>,
    pub(super) snap: Snapshot,
    pub(super) table: NodeTable,
}

fn circuit_cache() -> &'static Mutex<Vec<(String, Instant, Arc<Loaded>)>> {
    static CACHE: OnceLock<Mutex<Vec<(String, Instant, Arc<Loaded>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(Vec::new()))
}

fn cached(key: &str) -> Option<Arc<Loaded>> {
    let mut guard = circuit_cache().lock().ok()?;
    guard.retain(|e| e.1.elapsed() < Duration::from_secs(600));
    guard.iter().find(|e| e.0 == key).map(|e| e.2.clone())
}

fn remember(key: String, loaded: Arc<Loaded>) {
    if let Ok(mut guard) = circuit_cache().lock() {
        guard.retain(|e| e.0 != key);
        guard.insert(0, (key, Instant::now(), loaded));
        guard.truncate(2);
    }
}

fn decode(label: String, saved_at_ms: Option<u64>, raw: &str) -> Result<Loaded, String> {
    let (snap, labels) =
        network::decode_snapshot(raw).map_err(|e| format!("not an AARNN snapshot: {e}"))?;
    let mut table = network::node_table_from_snapshot(&snap, labels.as_ref());
    if table.meta.name.is_empty() {
        table.meta.name = label.clone();
    }
    Ok(Loaded {
        label,
        saved_at_ms,
        snap,
        table,
    })
}

pub(super) async fn load_circuit(
    state: &AppState,
    user: &AuthUser,
    spec: &SourceSpec,
) -> Result<Arc<Loaded>, Response> {
    match spec {
        SourceSpec::Workspace {
            workspace_id,
            owner,
        } => {
            let owner = resolve_runtime_workspace_owner(user, owner.as_deref())?;
            let saved = state
                .runtime
                .workspace_saved_snapshot(&owner, workspace_id, None)
                .await
                .map_err(|e| error(StatusCode::NOT_FOUND, e.to_string()))?
                .ok_or_else(|| {
                    error(
                        StatusCode::NOT_FOUND,
                        "the workspace has no saved snapshot yet",
                    )
                })?;
            if saved.snapshot_json.trim().is_empty() {
                return Err(error(
                    StatusCode::NOT_FOUND,
                    "the workspace has no saved snapshot yet",
                ));
            }
            let key = format!("ws:{owner}:{workspace_id}:{:?}", saved.saved_at_ms);
            if let Some(hit) = cached(&key) {
                return Ok(hit);
            }
            let label = format!("workspace {workspace_id}");
            let at = saved.saved_at_ms;
            let raw = saved.snapshot_json;
            let loaded = Arc::new(blocking(move || decode(label, at, &raw)).await?);
            remember(key, loaded.clone());
            Ok(loaded)
        }
        SourceSpec::Library { path } => {
            let root = library_root();
            let abs = library::resolve(&root, path)
                .ok_or_else(|| bad_request("path outside the library"))?;
            let modified = std::fs::metadata(&abs)
                .and_then(|m| m.modified())
                .map_err(|e| error(StatusCode::NOT_FOUND, e.to_string()))?;
            let mtime = modified
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let key = format!("lib:{}:{mtime}", abs.display());
            if let Some(hit) = cached(&key) {
                return Ok(hit);
            }
            let label = path.clone();
            let loaded = Arc::new(
                blocking(move || {
                    let raw = std::fs::read_to_string(&abs).map_err(|e| e.to_string())?;
                    decode(label, Some(mtime as u64), &raw)
                })
                .await?,
            );
            remember(key, loaded.clone());
            Ok(loaded)
        }
    }
}

#[derive(Deserialize)]
struct AnalyticsRequest {
    source: SourceSpec,
    #[serde(default)]
    options: AnalyticsOptions,
}

fn clamp_options(mut o: AnalyticsOptions) -> AnalyticsOptions {
    o.max_groups = o.max_groups.clamp(2, 64);
    o.histogram_bins = o.histogram_bins.clamp(5, 200);
    o.chunk_weights = o.chunk_weights.clamp(1 << 16, 1 << 24);
    o
}

async fn circuit_analytics(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<AnalyticsRequest>,
) -> Response {
    let loaded = match load_circuit(&state, &user, &req.source).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let opts = clamp_options(req.options);
    let l = loaded.clone();
    let t0 = Instant::now();
    let result = blocking(move || {
        Ok(run_isolated(|| {
            analytics::analyse_snapshot(&l.table, &l.snap, opts)
        }))
    })
    .await;
    match result {
        Ok(a) => Json(json!({
            "label": loaded.label,
            "saved_at_ms": loaded.saved_at_ms,
            "meta": loaded.table.meta,
            "populations": loaded.table.populations,
            "io": [
                loaded.table.range(network::Population::Sensory).map_or(0, |r| r.len()),
                loaded.table.range(network::Population::Output).map_or(0, |r| r.len()),
            ],
            "analytics": a,
            "wall_ms": t0.elapsed().as_secs_f64() * 1e3,
        }))
        .into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct DrillRequest {
    source: SourceSpec,
    #[serde(default)]
    options: AnalyticsOptions,
    groups: Vec<String>,
    pre_group: String,
    post_group: String,
    #[serde(default)]
    limit: Option<usize>,
}

async fn circuit_drill(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<DrillRequest>,
) -> Response {
    let loaded = match load_circuit(&state, &user, &req.source).await {
        Ok(l) => l,
        Err(r) => return r,
    };
    let opts = clamp_options(req.options);
    let limit = req.limit.unwrap_or(200).clamp(1, 2000);
    let result = blocking(move || {
        let mats = network::snapshot_matrices(&loaded.snap);
        let kinds: Vec<_> = mats
            .iter()
            .map(|(k, v)| (*k, v.nrows(), v.ncols()))
            .collect();
        let never = std::sync::atomic::AtomicBool::new(false);
        analytics::drill_down_chunked(
            &loaded.table,
            &kinds,
            &opts,
            &req.groups,
            &req.pre_group,
            &req.post_group,
            limit,
            &never,
            |kind, f| {
                if let Some((_, v)) = mats.iter().find(|m| m.0 == kind) {
                    f(v.view());
                }
            },
        )
        .ok_or_else(|| "cancelled".to_string())
    })
    .await;
    match result {
        Ok(d) => Json(d).into_response(),
        Err(r) => r,
    }
}

// ------------------------------------------------------------- morphology

/// A cell to view or simulate.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum CellRequest {
    /// A morphology file in the library.
    Library { path: String },
    /// An uploaded SWC/ASC text.
    Upload {
        name: String,
        format: String,
        content: String,
    },
    /// The canonical cell of a topology class.
    Canonical { class: String },
    /// A cell of a network (global index into its node table).
    Network { source: SourceSpec, cell: usize },
}

pub(super) fn hints(species: Option<&str>) -> TopologyHints {
    TopologyHints {
        species: species.map(str::to_string).filter(|s| !s.trim().is_empty()),
        ..Default::default()
    }
}

fn canonical_class(name: &str) -> Result<NeuronTopology, String> {
    match morph::topology_from_name(name) {
        NeuronTopology::Unknown => Err(format!("unknown topology class {name:?}")),
        c => Ok(c),
    }
}

/// Morphology of a cell request: `(name, morphology, origin)`. Network
/// cells use their reconstruction in the library when present, else the
/// canonical cell of their topology class.
pub(super) async fn cell_morphology(
    state: &AppState,
    user: &AuthUser,
    req: &CellRequest,
) -> Result<(String, Morphology, String, Option<(Arc<Loaded>, usize)>), Response> {
    match req.clone() {
        CellRequest::Library { path } => {
            let abs = library::resolve(&library_root(), &path)
                .ok_or_else(|| bad_request("path outside the library"))?;
            let name = abs
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let m = blocking(move || morph::load_file(&abs).map_err(|e| e.to_string())).await?;
            Ok((name, m, "file".into(), None))
        }
        CellRequest::Upload {
            name,
            format,
            content,
        } => {
            if content.len() > MAX_UPLOAD_BYTES {
                return Err(error(StatusCode::PAYLOAD_TOO_LARGE, "file too large"));
            }
            let m =
                blocking(move || morph::parse_text(&format, &content).map_err(|e| e.to_string()))
                    .await?;
            Ok((name, m, "file".into(), None))
        }
        CellRequest::Canonical { class } => {
            let c = canonical_class(&class).map_err(bad_request)?;
            Ok((
                format!("canonical {}", c.name()),
                morph::canonical(c),
                "canonical".into(),
                None,
            ))
        }
        CellRequest::Network { source, cell } => {
            let loaded = load_circuit(state, user, &source).await?;
            let node = loaded
                .table
                .nodes
                .get(cell)
                .cloned()
                .ok_or_else(|| bad_request(format!("cell {cell} is not in the network")))?;
            let name = analytics::node_label(&node);
            let found = node
                .morphology
                .as_deref()
                .and_then(|m| library::find_morphology(&library_root(), m));
            if let Some(p) = found {
                let m = blocking(move || morph::load_file(&p).map_err(|e| e.to_string())).await?;
                return Ok((name, m, "file".into(), Some((loaded, cell))));
            }
            let class = node
                .topology
                .as_deref()
                .map(morph::topology_from_name)
                .filter(|c| *c != NeuronTopology::Unknown)
                .unwrap_or(NeuronTopology::Multipolar);
            Ok((
                name,
                morph::canonical(class),
                "canonical".into(),
                Some((loaded, cell)),
            ))
        }
    }
}

#[derive(Deserialize)]
struct MorphologyRequest {
    cell: CellRequest,
    #[serde(default)]
    species: Option<String>,
}

async fn analyse_cell(
    state: &AppState,
    user: &AuthUser,
    req: MorphologyRequest,
) -> Result<morph::MorphologyReport, Response> {
    let (name, m, origin, net) = cell_morphology(state, user, &req.cell).await?;
    let species = req
        .species
        .or_else(|| net.as_ref().and_then(|(l, _)| l.table.meta.species.clone()));
    let format = match &req.cell {
        CellRequest::Upload { format, .. } => format.clone(),
        CellRequest::Library { path } => path.rsplit('.').next().unwrap_or("").to_string(),
        _ => origin.clone(),
    };
    blocking(move || {
        Ok(run_isolated(|| {
            morph::analyse(
                &name,
                &format,
                &origin,
                &m,
                &hints(species.as_deref()),
                RENDER_SEGMENTS,
            )
        }))
    })
    .await
}

async fn morphology(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<MorphologyRequest>,
) -> Response {
    match analyse_cell(&state, &user, req).await {
        Ok(r) => Json(r).into_response(),
        Err(r) => r,
    }
}

#[derive(Deserialize)]
struct CompareRequest {
    a: MorphologyRequest,
    b: MorphologyRequest,
}

async fn morphology_compare(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<CompareRequest>,
) -> Response {
    let a = match analyse_cell(&state, &user, req.a).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let b = match analyse_cell(&state, &user, req.b).await {
        Ok(r) => r,
        Err(r) => return r,
    };
    let rows = morph::compare(&a, &b);
    Json(json!({ "a": a, "b": b, "rows": rows })).into_response()
}

// ----------------------------------------------------------------- embody

#[derive(Deserialize)]
struct EmbodyQuery {
    #[serde(default)]
    inputs: Option<u64>,
    #[serde(default)]
    outputs: Option<u64>,
}

/// Bodies a network can be put in, the engines that host each, and (given
/// the network's inputs and outputs) how its channels fit each body.
async fn embodiments(Query(q): Query<EmbodyQuery>) -> Response {
    let bodies = match blocking(|| Ok(embody::embodiments(&embody::embodiments_dir()))).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let rows: Vec<Value> = bodies
        .iter()
        .map(|b| {
            let fit = match (q.inputs, q.outputs) {
                (Some(i), Some(o)) => Some(embody::io_fit(i, o, b)),
                _ => None,
            };
            json!({ "body": b, "fit": fit })
        })
        .collect();
    Json(json!({
        "bodies": rows,
        "launch": "simulated engines (MuJoCo, then Webots) launch from Embody; the web runs them headless in lock-step with a step budget; the real hexapod is armed only on the robot itself (owner decision D2)",
    }))
    .into_response()
}

#[derive(Deserialize)]
struct EmbodyCheckRequest {
    /// The network (absent for a SONATA circuit whose I/O is chosen at
    /// import: only the body side is reported).
    #[serde(default)]
    source: Option<SourceSpec>,
    #[serde(default)]
    network: Option<String>,
    body: String,
    engine: String,
}

/// The binding check: label-matched sensor and motor channels, the 2 ms
/// clock, digests, and each channel's provenance on the engine (real,
/// estimated or unavailable). Portability between engines is untested.
async fn embody_check(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<EmbodyCheckRequest>,
) -> Response {
    let Some(engine) = embody::Engine::from_key(&req.engine) else {
        return bad_request(format!("unknown engine {:?}", req.engine));
    };
    let net = match &req.source {
        Some(src) => match load_circuit(&state, &user, src).await {
            Ok(l) => embody::network_io(req.network.as_deref().unwrap_or(&l.label), &l.table),
            Err(r) => return r,
        },
        None => embody::NetworkIo {
            name: req.network.clone().unwrap_or_default(),
            ..Default::default()
        },
    };
    // A converted SONATA circuit in the library: which body channels the
    // conversion bound to cells, from the report saved beside it.
    let converted = match &req.source {
        Some(SourceSpec::Library { path }) => library::resolve(&library_root(), path),
        _ => None,
    };
    let body_id = req.body.clone();
    let result = blocking(move || {
        let dir = embody::embodiments_dir();
        let body = embody::embodiments(&dir)
            .into_iter()
            .find(|b| b.id == body_id)
            .ok_or_else(|| format!("unknown body {body_id:?}"))?;
        let mut c = embody::binding_check(&dir, &body, engine, &net)?;
        if let Some(cb) = converted
            .as_deref()
            .and_then(aarnn_rust::neuro_explorer::sonata_ops::cell_binding_of)
        {
            cb.attach(&mut c);
        }
        Ok(c)
    })
    .await;
    match result {
        Ok(c) => Json(c).into_response(),
        Err(r) => r,
    }
}

// ------------------------------------------------------------ simulation

async fn single_neuron_form() -> Response {
    let schema = form::single_neuron_form();
    let defaults = form::default_values(&schema);
    Json(json!({
        "schema": schema,
        "defaults": defaults,
        "max_coordinates": WEB_MAX_COORDINATES,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct FormDiffRequest {
    current: Value,
    proposed: Value,
}

/// The proposed-change hook: an assistant (chat, MCP or agent) proposes
/// whole form values; this returns the per-field changes the GUI overlays
/// for the user to accept or reject, plus the proposal's scan size and any
/// validation error. Nothing runs from here.
async fn single_neuron_form_diff(Json(req): Json<FormDiffRequest>) -> Response {
    let schema = form::single_neuron_form();
    let changes = form::diff(&schema, &req.current, &req.proposed);
    let coordinates = form::coordinate_count(&schema, &req.proposed);
    let problem = form::expand_single_neuron(&req.proposed).err();
    Json(json!({
        "changes": changes,
        "coordinates": coordinates,
        "max_coordinates": WEB_MAX_COORDINATES,
        "error": problem,
    }))
    .into_response()
}

fn sim_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| tokio::sync::Semaphore::new(SIM_SLOTS))
}

#[derive(Deserialize)]
struct SimulateRequest {
    cell: CellRequest,
    /// Form values (see `GET /api/neuro/forms/single-neuron`).
    form: Value,
    #[serde(default)]
    species: Option<String>,
    /// Kernel for cells without a network: `izh`, `lif` or `aarnn`.
    #[serde(default)]
    model: Option<String>,
    /// Izhikevich preset for cells without a network (`RS`, `FS`, ...).
    #[serde(default)]
    preset: Option<String>,
}

#[derive(Serialize)]
struct SimulateRun {
    label: String,
    result: SimResult,
}

async fn simulate(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Json(req): Json<SimulateRequest>,
) -> Response {
    let mut runs = match form::expand_single_neuron(&req.form) {
        Ok(r) => r,
        Err(e) => return bad_request(e),
    };
    if runs.len() > WEB_MAX_COORDINATES {
        return bad_request(format!(
            "{} scan coordinates; at most {WEB_MAX_COORDINATES} per request",
            runs.len()
        ));
    }
    for (_, r) in &mut runs {
        r.budget = Some(r.budget.unwrap_or(4.0e8).min(WEB_MAX_BUDGET));
    }
    let Ok(permit) = sim_slots().try_acquire() else {
        return error(
            StatusCode::TOO_MANY_REQUESTS,
            "the single-neuron simulator is busy; try again shortly",
        );
    };
    let cell = match cell_spec(
        &state,
        &user,
        &req.cell,
        req.species.clone(),
        req.model.clone(),
        req.preset.clone(),
    )
    .await
    {
        Ok(c) => c,
        Err(r) => return r,
    };
    let result = blocking(move || {
        let never = std::sync::atomic::AtomicBool::new(false);
        let mut out = Vec::with_capacity(runs.len());
        for (label, r) in runs {
            let result = run_isolated(|| sn::simulate(&cell, &r, &never)).ok_or("cancelled")?;
            out.push(SimulateRun { label, result });
        }
        Ok((cell.name.clone(), out))
    })
    .await;
    drop(permit);
    match result {
        Ok((cell, runs)) => Json(json!({
            "cell": cell,
            "runs": runs,
            "finished_unix_ms": SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
        }))
        .into_response(),
        Err(r) => r,
    }
}

/// The simulated cell of a request: a network cell keeps its own biology;
/// other cells take the kernel and preset asked for (Izhikevich RS by
/// default).
pub(super) async fn cell_spec(
    state: &AppState,
    user: &AuthUser,
    cell: &CellRequest,
    species: Option<String>,
    model: Option<String>,
    preset: Option<String>,
) -> Result<CellSpec, Response> {
    let (name, m, origin, net) = cell_morphology(state, user, cell).await?;
    let species = species.or_else(|| net.as_ref().and_then(|(l, _)| l.table.meta.species.clone()));
    let model = model.unwrap_or_else(|| "izh".into());
    let preset = preset.unwrap_or_else(|| "RS".into());
    blocking(move || {
        Ok(match net {
            Some((loaded, g)) => {
                let bio = sn::bio_for_node(&loaded.snap.net, &loaded.table, g);
                let meta = &loaded.table.meta;
                let dt = if meta.step > 0 {
                    meta.t_ms / meta.step as f64
                } else {
                    1.0
                };
                CellSpec::from_network_cell(
                    &loaded.table,
                    g,
                    bio,
                    "aarnn",
                    dt,
                    Default::default(),
                    Some((m, origin)),
                )
            }
            None => CellSpec::from_morphology(
                &name,
                m,
                &origin,
                &hints(species.as_deref()),
                &model,
                &preset,
            ),
        })
    })
    .await
}
