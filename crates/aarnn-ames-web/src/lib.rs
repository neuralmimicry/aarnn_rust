// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! AMES web service and GUI (`ames-web`): FPAA circuit provenance records
//! with their SPICE netlist, AARNN kernel portion and evidence; SPICE
//! waveforms of the PCB equivalent; an autorouted two-layer PCB with BOM and
//! KiCad netlist; FPAA-versus-software comparisons; the experiments; and the
//! FPAA capacity summary and metrics, including the distributed board
//! registry and node demand (contract v1.1).
//!
//! Non-blocking throughout: file scans, ngspice runs and autorouting run on
//! blocking workers, CPU jobs on a bounded pool with deduplicated, cached
//! results; requests never wait for a job.

pub mod api;
pub mod auth;
pub mod bom;
pub mod capacity;
pub mod comparison;
pub mod config;
pub mod discovery;
pub mod error;
pub mod events;
pub mod experiments;
pub mod fleet;
pub mod jobs;
pub mod metrics;
pub mod pcb;
pub mod spice;
pub mod storage;
pub mod store;
pub mod ui;
pub mod usefulness;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use tokio::sync::{broadcast, watch};

use crate::config::Config;
use crate::error::ApiError;
use crate::events::Event;
use crate::experiments::Results;
use crate::fleet::Fleet;
use crate::jobs::{JobCache, JobKind, Pool};
use crate::pcb::Layout;
use crate::spice::Waveforms;
use crate::store::Store;

pub struct App {
    pub cfg: Config,
    pub store: Store,
    pub results: Results,
    pub fleet: Fleet,
    pub pool: Arc<Pool>,
    pub waveforms: Arc<JobCache<Waveforms>>,
    pub layouts: Arc<JobCache<Layout>>,
    pub events: broadcast::Sender<Event>,
    pub shutdown_tx: watch::Sender<bool>,
    pub shutdown: watch::Receiver<bool>,
    pub http: reqwest::Client,
    pub auth_cache: auth::AuthCache,
    pub discovery: discovery::Discovery,
    /// Storage accounting and pressure pruning.
    pub storage: storage::Storage,
}

impl App {
    pub fn new(cfg: Config) -> Arc<Self> {
        let (events, _) = broadcast::channel(512);
        let (shutdown_tx, shutdown) = watch::channel(false);
        let fleet_path = cfg.state_dir.as_ref().map(|d| d.join("fleet.json"));
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("HTTP client configuration is valid");
        Arc::new(Self {
            store: Store::new(cfg.circuit_dir.clone()),
            results: Results::default(),
            fleet: Fleet::new(fleet_path),
            pool: Arc::new(Pool::new(cfg.workers, events.clone())),
            waveforms: JobCache::new(JobKind::Waveform, 256),
            layouts: JobCache::new(JobKind::Pcb, 256),
            events,
            shutdown_tx,
            shutdown,
            http,
            auth_cache: auth::AuthCache::default(),
            discovery: discovery::Discovery::new(cfg.discovery.clone(), cfg.state_dir.as_deref()),
            storage: storage::Storage::new(cfg.storage.clone()),
            cfg,
        })
    }

    /// Stop background work, end event streams and kill running jobs.
    pub fn begin_shutdown(&self) {
        self.pool.cancel.store(true, Ordering::Relaxed);
        let _ = self.shutdown_tx.send(true);
    }

    /// One scan of the circuit directory and the results (blocking).
    pub fn scan_all(&self) {
        for e in self.store.scan_full() {
            let _ = self
                .events
                .send(Event::circuit(serde_json::json!(e.summary())));
        }
        for (name, kind) in self
            .results
            .scan(self.cfg.results_dir.as_deref(), &self.cfg.decision_logs)
        {
            let _ = self.events.send(Event::experiment(&name, kind));
        }
    }
}

/// One storage pass (blocking): accounting and pressure, and pruning only
/// when pressure is tight. Pruned records leave the store, pruned runs are
/// marked in the discovery state, and the UI hears of it.
pub fn storage_pass(app: &App) -> Arc<storage::PassReport> {
    let (results, open_tasks, task_kernels, promotions) = discovery::storage_view(app);
    let snap = storage::Snapshot {
        store_dir: app.cfg.circuit_dir.clone(),
        records: app.store.all(),
        work_dir: app.discovery.cfg.work_dir.clone(),
        import_dirs: app.discovery.cfg.import_dirs.clone(),
        state_dir: app.cfg.state_dir.clone(),
        results,
        open_tasks,
        task_kernels,
        promotions,
    };
    let report = app.storage.run(&snap, &app.cfg.usefulness);
    for id in &report.pruned_records {
        app.store.forget(id);
    }
    discovery::mark_pruned(app, &report.pruned_results);
    let tight = report.pressure_before.as_ref().is_some_and(|p| p.tight);
    let _ = app.events.send(Event::storage(
        if report.actions.is_empty() {
            "pass"
        } else {
            "pruned"
        },
        serde_json::json!({
            "tight": tight,
            "episode": report.episode,
            "actions": report.actions.len(),
            "freed_bytes": report.freed_bytes,
            "owned_bytes": report.accounting.owned_bytes,
            "pruned_records": report.pruned_records,
            "pruned_results": report.pruned_results.iter().map(|x| &x.0).collect::<Vec<_>>(),
        }),
    ));
    report
}

/// Starts a storage pass on a blocking worker unless one is running.
fn spawn_storage_pass(app: &Arc<App>) {
    if app.storage.in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    let a = app.clone();
    tokio::spawn(async move {
        let b = a.clone();
        let _ = tokio::task::spawn_blocking(move || storage_pass(&b)).await;
        a.storage.in_flight.store(false, Ordering::Release);
    });
}

/// Initial scan, then the index tail, periodic rescans, storage passes and
/// fleet snapshots until shutdown.
pub async fn background(app: Arc<App>) {
    let a = app.clone();
    let _ = tokio::task::spawn_blocking(move || a.scan_all()).await;
    spawn_storage_pass(&app);
    if app.discovery.cfg.mode != discovery::Mode::Off {
        tokio::spawn(discovery::run(app.clone()));
    }
    let mut shutdown = app.shutdown.clone();
    let mut tail = tokio::time::interval(app.cfg.tail);
    let mut rescan = tokio::time::interval(app.cfg.rescan);
    let mut snapshot = tokio::time::interval(Duration::from_secs(10));
    let mut storage_tick = tokio::time::interval(app.storage.cfg.interval);
    for t in [&mut tail, &mut rescan, &mut snapshot, &mut storage_tick] {
        t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        t.reset();
    }
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            _ = tail.tick() => {
                let a = app.clone();
                if let Ok(new) = tokio::task::spawn_blocking(move || a.store.tail_index()).await {
                    for e in new {
                        let _ = app.events.send(Event::circuit(serde_json::json!(e.summary())));
                    }
                }
            }
            _ = rescan.tick() => {
                let a = app.clone();
                let _ = tokio::task::spawn_blocking(move || a.scan_all()).await;
            }
            _ = storage_tick.tick() => spawn_storage_pass(&app),
            _ = snapshot.tick() => {
                let a = app.clone();
                if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a.fleet.save_if_dirty()).await {
                    eprintln!("ames-web: fleet snapshot: {e}");
                }
            }
        }
    }
    let a = app.clone();
    let _ = tokio::task::spawn_blocking(move || a.fleet.save_if_dirty()).await;
}

/// Request timeout for everything except the event stream.
async fn timeout_mw(State(app): State<Arc<App>>, req: Request<Body>, next: Next) -> Response {
    if req.uri().path().ends_with("/events") {
        return next.run(req).await;
    }
    match tokio::time::timeout(app.cfg.request_timeout, next.run(req)).await {
        Ok(r) => r,
        Err(_) => ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "request_timeout",
            "the request took too long",
        )
        .into_response(),
    }
}

/// Plain-text framework errors (413, 405, 404, 400 from extractors) become
/// JSON; every response gets nosniff.
async fn json_errors(req: Request<Body>, next: Next) -> Response {
    let mut r = next.run(req).await;
    let status = r.status();
    let is_json = r
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if (status.is_client_error() || status.is_server_error()) && !is_json {
        let (code, message) = match status {
            StatusCode::PAYLOAD_TOO_LARGE => ("payload_too_large", "request body too large"),
            StatusCode::METHOD_NOT_ALLOWED => ("method_not_allowed", "method not allowed"),
            StatusCode::NOT_FOUND => ("not_found", "no such route"),
            StatusCode::UNSUPPORTED_MEDIA_TYPE => ("json_required", "send application/json"),
            StatusCode::BAD_REQUEST => ("bad_request", "malformed request"),
            _ => ("error", "request failed"),
        };
        r = ApiError::new(status, code, message).into_response();
    }
    r.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    r
}

async fn not_found() -> Response {
    ApiError::not_found("not_found", "no such route").into_response()
}

fn inner_router(app: &Arc<App>) -> Router<Arc<App>> {
    let fleet_limit = DefaultBodyLimit::max(app.cfg.max_fleet_body_bytes);
    let api = Router::new()
        .route(
            "/api/ames/v1/circuits",
            get(api::list_circuits)
                .post(api::ingest)
                .layer(DefaultBodyLimit::max(app.cfg.max_body_bytes)),
        )
        .route("/api/ames/v1/circuits/{id}", get(api::get_circuit))
        .route("/api/ames/v1/circuits/{id}/netlist", get(api::netlist))
        .route("/api/ames/v1/circuits/{id}/waveforms", get(api::waveforms))
        .route("/api/ames/v1/circuits/{id}/pcb", get(api::pcb_layout))
        .route("/api/ames/v1/circuits/{id}/pcb.svg", get(api::pcb_svg))
        .route("/api/ames/v1/circuits/{id}/pcb.kicad.net", get(api::kicad))
        .route("/api/ames/v1/circuits/{id}/bom", get(api::bom))
        .route(
            "/api/ames/v1/circuits/{id}/comparison",
            get(api::comparison),
        )
        .route("/api/ames/v1/comparisons", get(api::comparisons))
        .route("/api/ames/v1/experiments", get(api::experiments))
        .route("/api/ames/v1/experiments/{name}", get(api::experiment))
        .route("/api/ames/v1/capacity", get(api::capacity))
        .route("/api/ames/v1/usefulness", get(api::usefulness_table))
        .route("/api/ames/v1/storage", get(api::storage))
        .route("/api/ames/v1/discovery", get(api::discovery))
        .route("/api/ames/v1/discovery/fronts", get(api::discovery_fronts))
        .route("/api/ames/v1/discovery/best", get(api::discovery_best))
        .route(
            "/api/ames/v1/discovery/interweave",
            get(api::discovery_interweave),
        )
        .route(
            "/api/ames/v1/discovery/calibration",
            get(api::discovery_calibration),
        )
        .route(
            "/api/ames/v1/discovery/registry",
            get(api::discovery_registry),
        )
        .route(
            "/api/ames/v1/discovery/approvals/{id}",
            post(api::discovery_approval).layer(fleet_limit),
        )
        .route("/api/ames/v1/events", get(api::events))
        .route("/api/ames/v1/fpaa/boards", get(api::boards))
        .route(
            "/api/ames/v1/fpaa/boards/heartbeat",
            post(api::heartbeat).layer(fleet_limit),
        )
        .route(
            "/api/ames/v1/fpaa/demand",
            post(api::demand).layer(fleet_limit),
        )
        .route_layer(middleware::from_fn_with_state(app.clone(), auth::authorise))
        .layer(middleware::from_fn_with_state(app.clone(), timeout_mw));
    Router::new()
        .route("/healthz", get(api::healthz))
        .route("/readyz", get(api::readyz))
        .route("/metrics", get(api::metrics))
        .route("/", get(ui::index))
        .route("/index.html", get(ui::index))
        .route("/assets/{file}", get(ui::asset))
        .merge(api)
        .fallback(not_found)
}

/// The full router: everything at the root and, when `AMES_BASE_PATH` is
/// set, under the base path too (so it works whether or not the proxy
/// strips the prefix).
pub fn router(app: Arc<App>) -> Router {
    let inner = inner_router(&app);
    let base = app.cfg.base_path.clone();
    let mut r = inner.clone();
    if !base.is_empty() {
        r = r
            .route(&format!("{base}/"), get(ui::index))
            .nest(&base, inner);
    }
    r.layer(middleware::from_fn(json_errors)).with_state(app)
}
