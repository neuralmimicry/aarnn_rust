// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Who may use an FPAA gateway: the shared `service_access` contract.
//!
//! The mechanism is Gail's (`gail/src/trading_dashboard.rs`): the caller's
//! credential is forwarded to Customers' `/api/session`, and the session's
//! `service_access` map decides. The service name is `fpaa`; claims are
//! `fpaa:observe` (status), `fpaa:use` (leases and the sanctioned
//! operations) and `fpaa:control` (revoking any lease, emergency stop).
//! Only an explicit `fpaa` entry grants anything: there is no human
//! fallback, and service-account tokens need their own entry.
//!
//! A static token file (`dev_token`) exists for development only, and
//! `off` is accepted only on a loopback listener.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header::AUTHORIZATION};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The service key in `service_access`.
pub const SERVICE: &str = "fpaa";

const MAX_SESSION_BYTES: usize = 64 * 1024;
const MAX_TOKEN_BYTES: usize = 4096;
const CACHE_OK: Duration = Duration::from_secs(30);
const CACHE_DENIED: Duration = Duration::from_secs(5);
const CACHE_CAP: usize = 1024;

/// The `service_access` ladder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    None,
    Request,
    Observe,
    Use,
    Control,
}

impl Level {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "request" => Some(Self::Request),
            "observe" => Some(Self::Observe),
            "use" => Some(Self::Use),
            "control" => Some(Self::Control),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Request => "request",
            Self::Observe => "observe",
            Self::Use => "use",
            Self::Control => "control",
        }
    }
}

/// An authenticated caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    /// Customers' `user` (for a service account, its principal name).
    pub subject: String,
    /// `person`, `service_account`, `dev_token` or `anonymous`.
    pub identity_type: String,
    pub level: Level,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    /// No credential, or Customers does not accept it.
    Unauthenticated,
    /// Authenticated, but without the `fpaa` level needed.
    Forbidden,
    /// Customers could not be asked.
    Unavailable,
}

impl AuthError {
    pub fn status(self) -> StatusCode {
        match self {
            Self::Unauthenticated => StatusCode::UNAUTHORIZED,
            Self::Forbidden => StatusCode::FORBIDDEN,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Unauthenticated => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::Unavailable => "auth_unavailable",
        }
    }
}

/// One development token (stored hashed).
#[derive(Clone)]
pub struct DevToken {
    sha256: [u8; 32],
    pub subject: String,
    pub level: Level,
}

impl std::fmt::Debug for DevToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevToken")
            .field("subject", &self.subject)
            .field("level", &self.level)
            .finish_non_exhaustive()
    }
}

/// Parse a development token file: one `<token> [level] [subject]` per
/// line (`#` starts a comment; the level defaults to `use`). Tokens are
/// at least 16 characters.
pub fn parse_dev_tokens(text: &str) -> Result<Vec<DevToken>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let token = parts.next().unwrap_or("");
        if token.len() < 16 || token.len() > MAX_TOKEN_BYTES {
            return Err(format!(
                "token file line {}: a token must be 16-{MAX_TOKEN_BYTES} characters",
                i + 1
            ));
        }
        let level = match parts.next() {
            Some(l) => Level::parse(l)
                .ok_or_else(|| format!("token file line {}: unknown level {l:?}", i + 1))?,
            None => Level::Use,
        };
        let subject = parts
            .next()
            .map(str::to_string)
            .unwrap_or_else(|| format!("dev-token-{}", i + 1));
        out.push(DevToken {
            sha256: sha256(token.as_bytes()),
            subject,
            level,
        });
    }
    if out.is_empty() {
        return Err("token file holds no tokens".into());
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub enum AuthMode {
    /// Everyone is `control` (accepted only on a loopback listener).
    Off,
    /// Static tokens (development only).
    DevTokens(Vec<DevToken>),
    /// Customers' `/api/session` decides (the default).
    ServiceAccess {
        session_url: String,
        timeout: Duration,
    },
}

impl AuthMode {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::DevTokens(_) => "dev_token",
            Self::ServiceAccess { .. } => "service_access",
        }
    }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The bearer token of a request (bounded, printable).
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(AUTHORIZATION)?.to_str().ok()?;
    let token = value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))?
        .trim();
    (!token.is_empty()
        && token.len() <= MAX_TOKEN_BYTES
        && !token.chars().any(|c| c.is_control() || c == ' '))
    .then_some(token)
}

/// The `fpaa` level a Customers session grants. Only an explicit `fpaa`
/// entry counts. Flags (`can_control`, `can_use`, `can_observe`) decide
/// when present; otherwise `access_level` (or `level`) does.
pub fn principal_from_session(session: &Value) -> Result<Principal, AuthError> {
    if session.get("authenticated").and_then(Value::as_bool) != Some(true) {
        return Err(AuthError::Unauthenticated);
    }
    let subject = session
        .get("user")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|u| !u.is_empty() && u.len() <= 256 && !u.chars().any(char::is_control))
        .ok_or(AuthError::Unauthenticated)?
        .to_string();
    let identity_type = session
        .get("identity_type")
        .and_then(Value::as_str)
        .unwrap_or("person")
        .trim()
        .to_ascii_lowercase();
    let entry = match session.get("service_access") {
        Some(Value::Object(map)) => map
            .iter()
            .find(|(k, _)| k.trim().eq_ignore_ascii_case(SERVICE))
            .map(|(_, v)| v.clone()),
        Some(Value::Array(items)) => items
            .iter()
            .find(|v| {
                v.get("service_key")
                    .or_else(|| v.get("key"))
                    .and_then(Value::as_str)
                    .is_some_and(|k| k.trim().eq_ignore_ascii_case(SERVICE))
            })
            .cloned(),
        _ => None,
    };
    let level = match entry {
        Some(Value::String(level)) => Level::parse(&level).unwrap_or(Level::None),
        Some(Value::Object(map)) => {
            let named = map
                .get("access_level")
                .or_else(|| map.get("level"))
                .and_then(Value::as_str)
                .and_then(Level::parse)
                .unwrap_or(Level::None);
            let flag = |name: &str, implied: Level| match map.get(name).and_then(Value::as_bool) {
                Some(v) => v,
                None => named >= implied,
            };
            if flag("can_control", Level::Control) {
                Level::Control
            } else if flag("can_use", Level::Use) {
                Level::Use
            } else if flag("can_observe", Level::Observe) {
                Level::Observe
            } else {
                Level::None
            }
        }
        _ => Level::None,
    };
    Ok(Principal {
        subject,
        identity_type,
        level,
    })
}

type CacheEntry = (Instant, Result<Principal, AuthError>);

/// Checks credentials for the gateway.
pub struct Authenticator {
    mode: AuthMode,
    client: reqwest::Client,
    cache: Mutex<HashMap<[u8; 32], CacheEntry>>,
}

impl Authenticator {
    pub fn new(mode: AuthMode) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self {
            mode,
            client,
            cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn mode(&self) -> &AuthMode {
        &self.mode
    }

    /// The caller, if `required` is met.
    pub async fn authorize(
        &self,
        headers: &HeaderMap,
        required: Level,
    ) -> Result<Principal, AuthError> {
        let p = self.authenticate(headers).await?;
        if p.level >= required {
            Ok(p)
        } else {
            Err(AuthError::Forbidden)
        }
    }

    pub async fn authenticate(&self, headers: &HeaderMap) -> Result<Principal, AuthError> {
        match &self.mode {
            AuthMode::Off => Ok(Principal {
                subject: "anonymous".into(),
                identity_type: "anonymous".into(),
                level: Level::Control,
            }),
            AuthMode::DevTokens(tokens) => {
                let token = bearer(headers).ok_or(AuthError::Unauthenticated)?;
                let h = sha256(token.as_bytes());
                tokens
                    .iter()
                    .find(|t| ct_eq(&t.sha256, &h))
                    .map(|t| Principal {
                        subject: t.subject.clone(),
                        identity_type: "dev_token".into(),
                        level: t.level,
                    })
                    .ok_or(AuthError::Unauthenticated)
            }
            AuthMode::ServiceAccess {
                session_url,
                timeout,
            } => {
                let token = bearer(headers).ok_or(AuthError::Unauthenticated)?;
                let key = sha256(token.as_bytes());
                if let Some(hit) = self.cached(&key) {
                    return hit;
                }
                let result = self.ask_customers(session_url, *timeout, token).await;
                self.remember(key, &result);
                result
            }
        }
    }

    fn cached(&self, key: &[u8; 32]) -> Option<Result<Principal, AuthError>> {
        let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache
            .get(key)
            .filter(|(until, _)| Instant::now() < *until)
            .map(|(_, r)| r.clone())
    }

    fn remember(&self, key: [u8; 32], result: &Result<Principal, AuthError>) {
        let ttl = match result {
            Ok(_) => CACHE_OK,
            Err(AuthError::Unauthenticated | AuthError::Forbidden) => CACHE_DENIED,
            // Customers was down: ask again next time.
            Err(AuthError::Unavailable) => return,
        };
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= CACHE_CAP {
            let now = Instant::now();
            cache.retain(|_, (until, _)| *until > now);
            if cache.len() >= CACHE_CAP {
                cache.clear();
            }
        }
        cache.insert(key, (Instant::now() + ttl, result.clone()));
    }

    async fn ask_customers(
        &self,
        session_url: &str,
        timeout: Duration,
        token: &str,
    ) -> Result<Principal, AuthError> {
        let request = async {
            let response = self
                .client
                .get(session_url)
                .header("Accept", "application/json")
                .header(AUTHORIZATION, format!("Bearer {token}"))
                .send()
                .await
                .map_err(|_| AuthError::Unavailable)?;
            if matches!(
                response.status(),
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
            ) {
                return Err(AuthError::Unauthenticated);
            }
            if response.status() != StatusCode::OK
                || response
                    .content_length()
                    .is_some_and(|n| n > MAX_SESSION_BYTES as u64)
            {
                return Err(AuthError::Unavailable);
            }
            read_bounded(response, MAX_SESSION_BYTES)
                .await
                .ok_or(AuthError::Unavailable)
        };
        let bytes = tokio::time::timeout(timeout, request)
            .await
            .map_err(|_| AuthError::Unavailable)??;
        let session: Value = serde_json::from_slice(&bytes).map_err(|_| AuthError::Unavailable)?;
        principal_from_session(&session)
    }
}

/// A response body of at most `cap` bytes (`None` when larger or broken).
pub async fn read_bounded(mut response: reqwest::Response, cap: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if out.len() + chunk.len() > cap {
            return None;
        }
        out.extend_from_slice(&chunk);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_an_explicit_fpaa_entry_grants() {
        let p = principal_from_session(&json!({
            "authenticated": true, "user": "svc-aarnn-cpu-b", "identity_type": "service_account",
            "service_access": {"fpaa": {"access_level": "use", "can_observe": true, "can_use": true, "can_control": false}}
        }))
        .unwrap();
        assert_eq!(p.level, Level::Use);
        assert_eq!(p.identity_type, "service_account");
        // Other services grant nothing here, even control.
        let p = principal_from_session(&json!({
            "authenticated": true, "user": "svc", "identity_type": "service_account",
            "service_access": {"aarnn": {"access_level": "control"}, "ames": "control"}
        }))
        .unwrap();
        assert_eq!(p.level, Level::None);
        // A false flag beside a stronger named level does not grant it.
        let p = principal_from_session(&json!({
            "authenticated": true, "user": "u",
            "service_access": {"fpaa": {"access_level": "control", "can_control": false}}
        }))
        .unwrap();
        assert_eq!(p.level, Level::Use);
        // Array form and a direct string level.
        let p = principal_from_session(&json!({
            "authenticated": true, "user": "u",
            "service_access": [{"service_key": "FPAA", "access_level": "observe"}]
        }))
        .unwrap();
        assert_eq!(p.level, Level::Observe);
        let p = principal_from_session(&json!({
            "authenticated": true, "user": "u", "service_access": {"fpaa": "control"}
        }))
        .unwrap();
        assert_eq!(p.level, Level::Control);
        assert_eq!(
            principal_from_session(&json!({"authenticated": false, "user": null})),
            Err(AuthError::Unauthenticated)
        );
        assert_eq!(
            principal_from_session(&json!({"authenticated": true, "user": ""})),
            Err(AuthError::Unauthenticated)
        );
    }

    #[test]
    fn dev_token_file_parses_and_rejects_short_tokens() {
        let t = parse_dev_tokens(
            "# dev\nnode-token-aaaaaaaaaaaa use node-a\nobserver-token-bbbbbbbb observe\n",
        )
        .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].subject, "node-a");
        assert_eq!(t[1].level, Level::Observe);
        assert!(parse_dev_tokens("short").is_err());
        assert!(parse_dev_tokens("aaaaaaaaaaaaaaaaaaaa godlike").is_err());
        assert!(parse_dev_tokens("\n# nothing\n").is_err());
        assert!(!format!("{:?}", t[0]).contains("node-token"));
    }

    #[test]
    fn bearer_is_bounded_and_printable() {
        let mut h = HeaderMap::new();
        assert_eq!(bearer(&h), None);
        h.insert(AUTHORIZATION, "Bearer abc".parse().unwrap());
        assert_eq!(bearer(&h), Some("abc"));
        h.insert(AUTHORIZATION, "Basic abc".parse().unwrap());
        assert_eq!(bearer(&h), None);
        h.insert(AUTHORIZATION, "Bearer ".parse().unwrap());
        assert_eq!(bearer(&h), None);
    }
}
