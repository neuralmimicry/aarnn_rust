// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Human approvals: signed, single-use, expiring tokens bound to one
//! operation and one session.
//!
//! A person approves an operation in the web UI; the UI asks this module
//! to issue a token for the operation's hash (SHA-256 over the tool name,
//! the canonical arguments without approval fields, and the target
//! tenant) and for the session the approved call will come from. The agent
//! passes the token back with the call. The verifier checks the HMAC, the
//! expiry, the operation hash, the session, that the call comes from the
//! person who approved (the same authenticated principal), and that the
//! token was not used before.
//!
//! Sessions are issued by the server, never chosen by the client: the MCP
//! session id from `initialize` (the transport only routes ids it issued,
//! and the web UI binds each to the principal that opened it), a session
//! the web UI issues for a forwarding stdio server, or the person's own
//! chat session.
//!
//! A token is reserved while the approved operation runs and consumed only
//! when the operation succeeds, so a call that fails (for example because
//! the estimate changed) leaves the approval usable. The used-token set
//! lives in memory, so tokens issued before this process started are
//! refused: a restart cannot make a used approval usable again.
//!
//! Known limits until Conductor's `agent_approvals` (estate plan M2): the
//! used-token set is per process, so with several replicas sharing one
//! key a token could be used once on each replica within its life (at
//! most 15 minutes, 5 by default); and restarts are detected with the
//! wall clock, so a clock stepped back across a restart could let a token
//! issued just before it pass the issued-before-restart check (it still
//! expires and is single use within the process).
//!
//! Without `NM_AARNN_MCP_APPROVAL_KEY` (at least 32 bytes) every tool that
//! needs a human approval is refused (fail closed). Conductor's
//! `agent_approvals` (estate plan M2) will replace the local key once it
//! exists.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

/// Default life of an approval: long enough to switch from the approval
/// to the agent, short enough to be fresh.
pub const DEFAULT_TTL_S: u64 = 5 * 60;
/// Longest life an approval can be issued with.
pub const MAX_TTL_S: u64 = 15 * 60;
/// Used approvals remembered at once (they are dropped when they expire).
const CONSUMED_LIMIT: usize = 65_536;

/// Fields that never take part in the operation hash.
const EXCLUDED: &[&str] = &["approval_token", "idempotency_key"];

/// `sha256:<hex>` of the operation.
pub fn op_hash(tool: &str, args: &Value, tenant: &str) -> String {
    let mut args = args.clone();
    if let Some(map) = args.as_object_mut() {
        for key in EXCLUDED {
            map.remove(*key);
        }
    }
    let canonical = aarnn_experiment::campaign::canonical_json(&serde_json::json!({
        "tool": tool,
        "args": args,
        "tenant": tenant,
    }));
    format!(
        "sha256:{}",
        hex::encode(Sha256::digest(canonical.as_bytes()))
    )
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Claims {
    id: String,
    op: String,
    /// Issued at, milliseconds since the epoch.
    iat_ms: u64,
    exp: u64,
    /// The person who approved.
    by: String,
    /// The session the approved call must come from.
    session: String,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ApprovalError {
    #[error("human approvals are not configured on this server")]
    NotConfigured,
    /// No token: the person approves in the web UI for `session`, the
    /// session this call came from.
    #[error(
        "this operation needs a person's approval; ask them to approve it in the AARNN web UI for session `{}`",
        .session.as_deref().unwrap_or("(none)")
    )]
    Missing { session: Option<String> },
    #[error("the approval token is not valid")]
    Invalid,
    #[error("the approval has expired")]
    Expired,
    #[error("the approval was given before the server restarted; approve it again")]
    IssuedBeforeRestart,
    #[error("the approval is for a different operation")]
    WrongOperation,
    #[error("the approval is for a different session")]
    WrongSession,
    /// The call does not come from the person who approved.
    #[error("the approval was given by a different account")]
    WrongPrincipal,
    #[error("the approval was already used")]
    AlreadyUsed,
    #[error("too many approvals are outstanding; try again in a few minutes")]
    Overloaded,
}

/// A verified approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Approved {
    pub approval_id: String,
    pub approved_by: String,
}

#[derive(Debug, Default)]
struct Used {
    /// Consumed approval ids and when they expire (seconds).
    consumed: HashMap<String, u64>,
    /// Approvals reserved by an operation that is still running.
    in_flight: HashSet<String>,
}

/// Issues and verifies approval tokens.
pub struct ApprovalVerifier {
    key: Option<Vec<u8>>,
    started_ms: u64,
    used: Mutex<Used>,
}

impl std::fmt::Debug for ApprovalVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalVerifier")
            .field("configured", &self.key.is_some())
            .finish()
    }
}

/// An approval held by an operation that is running. Dropping it releases
/// the approval for another try; [`Reservation::commit`] consumes it.
#[derive(Debug)]
pub struct Reservation<'a> {
    verifier: &'a ApprovalVerifier,
    exp: u64,
    approved: Approved,
    done: bool,
}

impl Reservation<'_> {
    pub fn approved(&self) -> &Approved {
        &self.approved
    }

    /// The operation succeeded: the approval can never be used again.
    pub fn commit(mut self) -> Approved {
        let mut used = self.verifier.lock();
        used.in_flight.remove(&self.approved.approval_id);
        used.consumed
            .insert(self.approved.approval_id.clone(), self.exp);
        self.done = true;
        self.approved.clone()
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.verifier
                .lock()
                .in_flight
                .remove(&self.approved.approval_id);
        }
    }
}

fn now_s() -> u64 {
    now_ms() / 1000
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Session ids approvals can be bound to.
pub fn valid_session(session: &str) -> bool {
    (1..=128).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

impl ApprovalVerifier {
    /// With a key of at least 32 bytes; shorter keys are treated as absent.
    pub fn new(key: Option<Vec<u8>>) -> Self {
        Self {
            key: key.filter(|k| k.len() >= 32),
            started_ms: now_ms(),
            used: Mutex::new(Used::default()),
        }
    }

    /// From `NM_AARNN_MCP_APPROVAL_KEY` or the file named by
    /// `NM_AARNN_MCP_APPROVAL_KEY_FILE`.
    pub fn from_env() -> Self {
        let key = std::env::var("NM_AARNN_MCP_APPROVAL_KEY_FILE")
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).trim().as_bytes().to_vec())
            .or_else(|| {
                std::env::var("NM_AARNN_MCP_APPROVAL_KEY")
                    .ok()
                    .map(|k| k.into_bytes())
            });
        Self::new(key)
    }

    pub fn configured(&self) -> bool {
        self.key.is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Used> {
        self.used.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn sign(&self, payload: &str) -> Option<String> {
        let mut mac = HmacSha256::new_from_slice(self.key.as_ref()?).ok()?;
        mac.update(payload.as_bytes());
        Some(hex::encode(mac.finalize().into_bytes()))
    }

    /// Issues a token for `op`, usable only from `session` (called by the
    /// UI when a person approves). `ttl_s` is capped at [`MAX_TTL_S`].
    pub fn issue(
        &self,
        op: &str,
        approved_by: &str,
        session: &str,
        ttl_s: u64,
    ) -> Result<String, ApprovalError> {
        if !valid_session(session) {
            return Err(ApprovalError::WrongSession);
        }
        let iat_ms = now_ms();
        let claims = Claims {
            id: format!(
                "apr-{}",
                &op_hash(
                    "approval",
                    &serde_json::json!([op, approved_by, session, iat_ms, rand_nonce()]),
                    ""
                )[7..23]
            ),
            op: op.to_string(),
            iat_ms,
            exp: iat_ms / 1000 + ttl_s.clamp(1, MAX_TTL_S),
            by: approved_by.to_string(),
            session: session.to_string(),
        };
        let payload = hex::encode(serde_json::to_vec(&claims).map_err(|_| ApprovalError::Invalid)?);
        let signature = self.sign(&payload).ok_or(ApprovalError::NotConfigured)?;
        Ok(format!("{payload}.{signature}"))
    }

    /// Checks a token without touching the used set.
    fn check(
        &self,
        token: Option<&str>,
        op: &str,
        session: Option<&str>,
        principal: &str,
    ) -> Result<Claims, ApprovalError> {
        let key = self.key.as_ref().ok_or(ApprovalError::NotConfigured)?;
        let token = token
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ApprovalError::Missing {
                session: session.map(str::to_string),
            })?;
        let (payload, signature) = token.split_once('.').ok_or(ApprovalError::Invalid)?;
        // Constant-time comparison through the MAC API.
        let mut mac = HmacSha256::new_from_slice(key).map_err(|_| ApprovalError::Invalid)?;
        mac.update(payload.as_bytes());
        let signature_bytes = hex::decode(signature).map_err(|_| ApprovalError::Invalid)?;
        if mac.verify_slice(&signature_bytes).is_err() {
            return Err(ApprovalError::Invalid);
        }
        let claims: Claims = hex::decode(payload)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(ApprovalError::Invalid)?;
        if claims.exp < now_s() {
            return Err(ApprovalError::Expired);
        }
        if claims.iat_ms < self.started_ms {
            return Err(ApprovalError::IssuedBeforeRestart);
        }
        if claims.op != op {
            return Err(ApprovalError::WrongOperation);
        }
        if session != Some(claims.session.as_str()) {
            return Err(ApprovalError::WrongSession);
        }
        if claims.by != principal {
            return Err(ApprovalError::WrongPrincipal);
        }
        Ok(claims)
    }

    /// Verifies a token for `op` from `session` of `principal` (who must be
    /// the person who approved) and holds it for the operation. Commit the
    /// reservation when the operation succeeded; dropping it lets the
    /// person's approval be used for another try.
    pub fn reserve(
        &self,
        token: Option<&str>,
        op: &str,
        session: Option<&str>,
        principal: &str,
    ) -> Result<Reservation<'_>, ApprovalError> {
        let claims = self.check(token, op, session, principal)?;
        let mut used = self.lock();
        if used.consumed.contains_key(&claims.id) || used.in_flight.contains(&claims.id) {
            return Err(ApprovalError::AlreadyUsed);
        }
        if used.consumed.len() >= CONSUMED_LIMIT {
            let now = now_s();
            used.consumed.retain(|_, exp| *exp >= now);
            if used.consumed.len() >= CONSUMED_LIMIT {
                // Never forget an unexpired approval: refuse instead.
                return Err(ApprovalError::Overloaded);
            }
        }
        used.in_flight.insert(claims.id.clone());
        Ok(Reservation {
            verifier: self,
            exp: claims.exp,
            approved: Approved {
                approval_id: claims.id,
                approved_by: claims.by,
            },
            done: false,
        })
    }

    /// Verifies and consumes a token for `op` at once.
    pub fn verify(
        &self,
        token: Option<&str>,
        op: &str,
        session: Option<&str>,
        principal: &str,
    ) -> Result<Approved, ApprovalError> {
        Ok(self.reserve(token, op, session, principal)?.commit())
    }
}

fn rand_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(now_ms());
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn verifier() -> ApprovalVerifier {
        ApprovalVerifier::new(Some(vec![7u8; 32]))
    }

    #[test]
    fn tokens_are_bound_single_use_and_fail_closed() {
        let v = verifier();
        let op = op_hash(
            "experiment_submit",
            &json!({"spec": 1, "approval_token": "x"}),
            "alice",
        );
        assert_eq!(
            op,
            op_hash("experiment_submit", &json!({"spec": 1}), "alice")
        );
        assert_ne!(op, op_hash("experiment_submit", &json!({"spec": 1}), "bob"));
        let token = v.issue(&op, "alice", "s1", 60).unwrap();
        assert_eq!(
            v.verify(Some(&token), &op, Some("s2"), "alice"),
            Err(ApprovalError::WrongSession)
        );
        assert_eq!(
            v.verify(Some(&token), &op, None, "alice"),
            Err(ApprovalError::WrongSession),
            "a session-bound approval needs that session"
        );
        assert_eq!(
            v.verify(Some(&token), &op, Some("s1"), "mallory"),
            Err(ApprovalError::WrongPrincipal),
            "only the person who approved can use the approval"
        );
        assert!(v.verify(Some(&token), &op, Some("s1"), "alice").is_ok());
        assert_eq!(
            v.verify(Some(&token), &op, Some("s1"), "alice"),
            Err(ApprovalError::AlreadyUsed)
        );
        assert_eq!(
            v.issue(&op, "alice", "", 60),
            Err(ApprovalError::WrongSession),
            "every approval is bound to a session"
        );
        let other = v.issue(&op, "alice", "s1", 60).unwrap();
        assert_eq!(
            v.verify(Some(&other), "sha256:other", Some("s1"), "alice"),
            Err(ApprovalError::WrongOperation)
        );
        let mut forged = v.issue(&op, "alice", "s1", 60).unwrap();
        forged.replace_range(0..2, "00");
        assert_eq!(
            v.verify(Some(&forged), &op, Some("s1"), "alice"),
            Err(ApprovalError::Invalid)
        );
        let missing = v.verify(None, &op, Some("s1"), "alice").unwrap_err();
        assert_eq!(
            missing,
            ApprovalError::Missing {
                session: Some("s1".into())
            }
        );
        assert!(
            missing.to_string().contains("session `s1`"),
            "the refusal names the session to approve for"
        );
        let unconfigured = ApprovalVerifier::new(Some(b"short".to_vec()));
        assert_eq!(
            unconfigured.verify(Some(&token), &op, Some("s1"), "alice"),
            Err(ApprovalError::NotConfigured)
        );
    }

    /// Review finding 5: an approval is consumed only when the operation
    /// it approved succeeds, and only once even while it runs.
    #[test]
    fn approvals_are_consumed_only_when_the_operation_succeeds() {
        let v = verifier();
        let op = op_hash("experiment_submit", &json!({"spec": 2}), "alice");
        let token = v.issue(&op, "alice", "s1", 60).unwrap();
        {
            let held = v.reserve(Some(&token), &op, Some("s1"), "alice").unwrap();
            assert_eq!(
                v.reserve(Some(&token), &op, Some("s1"), "alice").err(),
                Some(ApprovalError::AlreadyUsed),
                "a reserved approval cannot be used twice at once"
            );
            drop(held);
        }
        // The first try failed and dropped its reservation: usable again.
        let held = v.reserve(Some(&token), &op, Some("s1"), "alice").unwrap();
        let approved = held.commit();
        assert!(approved.approval_id.starts_with("apr-"));
        assert_eq!(
            v.reserve(Some(&token), &op, Some("s1"), "alice").err(),
            Some(ApprovalError::AlreadyUsed)
        );
    }

    /// Review finding 10: the used set is in memory, so a restart refuses
    /// approvals issued before it instead of accepting a replay.
    #[test]
    fn approvals_from_before_a_restart_are_refused() {
        let before = verifier();
        let op = op_hash("runs_admin_cancel", &json!({"experiment_id": "e"}), "bob");
        let token = before.issue(&op, "admin", "s1", 60).unwrap();
        assert!(
            before
                .verify(Some(&token), &op, Some("s1"), "admin")
                .is_ok()
        );
        std::thread::sleep(std::time::Duration::from_millis(3));
        let restarted = verifier();
        assert_eq!(
            restarted.verify(Some(&token), &op, Some("s1"), "admin"),
            Err(ApprovalError::IssuedBeforeRestart)
        );
        assert!(
            v_ttl_is_capped(&restarted, &op),
            "issued approvals live at most MAX_TTL_S"
        );
    }

    fn v_ttl_is_capped(v: &ApprovalVerifier, op: &str) -> bool {
        let token = v.issue(op, "admin", "s1", 24 * 3600).unwrap();
        let payload = token.split_once('.').unwrap().0;
        let claims: Claims = serde_json::from_slice(&hex::decode(payload).unwrap()).unwrap();
        claims.exp <= claims.iat_ms / 1000 + MAX_TTL_S
    }
}
