// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The shared `service_access` contract, checked the way Gail checks it
//! (`gail/src/trading_dashboard.rs` / `app.rs`): the caller's Customers
//! credential is sent to Customers' `/api/session` (no redirects, a timeout,
//! a 64 KiB bounded body), and the answer must be `authenticated` with a
//! valid user and an explicit `service_access.ames` entry granting the
//! level. Only the configured session cookie is forwarded, never other
//! cookies; a bearer token is forwarded as the `Authorization` header,
//! which Customers' `/api/session` validates too (service accounts get only
//! their explicit grants there: no human fallback, and none is added here).
//! State-changing requests authenticated by a cookie must come from the
//! configured public origin, as in Gail.
//!
//! Levels: `observe` for GET, `use` for POST (ingest, heartbeats, demand),
//! `control` reserved. Successful validations are cached for a few seconds
//! by a SHA-256 of the credential (the credential itself is never stored).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::App;
use crate::config::AuthMode;
use crate::error::ApiError;

pub const SERVICE: &str = "ames";
const MAX_CUSTOMERS_SESSION_BYTES: usize = 64 * 1024;
const MAX_CACHE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Observe,
    Use,
    Control,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub user: String,
    pub identity_type: Option<String>,
    pub can_observe: bool,
    pub can_use: bool,
    pub can_control: bool,
    pub via: &'static str,
}

impl Access {
    pub fn allows(&self, level: Level) -> bool {
        match level {
            Level::Observe => self.can_observe,
            Level::Use => self.can_use,
            Level::Control => self.can_control,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    Unauthenticated,
    AccessDenied,
    CustomersUnavailable,
}

#[derive(Deserialize)]
struct CustomersSession {
    authenticated: bool,
    user: Option<String>,
    identity_type: Option<String>,
    service_access: Option<HashMap<String, CustomersServiceAccess>>,
}

#[derive(Deserialize)]
struct CustomersServiceAccess {
    can_observe: Option<bool>,
    can_use: Option<bool>,
    can_control: Option<bool>,
}

#[derive(Default)]
pub struct AuthCache {
    entries: std::sync::Mutex<HashMap<[u8; 32], (Instant, Access)>>,
}

/// The credential to forward: a bearer token, or the one configured session
/// cookie. Ambiguous headers (two Authorization or Cookie headers, or the
/// cookie named twice) are refused.
fn credential(
    headers: &HeaderMap,
    cookie_name: &str,
) -> Option<(&'static str, String, HeaderValue)> {
    let mut auths = headers.get_all(header::AUTHORIZATION).iter();
    if let Some(a) = auths.next() {
        if auths.next().is_some() {
            return None;
        }
        let raw = a.to_str().ok()?.trim();
        let (scheme, token) = raw.split_once(' ')?;
        let token = token.trim();
        if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || token.len() > 4096 {
            return None;
        }
        let value = HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
        return Some(("bearer", format!("b:{token}"), value));
    }
    let mut cookies = headers.get_all(header::COOKIE).iter();
    let raw = cookies.next()?.to_str().ok()?;
    if cookies.next().is_some() {
        return None;
    }
    let mut matching = raw.split(';').filter_map(|part| {
        let (name, value) = part.trim().split_once('=')?;
        (name.trim() == cookie_name).then(|| value.trim())
    });
    let value = matching.next()?;
    if value.is_empty() || matching.next().is_some() {
        return None;
    }
    let header_value = HeaderValue::from_str(&format!("{cookie_name}={value}")).ok()?;
    Some(("cookie", format!("c:{value}"), header_value))
}

async fn read_bounded(mut response: reqwest::Response) -> Result<Vec<u8>, AccessError> {
    let mut body = Vec::with_capacity(1024);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| AccessError::CustomersUnavailable)?
    {
        if body.len().saturating_add(chunk.len()) > MAX_CUSTOMERS_SESSION_BYTES {
            return Err(AccessError::CustomersUnavailable);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Ask Customers about the credential.
pub async fn validate(
    app: &App,
    via: &'static str,
    header_value: HeaderValue,
) -> Result<Access, AccessError> {
    let base = app
        .cfg
        .customers_api_base
        .as_deref()
        .ok_or(AccessError::CustomersUnavailable)?;
    let url = format!("{base}/api/session");
    let request = async {
        let mut req = app.http.get(&url).header("Accept", "application/json");
        req = if via == "bearer" {
            req.header(header::AUTHORIZATION, header_value)
        } else {
            req.header(header::COOKIE, header_value)
        };
        let response = req
            .send()
            .await
            .map_err(|_| AccessError::CustomersUnavailable)?;
        if matches!(
            response.status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ) {
            return Err(AccessError::Unauthenticated);
        }
        if response.status() != StatusCode::OK
            || response
                .content_length()
                .is_some_and(|l| l > MAX_CUSTOMERS_SESSION_BYTES as u64)
        {
            return Err(AccessError::CustomersUnavailable);
        }
        read_bounded(response).await
    };
    let bytes = tokio::time::timeout(app.cfg.customers_timeout, request)
        .await
        .map_err(|_| AccessError::CustomersUnavailable)??;
    let session: CustomersSession =
        serde_json::from_slice(&bytes).map_err(|_| AccessError::CustomersUnavailable)?;
    if !session.authenticated {
        return Err(AccessError::Unauthenticated);
    }
    let user = session
        .user
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty() && u.len() <= 256 && !u.chars().any(char::is_control))
        .ok_or(AccessError::Unauthenticated)?
        .to_string();
    let access = session
        .service_access
        .as_ref()
        .and_then(|s| s.get(SERVICE))
        .ok_or(AccessError::AccessDenied)?;
    if access.can_observe != Some(true) {
        return Err(AccessError::AccessDenied);
    }
    Ok(Access {
        user,
        identity_type: session.identity_type,
        can_observe: true,
        can_use: access.can_use == Some(true),
        can_control: access.can_control == Some(true),
        via,
    })
}

/// Gail's same-origin rule for state changes made with a browser cookie.
fn same_origin(public_base: Option<&str>, headers: &HeaderMap) -> bool {
    let Some(expected) = public_base else {
        return false;
    };
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let norm = |s: &str| {
        let s = s.trim().trim_end_matches('/');
        let (scheme, rest) = s.split_once("://")?;
        let host = rest.split('/').next()?;
        Some(format!(
            "{}://{}",
            scheme.to_ascii_lowercase(),
            host.to_ascii_lowercase()
        ))
    };
    match (norm(expected), norm(origin)) {
        (Some(a), Some(b)) => a == b && !origin.trim_end_matches('/').contains(['?', '#']),
        _ => false,
    }
}

pub fn level_for(method: &Method) -> Level {
    if matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        Level::Observe
    } else {
        Level::Use
    }
}

fn error_response(app: &App, e: AccessError, level: Level) -> Response {
    match e {
        AccessError::Unauthenticated => {
            let mut body = json!({"error": "login_required", "message": "Sign in with a NeuralMimicry account, or send a Customers bearer token."});
            if let Some(login) = &app.cfg.customers_login_url {
                body["login_url"] = json!(login);
            }
            let mut r = (StatusCode::UNAUTHORIZED, axum::Json(body)).into_response();
            r.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            r
        }
        AccessError::AccessDenied => ApiError::new(
            StatusCode::FORBIDDEN,
            if level == Level::Observe {
                "ames_access_denied"
            } else {
                "use_access_required"
            },
            if level == Level::Observe {
                "Your account has no ames:observe access."
            } else {
                "This action needs ames:use access."
            },
        )
        .into_response(),
        AccessError::CustomersUnavailable => ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "session_validation_unavailable",
            "Customers could not validate the credential. Please retry shortly.",
        )
        .into_response(),
    }
}

/// Middleware for the AMES API routes.
pub async fn authorise(
    State(app): State<Arc<App>>,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let level = level_for(request.method());
    if app.cfg.auth == AuthMode::Off {
        request.extensions_mut().insert(Access {
            user: "auth-off".into(),
            identity_type: None,
            can_observe: true,
            can_use: true,
            can_control: false,
            via: "auth_off",
        });
        return next.run(request).await;
    }
    let Some((via, secret, header_value)) =
        credential(request.headers(), &app.cfg.customers_session_cookie)
    else {
        return error_response(&app, AccessError::Unauthenticated, level);
    };
    let key: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
    let ttl = app.cfg.auth_cache_ttl;
    let cached = {
        let mut cache = app.auth_cache.entries.lock().expect("auth cache lock");
        match cache.get(&key) {
            Some((at, a)) if at.elapsed() < ttl => Some(a.clone()),
            Some(_) => {
                cache.remove(&key);
                None
            }
            None => None,
        }
    };
    let access = match cached {
        Some(a) => a,
        None => match validate(&app, via, header_value).await {
            Ok(a) => {
                let mut cache = app.auth_cache.entries.lock().expect("auth cache lock");
                if cache.len() >= MAX_CACHE {
                    cache.retain(|_, (at, _)| at.elapsed() < ttl);
                    if cache.len() >= MAX_CACHE {
                        cache.clear();
                    }
                }
                if ttl > Duration::ZERO {
                    cache.insert(key, (Instant::now(), a.clone()));
                }
                a
            }
            Err(e) => return error_response(&app, e, level),
        },
    };
    if !access.allows(level) {
        return error_response(&app, AccessError::AccessDenied, level);
    }
    if level != Level::Observe
        && via == "cookie"
        && !same_origin(app.cfg.public_base_url.as_deref(), request.headers())
    {
        return ApiError::new(
            StatusCode::FORBIDDEN,
            "same_origin_required",
            "This action must be submitted from the AMES origin, or with a bearer token.",
        )
        .into_response();
    }
    request.extensions_mut().insert(access);
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_forward_only_bearer_or_the_named_cookie() {
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer abc"),
        );
        let (via, _, v) = credential(&h, "nm").unwrap();
        assert_eq!(via, "bearer");
        assert_eq!(v, "Bearer abc");
        let mut h = HeaderMap::new();
        h.insert(
            header::COOKIE,
            HeaderValue::from_static("x=1; nm=s%2B; y=2"),
        );
        let (via, _, v) = credential(&h, "nm").unwrap();
        assert_eq!(via, "cookie");
        assert_eq!(v, "nm=s%2B");
        for bad in ["nm=", "nm=a; nm=b", "other=1"] {
            let mut h = HeaderMap::new();
            h.insert(header::COOKIE, HeaderValue::from_str(bad).unwrap());
            assert!(credential(&h, "nm").is_none(), "{bad}");
        }
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, HeaderValue::from_static("Basic abc"));
        assert!(credential(&h, "nm").is_none());
    }

    #[test]
    fn origin_rule() {
        let mut h = HeaderMap::new();
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://api.neuralmimicry.ai"),
        );
        assert!(same_origin(Some("https://api.neuralmimicry.ai/ames"), &h));
        assert!(!same_origin(Some("https://evil.example"), &h));
        assert!(!same_origin(None, &h));
    }
}
