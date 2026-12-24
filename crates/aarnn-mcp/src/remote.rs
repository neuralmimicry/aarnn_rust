// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Forwards tool calls to a running AARNN web UI (`/api/agentic/tools`).
//!
//! The stdio server is a thin client: the web UI authenticates the bearer
//! token, works out the tenant and scopes, and applies the same registry,
//! approvals and audit as for every other channel. Nothing is decided here.
//!
//! The agent session that human approvals are bound to is issued by the
//! web UI (`POST /api/agentic/sessions`, bound to the token's principal),
//! not chosen here: the forwarder asks for one on first use and sends it as
//! `x-agentic-session`. If the web UI no longer knows it (a restart), a
//! fresh one is opened and the refused call is sent once more (it was
//! refused before anything ran).

use crate::approval::valid_session;
use crate::policy::Caller;
use crate::server::{Dispatch, ToolDescriptor};
use crate::tools::{BoxFuture, ToolError, ToolOutcome};
use serde_json::Value;
use std::time::Duration;

/// Error code the web UI answers for a session it did not issue to this
/// principal (or has forgotten).
pub const UNKNOWN_SESSION: &str = "unknown_agent_session";

/// Connection settings for the remote dispatcher.
#[derive(Clone, Debug)]
pub struct RemoteConfig {
    /// Base URL of the AARNN web UI, e.g. `http://127.0.0.1:8080`.
    pub base_url: String,
    /// Bearer token (a web UI session or service token). Never logged.
    pub token: Option<String>,
    pub timeout: Duration,
}

impl RemoteConfig {
    /// `NM_AARNN_API_BASE`, `NM_AARNN_API_TOKEN` or `NM_AARNN_API_TOKEN_FILE`,
    /// `NM_AARNN_API_TIMEOUT_S` (default 60).
    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("NM_AARNN_API_BASE")
            .ok()?
            .trim()
            .trim_end_matches('/')
            .to_string();
        if base_url.is_empty() {
            return None;
        }
        let token = std::env::var("NM_AARNN_API_TOKEN")
            .ok()
            .or_else(|| {
                std::env::var("NM_AARNN_API_TOKEN_FILE")
                    .ok()
                    .and_then(|path| std::fs::read_to_string(path).ok())
            })
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let timeout = std::env::var("NM_AARNN_API_TIMEOUT_S")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(60)
            .clamp(1, 600);
        Some(Self {
            base_url,
            token,
            timeout: Duration::from_secs(timeout),
        })
    }
}

/// Dispatch over HTTP.
pub struct RemoteDispatch {
    config: RemoteConfig,
    http: reqwest::Client,
    /// The agent session the web UI issued to this forwarder.
    session: tokio::sync::Mutex<Option<String>>,
}

impl RemoteDispatch {
    pub fn new(config: RemoteConfig) -> Result<Self, ToolError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|e| ToolError::Unsupported {
                message: e.to_string(),
            })?;
        Ok(Self {
            config,
            http,
            session: tokio::sync::Mutex::new(None),
        })
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        session: Option<&str>,
    ) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.config.base_url));
        if let Some(token) = &self.config.token {
            request = request.bearer_auth(token);
        }
        if let Some(session) = session {
            request = request.header("x-agentic-session", session);
        }
        request.header("x-agentic-channel", "stdio")
    }

    /// The web UI's session for this forwarder, opened on first use. None
    /// when the web UI does not issue sessions (calls then carry none and
    /// approvals cannot be used).
    async fn session(&self) -> Option<String> {
        let mut held = self.session.lock().await;
        if held.is_none() {
            *held = self.open_session().await;
        }
        held.clone()
    }

    async fn open_session(&self) -> Option<String> {
        let response = self
            .request(reqwest::Method::POST, "/api/agentic/sessions", None)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            tracing::warn!(status = %response.status(), "the web UI did not issue an agent session");
            return None;
        }
        let body: Value = response.json().await.ok()?;
        body.get("session")
            .and_then(Value::as_str)
            .filter(|s| valid_session(s))
            .map(str::to_string)
    }

    /// Forgets `stale` so the next call opens a new session.
    async fn forget_session(&self, stale: &str) {
        let mut held = self.session.lock().await;
        if held.as_deref() == Some(stale) {
            *held = None;
        }
    }

    /// Sends a request built by `build` with the current session; on an
    /// unknown-session refusal opens a new session and sends it once more.
    async fn send(
        &self,
        build: impl Fn(Option<&str>) -> reqwest::RequestBuilder,
    ) -> Result<(reqwest::StatusCode, Value), ToolError> {
        let mut retried = false;
        loop {
            let session = self.session().await;
            let response = build(session.as_deref())
                .send()
                .await
                .map_err(unreachable)?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            let unknown = status == reqwest::StatusCode::BAD_REQUEST
                && body.pointer("/error/code").and_then(Value::as_str) == Some(UNKNOWN_SESSION);
            match (unknown, &session, retried) {
                (true, Some(stale), false) => {
                    self.forget_session(stale).await;
                    retried = true;
                }
                _ => return Ok((status, body)),
            }
        }
    }
}

fn unreachable(error: reqwest::Error) -> ToolError {
    ToolError::Unsupported {
        message: format!(
            "the AARNN web UI did not answer ({}); is it running and is NM_AARNN_API_BASE right?",
            if error.is_timeout() {
                "timed out"
            } else {
                "connection failed"
            }
        ),
    }
}

fn remote_error(status: reqwest::StatusCode, body: &Value) -> ToolError {
    body.pointer("/error/detail")
        .and_then(|detail| serde_json::from_value::<ToolError>(detail.clone()).ok())
        .unwrap_or_else(|| ToolError::Unsupported {
            message: body
                .pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("the AARNN web UI answered {status}")),
        })
}

impl Dispatch for RemoteDispatch {
    // The web UI works out who the caller is from the token.
    fn list<'a>(
        &'a self,
        _caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Vec<ToolDescriptor>, ToolError>> {
        Box::pin(async move {
            let (status, body) = self
                .send(|session| self.request(reqwest::Method::GET, "/api/agentic/tools", session))
                .await?;
            if !status.is_success() {
                return Err(remote_error(status, &body));
            }
            serde_json::from_value(body.get("tools").cloned().unwrap_or(Value::Null)).map_err(|e| {
                ToolError::Unsupported {
                    message: format!("unexpected tool list from the web UI: {e}"),
                }
            })
        })
    }

    fn call<'a>(
        &'a self,
        _caller: &'a Caller,
        name: &'a str,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') || name.len() > 64 {
                return Err(ToolError::InvalidArguments {
                    message: "bad tool name".into(),
                });
            }
            let path = format!("/api/agentic/tools/{name}");
            let (status, body) = self
                .send(|session| {
                    self.request(reqwest::Method::POST, &path, session)
                        .json(&args)
                })
                .await?;
            if !status.is_success() {
                return Err(remote_error(status, &body));
            }
            serde_json::from_value(body).map_err(|e| ToolError::Unsupported {
                message: format!("unexpected tool result from the web UI: {e}"),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{Channel, Scope};
    use axum::Json;
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct Seen {
        opened: usize,
        sessions: Vec<Option<String>>,
        forget_next: bool,
    }

    /// A stand-in web UI: issues `agt-<n>` sessions, and once forgets the
    /// session it issued (as after a restart).
    async fn web_ui(seen: Arc<Mutex<Seen>>) -> String {
        let issue = seen.clone();
        let app = axum::Router::new()
            .route(
                "/api/agentic/sessions",
                axum::routing::post(move || {
                    let seen = issue.clone();
                    async move {
                        let mut seen = seen.lock().unwrap();
                        seen.opened += 1;
                        Json(json!({"session": format!("agt-{}", seen.opened)}))
                    }
                }),
            )
            .route(
                "/api/agentic/tools/{name}",
                axum::routing::post(move |headers: HeaderMap| {
                    let seen = seen.clone();
                    async move {
                        let mut seen = seen.lock().unwrap();
                        let session = headers
                            .get("x-agentic-session")
                            .and_then(|v| v.to_str().ok())
                            .map(str::to_string);
                        seen.sessions.push(session);
                        if std::mem::take(&mut seen.forget_next) {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({"error": {"code": UNKNOWN_SESSION, "message": "unknown"}})),
                            );
                        }
                        (StatusCode::OK, Json(json!({"text": "ok", "value": {}})))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{addr}")
    }

    /// Review round 2, G: the forwarder sends the session the web UI
    /// issued (never its own), and opens a new one once if the web UI has
    /// forgotten it.
    #[tokio::test]
    async fn the_forwarder_uses_the_session_the_web_ui_issued() {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let base = web_ui(seen.clone()).await;
        let remote = RemoteDispatch::new(RemoteConfig {
            base_url: base,
            token: Some("t".into()),
            timeout: Duration::from_secs(5),
        })
        .unwrap();
        let caller = Caller {
            session: Some("stdio-chosen-by-the-client".into()),
            ..Caller::local("alice", Scope::Use, Channel::Stdio)
        };
        remote
            .call(&caller, "library_list", json!({}))
            .await
            .unwrap();
        remote
            .call(&caller, "library_list", json!({}))
            .await
            .unwrap();
        seen.lock().unwrap().forget_next = true;
        remote
            .call(&caller, "library_list", json!({}))
            .await
            .unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.opened, 2);
        assert_eq!(
            seen.sessions,
            [
                Some("agt-1".to_string()),
                Some("agt-1".to_string()),
                Some("agt-1".to_string()),
                Some("agt-2".to_string()),
            ]
        );
    }
}
