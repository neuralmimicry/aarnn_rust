// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The single-page UI, embedded in the binary (no CDN): HTML, CSS, vanilla
//! JavaScript and the NeuralMimicry icon.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::App;
use crate::error::ApiError;

const INDEX: &str = include_str!("../assets/index.html");
const APP_JS: &str = include_str!("../assets/app.js");
const APP_CSS: &str = include_str!("../assets/app.css");
const ICON: &[u8] = include_bytes!("../assets/neuralmimicryicon512.png");

/// FNV-1a 64 of the script and stylesheet, appended to their URLs
/// (`?v=...`) so a browser loads a new build at once instead of keeping the
/// cached copy for `max-age`.
const ASSET_VERSION: u64 = fnv1a(
    APP_CSS.as_bytes(),
    fnv1a(APP_JS.as_bytes(), 0xcbf2_9ce4_8422_2325),
);

const fn fnv1a(bytes: &[u8], mut hash: u64) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                   img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; \
                   frame-ancestors 'none'";

pub fn index_html(base: &str) -> String {
    INDEX
        .replace("__BASE__", base)
        .replace("__VERSION__", env!("CARGO_PKG_VERSION"))
        .replace("__ASSET_VERSION__", &format!("{ASSET_VERSION:016x}"))
}

pub async fn index(State(app): State<Arc<App>>) -> Response {
    let mut r = index_html(&app.cfg.base_path).into_response();
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("same-origin"),
    );
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    r
}

pub async fn asset(Path(file): Path<String>) -> Response {
    let (body, ct): (&'static [u8], &'static str) = match file.as_str() {
        "app.js" => (APP_JS.as_bytes(), "text/javascript; charset=utf-8"),
        "app.css" => (APP_CSS.as_bytes(), "text/css; charset=utf-8"),
        "neuralmimicryicon512.png" => (ICON, "image/png"),
        _ => {
            return ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such asset")
                .into_response();
        }
    };
    let mut r = body.into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(ct));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    r
}
