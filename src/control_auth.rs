// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Bearer credentials of the cluster control plane (`UpdateNetwork`).
//!
//! The orchestrator's gRPC port is plain HTTP on the cluster network, and
//! `NM_INSECURE_TRUSTED_NETWORK=1` deployments run without live mTLS. Any
//! host that reaches the port can send a control update.
//!
//! - RETIRE requires `authorization: Bearer <token>`, matching
//!   `NM_ORCHESTRATOR_BEARER_TOKEN` or `NM_MANAGEMENT_BEARER_TOKEN`.
//!   Tokens are compared in constant time, as SHA-256 digests, so the
//!   comparison leaks neither content nor length. With no token
//!   configured, RETIRE is refused (fail closed). Trusted-network mode
//!   does not bypass this.
//! - The other mutating updates (START, STOP, REPEAT, RESET, NEW, and the
//!   growth, weight and config updates) are audited only. Each one that
//!   arrives without a valid bearer is counted. One `[security]` line is
//!   logged per peer and action every [`AUDIT_LOG_INTERVAL`]. The counts
//!   show which callers lack the token before a later release enforces it.

use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};
use tonic::metadata::MetadataMap;

/// Environment variables that hold the accepted control bearer (either).
pub const BEARER_ENV: [&str; 2] = ["NM_ORCHESTRATOR_BEARER_TOKEN", "NM_MANAGEMENT_BEARER_TOKEN"];
/// Trusted-network mode: reported in the audit, never a bypass.
pub const TRUSTED_NETWORK_ENV: &str = "NM_INSECURE_TRUSTED_NETWORK";
/// At most one `[security]` line per (peer, action) in this interval.
pub const AUDIT_LOG_INTERVAL: Duration = Duration::from_secs(600);
/// A longer `authorization` value is refused unread.
const MAX_BEARER_BYTES: usize = 4096;
/// Bound on the (peer, action) rate-limit table.
pub const AUDIT_KEYS_MAX: usize = 4096;

/// How a control update's bearer compares with the configured ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Verdict {
    Valid,
    /// No `authorization` metadata.
    Missing,
    /// An `authorization` value that is not a configured bearer.
    Invalid,
    /// No bearer is configured on this node: none can be valid.
    Unconfigured,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Missing => "missing",
            Self::Invalid => "invalid",
            Self::Unconfigured => "unconfigured",
        }
    }
}

/// The accepted bearers, kept only as SHA-256 digests.
#[derive(Clone, Default)]
pub struct ControlCredentials {
    accepted: Vec<[u8; 32]>,
    trusted_network: bool,
}

impl std::fmt::Debug for ControlCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlCredentials")
            .field("bearers", &self.accepted.len())
            .field("trusted_network", &self.trusted_network)
            .finish()
    }
}

impl ControlCredentials {
    /// From [`BEARER_ENV`] and [`TRUSTED_NETWORK_ENV`].
    pub fn from_env() -> Self {
        Self::new(
            BEARER_ENV
                .iter()
                .filter_map(|name| std::env::var(name).ok()),
            env_flag(TRUSTED_NETWORK_ENV),
        )
    }

    /// `tokens` may carry a `Bearer ` prefix; blank ones are ignored.
    pub fn new<I, S>(tokens: I, trusted_network: bool) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self {
            accepted: tokens
                .into_iter()
                .filter_map(|token| {
                    normalized(token.as_ref()).map(|token| sha256(token.as_bytes()))
                })
                .collect(),
            trusted_network,
        }
    }

    /// Whether any bearer is configured.
    pub fn configured(&self) -> bool {
        !self.accepted.is_empty()
    }

    /// Whether the node runs in trusted-network mode (audit only).
    pub fn trusted_network(&self) -> bool {
        self.trusted_network
    }

    /// The verdict on a request's `authorization` metadata. Every
    /// configured digest is compared, in constant time.
    pub fn check(&self, metadata: &MetadataMap) -> Verdict {
        if self.accepted.is_empty() {
            return Verdict::Unconfigured;
        }
        let Some(value) = metadata.get("authorization") else {
            return Verdict::Missing;
        };
        let Some(supplied) = value
            .to_str()
            .ok()
            .filter(|value| value.len() <= MAX_BEARER_BYTES)
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|token| !token.is_empty())
        else {
            return Verdict::Invalid;
        };
        let digest = sha256(supplied.as_bytes());
        let matched = self.accepted.iter().fold(false, |matched, accepted| {
            matched | ct_eq(accepted, &digest)
        });
        if matched {
            Verdict::Valid
        } else {
            Verdict::Invalid
        }
    }
}

/// One audited (action, verdict): how many, and the last caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditCount {
    pub count: u64,
    pub last_peer: String,
    pub last_node_id: String,
    pub last_seen_ms: u64,
}

#[derive(Default)]
struct AuditState {
    last_logged: HashMap<(String, &'static str), Instant>,
    /// When the "table full" line was last logged.
    table_full_logged: Option<Instant>,
    counts: BTreeMap<(&'static str, Verdict), AuditCount>,
}

/// What to log for one audited control update.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum AuditLine {
    /// The `[security]` line for this caller and action.
    Log,
    /// The rate-limit table is full of recent callers, so this caller's
    /// line cannot be rate limited: one line says so instead, at most once
    /// per [`AUDIT_LOG_INTERVAL`]. The update is counted all the same.
    TableFull,
    /// Nothing: this caller and action were logged recently.
    Quiet,
}

/// A node's control-plane credentials and the audit of control updates
/// that lacked them.
#[derive(Default)]
pub struct ControlAuth {
    credentials: RwLock<ControlCredentials>,
    audit: Mutex<AuditState>,
}

impl ControlAuth {
    pub fn from_env() -> Self {
        Self::with_credentials(ControlCredentials::from_env())
    }

    pub fn with_credentials(credentials: ControlCredentials) -> Self {
        Self {
            credentials: RwLock::new(credentials),
            audit: Mutex::default(),
        }
    }

    /// Replace the credentials, whatever the environment holds (tests).
    #[cfg(test)]
    pub(crate) fn set_credentials(&self, credentials: ControlCredentials) {
        *self
            .credentials
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = credentials;
    }

    pub fn credentials(&self) -> ControlCredentials {
        self.credentials
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn check(&self, metadata: &MetadataMap) -> Verdict {
        self.credentials
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .check(metadata)
    }

    /// Count a control update `action` whose bearer was not valid. Returns
    /// what to log: its line the first time for its (peer, action), then at
    /// most once per [`AUDIT_LOG_INTERVAL`] (see [`AuditLine`]).
    pub fn record(
        &self,
        action: &'static str,
        verdict: Verdict,
        peer: Option<SocketAddr>,
        node_id: Option<&str>,
        now: Instant,
        now_ms: u64,
    ) -> AuditLine {
        let peer_label = peer.map_or_else(|| "unknown".to_owned(), |peer| peer.to_string());
        // The port changes with every connection: the host is the caller.
        let peer_key = peer.map_or_else(|| "unknown".to_owned(), |peer| peer.ip().to_string());
        let mut audit = self
            .audit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = audit.counts.entry((action, verdict)).or_default();
        count.count = count.count.saturating_add(1);
        count.last_peer = peer_label;
        count.last_node_id = node_id.unwrap_or_default().to_owned();
        count.last_seen_ms = now_ms;
        let key = (peer_key, action);
        if audit
            .last_logged
            .get(&key)
            .is_some_and(|logged| now.saturating_duration_since(*logged) < AUDIT_LOG_INTERVAL)
        {
            return AuditLine::Quiet;
        }
        if audit.last_logged.len() >= AUDIT_KEYS_MAX {
            audit
                .last_logged
                .retain(|_, logged| now.saturating_duration_since(*logged) < AUDIT_LOG_INTERVAL);
            if audit.last_logged.len() >= AUDIT_KEYS_MAX {
                // Still full of recent callers: the count goes on and a
                // flood of hosts never grows the table; one line says so.
                if audit.table_full_logged.is_some_and(|logged| {
                    now.saturating_duration_since(logged) < AUDIT_LOG_INTERVAL
                }) {
                    return AuditLine::Quiet;
                }
                audit.table_full_logged = Some(now);
                return AuditLine::TableFull;
            }
        }
        audit.last_logged.insert(key, now);
        AuditLine::Log
    }

    /// Every audited (action, verdict) with its count.
    pub fn audit_counts(&self) -> Vec<(&'static str, Verdict, AuditCount)> {
        self.audit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .counts
            .iter()
            .map(|((action, verdict), count)| (*action, *verdict, count.clone()))
            .collect()
    }

    /// The audit as Prometheus text.
    pub fn prometheus_text(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let _ = writeln!(
            out,
            "# HELP aarnn_control_unauthenticated_total Control updates (UpdateNetwork) without a valid bearer, by action and verdict (only retire is refused)."
        );
        let _ = writeln!(out, "# TYPE aarnn_control_unauthenticated_total counter");
        for (action, verdict, count) in self.audit_counts() {
            let _ = writeln!(
                out,
                "aarnn_control_unauthenticated_total{{action=\"{action}\",verdict=\"{}\"}} {}",
                verdict.label(),
                count.count
            );
        }
        let credentials = self.credentials();
        let _ = writeln!(
            out,
            "# HELP aarnn_control_bearer_configured Whether a control bearer is configured (1) or not (0)."
        );
        let _ = writeln!(out, "# TYPE aarnn_control_bearer_configured gauge");
        let _ = writeln!(
            out,
            "aarnn_control_bearer_configured {}",
            u8::from(credentials.configured())
        );
        out
    }
}

pub(crate) fn normalized(token: &str) -> Option<&str> {
    let token = token.trim();
    let token = token
        .strip_prefix("Bearer ")
        .or_else(|| token.strip_prefix("bearer "))
        .unwrap_or(token)
        .trim();
    (!token.is_empty()).then_some(token)
}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Constant-time equality of two digests.
pub(crate) fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    std::hint::black_box(a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y))) == 0
}

fn env_flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata(authorization: Option<&str>) -> MetadataMap {
        let mut metadata = MetadataMap::new();
        if let Some(value) = authorization {
            metadata.insert("authorization", value.parse().unwrap());
        }
        metadata
    }

    #[test]
    fn only_a_configured_bearer_is_valid() {
        let credentials = ControlCredentials::new(["Bearer orchestrator-token", "  "], false);
        assert!(credentials.configured());
        for (authorization, verdict) in [
            (Some("Bearer orchestrator-token"), Verdict::Valid),
            (Some("bearer orchestrator-token "), Verdict::Valid),
            (None, Verdict::Missing),
            (Some("Bearer other-token"), Verdict::Invalid),
            (Some("Bearer orchestrator-token-and-more"), Verdict::Invalid),
            (Some("Bearer orchestrator-toke"), Verdict::Invalid),
            (Some("Bearer "), Verdict::Invalid),
            (Some("Basic orchestrator-token"), Verdict::Invalid),
            (Some("orchestrator-token"), Verdict::Invalid),
        ] {
            assert_eq!(
                credentials.check(&metadata(authorization)),
                verdict,
                "{authorization:?}"
            );
        }
        // Either configured bearer is accepted.
        let both = ControlCredentials::new(["orchestrator-token", "management-token"], false);
        assert_eq!(
            both.check(&metadata(Some("Bearer management-token"))),
            Verdict::Valid
        );
        assert_eq!(
            both.check(&metadata(Some("Bearer orchestrator-token"))),
            Verdict::Valid
        );
        // A huge value is refused unread.
        let huge = format!("Bearer {}", "x".repeat(MAX_BEARER_BYTES));
        assert_eq!(credentials.check(&metadata(Some(&huge))), Verdict::Invalid);
    }

    #[test]
    fn without_a_configured_bearer_nothing_is_valid_even_on_a_trusted_network() {
        let credentials = ControlCredentials::new(Vec::<String>::new(), true);
        assert!(!credentials.configured() && credentials.trusted_network());
        for authorization in [None, Some("Bearer "), Some("Bearer anything")] {
            assert_eq!(
                credentials.check(&metadata(authorization)),
                Verdict::Unconfigured
            );
        }
        // The token is never kept: only its digest.
        let debug = format!("{:?}", ControlCredentials::new(["secret-token"], false));
        assert!(!debug.contains("secret-token"), "{debug}");
    }

    #[test]
    fn the_audit_logs_once_per_peer_and_action_every_ten_minutes_and_counts_all() {
        let auth = ControlAuth::default();
        let start = Instant::now();
        let peer = |port| Some(SocketAddr::from(([192, 0, 2, 30], port)));
        let other = Some(SocketAddr::from(([192, 0, 2, 31], 5000)));
        let record = |action, verdict, peer, node_id, now, now_ms| {
            auth.record(action, verdict, peer, node_id, now, now_ms)
        };
        assert_eq!(
            record("stop", Verdict::Missing, peer(40000), None, start, 1),
            AuditLine::Log
        );
        // Same host from another connection, same action: counted, quiet.
        assert_eq!(
            record(
                "stop",
                Verdict::Missing,
                peer(40001),
                Some("cpu-c"),
                start,
                2
            ),
            AuditLine::Quiet
        );
        assert_eq!(
            record(
                "stop",
                Verdict::Invalid,
                peer(40002),
                None,
                start + AUDIT_LOG_INTERVAL - Duration::from_secs(1),
                3
            ),
            AuditLine::Quiet
        );
        // Another action, another host: logged.
        assert_eq!(
            record("reset", Verdict::Missing, peer(40003), None, start, 4),
            AuditLine::Log
        );
        assert_eq!(
            record("stop", Verdict::Missing, other, None, start, 5),
            AuditLine::Log
        );
        // Ten minutes later: logged again.
        assert_eq!(
            record(
                "stop",
                Verdict::Missing,
                peer(40004),
                None,
                start + AUDIT_LOG_INTERVAL,
                6
            ),
            AuditLine::Log
        );
        let counts = auth.audit_counts();
        let stop_missing = counts
            .iter()
            .find(|(action, verdict, _)| *action == "stop" && *verdict == Verdict::Missing)
            .map(|(_, _, count)| count.clone())
            .unwrap();
        assert_eq!(stop_missing.count, 4);
        assert_eq!(stop_missing.last_peer, "192.0.2.30:40004");
        assert_eq!(stop_missing.last_seen_ms, 6);
        assert_eq!(counts.len(), 3, "{counts:?}");
        let text = auth.prometheus_text();
        assert!(
            text.contains(
                "aarnn_control_unauthenticated_total{action=\"stop\",verdict=\"missing\"} 4"
            ),
            "{text}"
        );
        assert!(text.contains("aarnn_control_bearer_configured 0"), "{text}");
    }

    #[test]
    fn a_flood_of_hosts_never_grows_the_rate_limit_table() {
        let auth = ControlAuth::default();
        let now = Instant::now();
        let host = |index: u32| {
            Some(SocketAddr::from((
                std::net::Ipv4Addr::from(0x0a00_0000 + index),
                1,
            )))
        };
        let mut lines = HashMap::<AuditLine, u32>::new();
        for index in 0..(AUDIT_KEYS_MAX as u32 + 10) {
            *lines
                .entry(auth.record("new", Verdict::Missing, host(index), None, now, 0))
                .or_default() += 1;
        }
        assert_eq!(lines[&AuditLine::Log], AUDIT_KEYS_MAX as u32);
        assert_eq!(
            lines[&AuditLine::TableFull],
            1,
            "one line says the table is full, not one per caller"
        );
        assert_eq!(lines[&AuditLine::Quiet], 9);
        // Ten minutes on, the table is freed and new callers log again.
        assert_eq!(
            auth.record(
                "new",
                Verdict::Missing,
                host(u32::MAX >> 8),
                None,
                now + AUDIT_LOG_INTERVAL,
                0
            ),
            AuditLine::Log
        );
        let audit = auth.audit.lock().unwrap();
        assert!(audit.last_logged.len() <= AUDIT_KEYS_MAX);
        assert_eq!(
            audit.counts[&("new", Verdict::Missing)].count,
            AUDIT_KEYS_MAX as u64 + 11,
            "every update is counted"
        );
    }
}
