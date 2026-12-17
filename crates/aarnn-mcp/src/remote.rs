// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Forwards tool calls to a running AARNN web UI (`/api/agentic/tools`).
//!
//! The stdio server is a thin client: the web UI authenticates the bearer
//! token, works out the tenant and scopes, and applies the same registry,
//! approvals and audit as for every other channel. Nothing is decided here.

use crate::policy::Caller;
use crate::server::{Dispatch, ToolDescriptor};
use crate::tools::{BoxFuture, ToolError, ToolOutcome};
use serde_json::Value;
use std::time::Duration;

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
}

impl RemoteDispatch {
    pub fn new(config: RemoteConfig) -> Result<Self, ToolError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|e| ToolError::Unsupported {
                message: e.to_string(),
            })?;
        Ok(Self { config, http })
    }

    fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        caller: &Caller,
    ) -> reqwest::RequestBuilder {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.config.base_url));
        if let Some(token) = &self.config.token {
            request = request.bearer_auth(token);
        }
        if let Some(session) = &caller.session {
            request = request.header("x-agentic-session", session);
        }
        request.header("x-agentic-channel", "stdio")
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
    fn list<'a>(
        &'a self,
        caller: &'a Caller,
    ) -> BoxFuture<'a, Result<Vec<ToolDescriptor>, ToolError>> {
        Box::pin(async move {
            let response = self
                .request(reqwest::Method::GET, "/api/agentic/tools", caller)
                .send()
                .await
                .map_err(unreachable)?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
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
        caller: &'a Caller,
        name: &'a str,
        args: Value,
    ) -> BoxFuture<'a, Result<ToolOutcome, ToolError>> {
        Box::pin(async move {
            if !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') || name.len() > 64 {
                return Err(ToolError::InvalidArguments {
                    message: "bad tool name".into(),
                });
            }
            let response = self
                .request(
                    reqwest::Method::POST,
                    &format!("/api/agentic/tools/{name}"),
                    caller,
                )
                .json(&args)
                .send()
                .await
                .map_err(unreachable)?;
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            if !status.is_success() {
                return Err(remote_error(status, &body));
            }
            serde_json::from_value(body).map_err(|e| ToolError::Unsupported {
                message: format!("unexpected tool result from the web UI: {e}"),
            })
        })
    }
}
