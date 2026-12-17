// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Audit of agent actions on nmchain (`POST /api/events/agent_action`).
//!
//! Only digests are recorded, never arguments or results. R1 actions are
//! durable: when nmchain is unreachable they wait in a bounded outbox and
//! are retried. A record nmchain refuses (a 4xx other than 408 or 429) can
//! never succeed, so it is dead-lettered: logged in full (digests only),
//! counted and dropped, and never blocks the records behind it. R2 and
//! above fail closed: the action does not happen unless its audit record
//! was accepted.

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
    #[error("the audit ledger refused the record: {0}")]
    Rejected(String),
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
                Ok(())
            } else if status.is_server_error()
                || status == reqwest::StatusCode::REQUEST_TIMEOUT
                || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            {
                Err(AuditError::Unavailable(status.to_string()))
            } else {
                Err(AuditError::Rejected(status.to_string()))
            }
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
        match sink.record(&action).await {
            Ok(()) => Ok(()),
            Err(error) if risk >= Risk::R2 => Err(error),
            Err(AuditError::Rejected(reason)) => {
                // Retrying cannot help; keep the outbox for records that can.
                self.dead_letter(&action, &reason);
                Ok(())
            }
            Err(error) => {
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
    /// delivered. Refused records are dead-lettered, records that failed
    /// for a transient reason go to the back, and the pass stops after a
    /// few transient failures in a row.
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
            match sink.record(&action).await {
                Ok(()) => {
                    delivered += 1;
                    transient = 0;
                }
                Err(AuditError::Rejected(reason)) => {
                    self.dead_letter(&action, &reason);
                    transient = 0;
                }
                Err(AuditError::Unavailable(_)) => {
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
}
