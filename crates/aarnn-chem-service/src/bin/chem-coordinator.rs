// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The chemistry coordinator.
//!
//! ```text
//! chem-coordinator --world spec.json --worker ADDR [--worker ADDR ...]
//!     [--tiles X,Y,Z] [--halo K] [--adaptive-halo]
//!     [--listen 127.0.0.1:47393] [--metrics 127.0.0.1:47394]
//! ```
//! Serves ChemCoordinator (Gate, Query, Join, TileMap) and Prometheus text
//! metrics over HTTP at /metrics.

use aarnn_chem::scenery::WorldSpec;
use aarnn_chem_service::coordinator::{Coordinator, CoordinatorService};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn die(msg: &str) -> ! {
    eprintln!("chem-coordinator: {msg}");
    std::process::exit(2)
}

#[tokio::main]
async fn main() {
    let mut world = None;
    let mut workers = Vec::new();
    let mut tiles = [1usize, 1, 1];
    let mut halo = 1usize;
    let mut adaptive = false;
    let mut listen = format!("127.0.0.1:{}", aarnn_chem_service::DEFAULT_COORDINATOR_PORT);
    let mut metrics = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--world" => world = args.next(),
            "--worker" => workers.push(args.next().unwrap_or_else(|| die("--worker needs ADDR"))),
            "--tiles" => {
                let v: Vec<usize> = args
                    .next()
                    .unwrap_or_default()
                    .split(',')
                    .filter_map(|x| x.parse().ok())
                    .collect();
                if v.len() != 3 {
                    die("--tiles needs X,Y,Z");
                }
                tiles = [v[0], v[1], v[2]];
            }
            "--halo" => {
                halo = args
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or_else(|| die("--halo needs K"))
            }
            "--adaptive-halo" => adaptive = true,
            "--listen" => listen = args.next().unwrap_or_else(|| die("--listen needs ADDR")),
            "--metrics" => metrics = args.next(),
            x => die(&format!("unknown argument {x}")),
        }
    }
    let world = world.unwrap_or_else(|| die("--world is required"));
    let text = std::fs::read_to_string(&world).unwrap_or_else(|e| die(&format!("{world}: {e}")));
    let spec: WorldSpec =
        serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("{world}: {e}")));
    let mut c = Coordinator::new(spec, &workers, tiles, halo)
        .await
        .unwrap_or_else(|e| die(&e));
    c.adaptive_halo = adaptive;
    let inner = Arc::new(tokio::sync::Mutex::new(c));
    let closing = inner.clone();
    if let Some(m) = metrics {
        let inner = inner.clone();
        let l = tokio::net::TcpListener::bind(&m)
            .await
            .unwrap_or_else(|e| die(&format!("metrics {m}: {e}")));
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else {
                    continue;
                };
                let inner = inner.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let body = inner.lock().await.metrics_text();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
    }
    let l = tokio::net::TcpListener::bind(&listen)
        .await
        .unwrap_or_else(|e| die(&format!("bind {listen}: {e}")));
    println!("listening {}", l.local_addr().expect("local addr"));
    let svc = CoordinatorService { inner };
    let served = tonic::transport::Server::builder()
        .add_service(svc.server())
        .serve_with_incoming(aarnn_chem_service::incoming(l));
    tokio::select! {
        r = served => if let Err(e) = r {
            die(&e.to_string());
        },
        () = stop_signal() => {
            // The next world on these workers gets their memory back.
            closing.lock().await.release().await;
        }
    }
}

/// Ctrl-C, or the stop signal a container or service manager sends.
async fn stop_signal() {
    #[cfg(unix)]
    if let Ok(mut term) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    {
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
        return;
    }
    let _ = tokio::signal::ctrl_c().await;
}
