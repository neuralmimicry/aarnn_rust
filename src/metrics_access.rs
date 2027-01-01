// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Who may read the orchestrator's Prometheus endpoint
//! (`NM_AUTOSCALE_METRICS_ADDR`).
//!
//! - On a loopback address the endpoint is open, as same-host tools expect.
//! - On any other address it needs a bearer token, read from the file named
//!   by [`TOKEN_FILE_ENV`]. Without one the endpoint does not start: an
//!   orchestrator on the host's own network has no network policy in front
//!   of it.
//! - A token file that is named but missing or empty also keeps the endpoint
//!   from starting, on loopback too: it was meant to be protected.
//!
//! The file is read again for each request, so a token can be replaced
//! without restarting the orchestrator. Prometheus sends the same file with
//! `authorization: { credentials_file: ... }`.
//!
//! What a scraper reads leaves the cluster, so no label carries text a
//! customer typed: see [`network_label`].

use crate::control_auth::{ct_eq, normalized, sha256};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use std::collections::BTreeSet;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};

/// The file holding the bearer token a scraper must send.
pub const TOKEN_FILE_ENV: &str = "NM_AUTOSCALE_METRICS_TOKEN_FILE";

/// The access rule of one endpoint.
#[derive(Clone, Debug)]
pub struct MetricsAccess {
    token_file: Option<PathBuf>,
}

impl MetricsAccess {
    /// The rule for an endpoint bound to `bound`, or why it must not start.
    pub fn new(bound: SocketAddr, token_file: Option<PathBuf>) -> Result<Self, String> {
        match &token_file {
            Some(path) => {
                read_digest(path).map_err(|why| format!("{TOKEN_FILE_ENV}: {why}"))?;
            }
            None if is_loopback(bound.ip()) => {}
            None => {
                return Err(format!(
                    "{bound} is not a loopback address and {TOKEN_FILE_ENV} is not set"
                ));
            }
        }
        Ok(Self { token_file })
    }

    /// Whether a request with these headers may read the metrics. A token
    /// file that can no longer be read admits nobody.
    pub fn allows(&self, headers: &HeaderMap) -> bool {
        let Some(path) = &self.token_file else {
            return true;
        };
        let supplied = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|token| !token.is_empty());
        let (Some(supplied), Ok(expected)) = (supplied, read_digest(path)) else {
            return false;
        };
        ct_eq(&expected, &sha256(supplied.as_bytes()))
    }
}

/// Serves `render` as Prometheus text at `/metrics` to callers `access`
/// admits; the others get 401 and `render` does not run.
pub fn router<F, Fut>(access: MetricsAccess, render: F) -> axum::Router
where
    F: Fn() -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = String> + Send + 'static,
{
    axum::Router::new().route(
        "/metrics",
        axum::routing::get(move |headers: HeaderMap| {
            let access = access.clone();
            let render = render.clone();
            async move {
                if !access.allows(&headers) {
                    return unauthorized();
                }
                (
                    [(header::CONTENT_TYPE, "text/plain; version=0.0.4")],
                    render().await,
                )
                    .into_response()
            }
        }),
    )
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, "Bearer")],
    )
        .into_response()
}

/// The digest of the token in `path`. The error names the file, never its
/// contents.
fn read_digest(path: &Path) -> Result<[u8; 32], String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("{}: {}", path.display(), error.kind()))?;
    normalized(&text)
        .map(|token| sha256(token.as_bytes()))
        .ok_or_else(|| format!("{} holds no token", path.display()))
}

/// The `network` label of a network. One the operator configured to start
/// with the orchestrator is named by its id. Any other id may hold a name a
/// customer gave their workspace, so its label is a digest of the id: the
/// same at every scrape, and an operator who knows the id can compute it.
pub fn network_label(configured: &BTreeSet<String>, network_id: &str) -> String {
    if configured.contains(network_id) {
        return network_id.to_owned();
    }
    let digest = sha256(network_id.as_bytes());
    let hex = digest[..6].iter().map(|byte| format!("{byte:02x}"));
    format!("sha256-{}", hex.collect::<String>())
}

fn is_loopback(ip: IpAddr) -> bool {
    ip.to_canonical().is_loopback()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    fn token_file(text: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("nm-metrics-token-{}", fastrand::u64(..)));
        std::fs::write(&path, text).unwrap();
        path
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn only_loopback_starts_without_a_token() {
        for open in [
            "127.0.0.1:1",
            "127.8.0.1:1",
            "[::1]:1",
            "[::ffff:127.0.0.1]:1",
        ] {
            assert!(MetricsAccess::new(addr(open), None).is_ok(), "{open}");
        }
        for exposed in ["0.0.0.0:1", "[::]:1", "192.0.2.7:1", "[2001:db8::7]:1"] {
            let error = MetricsAccess::new(addr(exposed), None).unwrap_err();
            assert!(error.contains(TOKEN_FILE_ENV), "{error}");
        }
    }

    #[test]
    fn a_named_token_file_must_hold_a_token() {
        let empty = token_file(" \n");
        let missing = empty.with_extension("missing");
        for bound in ["127.0.0.1:1", "0.0.0.0:1"] {
            assert!(MetricsAccess::new(addr(bound), Some(empty.clone())).is_err());
            assert!(MetricsAccess::new(addr(bound), Some(missing.clone())).is_err());
        }
        std::fs::remove_file(empty).unwrap();
    }

    #[tokio::test]
    async fn a_scrape_needs_the_token_and_may_change_it() {
        let path = token_file("first\n");
        let access = MetricsAccess::new(addr("0.0.0.0:1"), Some(path.clone())).unwrap();
        let renders = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&renders);
        let app = router(access, move || {
            counted.fetch_add(1, Ordering::Relaxed);
            async { "up 1\n".to_owned() }
        });
        let scrape = |authorization: Option<&str>| {
            let mut request = Request::get("/metrics");
            if let Some(value) = authorization {
                request = request.header(header::AUTHORIZATION, value);
            }
            let request = request.body(Body::empty()).unwrap();
            let app = app.clone();
            async move { app.oneshot(request).await.unwrap() }
        };
        for refused in [None, Some("Bearer second"), Some("Bearer "), Some("first")] {
            let response = scrape(refused).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{refused:?}");
            assert_eq!(response.headers()[header::WWW_AUTHENTICATE], "Bearer");
        }
        assert_eq!(renders.load(Ordering::Relaxed), 0);
        let response = scrape(Some("Bearer first")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 64)
            .await
            .unwrap();
        assert_eq!(&body[..], b"up 1\n");

        std::fs::write(&path, "second").unwrap();
        assert_eq!(
            scrape(Some("Bearer first")).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(scrape(Some("Bearer second")).await.status(), StatusCode::OK);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            scrape(Some("Bearer second")).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }

    #[test]
    fn only_configured_networks_are_named() {
        let configured = BTreeSet::from(["shared".to_owned()]);
        assert_eq!(network_label(&configured, "shared"), "shared");
        // printf %s abc | sha256sum | cut -c1-12
        assert_eq!(network_label(&configured, "abc"), "sha256-ba7816bf8f01");
    }

    #[tokio::test]
    async fn loopback_without_a_token_stays_open() {
        let access = MetricsAccess::new(addr("127.0.0.1:1"), None).unwrap();
        let app = router(access, || async { String::new() });
        let request = Request::get("/metrics").body(Body::empty()).unwrap();
        assert_eq!(app.oneshot(request).await.unwrap().status(), StatusCode::OK);
    }
}
