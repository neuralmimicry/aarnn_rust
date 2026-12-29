// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Audit of agent actions on nmchain (`POST /api/events/agent_action`).
//!
//! Only digests are recorded, never arguments or results. R1 actions are
//! durable: when nmchain is unreachable they wait in a bounded outbox and
//! are retried, and once the outbox is full new R1 actions are refused.
//! R2 and above fail closed: the action does not happen unless its audit
//! record was accepted.
//!
//! How nmchain's answers are read:
//! - 2xx: recorded.
//! - 400, 409 or 422 with nmchain's own error body (`{"error": ...}`): the
//!   record itself is malformed or breaks a ledger rule and can never
//!   succeed, so it is dead-lettered: logged in full (digests only),
//!   counted and dropped, and never blocks the records behind it.
//! - 401 or 403: this server's credentials are wrong or expired. That is a
//!   configuration fault, not a bad record: records stay in the outbox (so
//!   the server fails closed once it fills) and an alert is logged and
//!   counted ([`Auditor::auth_failures`]).
//! - Anything else (5xx, 404 when the endpoint is off or the URL is wrong,
//!   408, 429, other 4xx, a 400 without nmchain's body, no answer): the
//!   ledger is unavailable; records stay in the outbox.

use crate::policy::Risk;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Outcome values nmchain accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    ApprovalRequested,
    ApprovalGranted,
    ApprovalDenied,
    ApprovalExpired,
    ApprovalConsumed,
    Dispatched,
    Succeeded,
    Failed,
    Refused,
    ReconciliationRequired,
}

/// The nmchain `AgentActionRequest`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentAction {
    pub request_id: String,
    pub principal: String,
    pub act_chain: Vec<String>,
    pub server: String,
    pub tool: String,
    /// `sha256:<64 hex>`.
    pub args_digest: String,
    pub risk: String,
    pub approval_id: Option<String>,
    pub outcome: Outcome,
    pub result_digest: Option<String>,
    /// RFC 3339 UTC.
    pub ts: String,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum AuditError {
    #[error("the audit ledger is unavailable: {0}")]
    Unavailable(String),
    /// nmchain refused this server's credentials (401/403). Records stay
    /// queued; operators are alerted.
    #[error("the audit ledger refused this server's credentials: {0}")]
    Auth(String),
    /// nmchain says the record itself is malformed (400/409/422 with its
    /// error body). Retrying cannot help.
    #[error("the audit ledger refused the record: {0}")]
    Rejected(String),
}

/// Counters for dashboards and alerts.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditHealth {
    pub configured: bool,
    pub pending: usize,
    pub dead_lettered: u64,
    /// 401/403 answers from nmchain since start (alert when it grows).
    pub auth_failures: u64,
}

/// Largest error body read from nmchain.
const ERROR_BODY_LIMIT: usize = 4096;

async fn read_capped(mut response: reqwest::Response, limit: usize) -> Vec<u8> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        let room = limit.saturating_sub(body.len());
        body.extend_from_slice(&chunk[..chunk.len().min(room)]);
        if body.len() >= limit {
            break;
        }
    }
    body
}

/// Classifies a non-2xx answer from nmchain.
pub fn classify(status: u16, body: &[u8]) -> AuditError {
    let label = reqwest::StatusCode::from_u16(status)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| status.to_string());
    match status {
        401 | 403 => AuditError::Auth(label),
        400 | 409 | 422 => {
            // Only nmchain's own refusal means the record is bad; a proxy's
            // page or an empty body says nothing about the record.
            let error = serde_json::from_slice::<serde_json::Value>(body)
                .ok()
                .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string));
            match error {
                Some(error) => AuditError::Rejected(format!("{label}: {error}")),
                None => AuditError::Unavailable(format!("{label} without an nmchain error body")),
            }
        }
        _ => AuditError::Unavailable(label),
    }
}

/// Somewhere audit records go.
pub trait AuditSink: Send + Sync + 'static {
    fn record<'a>(&'a self, action: &'a AgentAction) -> BoxFuture<'a, Result<(), AuditError>>;
}

/// Records in memory (tests, `--mock`).
#[derive(Debug, Default)]
pub struct MemoryAudit {
    pub records: Mutex<Vec<AgentAction>>,
    pub fail: std::sync::atomic::AtomicBool,
}

impl AuditSink for MemoryAudit {
    fn record<'a>(&'a self, action: &'a AgentAction) -> BoxFuture<'a, Result<(), AuditError>> {
        Box::pin(async move {
            if self.fail.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(AuditError::Unavailable("test failure".into()));
            }
            self.records
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .push(action.clone());
            Ok(())
        })
    }
}

/// Writes records to nmchain over HTTP.
#[derive(Clone, Debug)]
pub struct NmchainAudit {
    url: String,
    token: Option<String>,
    client: reqwest::Client,
}

impl NmchainAudit {
    /// From `NMCHAIN_API_BASE` (or `NM_NMCHAIN_URL`) and
    /// `NMCHAIN_API_TOKEN` / `NM_NMCHAIN_TOKEN`. `None` when unset.
    pub fn from_env() -> Option<Self> {
        let base = std::env::var("NMCHAIN_API_BASE")
            .or_else(|_| std::env::var("NM_NMCHAIN_URL"))
            .ok()
            .filter(|v| !v.trim().is_empty())?;
        let token = std::env::var("NMCHAIN_API_TOKEN")
            .or_else(|_| std::env::var("NM_NMCHAIN_TOKEN"))
            .ok()
            .filter(|v| !v.trim().is_empty());
        Some(Self::new(&base, token))
    }

    pub fn new(base: &str, token: Option<String>) -> Self {
        Self {
            url: format!("{}/api/events/agent_action", base.trim_end_matches('/')),
            token,
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default(),
        }
    }
}

impl AuditSink for NmchainAudit {
    fn record<'a>(&'a self, action: &'a AgentAction) -> BoxFuture<'a, Result<(), AuditError>> {
        Box::pin(async move {
            let mut request = self.client.post(&self.url).json(action);
            if let Some(token) = &self.token {
                request = request.bearer_auth(token);
            }
            let response = request
                .send()
                .await
                .map_err(|e| AuditError::Unavailable(e.to_string()))?;
            let status = response.status();
            if status.is_success() {
                return Ok(());
            }
            let body = if matches!(status.as_u16(), 400 | 409 | 422) {
                read_capped(response, ERROR_BODY_LIMIT).await
            } else {
                Vec::new()
            };
            Err(classify(status.as_u16(), &body))
        })
    }
}

/// The audit front: R1 records go through a bounded outbox; R2 and above
/// must be accepted before the action proceeds.
pub struct Auditor {
    sink: Option<Arc<dyn AuditSink>>,
    outbox: Mutex<VecDeque<AgentAction>>,
    capacity: usize,
    dead_letters: AtomicU64,
    auth_failures: AtomicU64,
}

/// Transient failures in a row after which a flush pass stops (nmchain is
/// down; the rest would fail the same way).
const FLUSH_TRANSIENT_LIMIT: usize = 3;

impl std::fmt::Debug for Auditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Auditor")
            .field("configured", &self.sink.is_some())
            .field("outbox", &self.pending())
            .field("dead_letters", &self.dead_lettered())
            .field("auth_failures", &self.auth_failures())
            .finish()
    }
}

impl Auditor {
    pub fn new(sink: Option<Arc<dyn AuditSink>>) -> Self {
        Self {
            sink,
            outbox: Mutex::new(VecDeque::new()),
            capacity: 10_000,
            dead_letters: AtomicU64::new(0),
            auth_failures: AtomicU64::new(0),
        }
    }

    pub fn from_env() -> Self {
        Self::new(NmchainAudit::from_env().map(|s| Arc::new(s) as Arc<dyn AuditSink>))
    }

    pub fn pending(&self) -> usize {
        self.outbox.lock().map(|o| o.len()).unwrap_or(0)
    }

    /// Records nmchain refused and that were dropped after logging.
    pub fn dead_lettered(&self) -> u64 {
        self.dead_letters.load(Ordering::Relaxed)
    }

    /// Times nmchain refused this server's credentials.
    pub fn auth_failures(&self) -> u64 {
        self.auth_failures.load(Ordering::Relaxed)
    }

    pub fn health(&self) -> AuditHealth {
        AuditHealth {
            configured: self.sink.is_some(),
            pending: self.pending(),
            dead_lettered: self.dead_lettered(),
            auth_failures: self.auth_failures(),
        }
    }

    /// Alert: the audit credentials are refused. Logged on the first
    /// failure and every 50th after it (the flusher retries every few
    /// seconds), always counted.
    fn note(&self, error: &AuditError) {
        let AuditError::Auth(reason) = error else {
            return;
        };
        let total = self.auth_failures.fetch_add(1, Ordering::Relaxed) + 1;
        if total == 1 || total.is_multiple_of(50) {
            tracing::error!(
                target: "aarnn_mcp::audit",
                alert = "audit_auth_failure",
                %reason,
                auth_failures = total,
                pending = self.pending(),
                "ALERT: nmchain refuses this server's audit credentials; R1 records are queued (new R1 actions are refused once the outbox fills) and R2+ actions are refused until NMCHAIN_API_TOKEN is fixed"
            );
        }
    }

    fn dead_letter(&self, action: &AgentAction, reason: &str) {
        let total = self.dead_letters.fetch_add(1, Ordering::Relaxed) + 1;
        tracing::error!(
            target: "aarnn_mcp::audit",
            %reason,
            dead_letters = total,
            record = %serde_json::to_string(action).unwrap_or_default(),
            "nmchain refused an agent audit record; dropped from the outbox"
        );
    }

    /// Records an action of `risk`. Err means the action must not proceed.
    pub async fn record(&self, risk: Risk, action: AgentAction) -> Result<(), AuditError> {
        if risk == Risk::R0 {
            return Ok(());
        }
        tracing::info!(
            target: "aarnn_mcp::audit",
            tool = %action.tool,
            principal = %action.principal,
            risk = %action.risk,
            outcome = ?action.outcome,
            args = %action.args_digest,
            "agent action"
        );
        let Some(sink) = &self.sink else {
            return if risk >= Risk::R2 {
                Err(AuditError::Unavailable("nmchain is not configured".into()))
            } else {
                Ok(())
            };
        };
        let result = sink.record(&action).await;
        if let Err(error) = &result {
            self.note(error);
        }
        match result {
            Ok(()) => Ok(()),
            Err(error) if risk >= Risk::R2 => Err(error),
            Err(AuditError::Rejected(reason)) => {
                // Retrying cannot help; keep the outbox for records that can.
                self.dead_letter(&action, &reason);
                Ok(())
            }
            Err(error) => {
                // Unavailable or Auth: keep the record.
                tracing::warn!(%error, "audit deferred to the outbox");
                let mut outbox = self.outbox.lock().unwrap_or_else(|p| p.into_inner());
                if outbox.len() >= self.capacity {
                    // Refuse new R1 actions rather than lose records.
                    return Err(AuditError::Unavailable("audit outbox is full".into()));
                }
                outbox.push_back(action);
                Ok(())
            }
        }
    }

    /// Retries each record in the outbox once; returns how many were
    /// delivered. Malformed records are dead-lettered, records that failed
    /// for any other reason (credentials included) go to the back, and the
    /// pass stops after a few such failures in a row.
    pub async fn flush(&self) -> usize {
        let Some(sink) = &self.sink else {
            return 0;
        };
        let mut delivered = 0;
        let mut transient = 0;
        for _ in 0..self.pending() {
            let next = self
                .outbox
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop_front();
            let Some(action) = next else { break };
            let result = sink.record(&action).await;
            if let Err(error) = &result {
                self.note(error);
            }
            match result {
                Ok(()) => {
                    delivered += 1;
                    transient = 0;
                }
                Err(AuditError::Rejected(reason)) => {
                    self.dead_letter(&action, &reason);
                    transient = 0;
                }
                Err(AuditError::Unavailable(_) | AuditError::Auth(_)) => {
                    self.outbox
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .push_back(action);
                    transient += 1;
                    if transient >= FLUSH_TRANSIENT_LIMIT {
                        break;
                    }
                }
            }
        }
        delivered
    }

    /// Retries the outbox every `period` until the process ends.
    pub fn spawn_flusher(self: &Arc<Self>, period: Duration) {
        let auditor = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(period);
            loop {
                interval.tick().await;
                let Some(auditor) = auditor.upgrade() else {
                    break;
                };
                auditor.flush().await;
            }
        });
    }
}

/// RFC 3339 UTC timestamp of now.
pub fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn action() -> AgentAction {
        AgentAction {
            request_id: "r".into(),
            principal: "p".into(),
            act_chain: vec![],
            server: "aarnn-mcp".into(),
            tool: "t".into(),
            args_digest: format!("sha256:{}", "0".repeat(64)),
            risk: "R1".into(),
            approval_id: None,
            outcome: Outcome::Dispatched,
            result_digest: None,
            ts: now_rfc3339(),
        }
    }

    #[tokio::test]
    async fn r1_is_durable_and_r2_fails_closed() {
        let sink = Arc::new(MemoryAudit::default());
        let auditor = Auditor::new(Some(sink.clone()));
        sink.fail.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        assert_eq!(auditor.pending(), 1);
        assert!(auditor.record(Risk::R2, action()).await.is_err());
        sink.fail.store(false, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(auditor.flush().await, 1);
        assert_eq!(sink.records.lock().unwrap().len(), 1);
        let unconfigured = Auditor::new(None);
        assert!(unconfigured.record(Risk::R1, action()).await.is_ok());
        assert!(unconfigured.record(Risk::R2, action()).await.is_err());
        assert!(now_rfc3339().ends_with('Z'));
    }

    /// Refuses records for one tool, accepts the rest, or is down.
    #[derive(Default)]
    struct PickySink {
        down: std::sync::atomic::AtomicBool,
        accepted: Mutex<Vec<String>>,
    }

    impl AuditSink for PickySink {
        fn record<'a>(&'a self, action: &'a AgentAction) -> BoxFuture<'a, Result<(), AuditError>> {
            Box::pin(async move {
                if self.down.load(Ordering::Relaxed) {
                    return Err(AuditError::Unavailable("down".into()));
                }
                if action.tool == "poison" {
                    return Err(AuditError::Rejected("422 Unprocessable Entity".into()));
                }
                self.accepted.lock().unwrap().push(action.tool.clone());
                Ok(())
            })
        }
    }

    /// Review finding 9: a record nmchain refuses is dead-lettered instead
    /// of being retried forever in front of every other record.
    #[tokio::test]
    async fn refused_records_are_dead_lettered_and_never_block_the_outbox() {
        let sink = Arc::new(PickySink::default());
        let auditor = Auditor::new(Some(sink.clone()));
        sink.down.store(true, Ordering::Relaxed);
        for tool in ["poison", "first", "second"] {
            let mut record = action();
            record.tool = tool.into();
            assert!(auditor.record(Risk::R1, record).await.is_ok());
        }
        assert_eq!(auditor.pending(), 3);
        // Down: the pass stops early and keeps every record.
        assert_eq!(auditor.flush().await, 0);
        assert_eq!(auditor.pending(), 3);
        sink.down.store(false, Ordering::Relaxed);
        assert_eq!(auditor.flush().await, 2);
        assert_eq!(auditor.pending(), 0, "the refused record left the outbox");
        assert_eq!(auditor.dead_lettered(), 1);
        assert_eq!(*sink.accepted.lock().unwrap(), vec!["first", "second"]);
        // Refused at first try: dead-lettered, not queued.
        let mut record = action();
        record.tool = "poison".into();
        assert!(auditor.record(Risk::R1, record.clone()).await.is_ok());
        assert_eq!(auditor.pending(), 0);
        assert_eq!(auditor.dead_lettered(), 2);
        // R2 and above still fail closed on a refusal.
        assert!(auditor.record(Risk::R2, record).await.is_err());
    }

    #[test]
    fn nmchain_answers_are_classified() {
        let nmchain = br#"{"error":"unknown agent action fields: meta"}"#;
        assert!(matches!(classify(401, nmchain), AuditError::Auth(_)));
        assert!(matches!(classify(403, b""), AuditError::Auth(_)));
        for status in [404, 405, 408, 413, 415, 429, 500, 502, 503] {
            assert!(
                matches!(classify(status, nmchain), AuditError::Unavailable(_)),
                "{status}"
            );
        }
        for status in [400, 409, 422] {
            assert!(matches!(classify(status, nmchain), AuditError::Rejected(_)));
            // Not nmchain's answer (a proxy's page, an empty body).
            assert!(matches!(
                classify(status, b"<html>bad request</html>"),
                AuditError::Unavailable(_)
            ));
            assert!(matches!(classify(status, b""), AuditError::Unavailable(_)));
        }
    }

    /// A stand-in nmchain answering every record with a settable status
    /// and body.
    async fn stand_in() -> (String, Arc<Mutex<(u16, String)>>) {
        let answer = Arc::new(Mutex::new((200u16, String::new())));
        let shared = answer.clone();
        let app = axum::Router::new().route(
            "/api/events/agent_action",
            axum::routing::post(move || {
                let shared = shared.clone();
                async move {
                    let (status, body) = shared.lock().unwrap().clone();
                    (axum::http::StatusCode::from_u16(status).unwrap(), body)
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), answer)
    }

    /// Review round 2 (N2): an expired token (401), a writer that is not
    /// allowed (403) or a wrong URL / disabled endpoint (404) must not drop
    /// R1 records: they stay queued, the server fails closed once the
    /// outbox fills, and auth failures raise an alert. Only nmchain's own
    /// refusal of a record is dead-lettered.
    #[tokio::test]
    async fn auth_and_routing_errors_keep_records_only_bad_records_are_dead_lettered() {
        let (base, answer) = stand_in().await;
        let mut auditor = Auditor::new(Some(Arc::new(NmchainAudit::new(
            &base,
            Some("expired".into()),
        ))));
        auditor.capacity = 3;
        let set = |status: u16, body: &str| *answer.lock().unwrap() = (status, body.to_string());

        set(401, r#"{"error":"invalid_token"}"#);
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        assert_eq!(auditor.pending(), 1);
        assert_eq!(auditor.dead_lettered(), 0);
        assert_eq!(auditor.auth_failures(), 1);
        assert!(matches!(
            auditor.record(Risk::R2, action()).await,
            Err(AuditError::Auth(_))
        ));
        set(403, r#"{"error":"agent_action_writer_not_allowed"}"#);
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        set(404, r#"{"error":"agent_actions_disabled"}"#);
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        assert_eq!(auditor.pending(), 3);
        // Full: refuse the action rather than lose its record.
        assert!(auditor.record(Risk::R1, action()).await.is_err());
        assert_eq!(auditor.dead_lettered(), 0);
        assert_eq!(auditor.auth_failures(), 3);
        // Still refused on a flush: nothing is lost.
        set(401, r#"{"error":"invalid_token"}"#);
        assert_eq!(auditor.flush().await, 0);
        assert_eq!(auditor.pending(), 3);

        // Credentials fixed: the queue drains.
        set(200, "");
        assert_eq!(auditor.flush().await, 3);
        assert_eq!(auditor.pending(), 0);
        // nmchain's own refusal of a record: dead-lettered, not queued.
        set(422, r#"{"error":"unknown agent action fields: meta"}"#);
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        assert_eq!(auditor.pending(), 0);
        assert_eq!(auditor.dead_lettered(), 1);
        // The same status from something else is kept.
        set(400, "<html>bad request</html>");
        assert!(auditor.record(Risk::R1, action()).await.is_ok());
        assert_eq!(auditor.pending(), 1);
        assert_eq!(auditor.dead_lettered(), 1);
        let health = auditor.health();
        assert!(health.configured);
        assert!(health.auth_failures >= 4);
    }
}
