// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Streamable HTTP transport, for mounting inside the AARNN web UI behind
//! its authentication.
//!
//! The host's auth middleware must put a [`Caller`] into each request's
//! extensions; requests without one are refused. Hosts are checked against
//! an explicit allow-list (DNS-rebinding protection; loopback by default).
//! The RFC 9728 protected-resource metadata is only served in the hosted
//! preview, which stays off until the public-exposure review (M3).

use crate::policy::Caller;
use crate::server::{AarnnMcpServer, CallerSource, Dispatch};
use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Serialize;
use std::net::SocketAddr;
use std::sync::Arc;

/// Scopes the AARNN MCP resource understands.
pub const SCOPES: [&str; 3] = ["aarnn:observe", "aarnn:use", "aarnn:control"];

/// Largest MCP request body (tool arguments are small; specs are < 256 KiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 1024 * 1024;

/// RFC 9728 protected-resource metadata (hosted preview only).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ProtectedResource {
    pub resource: String,
    pub authorization_servers: Vec<String>,
    pub scopes_supported: Vec<String>,
    pub bearer_methods_supported: Vec<String>,
    pub resource_name: String,
    pub resource_documentation: String,
}

/// HTTP transport settings.
#[derive(Clone, Debug)]
pub struct HttpConfig {
    /// `Host` header values accepted (DNS-rebinding protection).
    pub allowed_hosts: Vec<String>,
    /// Browser origins accepted; empty means requests carrying an `Origin`
    /// header are refused (agents do not send one).
    pub allowed_origins: Vec<String>,
    pub max_body_bytes: usize,
    /// Set only in the hosted preview.
    pub protected_resource: Option<ProtectedResource>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            allowed_hosts: vec!["localhost".into(), "127.0.0.1".into(), "::1".into()],
            allowed_origins: Vec::new(),
            max_body_bytes: DEFAULT_MAX_BODY_BYTES,
            protected_resource: None,
        }
    }
}

fn list(name: &str) -> Option<Vec<String>> {
    std::env::var(name).ok().map(|v| {
        v.split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    })
}

impl HttpConfig {
    /// `NM_AARNN_MCP_ALLOWED_HOSTS`, `NM_AARNN_MCP_ALLOWED_ORIGINS` (comma
    /// lists), `NM_AARNN_MCP_MAX_BODY_BYTES`, and for the hosted preview
    /// `NM_AARNN_MCP_HOSTED_PREVIEW=1` with `NM_AARNN_MCP_RESOURCE` and
    /// `NM_AARNN_MCP_AUTH_SERVER`.
    pub fn from_env() -> Self {
        let mut config = Self::default();
        if let Some(hosts) = list("NM_AARNN_MCP_ALLOWED_HOSTS").filter(|h| !h.is_empty()) {
            config.allowed_hosts = hosts;
        }
        if let Some(origins) = list("NM_AARNN_MCP_ALLOWED_ORIGINS") {
            config.allowed_origins = origins;
        }
        if let Some(bytes) = std::env::var("NM_AARNN_MCP_MAX_BODY_BYTES")
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
        {
            config.max_body_bytes = bytes.clamp(16 * 1024, 8 * 1024 * 1024);
        }
        let preview = std::env::var("NM_AARNN_MCP_HOSTED_PREVIEW")
            .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes"));
        if preview {
            let resource = std::env::var("NM_AARNN_MCP_RESOURCE")
                .unwrap_or_else(|_| "https://aarnn.neuralmimicry.ai/mcp".into());
            let auth = std::env::var("NM_AARNN_MCP_AUTH_SERVER")
                .unwrap_or_else(|_| "https://neuralmimicry.ai".into());
            config.protected_resource = Some(ProtectedResource {
                resource,
                authorization_servers: vec![auth],
                scopes_supported: SCOPES.iter().map(|s| s.to_string()).collect(),
                bearer_methods_supported: vec!["header".into()],
                resource_name: "NeuralMimicry AARNN".into(),
                resource_documentation: "https://neuralmimicry.ai/docs/aarnn/mcp".into(),
            });
        }
        config
    }
}

/// Why the transport refused to start.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HttpGuardError {
    #[error(
        "refusing to serve MCP on non-loopback address {0} without authentication; bind to 127.0.0.1 or enable auth"
    )]
    UnauthenticatedNonLoopback(SocketAddr),
}

/// Estate rule G6: with authentication off, MCP is served on loopback only
/// (an IPv4-mapped IPv6 loopback such as `::ffff:127.0.0.1` counts).
pub fn guard_bind(addr: SocketAddr, auth_enabled: bool) -> Result<(), HttpGuardError> {
    if auth_enabled || addr.ip().to_canonical().is_loopback() {
        Ok(())
    } else {
        Err(HttpGuardError::UnauthenticatedNonLoopback(addr))
    }
}

/// The MCP tower service. Mount it at `/mcp` behind the host's auth layer.
pub fn mcp_service(
    dispatch: Arc<dyn Dispatch>,
    config: &HttpConfig,
) -> StreamableHttpService<AarnnMcpServer, LocalSessionManager> {
    let server = AarnnMcpServer::new(dispatch, CallerSource::HttpExtension);
    let mut transport = StreamableHttpServerConfig::default()
        .with_allowed_hosts(config.allowed_hosts.clone())
        .with_allowed_origins(config.allowed_origins.clone())
        .with_max_request_body_bytes(config.max_body_bytes)
        .with_json_response(true);
    if config.allowed_origins.is_empty() {
        transport = transport.enforce_origin_validation();
    }
    StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        transport,
    )
}

/// A 401 that points the client at the protected-resource metadata
/// (RFC 9728 section 5.1) when the hosted preview is on.
pub fn unauthorized(config: &HttpConfig) -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({"error": "authentication required"})),
    )
        .into_response();
    let challenge = match &config.protected_resource {
        Some(resource) => {
            let origin = resource
                .resource
                .split('/')
                .take(3)
                .collect::<Vec<_>>()
                .join("/");
            format!(
                "Bearer resource_metadata=\"{origin}/.well-known/oauth-protected-resource\", scope=\"{}\"",
                SCOPES.join(" ")
            )
        }
        None => "Bearer".into(),
    };
    if let Ok(value) = HeaderValue::from_str(&challenge) {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, value);
    }
    response
}

/// Routes: `/mcp` and, in the hosted preview only, the protected-resource
/// metadata. The caller is expected to add its authentication layer
/// (inserting [`Caller`]) on top.
pub fn router(dispatch: Arc<dyn Dispatch>, config: &HttpConfig) -> axum::Router {
    let mut router = axum::Router::new().route_service("/mcp", mcp_service(dispatch, config));
    if let Some(resource) = config.protected_resource.clone() {
        let handler = move || {
            let resource = resource.clone();
            async move { Json(resource) }
        };
        router = router
            .route(
                "/.well-known/oauth-protected-resource",
                get(handler.clone()),
            )
            .route("/.well-known/oauth-protected-resource/mcp", get(handler));
    }
    router
}

/// A loopback-only auth layer for local development and tests: every
/// request becomes `caller`. Never use it on a non-loopback bind.
pub fn with_fixed_caller(router: axum::Router, caller: Caller) -> axum::Router {
    router.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            let caller = caller.clone();
            async move {
                request.extensions_mut().insert(caller);
                next.run(request).await
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unauthenticated_mcp_stays_on_loopback() {
        assert!(guard_bind("127.0.0.1:8080".parse().unwrap(), false).is_ok());
        assert!(guard_bind("[::1]:8080".parse().unwrap(), false).is_ok());
        assert!(guard_bind("[::ffff:127.0.0.1]:8080".parse().unwrap(), false).is_ok());
        assert!(guard_bind("[::]:8080".parse().unwrap(), false).is_err());
        assert!(guard_bind("[::ffff:10.0.0.1]:8080".parse().unwrap(), false).is_err());
        assert!(guard_bind("0.0.0.0:8080".parse().unwrap(), false).is_err());
        assert!(guard_bind("0.0.0.0:8080".parse().unwrap(), true).is_ok());
    }

    #[test]
    fn hosted_metadata_is_off_by_default() {
        let config = HttpConfig::default();
        assert!(config.protected_resource.is_none());
        let response = unauthorized(&config);
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
    }
}
