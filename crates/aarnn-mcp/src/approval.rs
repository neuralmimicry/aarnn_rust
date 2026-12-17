// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Human approvals: signed, single-use, expiring tokens bound to one
//! operation.
//!
//! A person approves an operation in the web UI; the UI asks this module
//! to issue a token for the operation's hash (SHA-256 over the tool name,
//! the canonical arguments without approval fields, and the target
//! tenant). The agent passes the token back with the call. The verifier
//! checks the HMAC, the expiry, the operation hash, the session when the
//! token is session-bound, and that the token was not used before.
//!
//! Without `NM_AARNN_MCP_APPROVAL_KEY` (at least 32 bytes) every tool that
//! needs a human approval is refused (fail closed). Conductor's
//! `agent_approvals` (estate plan M2) will replace the local key once it
//! exists.

use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

/// Default life of an approval (estate plan: 15 minutes).
pub const DEFAULT_TTL_S: u64 = 15 * 60;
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
    exp: u64,
    /// The person who approved.
    by: String,
    /// Session the approval is limited to, if any.
    session: Option<String>,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum ApprovalError {
    #[error("human approvals are not configured on this server")]
    NotConfigured,
    #[error("this operation needs a person's approval; ask them to approve it in the AARNN web UI")]
    Missing,
    #[error("the approval token is not valid")]
    Invalid,
    #[error("the approval has expired")]
    Expired,
    #[error("the approval is for a different operation")]
    WrongOperation,
    #[error("the approval is for a different session")]
    WrongSession,
    #[error("the approval was already used")]
    AlreadyUsed,
}

/// A verified approval.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Approved {
    pub approval_id: String,
    pub approved_by: String,
}

/// Issues and verifies approval tokens.
pub struct ApprovalVerifier {
    key: Option<Vec<u8>>,
    consumed: Mutex<(HashSet<String>, VecDeque<String>)>,
}

impl std::fmt::Debug for ApprovalVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalVerifier")
            .field("configured", &self.key.is_some())
            .finish()
    }
}

fn now_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ApprovalVerifier {
    /// With a key of at least 32 bytes; shorter keys are treated as absent.
    pub fn new(key: Option<Vec<u8>>) -> Self {
        Self {
            key: key.filter(|k| k.len() >= 32),
            consumed: Mutex::new((HashSet::new(), VecDeque::new())),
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

    fn sign(&self, payload: &str) -> Option<String> {
        let mut mac = HmacSha256::new_from_slice(self.key.as_ref()?).ok()?;
        mac.update(payload.as_bytes());
        Some(hex::encode(mac.finalize().into_bytes()))
    }

    /// Issues a token for `op` (called by the UI when a person approves).
    pub fn issue(
        &self,
        op: &str,
        approved_by: &str,
        session: Option<&str>,
        ttl_s: u64,
    ) -> Result<String, ApprovalError> {
        let claims = Claims {
            id: format!(
                "apr-{}",
                &op_hash(
                    "approval",
                    &serde_json::json!([op, approved_by, now_s(), rand_nonce()]),
                    ""
                )[7..23]
            ),
            op: op.to_string(),
            exp: now_s() + ttl_s.max(1),
            by: approved_by.to_string(),
            session: session.map(str::to_string),
        };
        let payload = hex::encode(serde_json::to_vec(&claims).map_err(|_| ApprovalError::Invalid)?);
        let signature = self.sign(&payload).ok_or(ApprovalError::NotConfigured)?;
        Ok(format!("{payload}.{signature}"))
    }

    /// Verifies and consumes a token for `op`.
    pub fn verify(
        &self,
        token: Option<&str>,
        op: &str,
        session: Option<&str>,
    ) -> Result<Approved, ApprovalError> {
        if self.key.is_none() {
            return Err(ApprovalError::NotConfigured);
        }
        let token = token
            .filter(|t| !t.is_empty())
            .ok_or(ApprovalError::Missing)?;
        let (payload, signature) = token.split_once('.').ok_or(ApprovalError::Invalid)?;
        let expected = self.sign(payload).ok_or(ApprovalError::NotConfigured)?;
        // Constant-time comparison through the MAC API.
        let mut mac =
            HmacSha256::new_from_slice(self.key.as_ref().ok_or(ApprovalError::NotConfigured)?)
                .map_err(|_| ApprovalError::Invalid)?;
        mac.update(payload.as_bytes());
        let signature_bytes = hex::decode(signature).map_err(|_| ApprovalError::Invalid)?;
        if mac.verify_slice(&signature_bytes).is_err() || expected.len() != signature.len() {
            return Err(ApprovalError::Invalid);
        }
        let claims: Claims = hex::decode(payload)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(ApprovalError::Invalid)?;
        if claims.exp < now_s() {
            return Err(ApprovalError::Expired);
        }
        if claims.op != op {
            return Err(ApprovalError::WrongOperation);
        }
        if claims.session.is_some() && claims.session.as_deref() != session {
            return Err(ApprovalError::WrongSession);
        }
        let mut consumed = self.consumed.lock().unwrap_or_else(|p| p.into_inner());
        if !consumed.0.insert(claims.id.clone()) {
            return Err(ApprovalError::AlreadyUsed);
        }
        consumed.1.push_back(claims.id.clone());
        if consumed.1.len() > CONSUMED_LIMIT
            && let Some(old) = consumed.1.pop_front()
        {
            consumed.0.remove(&old);
        }
        Ok(Approved {
            approval_id: claims.id,
            approved_by: claims.by,
        })
    }
}

fn rand_nonce() -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(now_s());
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
        let token = v.issue(&op, "alice", Some("s1"), 60).unwrap();
        assert_eq!(
            v.verify(Some(&token), &op, Some("s2")),
            Err(ApprovalError::WrongSession)
        );
        assert!(v.verify(Some(&token), &op, Some("s1")).is_ok());
        assert_eq!(
            v.verify(Some(&token), &op, Some("s1")),
            Err(ApprovalError::AlreadyUsed)
        );
        let other = v.issue(&op, "alice", None, 60).unwrap();
        assert_eq!(
            v.verify(Some(&other), "sha256:other", None),
            Err(ApprovalError::WrongOperation)
        );
        let mut forged = v.issue(&op, "alice", None, 60).unwrap();
        forged.replace_range(0..2, "00");
        assert_eq!(
            v.verify(Some(&forged), &op, None),
            Err(ApprovalError::Invalid)
        );
        assert_eq!(v.verify(None, &op, None), Err(ApprovalError::Missing));
        let unconfigured = ApprovalVerifier::new(Some(b"short".to_vec()));
        assert_eq!(
            unconfigured.verify(Some(&token), &op, None),
            Err(ApprovalError::NotConfigured)
        );
    }
}
