// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Agent and experiment-chat routes of the web UI.
//!
//! Everything here sits behind [`super::api_auth_middleware`] and goes
//! through one [`ToolRegistry`], so the scopes, risk classes, approvals and
//! audit are the same for the web chat, the desktop chat, `aarnn-mcp
//! --stdio` (which forwards to `/api/agentic/tools`) and MCP over HTTP
//! (`/api/mcp`, behind `NM_AARNN_MCP_HTTP=1`).
//!
//! Experiments run on private engine copies through the experiment
//! service; no handler here waits for a run, touches the management API,
//! or reaches the shared brain.
//!
//! Exposure (estate rule G6, security review of 17 Dec):
//! - With authentication on, callers are who the auth layer says.
//! - With authentication off on a loopback bind (a developer's machine),
//!   `x-nm-runtime-user` names the tenant, as for the rest of the web UI.
//! - With authentication off on any other bind, the agent routes are read
//!   only: every caller is `anonymous` with `aarnn:observe`, and approvals,
//!   chat turns, form edits and runs are refused.
//! - On a loopback bind the `Host` and `Origin` of every agent request must
//!   name a loopback host (DNS-rebinding guard); `NM_AGENTIC_ALLOWED_HOSTS`
//!   adds names (and turns the check on for other binds). A reverse proxy
//!   in front of a loopback bind must keep authentication on: the server
//!   cannot tell its requests from a local person's.
//! - Request bodies are capped at [`MAX_BODY_BYTES`].

use super::{AppState, AuthMode, AuthUser};
use aarnn_experiment::estimate::CostModel;
use aarnn_experiment::{ExperimentService, ServiceConfig};
use aarnn_mcp::approval::{DEFAULT_TTL_S, op_hash, valid_session};
use aarnn_mcp::chat::{ChatConfig, ChatManager};
use aarnn_mcp::gail::{ChatModel, GailClient, GailConfig};
use aarnn_mcp::http::HttpConfig;
use aarnn_mcp::policy::{Caller, Channel, Scope};
use aarnn_mcp::server::Dispatch;
use aarnn_mcp::tools::{ToolError, ToolRegistry};
use aarnn_rust::experiment_engine::RunnerExecutor;
use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum_extra::extract::cookie::CookieJar;
use serde::Deserialize;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;

/// Largest request body on the agent routes: a spec is at most 256 KiB
/// (`aarnn_experiment::limits::MAX_SPEC_BYTES`), plus its envelope.
pub(super) const MAX_BODY_BYTES: usize = 512 * 1024;

/// How far the agent routes trust a request, from the bind and auth mode.
#[derive(Clone, Debug)]
pub(super) struct Exposure {
    auth_enabled: bool,
    loopback: bool,
    /// Host names accepted in `Host` and `Origin`; empty accepts any.
    allowed_hosts: Vec<String>,
}

fn normalise_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

impl Exposure {
    pub(super) fn new(listen: Option<SocketAddr>, auth_enabled: bool) -> Self {
        let extra: Vec<String> = std::env::var("NM_AGENTIC_ALLOWED_HOSTS")
            .unwrap_or_default()
            .split(',')
            .map(normalise_host)
            .filter(|h| !h.is_empty())
            .collect();
        Self::with_hosts(listen, auth_enabled, extra)
    }

    pub(super) fn with_hosts(
        listen: Option<SocketAddr>,
        auth_enabled: bool,
        extra_hosts: Vec<String>,
    ) -> Self {
        // An address that does not parse is not known to be loopback.
        let loopback = listen.is_some_and(|addr| addr.ip().is_loopback());
        let mut allowed_hosts = extra_hosts;
        if loopback {
            allowed_hosts.extend(["localhost", "127.0.0.1", "::1"].map(String::from));
        }
        Self {
            auth_enabled,
            loopback,
            allowed_hosts,
        }
    }

    /// Authentication off on a loopback bind: a developer's own machine.
    fn local_dev(&self) -> bool {
        !self.auth_enabled && self.loopback
    }

    /// Authentication off on a reachable bind: read only, anonymous.
    fn open(&self) -> bool {
        !self.auth_enabled && !self.loopback
    }

    fn host_allowed(&self, host: &str) -> bool {
        self.allowed_hosts.is_empty() || self.allowed_hosts.contains(&normalise_host(host))
    }

    /// `Host` and `Origin` against the allow-list (DNS rebinding).
    fn check_request(&self, headers: &HeaderMap) -> Result<(), &'static str> {
        if self.allowed_hosts.is_empty() {
            return Ok(());
        }
        if let Some(host) = headers.get(header::HOST) {
            let host = host
                .to_str()
                .ok()
                .and_then(|h| h.parse::<axum::http::uri::Authority>().ok())
                .ok_or("bad Host header")?;
            if !self.host_allowed(host.host()) {
                return Err("this host name is not allowed for the agent API");
            }
        }
        if let Some(origin) = headers.get(header::ORIGIN) {
            let origin = origin
                .to_str()
                .ok()
                .and_then(|o| o.parse::<axum::http::Uri>().ok())
                .ok_or("bad Origin header")?;
            if !origin.host().is_some_and(|h| self.host_allowed(h)) {
                return Err("requests from this origin are not allowed for the agent API");
            }
        }
        Ok(())
    }
}

/// Agent state shared by the routes.
pub(super) struct AgenticState {
    registry: ToolRegistry,
    chat: ChatManager,
    /// The chat model's name, read once (for `GET /api/agentic/chat`).
    chat_model: Option<String>,
    /// `/api/mcp` is served (flag on, and auth on or a loopback bind).
    mcp: Option<HttpConfig>,
    exposure: Arc<Exposure>,
}

impl AgenticState {
    /// Builds the registry over the local Runner executor, the chat over
    /// Gail when `NM_AGENTIC_GAIL_URL` is set, and `/api/mcp` when
    /// `NM_AARNN_MCP_HTTP=1` and estate rule G6 allows it.
    pub(super) fn from_env(listen: Option<SocketAddr>, auth_enabled: bool) -> Arc<Self> {
        let service = ExperimentService::new(
            Arc::new(RunnerExecutor::from_env()),
            ServiceConfig::from_env(),
            CostModel::from_env(),
        );
        let registry = aarnn_mcp::registry_from_env(service, None);
        let gail = GailConfig::from_env();
        let chat_model = gail.as_ref().map(|c| c.model.clone());
        let model = gail.and_then(|config| match GailClient::new(config) {
            Ok(client) => Some(Arc::new(client) as Arc<dyn ChatModel>),
            Err(error) => {
                eprintln!("[web_ui] experiment chat disabled: {error}");
                None
            }
        });
        let exposure = Exposure::new(listen, auth_enabled);
        if exposure.open() {
            eprintln!(
                "[web_ui] authentication is off on a non-loopback bind: the agent API is read only (no approvals, chat turns or runs)"
            );
        }
        let wanted = std::env::var("NM_AARNN_MCP_HTTP")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        let mcp = match (wanted, listen) {
            (true, Some(addr)) => match aarnn_mcp::http::guard_bind(addr, auth_enabled) {
                Ok(()) => Some(HttpConfig::from_env()),
                Err(error) => {
                    eprintln!("[web_ui] /api/mcp not served: {error}");
                    None
                }
            },
            _ => None,
        };
        Arc::new(Self {
            chat: ChatManager::new(registry.clone(), model, ChatConfig::default()),
            chat_model,
            registry,
            mcp,
            exposure: Arc::new(exposure),
        })
    }

    /// A state without Gail or MCP (tests): auth on, loopback bind.
    #[cfg(test)]
    pub(super) fn for_tests() -> Arc<Self> {
        Self::for_tests_with(Exposure::with_hosts(
            Some(SocketAddr::from(([127, 0, 0, 1], 0))),
            true,
            Vec::new(),
        ))
    }

    #[cfg(test)]
    pub(super) fn for_tests_with(exposure: Exposure) -> Arc<Self> {
        let service = ExperimentService::new(
            Arc::new(RunnerExecutor::from_env()),
            ServiceConfig::default(),
            CostModel::builtin(),
        );
        let registry = aarnn_mcp::registry_from_env(service, None);
        Arc::new(Self {
            chat: ChatManager::new(registry.clone(), None, ChatConfig::default()),
            chat_model: None,
            registry,
            mcp: None,
            exposure: Arc::new(exposure),
        })
    }
}

/// The caller for a web UI user. With authentication off on a reachable
/// bind nobody is trusted: one anonymous, read-only caller.
fn caller(
    exposure: &Exposure,
    user: &AuthUser,
    channel: Channel,
    session: Option<String>,
) -> Caller {
    if exposure.open() {
        return Caller {
            tenant: "anonymous".into(),
            principal: "anonymous".into(),
            scopes: [Scope::Observe].into_iter().collect(),
            channel,
            session,
        };
    }
    let scopes = [
        (super::AccessRequirement::aarnn_observe(), Scope::Observe),
        (super::AccessRequirement::aarnn_use(), Scope::Use),
        (super::AccessRequirement::aarnn_control(), Scope::Control),
    ]
    .into_iter()
    .filter(|(requirement, _)| user.can_access(*requirement))
    .map(|(_, scope)| scope)
    .collect();
    Caller {
        tenant: user.username.clone(),
        principal: user.username.clone(),
        scopes,
        channel,
        session,
    }
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty() && v.len() <= 128)
        .map(str::to_string)
}

fn tool_error(error: &ToolError) -> Response {
    let status = match error {
        ToolError::Policy(_) | ToolError::Approval(_) => StatusCode::FORBIDDEN,
        ToolError::InvalidArguments { .. } | ToolError::Form(_) => StatusCode::BAD_REQUEST,
        ToolError::Experiment(e) => {
            StatusCode::from_u16(e.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
        }
        ToolError::Audit { .. } => StatusCode::SERVICE_UNAVAILABLE,
        ToolError::Unsupported { .. } => StatusCode::NOT_IMPLEMENTED,
    };
    (status, Json(error.to_value())).into_response()
}

fn outcome(result: Result<aarnn_mcp::tools::ToolOutcome, ToolError>) -> Response {
    match result {
        Ok(outcome) => Json(outcome).into_response(),
        Err(error) => tool_error(&error),
    }
}

/// `GET /api/agentic/tools`: the tools this caller may use.
async fn list_tools(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Response {
    let caller = caller(&state.agentic.exposure, &user, Channel::Http, None);
    match Dispatch::list(&state.agentic.registry, &caller).await {
        Ok(tools) => Json(json!({ "tools": tools })).into_response(),
        Err(error) => tool_error(&error),
    }
}

/// `POST /api/agentic/tools/{name}`: calls one tool (the stdio MCP server
/// forwards here).
async fn call_tool(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: Option<Json<Value>>,
) -> Response {
    let channel = match header(&headers, "x-agentic-channel").as_deref() {
        Some("stdio") => Channel::Stdio,
        _ => Channel::Http,
    };
    let caller = caller(
        &state.agentic.exposure,
        &user,
        channel,
        header(&headers, "x-agentic-session"),
    );
    let args = body.map(|Json(v)| v).unwrap_or(Value::Null);
    outcome(Dispatch::call(&state.agentic.registry, &caller, &name, args).await)
}

#[derive(Deserialize)]
struct ChatMessageBody {
    message: String,
}

fn session_ok(session: &str) -> bool {
    (1..=64).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn bad_session() -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": {"code": "invalid_arguments", "message": "bad chat session id"}})),
    )
        .into_response()
}

/// `GET /api/agentic/chat`: whether the chat is available.
async fn chat_config(State(state): State<Arc<AppState>>) -> Response {
    Json(json!({
        "enabled": state.agentic.chat.enabled() && !state.agentic.exposure.open(),
        "model": state.agentic.chat_model,
        "mcp_http": state.agentic.mcp.is_some(),
        "form_layout": aarnn_experiment::schema::form_layout(),
    }))
    .into_response()
}

/// `GET /api/agentic/chat/{session}`: history, form and estimate.
async fn chat_state(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
) -> Response {
    if !session_ok(&session) {
        return bad_session();
    }
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    let (form, estimate, estimate_text) = state.agentic.chat.form(&caller, &session).await;
    Json(json!({
        "session_id": session,
        "entries": state.agentic.chat.history(&caller, &session),
        "form": form,
        "estimate": estimate,
        "estimate_text": estimate_text,
    }))
    .into_response()
}

/// `POST /api/agentic/chat/{session}`: one chat turn.
async fn chat_turn(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
    Json(body): Json<ChatMessageBody>,
) -> Response {
    if !session_ok(&session) {
        return bad_session();
    }
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Chat,
        Some(session.clone()),
    );
    match state
        .agentic
        .chat
        .turn(&caller, &session, &body.message)
        .await
    {
        Ok(turn) => Json(turn).into_response(),
        Err(error) => (
            StatusCode::from_u16(error.http_status()).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            Json(json!({"error": {"code": "chat", "message": error.to_string(), "detail": error}})),
        )
            .into_response(),
    }
}

/// `DELETE /api/agentic/chat/{session}`: forget the conversation.
async fn chat_close(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
) -> Response {
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    match state.agentic.chat.close(&caller, &session) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => (
            StatusCode::from_u16(error.http_status()).unwrap_or(StatusCode::CONFLICT),
            Json(json!({"error": {"code": "chat", "message": error.to_string(), "detail": error}})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct FormBody {
    value: Value,
}

/// `PUT /api/agentic/chat/{session}/form`: the person edits the form.
async fn chat_form_edit(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
    Json(body): Json<FormBody>,
) -> Response {
    if !session_ok(&session) {
        return bad_session();
    }
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    match state.agentic.chat.edit(&caller, &session, body.value) {
        Ok(form) => Json(form).into_response(),
        Err(error) => tool_error(&error),
    }
}

#[derive(Deserialize)]
struct ProposalBody {
    proposal_id: String,
}

/// `POST /api/agentic/chat/{session}/accept`.
async fn chat_accept(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
    Json(body): Json<ProposalBody>,
) -> Response {
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    match state
        .agentic
        .chat
        .accept(&caller, &session, &body.proposal_id)
    {
        Ok(form) => Json(form).into_response(),
        Err(error) => tool_error(&error),
    }
}

/// `POST /api/agentic/chat/{session}/reject`.
async fn chat_reject(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
    Json(body): Json<ProposalBody>,
) -> Response {
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    match state
        .agentic
        .chat
        .reject(&caller, &session, &body.proposal_id)
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => tool_error(&error),
    }
}

#[derive(Deserialize)]
struct RunBody {
    confirm_estimate_digest: String,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    approval_token: Option<String>,
}

/// `POST /api/agentic/chat/{session}/run`: the person presses Run.
async fn chat_run(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(session): Path<String>,
    Json(body): Json<RunBody>,
) -> Response {
    let caller = caller(
        &state.agentic.exposure,
        &user,
        Channel::Ui,
        Some(session.clone()),
    );
    outcome(
        state
            .agentic
            .chat
            .run(
                &caller,
                &session,
                &body.confirm_estimate_digest,
                body.idempotency_key,
                body.approval_token,
            )
            .await,
    )
}

#[derive(Deserialize)]
struct ApprovalBody {
    /// `experiment_submit` (real robot) or `runs_admin_cancel`.
    tool: String,
    /// The exact arguments the approved call will carry (without the
    /// approval token and idempotency key).
    args: Value,
    /// The session the approved call will come from: the chat session, or
    /// the agent's MCP session. The approval works only there.
    session: String,
}

/// `POST /api/agentic/approvals`: a person approves one exact operation.
///
/// Only a browser session may approve (not a bearer token an agent holds),
/// and with authentication off only on a loopback bind. The person needs
/// the tool's scope, and the token is single use, bound to the operation
/// hash and the session, and expires in 5 minutes.
async fn approve(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    headers: HeaderMap,
    jar: CookieJar,
    Json(body): Json<ApprovalBody>,
) -> Response {
    let forbidden = |message: &str| {
        (
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "approval", "message": message}})),
        )
            .into_response()
    };
    if state.agentic.exposure.open()
        || (state.auth.mode == AuthMode::None && !state.agentic.exposure.local_dev())
    {
        return forbidden(
            "approvals need authentication, or a web UI that listens on loopback only",
        );
    }
    if state.auth.mode != AuthMode::None
        && (headers.contains_key(axum::http::header::AUTHORIZATION)
            || jar.get("nm_session").is_none())
    {
        return forbidden("approvals are given by a person signed in to the AARNN web UI");
    }
    if !valid_session(&body.session) {
        return forbidden("an approval needs the session it is for");
    }
    let caller = caller(&state.agentic.exposure, &user, Channel::Ui, None);
    let (needed, tenant) = match body.tool.as_str() {
        "experiment_submit" => {
            let physical = body
                .args
                .pointer("/spec/embodiment/engine")
                .and_then(Value::as_str)
                == Some("real_hexapod");
            if !physical {
                return forbidden("only real-robot submissions need an approval");
            }
            (Scope::Use, caller.tenant.clone())
        }
        "runs_admin_cancel" => (
            Scope::Control,
            body.args
                .get("tenant")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
        _ => return forbidden("this operation cannot be approved here"),
    };
    if !caller.allows(needed) {
        return forbidden("your account cannot approve this operation");
    }
    let mut args = body.args;
    if let Some(map) = args.as_object_mut() {
        map.remove("approval_token");
        map.remove("idempotency_key");
        if body.tool == "runs_admin_cancel" {
            map.remove("tenant");
            map.insert("tenant".into(), json!(tenant));
        }
    }
    let op = op_hash(&body.tool, &args, &tenant);
    match state.agentic.registry.context().approvals.issue(
        &op,
        &caller.principal,
        &body.session,
        DEFAULT_TTL_S,
    ) {
        Ok(token) => Json(json!({
            "approval_token": token,
            "expires_in_s": DEFAULT_TTL_S,
            "operation": op,
            "session": body.session,
        }))
        .into_response(),
        Err(error) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"error": {"code": "approval", "message": error.to_string()}})),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct ResultsQuery {
    #[serde(default)]
    include_data: bool,
}

/// `GET /api/experiments`.
async fn experiments_list(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
) -> Response {
    let caller = caller(&state.agentic.exposure, &user, Channel::Ui, None);
    outcome(
        state
            .agentic
            .registry
            .call(&caller, "experiment_list", json!({}))
            .await,
    )
}

/// `GET /api/experiments/{id}`.
async fn experiment_status(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let caller = caller(&state.agentic.exposure, &user, Channel::Ui, None);
    outcome(
        state
            .agentic
            .registry
            .call(&caller, "experiment_status", json!({"experiment_id": id}))
            .await,
    )
}

/// `GET /api/experiments/{id}/results`.
async fn experiment_results(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
    Query(query): Query<ResultsQuery>,
) -> Response {
    let caller = caller(&state.agentic.exposure, &user, Channel::Ui, None);
    outcome(
        state
            .agentic
            .registry
            .call(
                &caller,
                "experiment_results",
                json!({"experiment_id": id, "include_data": query.include_data}),
            )
            .await,
    )
}

/// `POST /api/experiments/{id}/cancel`.
async fn experiment_cancel(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let caller = caller(&state.agentic.exposure, &user, Channel::Ui, None);
    outcome(
        state
            .agentic
            .registry
            .call(&caller, "experiment_cancel", json!({"experiment_id": id}))
            .await,
    )
}

/// `GET /api/experiments/{id}/events`: progress as server-sent events
/// until the experiment ends. Reads the service's watch channel; never
/// touches the engine.
async fn experiment_events(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    let service = &state.agentic.registry.context().service;
    let tenant = caller(&state.agentic.exposure, &user, Channel::Ui, None).tenant;
    let rx = match service.subscribe(&tenant, &id) {
        Ok(rx) => rx,
        Err(error) => {
            return tool_error(&ToolError::Experiment(error));
        }
    };
    let stream = futures_util::stream::unfold((rx, false), |(mut rx, done)| async move {
        if done {
            return None;
        }
        let status = rx.borrow_and_update().clone();
        let finished = status.state.is_final();
        let event = Event::default().event("status").json_data(&status).ok()?;
        if !finished && rx.changed().await.is_err() {
            return Some((Ok::<_, std::convert::Infallible>(event), (rx, true)));
        }
        Some((Ok(event), (rx, finished)))
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

/// Refuses agent requests the exposure does not allow: a foreign `Host` or
/// `Origin`, and anything but reading with authentication off on a
/// reachable bind.
async fn guard(
    State(exposure): State<Arc<Exposure>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let refuse = |message: &str| {
        (
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "exposure", "message": message}})),
        )
            .into_response()
    };
    if let Err(message) = exposure.check_request(request.headers()) {
        return refuse(message);
    }
    if exposure.open() {
        let path = super::api_request_path(&request);
        let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        let method = request.method().as_str();
        let method = if method == "HEAD" { "GET" } else { method };
        if access_requirement(method, &segments) != Some(super::AccessRequirement::aarnn_observe())
        {
            return refuse(
                "authentication is off and the web UI is not on loopback: the agent API is read only",
            );
        }
    }
    next.run(request).await
}

/// Puts the MCP caller into the request for `/api/mcp`.
async fn mcp_caller(
    State(exposure): State<Arc<Exposure>>,
    Extension(user): Extension<AuthUser>,
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let session = request
        .headers()
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    request
        .extensions_mut()
        .insert(caller(&exposure, &user, Channel::Http, session));
    next.run(request).await
}

/// The agent routes, merged into the authenticated `/api` router.
pub(super) fn routes(agentic: &AgenticState) -> Router<Arc<AppState>> {
    let mut router = Router::new()
        .route("/agentic/tools", get(list_tools))
        .route("/agentic/tools/{name}", post(call_tool))
        .route("/agentic/chat", get(chat_config))
        .route(
            "/agentic/chat/{session}",
            get(chat_state).post(chat_turn).delete(chat_close),
        )
        .route(
            "/agentic/chat/{session}/form",
            axum::routing::put(chat_form_edit),
        )
        .route("/agentic/chat/{session}/accept", post(chat_accept))
        .route("/agentic/chat/{session}/reject", post(chat_reject))
        .route("/agentic/chat/{session}/run", post(chat_run))
        .route("/agentic/approvals", post(approve))
        .route("/experiments", get(experiments_list))
        .route("/experiments/{id}", get(experiment_status))
        .route("/experiments/{id}/results", get(experiment_results))
        .route("/experiments/{id}/cancel", post(experiment_cancel))
        .route("/experiments/{id}/events", get(experiment_events));
    if let Some(config) = &agentic.mcp {
        let service = aarnn_mcp::http::mcp_service(Arc::new(agentic.registry.clone()), config);
        router = router.merge(Router::new().route_service("/mcp", service).layer(
            axum::middleware::from_fn_with_state(agentic.exposure.clone(), mcp_caller),
        ));
    }
    router
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(axum::middleware::from_fn_with_state(
            agentic.exposure.clone(),
            guard,
        ))
}

/// The `aarnn` access level each agent route needs, for
/// [`super::api_access_requirement`]. Tool policy applies on top.
pub(super) fn access_requirement(
    method: &str,
    segments: &[&str],
) -> Option<super::AccessRequirement> {
    use super::AccessRequirement as A;
    Some(match (method, segments) {
        ("GET", ["api", "agentic", "tools"]) => A::aarnn_observe(),
        ("POST", ["api", "agentic", "tools", _]) => A::aarnn_observe(),
        ("GET", ["api", "agentic", "chat"]) => A::aarnn_observe(),
        ("GET", ["api", "agentic", "chat", _]) => A::aarnn_observe(),
        ("POST" | "DELETE", ["api", "agentic", "chat", _]) => A::aarnn_use(),
        ("PUT", ["api", "agentic", "chat", _, "form"]) => A::aarnn_use(),
        ("POST", ["api", "agentic", "chat", _, "accept" | "reject" | "run"]) => A::aarnn_use(),
        ("POST", ["api", "agentic", "approvals"]) => A::aarnn_use(),
        ("GET", ["api", "experiments"]) => A::aarnn_observe(),
        ("GET", ["api", "experiments", _]) => A::aarnn_observe(),
        ("GET", ["api", "experiments", _, "results" | "events"]) => A::aarnn_observe(),
        ("POST", ["api", "experiments", _, "cancel"]) => A::aarnn_use(),
        ("GET" | "POST" | "DELETE", ["api", "mcp"]) => A::aarnn_observe(),
        _ => return None,
    })
}
