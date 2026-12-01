// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use anyhow::Context;
use reqwest::{Client, Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralSessionResponse {
    pub authenticated: bool,
    pub user: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    pub email: Option<String>,
    #[serde(default)]
    pub active_team: Option<Value>,
    pub team_count: Option<i64>,
    pub pending_invitation_count: Option<i64>,
    pub is_admin: Option<bool>,
    #[serde(default)]
    pub service_access: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralLoginResponse {
    pub status: Option<String>,
    pub user: Option<String>,
    pub role: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    pub email: Option<String>,
    #[serde(default)]
    pub active_team: Option<Value>,
    pub team_count: Option<i64>,
    pub pending_invitation_count: Option<i64>,
    pub is_admin: Option<bool>,
    #[serde(default)]
    pub service_access: Value,
    pub sso_token: Option<String>,
    pub sso_expires_in: Option<i64>,
    pub access_token: Option<String>,
    pub access_expires_at: Option<String>,
    pub error: Option<String>,
    pub details: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralTokenSnapshot {
    pub balance: i64,
    pub tokens: i64,
    pub paid_balance: i64,
    pub free_balance: i64,
    pub available: i64,
    pub reserved: i64,
    pub in_use: i64,
    pub last_topup_tokens: i64,
    pub capacity: i64,
    pub display_capacity: i64,
    pub low_threshold: i64,
    pub status: String,
    pub last_topup_at: Option<String>,
    pub updated_at: Option<String>,
    pub spent_total: i64,
    pub cashout_total: i64,
    pub shortfall_total: i64,
    pub free_grant_total: i64,
    pub scope: Option<String>,
    pub identity: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralTokenLedgerEntry {
    pub ts: Option<String>,
    #[serde(rename = "type")]
    pub entry_type: String,
    pub user: Option<String>,
    pub delta: i64,
    pub balance_after: i64,
    #[serde(default)]
    pub meta: Value,
    #[serde(default)]
    pub shortfall: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralTokenLedgerResponse {
    #[serde(default)]
    pub entries: Vec<CentralTokenLedgerEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct CentralTokenActionResponse {
    pub message: Option<String>,
    pub error: Option<String>,
    pub details: Option<String>,
    pub requested: Option<i64>,
    pub used: Option<i64>,
    pub shortfall: Option<i64>,
    pub entry: Option<CentralTokenLedgerEntry>,
    #[serde(flatten)]
    pub snapshot: CentralTokenSnapshot,
}

#[derive(Clone, Debug)]
pub struct CentralAuthClient {
    api: SharedApiClient,
    session_cache: Option<Arc<SessionCache>>,
}

/// Upper bound on cached bearer sessions. Callers are a handful of service
/// accounts plus signed-in users; past the bound new tokens are simply not
/// cached, so a flood of distinct tokens cannot grow memory.
const SESSION_CACHE_MAX_ENTRIES: usize = 4_096;

/// Short-lived cache of authenticated `/api/session` answers.
///
/// Every bearer request to the AARNN gateway used to call the shared auth
/// service synchronously. Service accounts (the Webots robot, Gail's mirror)
/// send several requests a second, so the auth service queued them and the
/// gateway answered after seconds or with `authentication_service_unavailable`.
/// Only authenticated answers are cached, keyed by a SHA-256 of the token so
/// the map never holds raw credentials. A revoked token or changed grant
/// takes effect after at most `ttl`.
#[derive(Debug)]
struct SessionCache {
    ttl: Duration,
    entries: Mutex<HashMap<[u8; 32], (Instant, CentralSessionResponse)>>,
}

impl SessionCache {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn key(access_token: &str) -> [u8; 32] {
        Sha256::digest(access_token.trim().as_bytes()).into()
    }

    fn get(&self, key: &[u8; 32], now: Instant) -> Option<CentralSessionResponse> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        match entries.get(key) {
            Some((expires_at, session)) if *expires_at > now => Some(session.clone()),
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    fn insert(&self, key: [u8; 32], session: &CentralSessionResponse, now: Instant) {
        if !session.authenticated {
            return;
        }
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if entries.len() >= SESSION_CACHE_MAX_ENTRIES && !entries.contains_key(&key) {
            entries.retain(|_, (expires_at, _)| *expires_at > now);
            if entries.len() >= SESSION_CACHE_MAX_ENTRIES {
                return;
            }
        }
        entries.insert(key, (now + self.ttl, session.clone()));
    }
}

#[derive(Clone, Debug)]
pub struct CentralTokenClient {
    api: SharedApiClient,
}

#[derive(Clone, Debug)]
struct SharedApiClient {
    base_url: String,
    client: Client,
    service_label: &'static str,
}

#[derive(Clone, Debug)]
pub struct CentralApiError {
    pub status: Option<u16>,
    pub message: String,
    pub payload: Value,
}

impl CentralApiError {
    fn from_response(status: StatusCode, payload: Value, service_label: &str) -> Self {
        let message = payload
            .get("details")
            .and_then(Value::as_str)
            .or_else(|| payload.get("error").and_then(Value::as_str))
            .map(str::to_string)
            .unwrap_or_else(|| {
                format!(
                    "{service_label} request failed with HTTP {}",
                    status.as_u16()
                )
            });
        Self {
            status: Some(status.as_u16()),
            message,
            payload,
        }
    }

    fn from_client_error(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            payload: json!({}),
        }
    }
}

impl fmt::Display for CentralApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for CentralApiError {}

impl SharedApiClient {
    fn new(
        base_url: impl Into<String>,
        timeout: Duration,
        service_label: &'static str,
    ) -> anyhow::Result<Self> {
        let client = Client::builder()
            .timeout(timeout)
            .build()
            .with_context(|| format!("failed to build {service_label} client"))?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            client,
            service_label,
        })
    }

    fn configured(&self) -> bool {
        !self.base_url.is_empty()
    }

    async fn request_json<B: Serialize, T: for<'de> Deserialize<'de>>(
        &self,
        method: Method,
        path: &str,
        body: Option<&B>,
        bearer_token: Option<&str>,
    ) -> Result<T, CentralApiError> {
        if !self.configured() {
            return Err(CentralApiError::from_client_error(format!(
                "{} client is not configured",
                self.service_label
            )));
        }
        let mut request = self
            .client
            .request(method, format!("{}{}", self.base_url, path))
            .header("Accept", "application/json");
        if let Some(token) = bearer_token
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request.send().await.map_err(|err| {
            CentralApiError::from_client_error(format!("{}: {}", self.service_label, err))
        })?;
        decode_response(response, self.service_label).await
    }
}

impl CentralAuthClient {
    pub fn new(base_url: impl Into<String>, timeout: Duration) -> anyhow::Result<Self> {
        Ok(Self {
            api: SharedApiClient::new(base_url, timeout, "central auth")?,
            session_cache: None,
        })
    }

    /// Cache authenticated session answers for `ttl` (see [`SessionCache`]).
    /// A zero `ttl` keeps every request uncached.
    pub fn with_session_cache_ttl(mut self, ttl: Duration) -> Self {
        self.session_cache = (!ttl.is_zero()).then(|| Arc::new(SessionCache::new(ttl)));
        self
    }

    pub fn configured(&self) -> bool {
        self.api.configured()
    }

    pub async fn session(
        &self,
        access_token: &str,
    ) -> Result<CentralSessionResponse, CentralApiError> {
        let cache_key = self
            .session_cache
            .as_ref()
            .map(|_| SessionCache::key(access_token));
        if let (Some(cache), Some(key)) = (self.session_cache.as_ref(), cache_key.as_ref()) {
            if let Some(session) = cache.get(key, Instant::now()) {
                return Ok(session);
            }
        }
        let session: CentralSessionResponse = self
            .api
            .request_json(
                Method::GET,
                "/api/session",
                None::<&Value>,
                Some(access_token),
            )
            .await?;
        if let (Some(cache), Some(key)) = (self.session_cache.as_ref(), cache_key) {
            cache.insert(key, &session, Instant::now());
        }
        Ok(session)
    }

    pub async fn login(
        &self,
        username: &str,
        password: &str,
    ) -> Result<CentralLoginResponse, CentralApiError> {
        self.api
            .request_json(
                Method::POST,
                "/api/login",
                Some(&json!({
                    "username": username.trim(),
                    "password": password,
                })),
                None,
            )
            .await
    }

    pub async fn oidc_exchange(
        &self,
        id_token: &str,
        access_token: Option<&str>,
    ) -> Result<CentralLoginResponse, CentralApiError> {
        self.api
            .request_json(
                Method::POST,
                "/api/oidc/exchange",
                Some(&json!({
                    "id_token": id_token,
                    "access_token": access_token.unwrap_or(""),
                })),
                None,
            )
            .await
    }
}

impl CentralTokenClient {
    pub fn new(base_url: impl Into<String>, timeout: Duration) -> anyhow::Result<Self> {
        Ok(Self {
            api: SharedApiClient::new(base_url, timeout, "billing api")?,
        })
    }

    pub fn configured(&self) -> bool {
        self.api.configured()
    }

    pub async fn token_snapshot(
        &self,
        access_token: &str,
    ) -> Result<CentralTokenSnapshot, CentralApiError> {
        self.api
            .request_json(
                Method::GET,
                "/api/tokens",
                None::<&Value>,
                Some(access_token),
            )
            .await
    }

    pub async fn token_ledger(
        &self,
        access_token: &str,
        limit: usize,
    ) -> Result<CentralTokenLedgerResponse, CentralApiError> {
        self.api
            .request_json(
                Method::GET,
                &format!("/api/tokens/ledger?limit={}", limit.max(1)),
                None::<&Value>,
                Some(access_token),
            )
            .await
    }

    pub async fn debit_tokens(
        &self,
        access_token: &str,
        amount: i64,
        request_id: &str,
        meta: Value,
    ) -> Result<CentralTokenActionResponse, CentralApiError> {
        self.api
            .request_json(
                Method::POST,
                "/api/tokens",
                Some(&json!({
                    "action": "debit",
                    "token_amount": amount,
                    "request_id": request_id,
                    "source": meta.get("source").and_then(Value::as_str).unwrap_or("aarnn"),
                    "note": meta.get("note").and_then(Value::as_str),
                    "operation": meta.get("operation").and_then(Value::as_str),
                    "workspace_id": meta.get("workspace_id").and_then(Value::as_str),
                })),
                Some(access_token),
            )
            .await
    }

    pub async fn refund_tokens(
        &self,
        access_token: &str,
        amount: i64,
        request_id: &str,
        meta: Value,
    ) -> Result<CentralTokenActionResponse, CentralApiError> {
        self.api
            .request_json(
                Method::POST,
                "/api/tokens",
                Some(&json!({
                    "action": "refund",
                    "token_amount": amount,
                    "request_id": request_id,
                    "source": meta.get("source").and_then(Value::as_str).unwrap_or("aarnn"),
                    "note": meta.get("note").and_then(Value::as_str),
                    "operation": meta.get("operation").and_then(Value::as_str),
                    "workspace_id": meta.get("workspace_id").and_then(Value::as_str),
                })),
                Some(access_token),
            )
            .await
    }
}

async fn decode_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
    service_label: &str,
) -> Result<T, CentralApiError> {
    let status = response.status();
    let payload = response.json::<Value>().await.unwrap_or_else(|_| json!({}));
    if !status.is_success() {
        return Err(CentralApiError::from_response(
            status,
            payload,
            service_label,
        ));
    }
    serde_json::from_value(payload)
        .map_err(|err| CentralApiError::from_client_error(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(user: &str, authenticated: bool) -> CentralSessionResponse {
        CentralSessionResponse {
            authenticated,
            user: Some(user.to_string()),
            ..CentralSessionResponse::default()
        }
    }

    #[test]
    fn session_cache_returns_authenticated_answers_until_they_expire() {
        let cache = SessionCache::new(Duration::from_secs(30));
        let now = Instant::now();
        let key = SessionCache::key("token-a");
        cache.insert(key, &session("webots", true), now);
        let hit = cache
            .get(&key, now + Duration::from_secs(29))
            .expect("cached within ttl");
        assert_eq!(hit.user.as_deref(), Some("webots"));
        assert!(cache.get(&key, now + Duration::from_secs(30)).is_none());
        assert!(
            cache.get(&key, now).is_none(),
            "an expired entry is evicted on read"
        );
    }

    #[test]
    fn session_cache_never_stores_unauthenticated_answers() {
        let cache = SessionCache::new(Duration::from_secs(30));
        let now = Instant::now();
        let key = SessionCache::key("token-b");
        cache.insert(key, &session("anon", false), now);
        assert!(cache.get(&key, now).is_none());
    }

    #[test]
    fn session_cache_keys_are_token_digests_and_ignore_surrounding_space() {
        assert_eq!(SessionCache::key("abc"), SessionCache::key(" abc\n"));
        assert_ne!(SessionCache::key("abc"), SessionCache::key("abd"));
    }

    #[test]
    fn session_cache_stops_growing_at_its_bound() {
        let cache = SessionCache::new(Duration::from_secs(30));
        let now = Instant::now();
        for index in 0..SESSION_CACHE_MAX_ENTRIES {
            cache.insert(
                SessionCache::key(&format!("token-{index}")),
                &session("u", true),
                now,
            );
        }
        let extra = SessionCache::key("one-too-many");
        cache.insert(extra, &session("u", true), now);
        assert!(
            cache.get(&extra, now).is_none(),
            "full cache skips new tokens"
        );
        // Expired entries are reclaimed before a new token is refused.
        let later = now + Duration::from_secs(31);
        cache.insert(extra, &session("u", true), later);
        assert!(cache.get(&extra, later).is_some());
    }

    #[test]
    fn zero_ttl_disables_the_session_cache() {
        let client = CentralAuthClient::new("http://127.0.0.1:9", Duration::from_secs(1))
            .expect("client")
            .with_session_cache_ttl(Duration::ZERO);
        assert!(client.session_cache.is_none());
        let cached = client.with_session_cache_ttl(Duration::from_secs(30));
        assert!(cached.session_cache.is_some());
    }
}
