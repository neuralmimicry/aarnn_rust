// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! HTTP handlers for `/api/ames/v1/*`, health, readiness and metrics.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{ApiError, ApiResult};
use crate::events::Event;
use crate::fleet::{DemandReport, FleetError, Heartbeat, live};
use crate::jobs::{JobError, Lookup};
use crate::store::{CircuitEntry, now_unix, substrate_name, valid_id};
use crate::usefulness::{self, Order};
use crate::{App, capacity, comparison, metrics, pcb, spice};
use aarnn_fpaa_orchestrator::working::{self, Use};

type AppState = State<Arc<App>>;

fn json_no_store(status: StatusCode, v: Value) -> Response {
    let mut r = (status, Json(v)).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn text(content_type: &'static str, body: String) -> Response {
    let mut r = body.into_response();
    r.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn pending(kind: &str, id: &str) -> Response {
    let mut r = json_no_store(
        StatusCode::ACCEPTED,
        json!({"status": "pending", "job": kind, "circuit": id, "retry_after_ms": 1000}),
    );
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    r
}

fn circuit(app: &App, id: &str) -> ApiResult<Arc<CircuitEntry>> {
    if !valid_id(id) {
        return Err(ApiError::bad_request(
            "invalid_id",
            "ids match ^[A-Za-z0-9._-]{1,128}$ and do not start with '.'",
        ));
    }
    app.store
        .get(id)
        .ok_or_else(|| ApiError::not_found("circuit_not_found", format!("no circuit '{id}'")))
}

// ---------------------------------------------------------------------------
// the working gate

/// Consumer-facing paths return only working circuits. `include=all` lists
/// everything (AMES-internal views: the GUI and research APIs); `use`
/// names the use the caller needs (`functional`, `biological`,
/// `hardware`, `hardware_biological`).
#[derive(Deserialize, Default)]
pub struct GateQuery {
    include: Option<String>,
    #[serde(rename = "use")]
    use_: Option<String>,
}

fn include_all(raw: Option<&str>) -> ApiResult<bool> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("working") => Ok(false),
        Some("all") => Ok(true),
        Some(other) => Err(ApiError::bad_request(
            "invalid_include",
            format!("include '{other}': use working (default) or all"),
        )),
    }
}

fn parse_use(raw: Option<&str>, default: Use) -> ApiResult<Use> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(default),
        Some(u) => Use::parse(u).ok_or_else(|| {
            ApiError::bad_request(
                "invalid_use",
                format!("use '{u}': functional, biological, hardware or hardware_biological"),
            )
        }),
    }
}

/// The hardware form of a use: fabrication and physical FPAAs.
fn hardware_form(u: Use) -> Use {
    if u.biological() {
        Use::HardwareBiological
    } else {
        Use::Hardware
    }
}

/// 409 `not_working` with the reasons, unless the record works for `u`.
fn require_working(e: &CircuitEntry, u: Use) -> ApiResult<()> {
    let why = working::record_refusals(&working::RecordEvidence::of(&e.record), u);
    if why.is_empty() {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::CONFLICT,
        "not_working",
        format!(
            "circuit '{}' is not working for {} use: {}",
            e.id,
            u.name(),
            why.join("; ")
        ),
    )
    .with_detail(json!({
        "circuit": e.id,
        "use": u.name(),
        "reasons": why,
        "working_for": working::record_uses(&e.record).into_iter().map(Use::name).collect::<Vec<_>>(),
        "hint": "only working circuits leave AMES; AMES-internal views may pass include=all",
    })))
}

/// A circuit a consumer may use: working for the use asked (functional by
/// default; the hardware form of it when `fabrication`), unless
/// `include=all`.
fn gated(app: &App, id: &str, q: &GateQuery, fabrication: bool) -> ApiResult<Arc<CircuitEntry>> {
    let e = circuit(app, id)?;
    if include_all(q.include.as_deref())? {
        return Ok(e);
    }
    let mut u = parse_use(q.use_.as_deref(), Use::Functional)?;
    if fabrication {
        u = hardware_form(u);
    }
    require_working(&e, u)?;
    Ok(e)
}

// ---------------------------------------------------------------------------
// health, readiness, metrics

pub async fn healthz() -> Response {
    json_no_store(StatusCode::OK, json!({"ok": true}))
}

pub async fn readyz(State(app): AppState) -> Response {
    let ready = app.store.ready.load(std::sync::atomic::Ordering::Relaxed);
    let body = json!({
        "ok": ready,
        "circuits": app.store.len(),
        "circuit_dir_exists": app.store.dir().is_dir(),
        "experiments": app.results.experiments().len(),
        "decision_logs": app.results.decision_logs().len(),
        "boards": app.fleet.boards().len(),
        "last_scan_unix_s": app.store.last_scan_unix.load(std::sync::atomic::Ordering::Relaxed),
        "spice": app.cfg.spice.is_some(),
    });
    json_no_store(
        if ready {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        body,
    )
}

pub fn capacity_now(app: &App) -> capacity::Capacity {
    capacity::compute(
        &app.store.all(),
        &app.results.decision_logs(),
        &app.fleet.boards(),
        &app.fleet.nodes(),
        &capacity::CapacityConfig {
            fallback_slots: app.cfg.fpaa_slots_fallback,
            rtt_threshold_ms: app.cfg.rtt_threshold_ms,
            pack_threshold: app.cfg.pack_threshold,
            unmet_window_s: app.cfg.unmet_window_s,
        },
        now_unix(),
    )
}

pub async fn metrics(State(app): AppState) -> Response {
    let app2 = app.clone();
    let body = tokio::task::spawn_blocking(move || {
        let cap = capacity_now(&app2);
        metrics::render(
            &cap,
            &app2.pool,
            &metrics::ServiceStats {
                ready: app2.store.ready.load(std::sync::atomic::Ordering::Relaxed),
                circuits: app2.store.len(),
                experiments: app2.results.experiments().len(),
                decision_logs: app2.results.decision_logs().len(),
                scan_errors: app2
                    .store
                    .scan_errors
                    .load(std::sync::atomic::Ordering::Relaxed),
            },
        ) + &crate::discovery::metrics(&app2)
            + &metrics::render_storage(&app2.storage)
            + &metrics::render_usefulness(&usefulness::rows(
                &app2.store.all(),
                &crate::discovery::storage_view(&app2).0,
                &[],
                &app2.cfg.usefulness,
            ))
    })
    .await
    .unwrap_or_default();
    text("text/plain; version=0.0.4; charset=utf-8", body)
}

// ---------------------------------------------------------------------------
// circuits

#[derive(Deserialize)]
pub struct ListQuery {
    substrate: Option<String>,
    layer: Option<String>,
    limit: Option<String>,
    /// `usefulness` (default: interleaved across kernels and circuit
    /// types), `global` or `newest`.
    sort: Option<String>,
    kernel: Option<String>,
    #[serde(rename = "type")]
    circuit_type: Option<String>,
}

fn parse_order(raw: Option<&str>) -> ApiResult<Order> {
    Order::parse(raw.unwrap_or("")).ok_or_else(|| {
        ApiError::bad_request(
            "invalid_sort",
            "sort must be usefulness (interleaved, default), global or newest",
        )
    })
}

fn opt(raw: &Option<String>) -> Option<&str> {
    raw.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Circuit provenance records. Default: only records working for `use`
/// (functional), ordered by usefulness (PROPOSED) interleaved across
/// kernels and circuit types; `include=all`, `sort=global|newest`,
/// `kernel` and `type` filters.
pub async fn list_circuits(
    State(app): AppState,
    Query(q): Query<ListQuery>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let all = include_all(g.include.as_deref())?;
    let u = parse_use(g.use_.as_deref(), Use::Functional)?;
    let how = parse_order(q.sort.as_deref())?;
    let substrate = match q
        .substrate
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some("fpaa_hardware" | "hardware") => Some("fpaa_hardware"),
        Some("fpaa_simulated" | "simulated") => Some("fpaa_simulated"),
        Some(other) => {
            return Err(ApiError::bad_request(
                "invalid_substrate",
                format!("substrate '{other}': use fpaa_hardware or fpaa_simulated"),
            ));
        }
    };
    let layer = match q.layer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => None,
        Some(l) => Some(l.parse::<u32>().map_err(|_| {
            ApiError::bad_request("invalid_layer", "layer must be a non-negative integer")
        })?),
    };
    let limit = match q.limit.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => 500,
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=1000).contains(n))
            .ok_or_else(|| ApiError::bad_request("invalid_limit", "limit must be 1..1000"))?,
    };
    let kernel = opt(&q.kernel).map(str::to_string);
    let ctype = opt(&q.circuit_type).map(str::to_string);
    let app2 = app.clone();
    let items = tokio::task::spawn_blocking(move || {
        let entries = app2.store.all();
        let by_id: std::collections::HashMap<&str, &Arc<CircuitEntry>> =
            entries.iter().map(|e| (e.id.as_str(), e)).collect();
        let rows: Vec<usefulness::Row> = entries
            .iter()
            .filter(|e| all || working::record_working(&e.record, u))
            .filter(|e| substrate.is_none_or(|w| substrate_name(e.record.substrate) == w))
            .filter(|e| layer.is_none_or(|l| e.record.aarnn.layer == l))
            .map(|e| usefulness::record_row(e, &app2.cfg.usefulness))
            .filter(|r| kernel.as_deref().is_none_or(|k| r.kernel == k))
            .filter(|r| ctype.as_deref().is_none_or(|t| r.circuit_type == t))
            .collect();
        usefulness::order(rows, how)
            .into_iter()
            .take(limit)
            .filter_map(|r| {
                let e = by_id.get(r.id.as_str())?;
                let mut v = json!(e.summary());
                v["circuit_type"] = json!(r.circuit_type);
                v["working_for"] = json!(r.working_for);
                v["usefulness"] = json!(r.usefulness);
                v["rank"] = json!(r.rank);
                v["kernel_rank"] = json!(r.kernel_rank);
                Some(v)
            })
            .collect::<Vec<Value>>()
    })
    .await
    .map_err(|e| ApiError::internal(format!("list worker: {e}")))?;
    Ok(json_no_store(StatusCode::OK, json!(items)))
}

#[derive(Deserialize)]
pub struct UsefulnessQuery {
    sort: Option<String>,
    kernel: Option<String>,
    #[serde(rename = "type")]
    circuit_type: Option<String>,
    /// `record` or `design`.
    kind: Option<String>,
    limit: Option<String>,
}

/// Every circuit permutation AMES holds (provenance records and kernel
/// designs) with its usefulness (PROPOSED) and the uses it is working for,
/// ordered by usefulness interleaved across kernels and circuit types.
/// Only working circuits unless `include=all`.
pub async fn usefulness_table(
    State(app): AppState,
    Query(q): Query<UsefulnessQuery>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let all = include_all(g.include.as_deref())?;
    let u = match opt(&g.use_) {
        None => None,
        Some(x) => Some(parse_use(Some(x), Use::Functional)?),
    };
    let how = parse_order(q.sort.as_deref())?;
    let kind = match opt(&q.kind) {
        None => None,
        Some(k @ ("record" | "design")) => Some(k.to_string()),
        Some(other) => {
            return Err(ApiError::bad_request(
                "invalid_kind",
                format!("kind '{other}': record or design"),
            ));
        }
    };
    let limit = match opt(&q.limit) {
        None => 2000,
        Some(l) => l
            .parse::<usize>()
            .ok()
            .filter(|n| (1..=20_000).contains(n))
            .ok_or_else(|| ApiError::bad_request("invalid_limit", "limit must be 1..20000"))?,
    };
    let kernel = opt(&q.kernel).map(str::to_string);
    let ctype = opt(&q.circuit_type).map(str::to_string);
    let app2 = app.clone();
    let body = tokio::task::spawn_blocking(move || {
        let (results, _, _, promotions) = crate::discovery::storage_view(&app2);
        let w = app2.cfg.usefulness;
        let every = usefulness::rows(&app2.store.all(), &results, &promotions, &w);
        let total = every.len();
        let working_total = every.iter().filter(|r| r.working()).count();
        let mut kernels: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        let mut types: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for r in &every {
            let k = kernels.entry(r.kernel.clone()).or_default();
            k.0 += 1;
            k.1 += usize::from(r.working());
            let t = types.entry(r.circuit_type.clone()).or_default();
            t.0 += 1;
            t.1 += usize::from(r.working());
        }
        let rows: Vec<usefulness::Row> = every
            .into_iter()
            .filter(|r| match u {
                Some(u) => r.works_for(u) || all,
                None => r.working() || all,
            })
            .filter(|r| kind.as_deref().is_none_or(|k| r.kind == k))
            .filter(|r| kernel.as_deref().is_none_or(|k| r.kernel == k))
            .filter(|r| ctype.as_deref().is_none_or(|t| r.circuit_type == t))
            .collect();
        let shown = rows.len();
        let rows: Vec<usefulness::Row> = usefulness::order(rows, how).into_iter().take(limit).collect();
        let count = |m: std::collections::BTreeMap<String, (usize, usize)>| -> Vec<Value> {
            m.into_iter()
                .map(|(k, (n, w))| json!({"name": k, "circuits": n, "working": w}))
                .collect()
        };
        json!({
            "label": usefulness::LABEL,
            "weights": w,
            "include": if all { "all" } else { "working" },
            "use": u.map(Use::name),
            "order": match how { Order::Interleaved => "usefulness_interleaved", Order::Global => "usefulness_global", Order::Newest => "newest" },
            "total": total,
            "working": working_total,
            "matching": shown,
            "kernels": count(kernels),
            "types": count(types),
            "rows": rows,
            "formula": "usefulness = weighted mean of possible, effective, practical, efficient and lowest cost (each 0..1); see docs/ames/hub-retention-and-ranking.md. PROPOSED: it orders and retains, it never changes a verdict.",
        })
    })
    .await
    .map_err(|e| ApiError::internal(format!("usefulness worker: {e}")))?;
    Ok(json_no_store(StatusCode::OK, body))
}

/// Storage accounting, pressure and the pruning audit.
pub async fn storage(State(app): AppState) -> Response {
    json_no_store(StatusCode::OK, app.storage.view())
}

pub async fn get_circuit(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, false)?;
    let mut r = json_no_store(StatusCode::OK, json!(e.record));
    if let Ok(v) = HeaderValue::from_str(&format!("\"{}\"", e.hash)) {
        r.headers_mut().insert(header::ETAG, v);
    }
    Ok(r)
}

pub async fn netlist(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, false)?;
    let spice = e
        .record
        .spice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("no_netlist", "the record has no SPICE netlist"))?;
    Ok(text("text/plain; charset=utf-8", spice.netlist.clone()))
}

#[derive(Deserialize)]
pub struct WaveQuery {
    periods: Option<String>,
}

pub async fn waveforms(
    State(app): AppState,
    Path(id): Path<String>,
    Query(q): Query<WaveQuery>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, false)?;
    let periods = match q
        .periods
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => spice::DEFAULT_PERIODS,
        Some(p) => p
            .parse::<u32>()
            .ok()
            .filter(|n| (1..=spice::MAX_PERIODS).contains(n))
            .ok_or_else(|| {
                ApiError::bad_request(
                    "invalid_periods",
                    format!("periods must be 1..{}", spice::MAX_PERIODS),
                )
            })?,
    };
    let Some(binary) = app.cfg.spice.clone() else {
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "spice_disabled",
            "waveforms are disabled (AMES_SPICE=off)",
        ));
    };
    if e.record.spice.is_none() {
        return Err(ApiError::not_found(
            "no_netlist",
            "the record has no SPICE netlist",
        ));
    }
    let key = format!("{}:{periods}", e.hash);
    let timeout = app.cfg.spice_timeout;
    let entry = e.clone();
    let lookup = app
        .waveforms
        .get_or_start(&app.pool, &key, &id, move |cancel| {
            spice::simulate(
                &entry.record,
                &entry.id,
                &entry.hash,
                &binary,
                periods,
                timeout,
                cancel,
            )
            .map_err(|err| JobError {
                cache: matches!(
                    err,
                    spice::SpiceError::Unsafe(_)
                        | spice::SpiceError::NoNetlist
                        | spice::SpiceError::Failed(_)
                ),
                message: err.to_string(),
            })
        });
    Ok(match lookup {
        Lookup::Ready(w) => json_no_store(StatusCode::OK, json!(*w)),
        Lookup::Failed(msg) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "simulation_failed",
            msg.as_str(),
        )
        .into_response(),
        Lookup::Pending => pending("waveform", &id),
    })
}

fn layout_lookup(app: &Arc<App>, e: &Arc<CircuitEntry>) -> ApiResult<Lookup<pcb::Layout>> {
    if e.record.spice.is_none() {
        return Err(ApiError::not_found(
            "no_netlist",
            "the record has no SPICE netlist",
        ));
    }
    let entry = e.clone();
    Ok(app
        .layouts
        .get_or_start(&app.pool, &e.hash, &e.id, move |cancel| {
            let spice = entry.record.spice.as_ref().expect("checked above");
            let combined = entry.record.interwoven.is_some();
            pcb::build_layout(&entry.id, &entry.hash, spice, combined, cancel).map_err(|m| {
                JobError {
                    cache: m != "cancelled",
                    message: m,
                }
            })
        }))
}

pub async fn pcb_layout(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, true)?;
    Ok(match layout_lookup(&app, &e)? {
        Lookup::Ready(l) => json_no_store(StatusCode::OK, json!(*l)),
        Lookup::Failed(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "pcb_failed", m.as_str())
                .into_response()
        }
        Lookup::Pending => pending("pcb", &id),
    })
}

pub async fn pcb_svg(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, true)?;
    Ok(match layout_lookup(&app, &e)? {
        Lookup::Ready(l) => {
            let svg = pcb::svg::render(&l);
            let mut r = text("image/svg+xml; charset=utf-8", svg);
            r.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
            );
            r
        }
        Lookup::Failed(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "pcb_failed", m.as_str())
                .into_response()
        }
        Lookup::Pending => pending("pcb", &id),
    })
}

fn iso8601(unix: f64) -> String {
    // Civil date from days since the epoch (Howard Hinnant's algorithm).
    let secs = unix.max(0.0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

pub async fn kicad(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, true)?;
    let spice = e
        .record
        .spice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("no_netlist", "the record has no SPICE netlist"))?;
    let (pkgs, _) = pcb::packages(spice, e.record.interwoven.is_some())
        .map_err(|m| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "pcb_failed", m))?;
    let body = pcb::kicad::netlist(
        &e.id,
        &e.record.title,
        &iso8601(e.record.logged_unix_s),
        &pkgs,
    );
    let mut r = text("text/plain; charset=utf-8", body);
    if let Ok(v) = HeaderValue::from_str(&format!("inline; filename=\"{}.net\"", e.id)) {
        r.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(r)
}

pub async fn bom(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, true)?;
    let spice = e
        .record
        .spice
        .as_ref()
        .ok_or_else(|| ApiError::not_found("no_netlist", "the record has no SPICE netlist"))?;
    let b = crate::bom::bom(&e.id, spice, e.record.interwoven.is_some())
        .map_err(|m| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "pcb_failed", m))?;
    Ok(json_no_store(StatusCode::OK, json!(b)))
}

pub async fn comparison(
    State(app): AppState,
    Path(id): Path<String>,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let e = gated(&app, &id, &g, false)?;
    let v = comparison::compare(&e, &app.results.decision_logs(), &app.results.experiments());
    Ok(json_no_store(StatusCode::OK, v))
}

pub async fn comparisons(State(app): AppState) -> Response {
    json_no_store(
        StatusCode::OK,
        json!(crate::experiments::arm_comparisons(
            &app.results.experiments()
        )),
    )
}

pub async fn ingest(State(app): AppState, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct
        .trim()
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "json_required",
            "send the CircuitRecord as application/json",
        ));
    }
    let record: aarnn_fpaa_orchestrator::circuit::CircuitRecord = serde_json::from_slice(&body)
        .map_err(|e| {
            ApiError::bad_request("invalid_record", format!("not a CircuitRecord: {e}"))
        })?;
    crate::store::validate_record(&record)
        .map_err(|m| ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_record", m))?;
    let _guard = app.store.ingest_lock.lock().await;
    let app2 = app.clone();
    let (entry, created) = tokio::task::spawn_blocking(move || app2.store.ingest(record))
        .await
        .map_err(|e| ApiError::internal(format!("ingest worker: {e}")))?
        .map_err(|m| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "store_failed", m))?;
    if created {
        let _ = app.events.send(Event::circuit(json!(entry.summary())));
    }
    Ok(json_no_store(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        json!({
            "id": entry.id,
            "record_id": entry.record.id,
            "created": created,
            "duplicate": !created,
            "content_hash": entry.hash,
            "substrate": substrate_name(entry.record.substrate),
        }),
    ))
}

// ---------------------------------------------------------------------------
// experiments and capacity

pub async fn experiments(State(app): AppState) -> Response {
    let mut items: Vec<Value> = app
        .results
        .experiments()
        .iter()
        .map(|e| e.summary.clone())
        .collect();
    for d in app.results.decision_logs() {
        items.push(json!({
            "name": d.name,
            "kind": "decisions",
            "arm": "decisions",
            "arm_kind": "decisions",
            "lines": d.lines,
            "events": d.events,
            "board": d.board,
            "circuits_logged": d.circuits_logged.len(),
            "modified_unix_s": d.stamp.1.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map(|x| x.as_secs_f64()),
        }));
    }
    items.sort_by(|a, b| {
        b["modified_unix_s"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["modified_unix_s"].as_f64().unwrap_or(0.0))
            .then(
                a["name"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["name"].as_str().unwrap_or("")),
            )
    });
    json_no_store(StatusCode::OK, json!(items))
}

pub async fn experiment(State(app): AppState, Path(name): Path<String>) -> ApiResult<Response> {
    if !valid_id(&name) {
        return Err(ApiError::bad_request(
            "invalid_id",
            "experiment names match ^[A-Za-z0-9._-]{1,128}$",
        ));
    }
    if let Some(e) = app.results.experiment(&name) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({"name": e.name, "kind": e.kind, "summary": e.summary, "data": e.raw}),
        ));
    }
    if let Some(d) = app
        .results
        .decision_logs()
        .into_iter()
        .find(|d| d.name == name)
    {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({"name": d.name, "kind": "decisions", "summary": *d}),
        ));
    }
    Err(ApiError::not_found(
        "experiment_not_found",
        format!("no experiment '{name}'"),
    ))
}

pub async fn capacity(State(app): AppState) -> Response {
    let app2 = app.clone();
    match tokio::task::spawn_blocking(move || capacity_now(&app2)).await {
        Ok(c) => json_no_store(StatusCode::OK, json!(c)),
        Err(e) => ApiError::internal(format!("capacity worker: {e}")).into_response(),
    }
}

// ---------------------------------------------------------------------------
// fleet (contract v1.1)

fn parse_json<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &Bytes,
    what: &str,
) -> ApiResult<T> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !ct
        .trim()
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "json_required",
            format!("send the {what} as application/json"),
        ));
    }
    serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("invalid_body", format!("not a valid {what}: {e}")))
}

fn fleet_error(e: FleetError) -> ApiError {
    match e {
        FleetError::Invalid(m) => {
            ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid_body", m)
        }
        FleetError::Full(m) => ApiError::new(StatusCode::TOO_MANY_REQUESTS, "registry_full", m),
    }
}

pub async fn heartbeat(
    State(app): AppState,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let hb: Heartbeat = parse_json(&headers, &body, "heartbeat")?;
    let (id, host, interval) = (hb.board_id.clone(), hb.host.clone(), hb.interval_s);
    app.fleet.heartbeat(hb).map_err(fleet_error)?;
    let _ = app.events.send(Event::fleet("board", &id, &host));
    Ok(json_no_store(
        StatusCode::OK,
        json!({"ok": true, "board_id": id, "live_until_unix_s": now_unix() + 3.0 * interval}),
    ))
}

pub async fn demand(State(app): AppState, headers: HeaderMap, body: Bytes) -> ApiResult<Response> {
    let report: DemandReport = parse_json(&headers, &body, "demand report")?;
    let (id, host) = (report.node_id.clone(), report.host.clone());
    let rtt = report.rtt_ms_to_boards.clone();
    app.fleet.demand(report).map_err(fleet_error)?;
    let _ = app.events.send(Event::fleet("demand", &id, &host));
    // Where this node could get a slot now, nearest first.
    let now = now_unix();
    let mut boards: Vec<Value> = app
        .fleet
        .boards()
        .into_iter()
        .filter(|b| {
            live(b.received_unix_s, b.heartbeat.interval_s, now)
                && b.heartbeat.healthy
                && !b.heartbeat.needs_heal
                && b.heartbeat.slots_in_use < b.heartbeat.slots_total
        })
        .map(|b| {
            json!({
                "board_id": b.heartbeat.board_id,
                "host": b.heartbeat.host,
                "endpoint": b.heartbeat.endpoint,
                "slots_free": b.heartbeat.slots_total - b.heartbeat.slots_in_use,
                "kernels_available": b.heartbeat.kernels_available,
                "rtt_ms": rtt.get(&b.heartbeat.board_id),
                "same_host": b.heartbeat.host == host,
            })
        })
        .collect();
    boards.sort_by(|a, b| {
        let key = |v: &Value| {
            (
                v["rtt_ms"].as_f64().unwrap_or(f64::INFINITY),
                !v["same_host"].as_bool().unwrap_or(false),
            )
        };
        let (ka, kb) = (key(a), key(b));
        ka.0.total_cmp(&kb.0).then(ka.1.cmp(&kb.1))
    });
    Ok(json_no_store(
        StatusCode::OK,
        json!({"ok": true, "node_id": id, "boards_with_free_slots": boards}),
    ))
}

pub async fn boards(State(app): AppState) -> Response {
    let now = now_unix();
    let list: Vec<Value> = app
        .fleet
        .boards()
        .into_iter()
        .map(|b| {
            let is_live = live(b.received_unix_s, b.heartbeat.interval_s, now);
            let leases: Vec<Value> = b
                .heartbeat
                .leases
                .iter()
                .map(|l| {
                    json!({
                        "lease_id": l.lease_id, "node_id": l.node_id, "chip": l.chip, "cab": l.cab,
                        "since_unix_s": l.since_unix_s, "ttl_s": l.ttl_s,
                        "expired": now > l.since_unix_s + l.ttl_s,
                    })
                })
                .collect();
            json!({
                "board_id": b.heartbeat.board_id,
                "host": b.heartbeat.host,
                "endpoint": b.heartbeat.endpoint,
                "chips": b.heartbeat.chips,
                "slots_total": b.heartbeat.slots_total,
                "slots_in_use": b.heartbeat.slots_in_use,
                "leases": leases,
                "kernels_available": b.heartbeat.kernels_available,
                "healthy": b.heartbeat.healthy,
                "needs_heal": b.heartbeat.needs_heal,
                "interval_s": b.heartbeat.interval_s,
                "version": b.heartbeat.version,
                "live": is_live,
                "status": if is_live { "live" } else { "stale" },
                "last_heartbeat_unix_s": b.received_unix_s,
                "age_s": (now - b.received_unix_s).max(0.0),
                "first_seen_unix_s": b.first_seen_unix_s,
                "heartbeats": b.heartbeats,
                "unhealthy_heartbeats": b.unhealthy_heartbeats,
                "packing_efficiency": b.heartbeat.efficiency().0,
                "efficiency_source": b.heartbeat.efficiency().1,
                "resources_total": b.heartbeat.resources_total,
                "resources_in_use": b.heartbeat.resources_in_use,
                "shared_leases": b.heartbeat.shared_leases,
                "circuits": b.heartbeat.circuits.iter().map(|c| json!({
                    "chip": c.chip, "cab": c.cab, "kernel": c.kernel, "circuit": c.label(),
                    "consumers": c.consumer_count(), "consumer_nodes": c.consumer_nodes(),
                    "shared": c.shared,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    let live_n = list
        .iter()
        .filter(|b| b["live"].as_bool() == Some(true))
        .count();
    json_no_store(
        StatusCode::OK,
        json!({"generated_unix_s": now, "live": live_n, "stale": list.len() - live_n, "boards": list}),
    )
}

// ---------------------------------------------------------------------------
// server-sent events

pub async fn events(State(app): AppState) -> Response {
    let mut rx = app.events.subscribe();
    let mut shutdown = app.shutdown.clone();
    let hello = json!({
        "circuits": app.store.len(),
        "experiments": app.results.experiments().len(),
        "boards": app.fleet.boards().len(),
    });
    let stream = async_stream::stream! {
        yield Ok::<SseEvent, Infallible>(SseEvent::default().event("hello").data(hello.to_string()));
        loop {
            tokio::select! {
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() { break; }
                }
                msg = rx.recv() => match msg {
                    Ok(ev) => yield Ok(SseEvent::default().event(ev.name).data(ev.data.to_string())),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        yield Ok(SseEvent::default().event("lagged").data(json!({"missed": n}).to_string()));
                    }
                    Err(_) => break,
                }
            }
        }
    };
    let mut r = Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r.headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    r
}

#[cfg(test)]
mod tests {
    #[test]
    fn iso_dates() {
        assert_eq!(super::iso8601(0.0), "1970-01-01T00:00:00Z");
        assert_eq!(super::iso8601(1_796_465_885.2), "2026-12-05T10:18:05Z");
    }
}

// ---------------------------------------------------------------------------
// autonomous discovery

async fn discovery_view(app: Arc<App>, f: fn(&App) -> Value) -> Response {
    match tokio::task::spawn_blocking(move || f(&app)).await {
        Ok(v) => json_no_store(StatusCode::OK, v),
        Err(e) => ApiError::internal(format!("discovery worker: {e}")).into_response(),
    }
}

/// The loop's state: mode, gates, priorities, queue, decisions with
/// reasons, promotions, hardware windows waiting for a person, adviser
/// notes.
pub async fn discovery(State(app): AppState) -> Response {
    discovery_view(app, crate::discovery::overview).await
}

/// Ranked candidates per kernel, context and device (Pareto fronts):
/// working candidates only unless `include=all` (research view).
pub async fn discovery_fronts(
    State(app): AppState,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let all = include_all(g.include.as_deref())?;
    match tokio::task::spawn_blocking(move || crate::discovery::fronts(&app, all)).await {
        Ok(v) => Ok(json_no_store(StatusCode::OK, v)),
        Err(e) => Err(ApiError::internal(format!("discovery worker: {e}"))),
    }
}

/// The best-known design per kernel and context: what orchestrators pull.
/// Only circuits working for `use` (functional by default) unless
/// `include=all`.
pub async fn discovery_best(
    State(app): AppState,
    Query(g): Query<GateQuery>,
) -> ApiResult<Response> {
    let all = include_all(g.include.as_deref())?;
    let u = parse_use(g.use_.as_deref(), Use::Functional)?;
    match tokio::task::spawn_blocking(move || crate::discovery::best_known(&app, u, all)).await {
        Ok(v) => Ok(json_no_store(StatusCode::OK, v)),
        Err(e) => Err(ApiError::internal(format!("discovery worker: {e}"))),
    }
}

/// Interwoven merging: mode, the last pass (candidates, exclusions with
/// reasons, groups), every recent evaluation with its selection physics,
/// verification and benefit numbers, and the combined records.
pub async fn discovery_interweave(State(app): AppState) -> Response {
    discovery_view(app, crate::discovery::interweave::view).await
}

/// Measured-over-predicted history and drift from hardware records.
pub async fn discovery_calibration(State(app): AppState) -> Response {
    discovery_view(app, |a| {
        json!(crate::discovery::calibration::compute(&a.store.all()))
    })
    .await
}

/// The kernel registry the loop plans from.
pub async fn discovery_registry(State(app): AppState) -> Response {
    json_no_store(
        StatusCode::OK,
        json!({
            "registry": app.discovery.registry,
            "error": app.discovery.registry_error,
        }),
    )
}

#[derive(Deserialize)]
struct ApprovalBody {
    decision: String,
    #[serde(default)]
    note: Option<String>,
}

/// A person approves or rejects a hardware window (needs `ames:control`;
/// refused when auth is off). Approval records the decision: an operator
/// runs the window with the Pi.Ka tooling, AMES never does.
pub async fn discovery_approval(
    State(app): AppState,
    access: Option<axum::Extension<crate::auth::Access>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let Some(axum::Extension(access)) = access.filter(|a| a.can_control) else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "ames_control_required",
            "Approving a hardware window needs ames:control access (never granted with auth off).",
        ));
    };
    let b: ApprovalBody = parse_json(&headers, &body, "approval")?;
    let approve = match b.decision.as_str() {
        "approve" => true,
        "reject" => false,
        _ => {
            return Err(ApiError::bad_request(
                "bad_decision",
                "decision must be approve or reject",
            ));
        }
    };
    let a = crate::discovery::decide_approval(&app.discovery, &id, approve, &access.user, b.note)
        .map_err(|e| {
        if e == "no such approval" {
            ApiError::not_found("not_found", e)
        } else {
            ApiError::new(StatusCode::CONFLICT, "conflict", e)
        }
    })?;
    let _ = app.events.send(Event::discovery(
        "approval",
        json!({"id": a.id, "state": a.state}),
    ));
    Ok(json_no_store(StatusCode::OK, json!(a)))
}
