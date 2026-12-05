// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `fpaa-gateway`: puts this host's FPAA on the network for AARNN nodes
//! anywhere (slot leases and the sanctioned operations over HTTP, in front
//! of the loopback-only `pika serve`). Configured by environment; see the
//! crate README.

use std::process::ExitCode;

use aarnn_fpaa_orchestrator::gateway::{GatewayConfig, serve_on};
use clap::Parser;

#[derive(Parser)]
#[command(
    about = "FPAA gateway: slot leases and sanctioned FPAA operations for remote AARNN nodes",
    long_about = "Configured by environment: FPAA_GATEWAY_LISTEN, FPAA_GATEWAY_PIKA_ADDRS (one \
                  loopback pika serve per stacked board), FPAA_GATEWAY_STACK_MAX, \
                  FPAA_GATEWAY_BACKEND (pika | sim[:SEED]), FPAA_GATEWAY_HOST (board ids are \
                  host:index), FPAA_GATEWAY_ADVERTISE_URL, FPAA_GATEWAY_CABS, \
                  FPAA_GATEWAY_REACH_HZ, FPAA_GATEWAY_ALLOW_BAND, FPAA_GATEWAY_LEASE_TTL_S, \
                  FPAA_GATEWAY_RENEW_S, FPAA_GATEWAY_RESERVE_S, FPAA_GATEWAY_MAX_SLOTS_PER_NODE, \
                  FPAA_GATEWAY_SHARE_REUSE_MS, FPAA_GATEWAY_TDM, FPAA_GATEWAY_AUTH_MODE, \
                  FPAA_GATEWAY_CUSTOMERS_API_BASE, FPAA_GATEWAY_DEV_TOKEN_FILE, AMES_HUB_URL, \
                  AMES_HUB_TOKEN_FILE and others (crates/aarnn-fpaa-orchestrator/README.md)."
)]
struct Cli {
    /// Validate the configuration, print it (no secrets) and exit.
    #[arg(long)]
    check: bool,
}

async fn shutdown_signal() {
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
        () = ctrl_c => {},
        () = term => {},
    }
    eprintln!("fpaa-gateway: stopping");
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let cfg = match GatewayConfig::from_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("fpaa-gateway: configuration: {e}");
            return ExitCode::from(2);
        }
    };
    if cli.check {
        println!(
            "{}",
            serde_json::to_string_pretty(&cfg.summary()).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("fpaa-gateway: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind(cfg.listen)
            .await
            .map_err(|e| format!("bind {}: {e}", cfg.listen))?;
        serve_on(listener, cfg, shutdown_signal()).await
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("fpaa-gateway: {e}");
            ExitCode::FAILURE
        }
    }
}
