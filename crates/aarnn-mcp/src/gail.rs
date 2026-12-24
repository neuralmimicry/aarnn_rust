// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The chat model: Gail's OpenAI-compatible `/v1/chat/completions` with the
//! `gail-auto` model.
//!
//! Gail keeps priority. This client never queues behind Gail: it holds at
//! most `max_in_flight` requests (one per chat session is enforced by the
//! chat manager on top), fails fast with "busy" when they are taken or when
//! Gail answers 429/503, and never asks for a smaller model. URL, token and
//! model come from the environment; nothing is hard-coded.

use crate::tools::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// The workflow name Gail sees (interactive pool, not trading).
pub const WORKFLOW: &str = "aarnn_experiment_chat";

/// One message to the model.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelMessage {
    /// `system`, `user` or `assistant`.
    pub role: String,
    pub content: String,
}

impl ModelMessage {
    pub fn new(role: &str, content: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            content: content.into(),
        }
    }
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModelTool {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

/// A request for one model step.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelRequest {
    pub session: String,
    pub messages: Vec<ModelMessage>,
    pub tools: Vec<ModelTool>,
}

/// What the model did.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ModelReply {
    Text { text: String },
    ToolCall { name: String, arguments: Value },
}

/// A model step and the model Gail resolved (for display).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelStep {
    pub reply: ModelReply,
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ModelError {
    #[error("the assistant is busy; try again in {retry_after_s} s")]
    Busy { retry_after_s: u64 },
    #[error("the assistant is in its safety fallback; try again later")]
    Degraded,
    #[error("the assistant is not configured on this server")]
    NotConfigured,
    #[error("the assistant is unavailable: {message}")]
    Unavailable { message: String },
}

/// Anything that can take a chat step.
pub trait ChatModel: Send + Sync + 'static {
    fn step<'a>(&'a self, request: ModelRequest) -> BoxFuture<'a, Result<ModelStep, ModelError>>;
}

/// Gail connection settings.
#[derive(Clone)]
pub struct GailConfig {
    /// Base URL, e.g. the in-cluster Gail service.
    pub url: String,
    pub token: Option<String>,
    /// File the token is read from; re-read when it changes.
    pub token_file: Option<std::path::PathBuf>,
    pub model: String,
    pub max_in_flight: usize,
    pub timeout: Duration,
    pub max_tokens: u32,
}

impl std::fmt::Debug for GailConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GailConfig")
            .field("url", &self.url)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("model", &self.model)
            .field("max_in_flight", &self.max_in_flight)
            .field("timeout", &self.timeout)
            .finish()
    }
}

fn env_u64(name: &str, default: u64, min: u64, max: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
        .clamp(min, max)
}

impl GailConfig {
    /// `NM_AGENTIC_GAIL_URL` (required), `NM_AGENTIC_GAIL_TOKEN_FILE` or
    /// `NM_AGENTIC_GAIL_TOKEN`, `NM_AGENTIC_GAIL_MODEL` (default
    /// `gail-auto`), `NM_AGENTIC_GAIL_MAX_IN_FLIGHT` (2),
    /// `NM_AGENTIC_GAIL_TIMEOUT_S` (120), `NM_AGENTIC_GAIL_MAX_TOKENS` (4096).
    pub fn from_env() -> Option<Self> {
        let url = std::env::var("NM_AGENTIC_GAIL_URL")
            .ok()?
            .trim()
            .trim_end_matches('/')
            .to_string();
        if url.is_empty() {
            return None;
        }
        let token_file = std::env::var_os("NM_AGENTIC_GAIL_TOKEN_FILE")
            .filter(|p| !p.is_empty())
            .map(std::path::PathBuf::from);
        let token = token_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .or_else(|| std::env::var("NM_AGENTIC_GAIL_TOKEN").ok())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let model = std::env::var("NM_AGENTIC_GAIL_MODEL")
            .ok()
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "gail-auto".into());
        Some(Self {
            url,
            token,
            token_file,
            model,
            max_in_flight: env_u64("NM_AGENTIC_GAIL_MAX_IN_FLIGHT", 2, 1, 16) as usize,
            timeout: Duration::from_secs(env_u64("NM_AGENTIC_GAIL_TIMEOUT_S", 120, 5, 900)),
            max_tokens: env_u64("NM_AGENTIC_GAIL_MAX_TOKENS", 4096, 256, 32768) as u32,
        })
    }
}

/// Gail over HTTP.
pub struct GailClient {
    config: GailConfig,
    http: reqwest::Client,
    permits: Arc<Semaphore>,
    /// The token as last read from `token_file`, and the file's mtime then.
    token: std::sync::Mutex<(Option<String>, Option<std::time::SystemTime>)>,
}

impl GailClient {
    pub fn new(config: GailConfig) -> Result<Self, ModelError> {
        let http = reqwest::Client::builder()
            .timeout(config.timeout)
            .build()
            .map_err(|e| ModelError::Unavailable {
                message: e.to_string(),
            })?;
        let permits = Arc::new(Semaphore::new(config.max_in_flight));
        let token = std::sync::Mutex::new((config.token.clone(), None));
        Ok(Self {
            config,
            http,
            permits,
            token,
        })
    }

    /// The bearer token. With a token file, the file is re-read (without
    /// blocking) only when its modification time changes, so a rotated
    /// token is picked up and an unchanged one costs one `stat`.
    async fn bearer(&self) -> Option<String> {
        if let Some(path) = &self.config.token_file
            && let Ok(modified) = tokio::fs::metadata(path).await.and_then(|m| m.modified())
        {
            let stale = self
                .token
                .lock()
                .map(|t| t.1 != Some(modified))
                .unwrap_or(true);
            if stale && let Ok(text) = tokio::fs::read_to_string(path).await {
                let text = text.trim().to_string();
                if let Ok(mut token) = self.token.lock() {
                    *token = ((!text.is_empty()).then_some(text), Some(modified));
                }
            }
        }
        self.token.lock().ok().and_then(|t| t.0.clone())
    }

    pub fn config(&self) -> &GailConfig {
        &self.config
    }

    /// Requests in flight now.
    pub fn in_flight(&self) -> usize {
        self.config.max_in_flight - self.permits.available_permits()
    }

    fn body(&self, request: &ModelRequest) -> Value {
        let tools = request
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {"name": t.name, "description": t.description, "parameters": t.parameters}}))
            .collect::<Vec<_>>();
        let mut body = json!({
            "model": self.config.model,
            "messages": request.messages,
            "max_tokens": self.config.max_tokens,
            "temperature": 0.2,
            "stream": false,
            "workflow": WORKFLOW,
            "metadata": {"source": "aarnn", "session": request.session},
        });
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
            body["tool_choice"] = json!("auto");
            body["parallel_tool_calls"] = json!(false);
        }
        body
    }
}

fn retry_after(response: &reqwest::Response) -> u64 {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(10)
        .clamp(1, 600)
}

/// Parses a chat completion. Tool calls are accepted only for names in
/// `tools`; anything else is returned as text.
pub fn parse_completion(body: &Value, tools: &[ModelTool]) -> Result<ModelStep, ModelError> {
    let gail = body.get("gail");
    let degraded = gail
        .and_then(|g| g.get("resolved_model"))
        .and_then(Value::as_str)
        .is_some_and(|m| m.eq_ignore_ascii_case("degraded_safety"))
        || body
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|m| m.eq_ignore_ascii_case("degraded_safety"));
    if degraded {
        return Err(ModelError::Degraded);
    }
    let model = gail
        .and_then(|g| g.get("resolved_model"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let message = body
        .pointer("/choices/0/message")
        .ok_or_else(|| ModelError::Unavailable {
            message: "the reply had no message".into(),
        })?;
    let known = |name: &str| tools.iter().any(|t| t.name == name);
    if let Some(call) = message.pointer("/tool_calls/0/function") {
        let name = call.get("name").and_then(Value::as_str).unwrap_or_default();
        if known(name) {
            let arguments = match call.get("arguments") {
                Some(Value::String(text)) => {
                    serde_json::from_str(text).unwrap_or_else(|_| json!({}))
                }
                Some(value @ Value::Object(_)) => value.clone(),
                _ => json!({}),
            };
            return Ok(ModelStep {
                reply: ModelReply::ToolCall {
                    name: name.into(),
                    arguments,
                },
                model,
            });
        }
    }
    let text = message
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    // Some models answer a tool call as bare JSON text.
    if text.starts_with('{')
        && let Ok(Value::Object(object)) = serde_json::from_str::<Value>(&text)
        && let Some(name) = object.get("name").and_then(Value::as_str)
        && known(name)
    {
        let arguments = object
            .get("arguments")
            .or_else(|| object.get("parameters"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        return Ok(ModelStep {
            reply: ModelReply::ToolCall {
                name: name.into(),
                arguments,
            },
            model,
        });
    }
    if text.is_empty() {
        return Err(ModelError::Unavailable {
            message: "the reply was empty".into(),
        });
    }
    Ok(ModelStep {
        reply: ModelReply::Text { text },
        model,
    })
}

impl ChatModel for GailClient {
    fn step<'a>(&'a self, request: ModelRequest) -> BoxFuture<'a, Result<ModelStep, ModelError>> {
        Box::pin(async move {
            // Backpressure: never queue behind Gail.
            let _permit = self
                .permits
                .clone()
                .try_acquire_owned()
                .map_err(|_| ModelError::Busy { retry_after_s: 5 })?;
            let mut http = self
                .http
                .post(format!("{}/v1/chat/completions", self.config.url))
                .json(&self.body(&request));
            if let Some(token) = self.bearer().await {
                http = http.bearer_auth(token);
            }
            let response = http.send().await.map_err(|e| ModelError::Unavailable {
                message: if e.is_timeout() {
                    "timed out".into()
                } else {
                    "connection failed".into()
                },
            })?;
            let status = response.status();
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS
                || status == reqwest::StatusCode::SERVICE_UNAVAILABLE
            {
                return Err(ModelError::Busy {
                    retry_after_s: retry_after(&response),
                });
            }
            if !status.is_success() {
                tracing::warn!(
                    status = status.as_u16(),
                    "gail refused an experiment chat step"
                );
                return Err(ModelError::Unavailable {
                    message: format!("Gail answered {}", status.as_u16()),
                });
            }
            let body: Value = response.json().await.map_err(|_| ModelError::Unavailable {
                message: "the reply was not JSON".into(),
            })?;
            parse_completion(&body, &request.tools)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool() -> Vec<ModelTool> {
        vec![ModelTool {
            name: "library_list".into(),
            description: String::new(),
            parameters: json!({}),
        }]
    }

    #[test]
    fn parses_tool_calls_text_and_degraded_replies() {
        let call = json!({"choices": [{"message": {"role": "assistant", "content": null, "tool_calls": [{"id": "c", "type": "function", "function": {"name": "library_list", "arguments": "{\"section\":\"examples\"}"}}]}}], "gail": {"resolved_model": "qwen"}});
        let step = parse_completion(&call, &tool()).unwrap();
        assert_eq!(
            step.reply,
            ModelReply::ToolCall {
                name: "library_list".into(),
                arguments: json!({"section": "examples"})
            }
        );
        assert_eq!(step.model.as_deref(), Some("qwen"));
        // A tool the chat may not call is plain text, never a call.
        let other = json!({"choices": [{"message": {"content": "{\"name\": \"experiment_submit\", \"arguments\": {}}"}}]});
        assert!(matches!(
            parse_completion(&other, &tool()).unwrap().reply,
            ModelReply::Text { .. }
        ));
        let degraded = json!({"choices": [{"message": {"content": "sorry"}}], "gail": {"resolved_model": "degraded_safety"}});
        assert_eq!(
            parse_completion(&degraded, &tool()),
            Err(ModelError::Degraded)
        );
    }
}
