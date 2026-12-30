// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A node's circuit records reach the hub: the orchestrator's pusher
//! (`aarnn_fpaa_orchestrator::hub_sync`) against a real `ames-web` router on
//! a socket. Legacy records with clashing ids are backfilled under global
//! ids, a hub that fails at first is retried, and a restart sends nothing
//! twice.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use aarnn_ames_web::config::Config;
use aarnn_ames_web::{App, router};
use aarnn_fpaa_orchestrator::circuit::{CircuitLog, CircuitRecord, assign_global_id};
use aarnn_fpaa_orchestrator::hub_sync::{
    CircuitPushConfig, CircuitPusher, LEDGER, PushStats, read_ledger,
};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::IntoResponse;

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ames-web-push-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn hw_record() -> CircuitRecord {
    serde_json::from_slice(
        &std::fs::read(
            data()
                .join("circuits-hw")
                .join("osc-c1-cab1-22b66ebc45c82ec5.json"),
        )
        .unwrap(),
    )
    .unwrap()
}

fn write_raw(dir: &Path, stem: &str, r: &CircuitRecord) {
    std::fs::write(
        dir.join(format!("{stem}.json")),
        serde_json::to_vec_pretty(r).unwrap(),
    )
    .unwrap();
}

async fn wait_for(mut f: impl FnMut() -> bool, secs: f64) -> bool {
    let end = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < end {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    f()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn node_records_reach_the_hub_once_with_global_ids() {
    let root = tempdir("e2e");
    let hub_dir = root.join("hub");
    let node_dir = root.join("node");
    std::fs::create_dir_all(&node_dir).unwrap();

    // The node's directory as production nodes have it today: legacy
    // records (no origin) where one configuration id names two different
    // events (`-2` suffix), plus a record written by the new runtime.
    let a = hw_record();
    let mut b = a.clone();
    b.logged_unix_s += 600.0;
    b.evidence.reward += 0.01;
    write_raw(&node_dir, &a.id, &a);
    write_raw(&node_dir, &format!("{}-2", a.id), &b);
    let mut c = a.clone();
    c.logged_unix_s += 1200.0;
    assign_global_id(&mut c, Some("cpu_b_mpi0"), Some("cpu-b"));
    CircuitLog::new(&node_dir).unwrap().write(&c).unwrap();
    std::fs::write(node_dir.join("not-a-record.json"), b"{\"schema\": 1}").unwrap();

    // The hub, failing the first two ingests with 503.
    let mut cfg = Config::local(hub_dir.clone());
    cfg.state_dir = None;
    cfg.spice = None;
    let app = App::new(cfg);
    app.scan_all();
    let posts = Arc::new(AtomicUsize::new(0));
    let p = Arc::clone(&posts);
    let flaky = router(app.clone()).layer(middleware::from_fn(
        move |req: Request<Body>, next: Next| {
            let p = Arc::clone(&p);
            async move {
                if req.method() == axum::http::Method::POST {
                    let n = p.fetch_add(1, Ordering::SeqCst);
                    if n < 2 {
                        return (StatusCode::SERVICE_UNAVAILABLE, "warming up").into_response();
                    }
                }
                next.run(req).await
            }
        },
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, flaky).await.unwrap();
    });

    let push_cfg = |url: String| {
        let mut c = CircuitPushConfig::new(url);
        c.host = Some("cpu-b".into());
        c.retry_initial_s = 0.1;
        c
    };
    let stats = Arc::new(PushStats::default());
    let pusher = CircuitPusher::spawn(
        push_cfg(format!("http://{addr}")),
        Some(node_dir.clone()),
        Arc::clone(&stats),
    )
    .unwrap();
    let done = wait_for(
        || {
            stats.pushed.load(Ordering::Relaxed) == 3
                && stats.rejected.load(Ordering::Relaxed) == 1
                && stats.pending.load(Ordering::Relaxed) == 0
        },
        20.0,
    )
    .await;
    assert!(
        done,
        "pushed {} rejected {} errors {} pending {} last {:?}",
        stats.pushed.load(Ordering::Relaxed),
        stats.rejected.load(Ordering::Relaxed),
        stats.errors.load(Ordering::Relaxed),
        stats.pending.load(Ordering::Relaxed),
        stats.last_error.lock().unwrap()
    );
    assert!(stats.errors.load(Ordering::Relaxed) >= 2, "the 503s count");

    // Three events, three distinct global ids, none of them the legacy id.
    let all = app.store.all();
    assert_eq!(
        all.len(),
        3,
        "{:?}",
        all.iter().map(|e| &e.id).collect::<Vec<_>>()
    );
    let mut ids: Vec<&str> = all.iter().map(|e| e.record.id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);
    assert!(ids.iter().all(|id| *id != a.id), "{ids:?}");
    assert!(ids.iter().any(|id| *id == c.id), "the runtime's id is kept");
    for e in &all {
        let o = e.record.origin.as_ref().expect("origin");
        assert_eq!(o.local_id, a.id);
        assert_eq!(e.id, e.record.id, "no suffix needed on the hub");
    }
    // The node's files are unchanged (the legacy id stays on disk).
    let back: CircuitRecord =
        serde_json::from_slice(&std::fs::read(node_dir.join(format!("{}.json", a.id))).unwrap())
            .unwrap();
    assert_eq!(back, a);
    let ledger = read_ledger(&node_dir);
    assert_eq!(ledger.len(), 4, "three stored and one rejected: {ledger:?}");

    // A restart sends nothing again.
    drop(pusher);
    tokio::time::sleep(Duration::from_millis(400)).await;
    let before = posts.load(Ordering::SeqCst);
    let stats2 = Arc::new(PushStats::default());
    let _again = CircuitPusher::spawn(
        push_cfg(format!("http://{addr}")),
        Some(node_dir.clone()),
        Arc::clone(&stats2),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert_eq!(posts.load(Ordering::SeqCst), before, "nothing re-sent");
    assert_eq!(stats2.pending.load(Ordering::Relaxed), 0);

    // Without the ledger (lost, or another directory) the hub stays
    // idempotent: everything comes back as a duplicate.
    std::fs::remove_file(node_dir.join(LEDGER)).unwrap();
    let stats3 = Arc::new(PushStats::default());
    let _third = CircuitPusher::spawn(
        push_cfg(format!("http://{addr}")),
        Some(node_dir.clone()),
        Arc::clone(&stats3),
    )
    .unwrap();
    assert!(wait_for(|| stats3.duplicates.load(Ordering::Relaxed) == 3, 10.0).await);
    assert_eq!(stats3.pushed.load(Ordering::Relaxed), 0);
    assert_eq!(app.store.all().len(), 3);

    server.abort();
    app.begin_shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
