// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-mcp`: the AARNN MCP server for local agents.
//!
//! ```text
//! aarnn-mcp [--stdio]            forward to a running AARNN web UI
//!                                (NM_AARNN_API_BASE, NM_AARNN_API_TOKEN[_FILE])
//! aarnn-mcp --mock [--stdio]     in-process mock engine (demos, tests)
//! aarnn-mcp --mock --http ADDR   streamable HTTP on a loopback address
//! aarnn-mcp --print-tools        the tool catalogue with policies, as JSON
//! aarnn-mcp --version
//! ```
//!
//! stdout carries the MCP protocol; logs go to stderr (`RUST_LOG`).

use aarnn_mcp::policy::{Caller, Channel, Scope};
use aarnn_mcp::remote::{RemoteConfig, RemoteDispatch};
use aarnn_mcp::server::{AarnnMcpServer, CallerSource, Dispatch};
use aarnn_mcp::tools;
use rmcp::ServiceExt;
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::Arc;

const USAGE: &str =
    "usage: aarnn-mcp [--stdio | --http 127.0.0.1:PORT] [--mock] [--print-tools] [--version]
  default       stdio, forwarding to the AARNN web UI at NM_AARNN_API_BASE
                (token in NM_AARNN_API_TOKEN or NM_AARNN_API_TOKEN_FILE)
  --mock        serve an in-process mock engine instead (no AARNN needed)
  --http ADDR   streamable HTTP at ADDR/mcp (loopback only; with --mock)";

struct Options {
    mock: bool,
    http: Option<SocketAddr>,
    print_tools: bool,
    version: bool,
}

fn parse_args() -> Result<Options, String> {
    let mut options = Options {
        mock: false,
        http: None,
        print_tools: false,
        version: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--stdio" => {}
            "--mock" => options.mock = true,
            "--print-tools" => options.print_tools = true,
            "--version" | "-V" => options.version = true,
            "--http" => {
                let addr = args.next().ok_or("--http needs an address")?;
                options.http = Some(
                    addr.parse()
                        .map_err(|e| format!("bad --http address: {e}"))?,
                );
            }
            "--help" | "-h" => return Err(String::new()),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    Ok(options)
}

fn local_caller(channel: Channel) -> Caller {
    let tenant = std::env::var("NM_AARNN_MCP_TENANT").unwrap_or_else(|_| "local".into());
    let level = std::env::var("NM_AARNN_MCP_SCOPE")
        .ok()
        .and_then(|s| Scope::parse(&s))
        .unwrap_or(Scope::Use);
    Caller {
        // Over HTTP the MCP session id is used instead, and when stdio
        // forwards to the web UI, the web UI issues the session.
        session: (channel == Channel::Stdio).then(process_session),
        ..Caller::local(&tenant, level, channel)
    }
}

/// One session id per server process (one agent session): the session
/// human approvals are bound to. A refusal for a missing approval names it.
fn process_session() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
    );
    format!("stdio-{:016x}", hasher.finish())
}

#[cfg(feature = "mock")]
fn mock_dispatch() -> Result<Arc<dyn Dispatch>, String> {
    use aarnn_experiment::estimate::CostModel;
    use aarnn_experiment::mock::MockExecutor;
    use aarnn_experiment::{ExperimentService, ServiceConfig};
    let service = ExperimentService::new(
        Arc::new(MockExecutor::default()),
        ServiceConfig::from_env(),
        CostModel::builtin(),
    );
    Ok(Arc::new(aarnn_mcp::registry_from_env(service, None)))
}

#[cfg(not(feature = "mock"))]
fn mock_dispatch() -> Result<Arc<dyn Dispatch>, String> {
    Err("this build has no mock engine; rebuild with --features mock".into())
}

async fn serve(options: Options) -> Result<(), String> {
    let dispatch: Arc<dyn Dispatch> = if options.mock {
        mock_dispatch()?
    } else {
        let config = RemoteConfig::from_env()
            .ok_or("set NM_AARNN_API_BASE to the AARNN web UI (or use --mock)")?;
        Arc::new(RemoteDispatch::new(config).map_err(|e| e.to_string())?)
    };
    if let Some(addr) = options.http {
        if !options.mock {
            return Err(
                "--http is for local development with --mock; the web UI serves /mcp itself".into(),
            );
        }
        aarnn_mcp::http::guard_bind(addr, false).map_err(|e| e.to_string())?;
        let config = aarnn_mcp::http::HttpConfig::default();
        let router = aarnn_mcp::http::with_fixed_caller(
            aarnn_mcp::http::router(dispatch, &config),
            local_caller(Channel::Http),
        );
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|e| e.to_string())?;
        tracing::info!(%addr, "aarnn-mcp listening (streamable HTTP, loopback)");
        return axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = tokio::signal::ctrl_c().await;
            })
            .await
            .map_err(|e| e.to_string());
    }
    let server = AarnnMcpServer::new(dispatch, CallerSource::Fixed(local_caller(Channel::Stdio)));
    let running = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| format!("MCP handshake failed: {e}"))?;
    running.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}

fn main() -> ExitCode {
    let options = match parse_args() {
        Ok(options) => options,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("{message}");
            }
            eprintln!("{USAGE}");
            return if message.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(2)
            };
        }
    };
    if options.version {
        println!("aarnn-mcp {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    if options.print_tools {
        let tools: Vec<_> = tools::catalogue()
            .into_iter()
            .map(|t| {
                serde_json::json!({
                    "name": t.name, "title": t.title, "description": t.description,
                    "scope": t.policy.scope.claim(), "risk": t.policy.risk.as_str(),
                    "approval": t.policy.approval, "chat_callable": t.policy.chat_callable,
                    "read_only": t.read_only, "destructive": t.destructive,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&tools).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("aarnn-mcp: {e}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(serve(options)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("aarnn-mcp: {message}");
            ExitCode::FAILURE
        }
    }
}
