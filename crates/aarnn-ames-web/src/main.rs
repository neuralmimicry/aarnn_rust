// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `ames-web`: the AMES web service and GUI. Configuration comes from the
//! environment (see the crate README); it shuts down gracefully on SIGTERM
//! or Ctrl-C.

use std::process::ExitCode;
use std::time::Duration;

use aarnn_ames_web::config::{AuthMode, Config};
use aarnn_ames_web::{App, background, router};

async fn signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = term => {},
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cfg = match Config::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ames-web: {e}");
            return ExitCode::from(2);
        }
    };
    if cfg.auth == AuthMode::ServiceAccess && cfg.customers_api_base.is_none() {
        eprintln!(
            "ames-web: AMES_CUSTOMERS_API_BASE is not set; API requests will be refused (503) \
             until it is (or use AMES_AUTH_MODE=off on loopback for development)"
        );
    }
    let listener = match tokio::net::TcpListener::bind(cfg.listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ames-web: cannot listen on {}: {e}", cfg.listen);
            return ExitCode::from(1);
        }
    };
    eprintln!(
        "ames-web {} on http://{}{}/ (circuits {}, results {}, spice {}, auth {:?}, workers {})",
        env!("CARGO_PKG_VERSION"),
        cfg.listen,
        cfg.base_path,
        cfg.circuit_dir.display(),
        cfg.results_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "-".into()),
        cfg.spice.as_deref().unwrap_or("off"),
        cfg.auth,
        cfg.workers
    );
    let app = App::new(cfg);
    let bg = tokio::spawn(background(app.clone()));
    let shutdown_app = app.clone();
    let served = axum::serve(listener, router(app.clone()))
        .with_graceful_shutdown(async move {
            signal().await;
            eprintln!("ames-web: shutting down");
            shutdown_app.begin_shutdown();
        })
        .await;
    app.begin_shutdown();
    // The background task writes the final fleet snapshot.
    let _ = tokio::time::timeout(Duration::from_secs(10), bg).await;
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ames-web: server error: {e}");
            ExitCode::from(1)
        }
    }
}
