// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Distributed FPAA access end to end, without hardware: gateways in front
//! of a `pika serve` stand-in (a JSON-lines TCP stub with the simulated
//! board's error model), nodes reaching them over HTTP on loopback.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use aarnn_fpaa_orchestrator::board::{FpaaBoard, FpaaSlot};
use aarnn_fpaa_orchestrator::demand::DemandReportConfig;
use aarnn_fpaa_orchestrator::gateway::{self, Backend, GatewayConfig, PikaTarget, RunningGateway};
use aarnn_fpaa_orchestrator::lease::{Io5Pin, LeaseMode};
use aarnn_fpaa_orchestrator::mock_pika::{MockPika, MockPikaConfig};
use aarnn_fpaa_orchestrator::orchestrator::{
    Command, Decision, DecisionEvent, Orchestrator, OrchestratorConfig, RhythmSource,
    decision_digest,
};
use aarnn_fpaa_orchestrator::pool::{FpaaPool, GatewayTarget, PoolConfig};
use aarnn_fpaa_orchestrator::remote::{ClientConfig, RemoteBoardConfig, RemoteFpaaBoard};
use aarnn_fpaa_orchestrator::runtime::{OrchestratorHandle, RuntimeConfig};
use aarnn_fpaa_orchestrator::selection::SlotTable;
use aarnn_fpaa_orchestrator::synthetic::{SyntheticConfig, SyntheticNetwork};
use serde_json::{Value, json};

const NODE_A: &str = "node-a-token-0123456789";
const NODE_B: &str = "node-b-token-0123456789";
const OBSERVER: &str = "observer-token-0123456";
const ADMIN: &str = "admin-token-01234567890";

fn tmpdir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "fpaa-dist-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn token_file() -> PathBuf {
    let p = tmpdir("tokens").join("tokens");
    std::fs::write(
        &p,
        format!(
            "{NODE_A} use svc-node-a\n{NODE_B} use svc-node-b\n{OBSERVER} observe svc-observer\n{ADMIN} control svc-admin\n"
        ),
    )
    .unwrap();
    p
}

fn mock(seed: u64) -> MockPika {
    MockPika::start(MockPikaConfig {
        seed,
        ..MockPikaConfig::default()
    })
    .unwrap()
}

fn config(pika: &MockPika, host: &str) -> GatewayConfig {
    let mut c = GatewayConfig {
        listen: "127.0.0.1:0".parse().unwrap(),
        pika: vec![PikaTarget {
            addr: pika.addr(),
            service_board: None,
        }],
        backend: Backend::Pika,
        host: host.into(),
        status_every: Duration::from_millis(200),
        ..GatewayConfig::default()
    };
    c.auth.mode = "dev_token".into();
    c.auth.dev_token_file = Some(token_file());
    c.lease.max_slots_per_node = 4;
    c
}

fn gateway(pika: &MockPika, host: &str, f: impl FnOnce(&mut GatewayConfig)) -> RunningGateway {
    let mut c = config(pika, host);
    f(&mut c);
    gateway::spawn(c).unwrap()
}

struct Api {
    http: reqwest::blocking::Client,
    base: String,
}

impl Api {
    fn new(gw: &RunningGateway) -> Self {
        Self {
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(10))
                .pool_max_idle_per_host(0)
                .build()
                .unwrap(),
            base: gw.url(),
        }
    }

    fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut r = self.http.request(method, format!("{}{path}", self.base));
        if let Some(t) = token {
            r = r.bearer_auth(t);
        }
        if let Some(b) = body {
            r = r.json(&b);
        }
        let resp = r.send().unwrap();
        let code = resp.status().as_u16();
        let text = resp.text().unwrap();
        (
            code,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    fn get(&self, path: &str, token: Option<&str>) -> (u16, Value) {
        self.send(reqwest::Method::GET, path, token, None)
    }

    fn post(&self, path: &str, token: Option<&str>, body: Value) -> (u16, Value) {
        self.send(reqwest::Method::POST, path, token, Some(body))
    }

    fn delete(&self, path: &str, token: Option<&str>) -> (u16, Value) {
        self.send(reqwest::Method::DELETE, path, token, None)
    }

    fn lease(&self, token: &str, node: &str, chips: &[usize]) -> (u16, Value) {
        let slots: Vec<Value> = chips.iter().map(|c| json!({"chip": c, "cab": 1})).collect();
        self.post(
            "/fpaa/v1/leases",
            Some(token),
            json!({"node_id": node, "host": format!("{node}-host"), "slots": slots,
                   "band_hz": [1.0, 100.0], "kernel": "fpaa_rhythm"}),
        )
    }
}

fn wait_for(mut f: impl FnMut() -> bool, secs: f64) -> bool {
    let until = Instant::now() + Duration::from_secs_f64(secs);
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// A small HTTP service on its own runtime (mock Customers, mock hub).
struct Service {
    addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Service {
    fn start(app: axum::Router) -> Self {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let thread = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let l = tokio::net::TcpListener::from_std(l).unwrap();
                axum::serve(l, app)
                    .with_graceful_shutdown(async move {
                        let _ = rx.await;
                    })
                    .await
                    .unwrap();
            });
        });
        Self {
            addr,
            stop: Some(tx),
            thread: Some(thread),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Path and body of each request a recording hub received.
type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// Records every JSON body POSTed to it.
fn recording_hub() -> (Service, Seen) {
    let seen: Seen = Arc::default();
    let s = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |req: axum::extract::Request| {
        let s = Arc::clone(&s);
        async move {
            let path = req.uri().path().to_string();
            let auth = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let bytes = axum::body::to_bytes(req.into_body(), 1 << 20)
                .await
                .unwrap();
            let mut v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            if let Some(o) = v.as_object_mut() {
                o.insert("_authorization".into(), json!(auth));
            }
            s.lock().unwrap().push((path, v));
            axum::Json(json!({"ok": true}))
        }
    });
    (Service::start(app), seen)
}

/// A port with nothing listening.
fn closed_port() -> String {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = l.local_addr().unwrap();
    drop(l);
    format!("http://{a}")
}

// ---------------------------------------------------------------------------
// Gateway
// ---------------------------------------------------------------------------

#[test]
fn two_nodes_contend_for_one_slot_and_the_queue_decides_the_next_holder() {
    let pika = mock(1);
    let gw = gateway(&pika, "gwhost", |_| {});
    let api = Api::new(&gw);
    let (code, a) = api.lease(NODE_A, "node-a", &[0]);
    assert_eq!(code, 201, "{a}");
    let id_a = a["lease_id"].as_str().unwrap().to_string();
    assert_eq!(a["placement"][0]["board_id"], "gwhost:0");
    // B wants the same chip: refused, queued first.
    let (code, b) = api.lease(NODE_B, "node-b", &[0]);
    assert_eq!(code, 409, "{b}");
    assert_eq!(b["error"], "slot_busy");
    assert_eq!(b["queue_position"], 1);
    // The status shows who holds what (INV-017 visibility).
    let (code, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert_eq!(code, 200);
    assert_eq!(st["slots_in_use"], 1);
    assert_eq!(st["leases"][0]["node_id"], "node-a");
    assert_eq!(st["waiting"][0]["node_id"], "node-b");
    // A releases; a third node cannot take the chip reserved for B.
    let (code, _) = api.delete(&format!("/fpaa/v1/leases/{id_a}"), Some(NODE_A));
    assert_eq!(code, 200);
    let (code, c) = api.lease(ADMIN, "node-c", &[0]);
    assert_eq!(code, 409, "{c}");
    assert_eq!(c["reserved"], true);
    let (code, b) = api.lease(NODE_B, "node-b", &[0]);
    assert_eq!(code, 201, "{b}");
    // A's old lease is gone for good.
    let (code, _) = api.post(
        &format!("/fpaa/v1/leases/{id_a}/rhythm"),
        Some(NODE_A),
        json!({"chip": 0, "cab": 1, "hz": 10.0}),
    );
    assert_eq!(code, 404);
}

#[test]
fn leases_expire_without_renewal_and_survive_with_it() {
    let pika = mock(2);
    let gw = gateway(&pika, "gwhost", |c| {
        c.lease.ttl_ms = 600;
        c.lease.renew_ms = 200;
    });
    let api = Api::new(&gw);
    let (_, a) = api.lease(NODE_A, "node-a", &[0]);
    let id_a = a["lease_id"].as_str().unwrap().to_string();
    let (_, b) = api.lease(NODE_A, "node-a", &[1]);
    let id_b = b["lease_id"].as_str().unwrap().to_string();
    // Renew B every 150 ms for 1.2 s; leave A alone.
    for _ in 0..8 {
        std::thread::sleep(Duration::from_millis(150));
        let (code, r) = api.post(
            &format!("/fpaa/v1/leases/{id_b}/renew"),
            Some(NODE_A),
            json!({}),
        );
        assert_eq!(code, 200, "{r}");
    }
    let (code, r) = api.post(
        &format!("/fpaa/v1/leases/{id_a}/renew"),
        Some(NODE_A),
        json!({}),
    );
    assert_eq!(code, 410, "A expired: {r}");
    assert_eq!(r["error"], "lease_gone");
    let (code, _) = api.post(
        &format!("/fpaa/v1/leases/{id_b}/rhythm"),
        Some(NODE_A),
        json!({"chip": 1, "cab": 1, "hz": 12.0}),
    );
    assert_eq!(code, 200, "B, renewed, is alive");
    // The expired chip is free for the next holder.
    let (code, _) = api.lease(NODE_B, "node-b", &[0]);
    assert_eq!(code, 201);
}

#[test]
fn auth_is_required_and_scoped() {
    let pika = mock(3);
    let gw = gateway(&pika, "gwhost", |_| {});
    let api = Api::new(&gw);
    assert_eq!(api.get("/healthz", None).0, 200);
    assert_eq!(api.get("/fpaa/v1/status", None).0, 401);
    assert_eq!(
        api.get("/fpaa/v1/status", Some("wrong-token-0000000000")).0,
        401
    );
    assert_eq!(api.get("/fpaa/v1/status", Some(OBSERVER)).0, 200);
    let (code, e) = api.lease(OBSERVER, "node-o", &[0]);
    assert_eq!(code, 403, "observe cannot lease: {e}");
    assert_eq!(api.lease("wrong-token-0000000000", "x", &[0]).0, 401);
    // Only control stops leasing.
    assert_eq!(
        api.post("/fpaa/v1/admin/stop", Some(NODE_A), json!({})).0,
        403
    );
    let (code, _) = api.lease(NODE_A, "node-a", &[0]);
    assert_eq!(code, 201);
    let (code, s) = api.post("/fpaa/v1/admin/stop", Some(ADMIN), json!({}));
    assert_eq!(code, 200);
    assert_eq!(s["revoked"].as_array().unwrap().len(), 1);
    let (code, e) = api.lease(NODE_A, "node-a", &[0]);
    assert_eq!((code, e["error"].as_str()), (503, Some("stopped")));
    assert_eq!(
        api.post("/fpaa/v1/admin/resume", Some(ADMIN), json!({})).0,
        200
    );
    assert_eq!(api.lease(NODE_A, "node-a", &[0]).0, 201);
    let metrics = api.get("/metrics", None).1;
    let text = metrics.as_str().unwrap();
    assert!(text.contains("fpaa_gateway_auth_denied_total"));
    assert!(text.contains("event=\"revoked\"} 1"), "{text}");
}

#[test]
fn remote_operations_are_refused_on_unleased_slots_and_only_sanctioned_ops_reach_the_board() {
    let pika = mock(4);
    let gw = gateway(&pika, "gwhost", |_| {});
    let api = Api::new(&gw);
    let (_, a) = api.lease(NODE_A, "node-a", &[0]);
    let id = a["lease_id"].as_str().unwrap().to_string();
    let rhythm = |chip: usize, hz: f64, token: &str| {
        api.post(
            &format!("/fpaa/v1/leases/{id}/rhythm"),
            Some(token),
            json!({"chip": chip, "cab": 1, "hz": hz}),
        )
    };
    let (code, r) = rhythm(0, 10.0, NODE_A);
    assert_eq!(code, 200, "{r}");
    assert!(r["expected_hz"].as_f64().is_some());
    assert!(r["gateway_ms"].as_f64().is_some());
    // Another chip, or another principal's use of this lease: refused.
    let (code, e) = rhythm(1, 10.0, NODE_A);
    assert_eq!((code, e["error"].as_str()), (403, Some("not_leased")));
    assert_eq!(rhythm(0, 10.0, NODE_B).0, 404);
    let (code, e) = api.post(
        &format!("/fpaa/v1/leases/{id}/measure"),
        Some(NODE_A),
        json!({"chip": 1, "expected_hz": 10.0}),
    );
    assert_eq!((code, e["error"].as_str()), (403, Some("not_leased")));
    let (code, m) = api.post(
        &format!("/fpaa/v1/leases/{id}/measure"),
        Some(NODE_A),
        json!({"chip": 0, "expected_hz": 10.0}),
    );
    assert_eq!(code, 200, "{m}");
    assert!((m["hz"].as_f64().unwrap() / 10.0 - 1.0).abs() < 0.03);
    assert!(m["uncertainty_hz"].as_f64().unwrap() > 0.0);
    // Outside the lease's band, malformed, or oversized: refused.
    assert_eq!(rhythm(0, 500.0, NODE_A).0, 400);
    assert_eq!(
        api.post(
            &format!("/fpaa/v1/leases/{id}/rhythm"),
            Some(NODE_A),
            json!({"chip": 0, "cab": 1, "hz": 10.0, "raw": [1, 2]}),
        )
        .0,
        400
    );
    let (code, e) = api.post(
        "/fpaa/v1/leases",
        Some(NODE_A),
        json!({"node_id": "bad node", "host": "h", "slots": [{"chip": 2, "cab": 1}],
               "band_hz": [1.0, 100.0], "kernel": "fpaa_rhythm"}),
    );
    assert_eq!(code, 400, "{e}");
    // A whole-chip kernel no primary here composes: capacity packing cannot
    // create (and remote programming is never offered).
    let (code, e) = api.post(
        "/fpaa/v1/leases",
        Some(NODE_A),
        json!({"node_id": "n", "host": "h", "slots": [{"chip": 2, "cab": 1}],
               "band_hz": [1.0, 100.0], "kernel": "active_dendrite"}),
    );
    assert_eq!(
        (code, e["error"].as_str()),
        (409, Some("no_circuit")),
        "{e}"
    );
    let (code, _) = api.post(
        "/fpaa/v1/leases",
        Some(NODE_A),
        json!({"node_id": "n", "host": "h", "slots": [{"chip": 2, "cab": 1}],
               "band_hz": [1.0, 100.0], "kernel": "nonsense"}),
    );
    assert_eq!(code, 400);
    // Over the body cap: 413, or the connection reset by a server that
    // stopped reading (either way nothing is processed).
    let big = json!({"pad": "x".repeat(64 * 1024)});
    match api
        .http
        .post(format!("{}/fpaa/v1/leases", api.base))
        .bearer_auth(NODE_A)
        .json(&big)
        .send()
    {
        Ok(r) => assert_eq!(r.status().as_u16(), 413),
        Err(e) => assert!(!e.is_timeout(), "{e}"),
    }
    assert_eq!(api.get("/healthz", None).0, 200);
    // There is no route to program, heal, sweep or poke the board.
    for path in ["program", "heal", "sweep", "update", "write", "osc"] {
        let (code, _) = api.post(
            &format!("/fpaa/v1/leases/{id}/{path}"),
            Some(ADMIN),
            json!({}),
        );
        assert_eq!(code, 404, "{path}");
        assert_eq!(
            api.post(&format!("/fpaa/v1/{path}"), Some(ADMIN), json!({}))
                .0,
            404
        );
    }
    let ops: BTreeSet<String> = pika.ops().into_iter().collect();
    let sanctioned: BTreeSet<String> = ["status", "band", "rhythm", "measure"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert!(ops.is_subset(&sanctioned), "{ops:?}");
}

#[test]
fn requests_are_rate_limited() {
    let pika = mock(5);
    let gw = gateway(&pika, "gwhost", |c| {
        c.rate_per_s = 1.0;
        c.rate_burst = 3.0;
    });
    let api = Api::new(&gw);
    let codes: Vec<u16> = (0..6)
        .map(|_| api.get("/fpaa/v1/status", Some(OBSERVER)).0)
        .collect();
    assert_eq!(&codes[..3], &[200, 200, 200]);
    assert!(codes[3..].contains(&429), "{codes:?}");
}

#[test]
fn service_access_tokens_are_checked_with_customers() {
    // Customers' /api/session, keyed by the bearer token.
    let app = axum::Router::new().route(
        "/api/session",
        axum::routing::get(|headers: axum::http::HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let body = match auth {
                "Bearer svc-use" => json!({"authenticated": true, "user": "svc-aarnn-cpu-b",
                    "identity_type": "service_account",
                    "service_access": {"fpaa": {"access_level": "use", "can_observe": true, "can_use": true, "can_control": false}}}),
                "Bearer svc-none" => json!({"authenticated": true, "user": "svc-other",
                    "identity_type": "service_account",
                    "service_access": {"aarnn": {"access_level": "control"}}}),
                _ => return (axum::http::StatusCode::UNAUTHORIZED, axum::Json(json!({}))),
            };
            (axum::http::StatusCode::OK, axum::Json(body))
        }),
    );
    let customers = Service::start(app);
    let pika = mock(6);
    let mut c = config(&pika, "gwhost");
    c.auth.mode = "service_access".into();
    c.auth.customers_api_base = Some(customers.url());
    let gw = gateway::spawn(c).unwrap();
    let api = Api::new(&gw);
    assert_eq!(api.lease("svc-use", "cpu-b", &[0]).0, 201);
    assert_eq!(
        api.lease("svc-none", "cpu-c", &[1]).0,
        403,
        "no fpaa entry: no grant"
    );
    assert_eq!(api.lease("svc-bad", "cpu-d", &[1]).0, 401);
    drop(customers);
    // Customers gone: a new token cannot be checked (cached ones still can).
    assert_eq!(api.lease("svc-fresh", "cpu-e", &[2]).0, 503);
    assert_eq!(api.get("/fpaa/v1/status", Some("svc-use")).0, 200);
}

#[test]
fn heartbeats_reach_the_hub_and_a_missing_hub_never_blocks() {
    let (hub, seen) = recording_hub();
    let dir = tmpdir("hubtoken");
    let hub_token = dir.join("hub-token");
    std::fs::write(&hub_token, "hub-secret\n").unwrap();
    let pika = mock(7);
    let gw = gateway(&pika, "pika-host", |c| {
        c.hub = Some(gateway::HubConfig {
            url: hub.url(),
            token_file: Some(hub_token.clone()),
            interval: Duration::from_millis(150),
        });
    });
    let api = Api::new(&gw);
    assert_eq!(api.lease(NODE_A, "cpu-b", &[2]).0, 201);
    assert!(
        wait_for(
            || seen
                .lock()
                .unwrap()
                .iter()
                .any(|(_, v)| v["slots_in_use"] == 1 && v["healthy"] == true),
            10.0
        ),
        "no heartbeat with the lease"
    );
    let (path, hb) = seen
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(_, v)| v["slots_in_use"] == 1)
        .cloned()
        .unwrap();
    assert_eq!(path, "/api/ames/v1/fpaa/boards/heartbeat");
    for k in [
        "board_id",
        "host",
        "endpoint",
        "chips",
        "slots_total",
        "slots_in_use",
        "leases",
        "kernels_available",
        "healthy",
        "needs_heal",
        "interval_s",
        "version",
        // v1.2 packing.
        "resources_total",
        "resources_in_use",
        "circuits",
        "consumers",
        "packing_efficiency",
        "shared_leases",
        // Stacking.
        "stack_positions_used",
        "stack_positions_max",
        "stack_index",
    ] {
        assert!(hb.get(k).is_some(), "heartbeat missing {k}: {hb}");
    }
    assert_eq!(hb["resources_total"]["cabs"], 4);
    assert_eq!(hb["resources_in_use"]["cabs"], 1);
    assert_eq!(hb["packing_efficiency"], 0.25);
    assert_eq!(hb["consumers"], 1);
    assert_eq!(hb["circuits"][0]["consumers"], 1);
    assert_eq!(hb["circuits"][0]["shared"], false);
    assert_eq!(hb["stack_positions_used"], 1);
    assert_eq!(hb["stack_positions_max"], 8);
    assert_eq!(hb["board_id"], "pika-host:0");
    assert_eq!(hb["host"], "pika-host");
    assert_eq!(hb["chips"], 4);
    assert_eq!(hb["slots_total"], 4);
    assert_eq!(hb["kernels_available"], json!(["fpaa_rhythm"]));
    let lease = &hb["leases"][0];
    for k in [
        "lease_id",
        "node_id",
        "chip",
        "cab",
        "since_unix_s",
        "ttl_s",
    ] {
        assert!(lease.get(k).is_some(), "lease entry missing {k}");
    }
    assert_eq!(lease["node_id"], "cpu-b");
    assert_eq!(lease["chip"], 2);
    assert_eq!(hb["_authorization"], "Bearer hub-secret");

    // A gateway whose hub does not exist serves as usual.
    let pika2 = mock(8);
    let gw2 = gateway(&pika2, "gwhost", |c| {
        c.hub = Some(gateway::HubConfig {
            url: closed_port(),
            token_file: None,
            interval: Duration::from_millis(100),
        });
    });
    let api2 = Api::new(&gw2);
    std::thread::sleep(Duration::from_millis(400));
    let t0 = Instant::now();
    assert_eq!(api2.lease(NODE_A, "cpu-b", &[0]).0, 201);
    assert!(t0.elapsed() < Duration::from_secs(2));
    let text = api2.get("/metrics", None).1;
    assert!(
        text.as_str()
            .unwrap()
            .contains("fpaa_gateway_hub_heartbeats_total{host=\"gwhost\",outcome=\"error\"}"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// Node side
// ---------------------------------------------------------------------------

fn client(token: &str, quantum_ms: f64) -> ClientConfig {
    ClientConfig {
        token: Some(token.into()),
        staleness_quantum_ms: quantum_ms,
        ..ClientConfig::default()
    }
}

#[test]
fn remote_board_leases_renews_measures_and_gives_back() {
    let pika = mock(9);
    // The lease must outlive a late renewal on a loaded CI runner: with a
    // 600 ms TTL and 150 ms renewals, a renewal more than 450 ms late lost
    // the lease (two concurrent test processes, 11 Dec 2026).
    let gw = gateway(&pika, "pika-host", |c| {
        c.lease.ttl_ms = 2000;
        c.lease.renew_ms = 250;
    });
    let mut b = RemoteFpaaBoard::new(RemoteBoardConfig {
        endpoint: gw.url(),
        node_id: "cpu-b".into(),
        node_host: "cpu-b".into(),
        kernel: "fpaa_rhythm".into(),
        client: client(NODE_A, 5.0),
        mode: LeaseMode::Exclusive,
        tolerance_pct: 2.0,
    });
    assert!(b.status().unwrap().usable().is_ok());
    assert!(
        b.is_hardware(),
        "the gateway says its backend is pika serve"
    );
    let slot = FpaaSlot { chip: 3, cab: 1 };
    assert!(b.set_rhythm(slot, 10.0).is_err(), "no lease yet");
    b.prepare(slot, 1.0, 100.0).unwrap();
    let applied = b.set_rhythm(slot, 10.0).unwrap();
    assert!(applied.config.is_some(), "codes and clocks come back");
    let m = b.measure(slot, 10.0).unwrap();
    assert!((m.hz / 10.0 - 1.0).abs() < 0.03);
    assert!(m.age_ms >= 5.0 && m.age_ms % 5.0 == 0.0, "age {}", m.age_ms);
    // Held well past the TTL by the background renewals.
    std::thread::sleep(Duration::from_millis(4500));
    b.set_rhythm(slot, 11.0).unwrap();
    assert!(b.stats().renewals >= 3, "{:?}", b.stats());
    let loc = b.locate(3).unwrap();
    assert_eq!(
        (loc.board_id.as_str(), loc.host.as_str()),
        ("pika-host:0", "pika-host")
    );
    // Given back: the gateway shows no lease.
    b.release(slot);
    let api = Api::new(&gw);
    assert_eq!(
        api.get("/fpaa/v1/status", Some(OBSERVER)).1["slots_in_use"],
        0
    );
    // A revoked lease fails the next write (the orchestrator then falls
    // back to software).
    b.prepare(slot, 1.0, 100.0).unwrap();
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    let id = st["leases"][0]["lease_id"].as_str().unwrap().to_string();
    assert_eq!(
        api.delete(&format!("/fpaa/v1/leases/{id}"), Some(ADMIN)).0,
        200
    );
    assert!(b.set_rhythm(slot, 12.0).is_err());
    // Dropping the board gives its leases back before drop returns (a
    // node that exits right after must not leave them to expire).
    b.prepare(slot, 1.0, 100.0).unwrap();
    assert_eq!(
        api.get("/fpaa/v1/status", Some(OBSERVER)).1["slots_in_use"],
        1
    );
    drop(b);
    assert_eq!(
        api.get("/fpaa/v1/status", Some(OBSERVER)).1["slots_in_use"],
        0
    );
}

/// Forwards TCP to `upstream`, holding every client->server chunk for
/// `delay` (a far-away gateway).
fn delay_proxy(upstream: SocketAddr, delay: Duration) -> (SocketAddr, Arc<AtomicBool>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let s = Arc::clone(&stop);
    l.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        while !s.load(Ordering::Relaxed) {
            let Ok((client, _)) = l.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = client.set_nonblocking(false);
            let Ok(server) = TcpStream::connect(upstream) else {
                continue;
            };
            let pump = |mut from: TcpStream, mut to: TcpStream, wait: Duration| {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 16 * 1024];
                    loop {
                        match from.read(&mut buf) {
                            Ok(0) | Err(_) => {
                                let _ = to.shutdown(std::net::Shutdown::Write);
                                return;
                            }
                            Ok(n) => {
                                std::thread::sleep(wait);
                                if to.write_all(&buf[..n]).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            };
            pump(
                client.try_clone().unwrap(),
                server.try_clone().unwrap(),
                delay,
            );
            pump(server, client, Duration::ZERO);
        }
    });
    (addr, stop)
}

fn two_slot_mock(seed: u64, legacy: bool) -> MockPika {
    MockPika::start(MockPikaConfig {
        seed,
        cabs: vec![2, 3],
        routes: if legacy {
            Vec::new()
        } else {
            vec![(2, Io5Pin::P), (3, Io5Pin::N)]
        },
        legacy,
        ..MockPikaConfig::default()
    })
    .unwrap()
}

#[test]
fn a_two_slot_gateway_measures_both_outputs_of_a_chip_apart() {
    let pika = two_slot_mock(31, false);
    let gw = gateway(&pika, "pika-host", |c| {
        c.cabs = gateway::two_slot_cabs(4);
        c.lease.max_slots_per_node = 8;
    });
    let api = Api::new(&gw);
    // Eight measured slots, each naming the pin a measurement reads.
    let (code, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert_eq!(code, 200, "{st}");
    let slots = st["slots"].as_array().unwrap();
    assert_eq!(slots.len(), 8);
    assert!(slots.iter().all(|s| s["measurable"] == true));
    assert_eq!(slots.iter().filter(|s| s["pin"] == "N").count(), 4);
    assert_eq!(slots.iter().filter(|s| s["pin"] == "P").count(), 4);

    // A node drives both outputs of chip 0, each measured on its own pin.
    let mut b = RemoteFpaaBoard::new(RemoteBoardConfig {
        endpoint: gw.url(),
        node_id: "cpu-b".into(),
        node_host: "cpu-b".into(),
        kernel: "fpaa_rhythm".into(),
        client: client(NODE_A, 5.0),
        mode: LeaseMode::Exclusive,
        tolerance_pct: 2.0,
    });
    assert!(b.status().unwrap().usable().is_ok());
    let (p, n) = (FpaaSlot { chip: 0, cab: 2 }, FpaaSlot { chip: 0, cab: 3 });
    for (slot, hz) in [(p, 10.0), (n, 40.0)] {
        b.prepare(slot, 1.0, 100.0).unwrap();
        b.set_rhythm(slot, hz).unwrap();
    }
    let (mp, mn) = (b.measure(p, 10.0).unwrap(), b.measure(n, 40.0).unwrap());
    assert!((mp.hz / 10.0 - 1.0).abs() < 0.03, "IO5P {}", mp.hz);
    assert!((mn.hz / 40.0 - 1.0).abs() < 0.03, "IO5N {}", mn.hz);
    let tp = pika.true_hz(0).unwrap();
    assert!((tp / 10.0 - 1.0).abs() < 0.03, "chip 0 CAB 2 runs at {tp}");

    // One lease holding both outputs of a chip must say which it measures.
    let (code, l) = api.post(
        "/fpaa/v1/leases",
        Some(NODE_B),
        json!({"node_id": "cpu-f", "host": "cpu-f-host",
               "slots": [{"chip": 2, "cab": 2}, {"chip": 2, "cab": 3}],
               "band_hz": [1.0, 100.0], "kernel": "fpaa_rhythm"}),
    );
    assert_eq!(code, 201, "{l}");
    let id = l["lease_id"].as_str().unwrap().to_string();
    for (cab, hz) in [(2, 12.0), (3, 30.0)] {
        let (code, r) = api.post(
            &format!("/fpaa/v1/leases/{id}/rhythm"),
            Some(NODE_B),
            json!({"chip": 2, "cab": cab, "hz": hz}),
        );
        assert_eq!(code, 200, "{r}");
    }
    let measure =
        |body: Value| api.post(&format!("/fpaa/v1/leases/{id}/measure"), Some(NODE_B), body);
    let (code, e) = measure(json!({"chip": 2, "expected_hz": 30.0}));
    assert_eq!(code, 400, "{e}");
    let (code, m) = measure(json!({"chip": 2, "cab": 3, "expected_hz": 30.0}));
    assert_eq!(code, 200, "{m}");
    assert_eq!((m["cab"].as_u64(), m["pin"].as_str()), (Some(3), Some("N")));
    assert!((m["hz"].as_f64().unwrap() / 30.0 - 1.0).abs() < 0.03, "{m}");
    let (code, m) = measure(json!({"chip": 2, "cab": 2, "expected_hz": 12.0}));
    assert_eq!(code, 200, "{m}");
    assert_eq!(m["pin"].as_str(), Some("P"));
    assert!((m["hz"].as_f64().unwrap() / 12.0 - 1.0).abs() < 0.03, "{m}");
    let (code, _) = measure(json!({"chip": 2, "cab": 4, "expected_hz": 12.0}));
    assert_eq!(code, 403, "CAB 4 is not in the lease");

    // A pika serve older than pins reads IO5P whatever is asked and names
    // no pin: the gateway refuses rather than report the wrong oscillator.
    let old = two_slot_mock(32, true);
    let gw_old = gateway(&old, "pika-host", |c| {
        c.cabs = gateway::two_slot_cabs(4);
        c.lease.max_slots_per_node = 8;
    });
    let mut b = RemoteFpaaBoard::new(RemoteBoardConfig {
        endpoint: gw_old.url(),
        node_id: "cpu-b".into(),
        node_host: "cpu-b".into(),
        kernel: "fpaa_rhythm".into(),
        client: client(NODE_A, 5.0),
        mode: LeaseMode::Exclusive,
        tolerance_pct: 2.0,
    });
    assert!(b.status().unwrap().usable().is_ok());
    for (slot, hz) in [(p, 10.0), (n, 40.0)] {
        b.prepare(slot, 1.0, 100.0).unwrap();
        b.set_rhythm(slot, hz).unwrap();
    }
    let e = b.measure(n, 40.0).unwrap_err().to_string();
    assert!(e.contains("IO5N"), "{e}");
    assert!(
        b.measure(p, 10.0).is_err(),
        "a pin cannot be confirmed either"
    );

    // A current pika serve whose board still runs Okika 4osc (no routes:
    // IO5P shows CAB 1 only) refuses to measure CAB 2 or 3 on any pin.
    let four = MockPika::start(MockPikaConfig {
        seed: 33,
        cabs: vec![2, 3],
        ..MockPikaConfig::default()
    })
    .unwrap();
    let gw_four = gateway(&four, "pika-host", |c| {
        c.cabs = gateway::two_slot_cabs(4);
        c.lease.max_slots_per_node = 8;
    });
    let mut b = RemoteFpaaBoard::new(RemoteBoardConfig {
        endpoint: gw_four.url(),
        node_id: "cpu-b".into(),
        node_host: "cpu-b".into(),
        kernel: "fpaa_rhythm".into(),
        client: client(NODE_A, 5.0),
        mode: LeaseMode::Exclusive,
        tolerance_pct: 2.0,
    });
    assert!(b.status().unwrap().usable().is_ok());
    for (slot, hz) in [(p, 10.0), (n, 40.0)] {
        b.prepare(slot, 1.0, 100.0).unwrap();
        b.set_rhythm(slot, hz).unwrap();
        let e = b.measure(slot, hz).unwrap_err().to_string();
        assert!(e.contains("reaches no IO5 pin"), "{e}");
    }
}

#[test]
fn one_node_runs_two_layers_on_one_chip_with_a_two_slot_gateway() {
    let pika = two_slot_mock(41, false);
    let gw = gateway(&pika, "pika-host", |c| {
        c.cabs = gateway::two_slot_cabs(4);
        c.lease.max_slots_per_node = 8;
    });
    // The node may use chip 0 only: two layers fit, one per pin.
    let run = run_node(&gw.url(), NODE_A, "node-a", "0", 41, 25_000);
    let mut used = BTreeSet::new();
    for c in &run.commands {
        if let Command::SetLayerRhythm {
            layer,
            source: RhythmSource::Fpaa { chip, cab, .. },
            ..
        } = c
        {
            assert_eq!(*chip, 0);
            used.insert((*layer, *cab));
        }
    }
    let cabs: BTreeSet<u8> = used.iter().map(|(_, c)| *c).collect();
    let layers: BTreeSet<u32> = used.iter().map(|(l, _)| *l).collect();
    assert_eq!(cabs, BTreeSet::from([2, 3]), "{used:?}");
    assert_eq!(layers.len(), 2, "{used:?}");
}

#[test]
fn pool_prefers_the_same_host_then_the_lowest_round_trip() {
    let (p1, p2, p3) = (mock(11), mock(12), mock(13));
    let near = gateway(&p1, "cpu-b", |_| {});
    let fast = gateway(&p2, "cpu-c", |_| {});
    let slow_gw = gateway(&p3, "cpu-d", |_| {});
    // Chips are numbered once, from each gateway's first probe, and that
    // probe includes connection setup. On a loaded CI runner a loopback
    // first probe has taken more than 40 ms (gpu-a, 11 Dec 2026), which ranked
    // the "fast" gateway behind the slow one, so the margin is wide.
    let (slow_addr, stop) = delay_proxy(slow_gw.addr, Duration::from_millis(250));
    let mut cfg = PoolConfig::new("cpu_b_node", "cpu-b");
    cfg.client = client(NODE_A, 5.0);
    // Listed worst first: the order must not matter.
    cfg.gateways = vec![
        GatewayTarget::parse(&format!("http://{slow_addr}")).unwrap(),
        GatewayTarget::parse(&fast.url()).unwrap(),
        GatewayTarget::parse(&format!("{}#0+1", near.url())).unwrap(),
    ];
    let mut pool = FpaaPool::new(cfg);
    // All three listen on loopback; their own host names decide locality
    // (cpu-c and cpu-d are remote, as through a tunnel).
    assert!(pool.status().unwrap().usable().is_ok());
    let offers = pool.inventory().unwrap();
    assert_eq!(
        offers.len(),
        2 + 4 + 4,
        "the near gateway is pinned to chips 0+1"
    );
    let board_of = |chip: usize| pool.locate(chip).unwrap().board_id;
    // Chips are numbered best first: this host, then the fast remote.
    assert_eq!(board_of(0), "cpu-b:0");
    assert_eq!(board_of(1), "cpu-b:0");
    assert_eq!(board_of(2), "cpu-c:0");
    assert_eq!(board_of(6), "cpu-d:0");
    let rank = |board: &str| {
        offers
            .iter()
            .find(|o| pool.locate(o.slot.chip).unwrap().board_id == board)
            .unwrap()
            .rank
    };
    let links = pool.links();
    assert!(
        links
            .iter()
            .find(|l| l.board_id == "cpu-b:0")
            .unwrap()
            .same_host
    );
    assert!(
        !links
            .iter()
            .find(|l| l.board_id == "cpu-d:0")
            .unwrap()
            .same_host
    );
    assert_eq!(rank("cpu-b:0"), 0);
    assert!(
        rank("cpu-c:0") > 0 && rank("cpu-c:0") < rank("cpu-d:0"),
        "near {} fast {} slow {}",
        rank("cpu-b:0"),
        rank("cpu-c:0"),
        rank("cpu-d:0")
    );
    // The orchestrator's slot table takes them in that order.
    let mut t = SlotTable::new(Vec::new(), true);
    t.update(&offers);
    let mut order = Vec::new();
    for layer in 0..10u32 {
        let s = t.free_slot(0).unwrap();
        assert!(t.assign(s, layer, 0));
        order.push(board_of(s.chip));
    }
    assert_eq!(&order[..2], &["cpu-b:0", "cpu-b:0"]);
    assert!(order[2..6].iter().all(|b| b == "cpu-c:0"), "{order:?}");
    assert!(order[6..].iter().all(|b| b == "cpu-d:0"), "{order:?}");
    // The local chip ids map back to each board's own chips.
    assert_eq!(pool.locate(2).unwrap().local_chip, 0);
    stop.store(true, Ordering::Relaxed);
}

#[test]
fn links_of_one_node_never_queue_for_each_others_cab() {
    // A process runs one link per managed network, all under the node's
    // id. Seen 7 Dec 2026: the second link kept naming the first link's
    // CAB (it looked like the node's own), queued behind it for good and
    // left the layer in software while other CABs were free.
    let p = mock(21);
    let gw = gateway(&p, "pika-host", |_| {});
    let link = || {
        let mut cfg = PoolConfig::new("tenant-aarnn-cpu-b", "cpu-b");
        cfg.client = client(NODE_A, 5.0);
        cfg.probe_every = Duration::from_millis(50);
        cfg.gateways = vec![GatewayTarget::parse(&gw.url()).unwrap()];
        FpaaPool::new(cfg)
    };
    let (mut first, mut second) = (link(), link());
    // `inventory` answers only when the offers change; keep the latest.
    let (mut first_offers, mut second_offers) = (Vec::new(), Vec::new());
    let pick = |offers: &[aarnn_fpaa_orchestrator::board::SlotOffer]| {
        let mut t = SlotTable::new(Vec::new(), true);
        t.update(offers);
        t.free_slot(0).unwrap()
    };
    assert!(first.status().unwrap().usable().is_ok());
    first_offers = first.inventory().unwrap_or(first_offers);
    let taken = pick(&first_offers);
    first.prepare(taken, 1.0, 100.0).unwrap();
    // Once the gateway reports the lease, the sibling ranks that CAB behind
    // every free one.
    let behind_free = wait_for(
        || {
            let _ = second.status();
            if let Some(o) = second.inventory() {
                second_offers = o;
            }
            let held = second_offers
                .iter()
                .find(|x| x.slot == taken)
                .map(|x| x.rank);
            let free = second_offers
                .iter()
                .filter(|x| x.slot != taken)
                .map(|x| x.rank)
                .min();
            held.zip(free).is_some_and(|(h, f)| h > f)
        },
        5.0,
    );
    assert!(behind_free, "{second_offers:?}");
    let next = pick(&second_offers);
    assert_ne!(next, taken);
    second
        .prepare(next, 1.0, 100.0)
        .expect("a free CAB is granted, not queued");
    // The holder still ranks its own CAB first.
    let _ = first.status();
    if let Some(o) = first.inventory() {
        first_offers = o;
    }
    let best = first_offers.iter().map(|o| o.rank).min().unwrap();
    assert_eq!(
        first_offers.iter().find(|o| o.slot == taken).unwrap().rank,
        best
    );
}

/// Drive a synchronous orchestrator on a synthetic network.
fn drive(o: &mut Orchestrator, net: &mut SyntheticNetwork, ticks: u64, cmds: &mut Vec<Command>) {
    for _ in 0..ticks {
        let frame = net.step();
        let tick = frame.tick;
        o.observe(&frame);
        if tick.is_multiple_of(10) {
            let c = o.plan(tick);
            cmds.extend(c.clone());
            net.apply(c);
        }
    }
}

fn is_fpaa(c: &Command) -> bool {
    matches!(
        c,
        Command::SetLayerRhythm {
            source: RhythmSource::Fpaa { .. },
            ..
        }
    )
}

#[test]
fn a_remote_failure_moves_layers_to_software_and_shows_as_unmet_demand() {
    let pika = mock(14);
    let gw = gateway(&pika, "pika-host", |_| {});
    let mut cfg = PoolConfig::new("cpu_b_node", "cpu-b");
    cfg.client = client(NODE_A, 5.0);
    cfg.gateways = vec![GatewayTarget::parse(&gw.url()).unwrap()];
    cfg.probe_every = Duration::from_millis(100);
    let mut o = Orchestrator::new(
        OrchestratorConfig {
            seed: 4,
            fpaa_slots: Vec::new(),
            ..OrchestratorConfig::default()
        },
        Box::new(FpaaPool::new(cfg)),
    );
    let mut net = SyntheticNetwork::new(&SyntheticConfig {
        layers: 4,
        seed: 4,
        dt_ms: 1.0,
    });
    let mut cmds = Vec::new();
    drive(&mut o, &mut net, 60_000, &mut cmds);
    assert!(cmds.iter().any(is_fpaa), "the remote FPAA was never used");
    let inventory = o
        .decisions()
        .iter()
        .find(|d| d.event == DecisionEvent::Board && d.reason.starts_with("inventory"))
        .expect("the pool's slots are recorded");
    assert!(
        inventory.reason.contains("pika-host:0 on pika-host"),
        "{}",
        inventory.reason
    );
    let served_before = o.demand_snapshot().layers_fpaa_served;
    // The gateway goes away.
    let down_tick = net.tick();
    gw.shutdown();
    let n = cmds.len();
    drive(&mut o, &mut net, 40_000, &mut cmds);
    let after: Vec<&Command> = cmds[n..].iter().collect();
    assert!(
        o.decisions().iter().any(|d| d.tick >= down_tick
            && (d.event == DecisionEvent::Fallback || d.event == DecisionEvent::Board)),
        "no fallback after the gateway went away"
    );
    assert!(
        !after.iter().any(|c| is_fpaa(c)),
        "FPAA commands after the board was gone"
    );
    assert!(
        after.iter().any(|c| matches!(
            c,
            Command::SetLayerRhythm {
                source: RhythmSource::Software,
                ..
            }
        )),
        "rhythms carried on in software"
    );
    let snap = o.demand_snapshot();
    assert_eq!(snap.layers_fpaa_served, 0);
    assert!(
        snap.layers_wanting_fpaa_unserved > 0,
        "served {served_before} before; now {snap:?}"
    );
    assert!(!snap.links[0].usable);
}

// ---------------------------------------------------------------------------
// End to end: two nodes, one gateway
// ---------------------------------------------------------------------------

struct NodeRun {
    digest: String,
    decisions: Vec<Decision>,
    commands: Vec<Command>,
}

fn run_node(gw_url: &str, token: &str, node: &str, chips: &str, seed: u64, ticks: u64) -> NodeRun {
    let mut pc = PoolConfig::new(node, "node-host");
    pc.client = client(token, 250.0);
    pc.gateways = vec![GatewayTarget::parse(&format!("{gw_url}#{chips}")).unwrap()];
    let h = OrchestratorHandle::spawn(
        OrchestratorConfig {
            seed,
            fpaa_slots: Vec::new(),
            ..OrchestratorConfig::default()
        },
        Box::new(FpaaPool::new(pc)),
        RuntimeConfig {
            plan_every_ticks: 10,
            ..RuntimeConfig::default()
        },
    )
    .unwrap();
    let mut net = SyntheticNetwork::new(&SyntheticConfig {
        layers: 2,
        seed,
        dt_ms: 1.0,
    });
    let mut decisions = Vec::new();
    let mut commands = Vec::new();
    let mut offered = 0u64;
    for _ in 0..ticks {
        // Lock step: the worker takes each frame (and plans) before the
        // network moves on, so the run depends only on the frames.
        let frame = net.step();
        while !h.offer(frame.clone()) {
            std::thread::sleep(Duration::from_micros(100));
        }
        offered += 1;
        while h.stats().frames_processed < offered {
            assert!(h.stats().worker_alive, "{:?}", h.stats().last_error);
            std::thread::yield_now();
        }
        let c = h.drain_commands();
        commands.extend(c.clone());
        net.apply(c);
        decisions.extend(h.drain_decisions());
    }
    decisions.extend(h.drain_decisions());
    assert_eq!(h.stats().frames_dropped, 0);
    h.shutdown();
    NodeRun {
        digest: decision_digest(&decisions),
        decisions,
        commands,
    }
}

fn two_nodes(seed: u64) -> (NodeRun, NodeRun, BTreeSet<String>, Vec<String>) {
    let pika = MockPika::start(MockPikaConfig {
        seed,
        reject_probability: 0.02,
        ..MockPikaConfig::default()
    })
    .unwrap();
    let gw = gateway(&pika, "pika-host", |c| c.lease.max_slots_per_node = 2);
    let url = gw.url();
    // Watch who holds leases while the nodes run.
    let holders: Arc<Mutex<BTreeSet<String>>> = Arc::default();
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = {
        let (holders, stop, api) = (Arc::clone(&holders), Arc::clone(&stop), Api::new(&gw));
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
                for l in st["leases"].as_array().into_iter().flatten() {
                    holders
                        .lock()
                        .unwrap()
                        .insert(l["node_id"].as_str().unwrap_or("").to_string());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    let (ua, ub) = (url.clone(), url.clone());
    let a = std::thread::spawn(move || run_node(&ua, NODE_A, "node-a", "0+1", seed, 25_000));
    let b = std::thread::spawn(move || run_node(&ub, NODE_B, "node-b", "2+3", seed + 100, 25_000));
    let (a, b) = (a.join().unwrap(), b.join().unwrap());
    stop.store(true, Ordering::Relaxed);
    watcher.join().unwrap();
    let ops = pika.ops();
    let seen = holders.lock().unwrap().clone();
    (a, b, seen, ops)
}

#[test]
fn two_nodes_share_one_gateway_with_deterministic_decisions() {
    let (a1, b1, holders, ops) = two_nodes(21);
    let (a2, b2, _, _) = two_nodes(21);
    // Both nodes drove the shared board.
    for (name, run) in [("a", &a1), ("b", &b1)] {
        let fpaa: Vec<&Command> = run.commands.iter().filter(|c| is_fpaa(c)).collect();
        assert!(!fpaa.is_empty(), "node {name} never used the FPAA");
        for c in fpaa {
            if let Command::SetLayerRhythm {
                staleness_ticks,
                effective_tick,
                ..
            } = c
            {
                // The latency margin plus the network: 250 ms rounded up.
                assert!(*staleness_ticks >= 5 + 250, "staleness {staleness_ticks}");
                assert!(*effective_tick > 0);
            }
        }
        assert!(
            run.decisions.iter().any(|d| d.event == DecisionEvent::Board
                && d.reason.contains("pika-host:0 on pika-host")),
            "node {name} never recorded its slots"
        );
    }
    assert!(
        holders.contains("node-a") && holders.contains("node-b"),
        "the gateway saw {holders:?}"
    );
    let sanctioned: BTreeSet<&str> = ["status", "band", "rhythm", "measure"]
        .into_iter()
        .collect();
    assert!(
        ops.iter().all(|o| sanctioned.contains(o.as_str())),
        "{ops:?}"
    );
    // Same frames, same seed: the same decisions on each node, run after
    // run, even with the other node sharing the gateway.
    for (name, x, y) in [("a", &a1, &a2), ("b", &b1, &b2)] {
        if let Some(i) = (0..x.decisions.len().min(y.decisions.len()))
            .find(|&i| x.decisions[i] != y.decisions[i])
        {
            panic!(
                "node {name} diverged at decision {i}:\n{}\n{}",
                serde_json::to_string(&x.decisions[i]).unwrap(),
                serde_json::to_string(&y.decisions[i]).unwrap()
            );
        }
    }
    assert_eq!(a1.digest, a2.digest, "node a diverged");
    assert_eq!(b1.digest, b2.digest, "node b diverged");
    assert_ne!(a1.digest, b1.digest);
    let summary: BTreeMap<&str, usize> = [
        ("a_decisions", a1.decisions.len()),
        ("b_decisions", b1.decisions.len()),
        (
            "a_fpaa_commands",
            a1.commands.iter().filter(|c| is_fpaa(c)).count(),
        ),
        (
            "b_fpaa_commands",
            b1.commands.iter().filter(|c| is_fpaa(c)).count(),
        ),
    ]
    .into_iter()
    .collect();
    eprintln!("two-node run: {summary:?}");
}

#[test]
fn demand_reports_reach_the_hub_and_failures_are_only_counted() {
    let (hub, seen) = recording_hub();
    let pika = mock(31);
    let gw = gateway(&pika, "pika-host", |_| {});
    let demand = |url: String| DemandReportConfig {
        hub_url: url,
        token_file: None,
        node_id: "cpu_b_mpi0".into(),
        host: "cpu-b".into(),
        brain_id: "brain-7".into(),
        interval_s: 0.2,
        software_kernel_instances: [("synaptic_filter".to_string(), 2)].into_iter().collect(),
    };
    let start = |url: String, node: &str| {
        let mut pc = PoolConfig::new(node, "cpu-b");
        pc.client = client(NODE_A, 5.0);
        pc.gateways = vec![GatewayTarget::parse(&gw.url()).unwrap()];
        OrchestratorHandle::spawn(
            OrchestratorConfig {
                fpaa_slots: Vec::new(),
                ..OrchestratorConfig::default()
            },
            Box::new(FpaaPool::new(pc)),
            RuntimeConfig {
                demand: Some(demand(url)),
                ..RuntimeConfig::default()
            },
        )
        .unwrap()
    };
    let h = start(hub.url(), "cpu_b_mpi0");
    let dead = start(closed_port(), "cpu_b_mpi1");
    let mut net = SyntheticNetwork::new(&SyntheticConfig {
        layers: 3,
        seed: 5,
        dt_ms: 1.0,
    });
    let mut net2 = SyntheticNetwork::new(&SyntheticConfig {
        layers: 3,
        seed: 6,
        dt_ms: 1.0,
    });
    for _ in 0..8_000 {
        let f = net.step();
        while !h.offer(f.clone()) {
            std::thread::sleep(Duration::from_micros(200));
        }
        net.apply(h.drain_commands());
        let f2 = net2.step();
        let _ = dead.offer(f2);
        net2.apply(dead.drain_commands());
    }
    // A report says what the node knew when it was sent: the layers are
    // assessed from the frames, the board's round trip is known once the
    // pool has polled the gateway, each on its own thread. Wait for a report
    // with both, rather than take whichever came last.
    let latest = |complete: bool| {
        seen.lock()
            .unwrap()
            .iter()
            .rev()
            .filter(|(p, _)| p == "/api/ames/v1/fpaa/demand")
            .find(|(_, v)| {
                !complete
                    || (v["layers_total"] == 3
                        && v["rtt_ms_to_boards"]["pika-host:0"].as_f64().is_some())
            })
            .map(|(_, v)| v.clone())
    };
    assert!(
        wait_for(|| latest(true).is_some(), 15.0),
        "no demand report with the assessed layers and the board's round trip; the last: {:?}",
        latest(false).map(|v| (v["layers_total"].clone(), v["boards"].clone()))
    );
    let report = latest(true).unwrap();
    assert_eq!(report["node_id"], "cpu_b_mpi0");
    assert_eq!(report["host"], "cpu-b");
    assert_eq!(report["network_id"], "brain-7");
    assert!(report.get("brain_id").is_none(), "one name for the network");
    assert!(report["kernels_wanted"]["fpaa_rhythm"].as_u64().is_some());
    assert_eq!(report["kernels_wanted"]["synaptic_filter"], 2);
    assert_eq!(report["kernels_wanted"]["active_dendrite"], 0);
    assert_eq!(report["migration"]["synaptic_filter"]["stage"], "software");
    let served = report["layers_fpaa_served"].as_u64().unwrap();
    assert_eq!(
        report["hardware_share"]["fpaa_rhythm"]["hardware"]
            .as_u64()
            .unwrap(),
        served
    );
    // The hub keeps a report while it handles the POST, before it answers;
    // the node counts the report as sent only once the answer is back, on its
    // reporting thread. The hub having it does not mean the count has moved:
    // wait for the count itself.
    assert!(
        wait_for(|| h.stats().demand_reports_sent > 0, 10.0),
        "the hub has demand reports but the node never counted one as sent: {:?}",
        h.stats()
    );
    // Only answered reports are counted: never more than the hub received.
    let sent = h.stats().demand_reports_sent;
    let received = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p == "/api/ames/v1/fpaa/demand")
        .count() as u64;
    assert!(
        sent <= received,
        "{sent} reports counted as sent, {received} received"
    );
    // The node whose hub is missing ran on, counting the failures.
    assert!(
        wait_for(|| dead.stats().demand_report_errors > 0, 10.0),
        "the node without a hub never counted a failed report: {:?}",
        dead.stats()
    );
    assert!(dead.stats().worker_alive);
    // A failure is recorded before it is counted, so its reason is there.
    assert!(dead.stats().demand_last_error.is_some());
}

// ---------------------------------------------------------------------------
// Stacked boards, packing and sharing
// ---------------------------------------------------------------------------

#[test]
fn two_boards_on_one_host_are_one_gateway() {
    let (p0, p1) = (mock(41), mock(42));
    let (hub, seen) = recording_hub();
    let gw = gateway(&p0, "pistack", |c| {
        c.pika.push(PikaTarget {
            addr: p1.addr(),
            service_board: None,
        });
        c.hub = Some(gateway::HubConfig {
            url: hub.url(),
            token_file: None,
            interval: Duration::from_millis(150),
        });
    });
    let api = Api::new(&gw);
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert_eq!(st["stack_positions_used"], 2);
    assert_eq!(st["stack_positions_max"], 8);
    assert_eq!(st["boards"][1]["board_id"], "pistack:1");
    assert_eq!(
        st["slots"].as_array().unwrap().len(),
        8,
        "4 chips per board"
    );
    assert_eq!(st["slots"][5]["board_id"], "pistack:1");
    assert_eq!(st["slots"][5]["local_chip"], 1);
    // Chip 5 is board 1's chip 1: only that board's service hears of it.
    let (code, a) = api.lease(NODE_A, "cpu-b", &[5]);
    assert_eq!(code, 201, "{a}");
    assert_eq!(a["placement"][0]["board_id"], "pistack:1");
    let id = a["lease_id"].as_str().unwrap().to_string();
    let (code, r) = api.post(
        &format!("/fpaa/v1/leases/{id}/rhythm"),
        Some(NODE_A),
        json!({"chip": 5, "cab": 1, "hz": 9.0}),
    );
    assert_eq!(code, 200, "{r}");
    assert_eq!(r["board_id"], "pistack:1");
    assert!(p1.ops().iter().any(|o| o == "rhythm"));
    assert!(!p0.ops().iter().any(|o| o == "rhythm"));
    assert!(p1.true_hz(1).is_some(), "board 1's chip 1 oscillates");
    // One heartbeat per board, each with the stack (board 1's showing the
    // lease).
    assert!(wait_for(
        || {
            let s = seen.lock().unwrap();
            s.iter()
                .any(|(_, v)| v["board_id"] == "pistack:0" && v["stack_positions_used"] == 2)
                && s.iter()
                    .any(|(_, v)| v["board_id"] == "pistack:1" && v["slots_in_use"] == 1)
        },
        10.0
    ));
    let hb1 = seen
        .lock()
        .unwrap()
        .iter()
        .rev()
        .find(|(_, v)| v["board_id"] == "pistack:1" && v["slots_in_use"] == 1)
        .unwrap()
        .1
        .clone();
    assert_eq!(hb1["stack_index"], 1);
    assert_eq!(hb1["slots_in_use"], 1);
    assert_eq!(
        hb1["leases"][0]["chip"], 1,
        "local chip in a board's heartbeat"
    );
    // Board 1 stops being ready: its chips leave leasing, board 0's stay.
    p1.set_ready(false);
    assert!(wait_for(
        || api.get("/fpaa/v1/status", Some(OBSERVER)).1["boards"][1]["usable"] == false,
        5.0
    ));
    let (code, e) = api.lease(NODE_B, "cpu-c", &[6]);
    assert_eq!(
        (code, e["error"].as_str()),
        (503, Some("board_unusable")),
        "{e}"
    );
    let (code, b) = api.post(
        "/fpaa/v1/leases",
        Some(NODE_B),
        json!({"node_id": "cpu-c", "host": "cpu-c", "count": 2,
               "band_hz": [1.0, 100.0], "kernel": "fpaa_rhythm"}),
    );
    assert_eq!(code, 201, "{b}");
    assert!(
        b["placement"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["board_id"] == "pistack:0")
    );
    // A node's pool sees both boards, with their own ids and local chips.
    let mut pc = PoolConfig::new("cpu-j", "cpu-j");
    pc.client = client(NODE_A, 5.0);
    pc.gateways = vec![GatewayTarget::parse(&gw.url()).unwrap()];
    let mut pool = FpaaPool::new(pc);
    assert!(pool.status().unwrap().usable().is_ok());
    let offers = pool.inventory().unwrap();
    assert_eq!(offers.len(), 8);
    let links = pool.links();
    let ids: BTreeSet<String> = links.iter().map(|l| l.board_id.clone()).collect();
    assert_eq!(
        ids,
        ["pistack:0", "pistack:1"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    assert!(
        !links
            .iter()
            .find(|l| l.board_id == "pistack:1")
            .unwrap()
            .usable
    );
    let loc = pool.locate(6).unwrap();
    assert_eq!((loc.board_id.as_str(), loc.local_chip), ("pistack:1", 2));
    // The down board's chips fail at once on the node, before any request.
    assert!(
        pool.prepare(FpaaSlot { chip: 6, cab: 1 }, 1.0, 100.0)
            .is_err()
    );
}

#[test]
fn shared_leases_multiplex_one_circuit_across_nodes() {
    let pika = mock(51);
    let gw = gateway(&pika, "pika-host", |_| {});
    let api = Api::new(&gw);
    let shared = |token: &str, node: &str, hz: f64| {
        api.post(
            "/fpaa/v1/leases",
            Some(token),
            json!({"node_id": node, "host": node, "count": 1, "band_hz": [1.0, 100.0],
                   "kernel": "fpaa_rhythm", "mode": "shared", "target_hz": hz,
                   "tolerance_pct": 2.0}),
        )
    };
    let (code, a) = shared(NODE_A, "cpu-b", 8.0);
    assert_eq!(code, 201, "{a}");
    let ida = a["lease_id"].as_str().unwrap().to_string();
    let chip = a["slots"][0]["chip"].as_u64().unwrap();
    let rhythm = |token: &str, id: &str, hz: f64| {
        api.post(
            &format!("/fpaa/v1/leases/{id}/rhythm"),
            Some(token),
            json!({"chip": chip, "cab": 1, "hz": hz, "tolerance_pct": 2.0}),
        )
    };
    assert_eq!(rhythm(NODE_A, &ida, 8.0).0, 200);
    // Another node, another network, wants 8.1 Hz: it joins the running
    // circuit instead of taking another chip.
    let (code, b) = shared(NODE_B, "cpu-c", 8.1);
    assert_eq!(code, 201, "{b}");
    assert_eq!(b["slots"][0]["chip"].as_u64(), Some(chip), "joined");
    let idb = b["lease_id"].as_str().unwrap().to_string();
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert_eq!(st["consumers"], 2);
    assert_eq!(st["resources_in_use"]["cabs"], 1);
    assert_eq!(st["shared_leases"], 2);
    assert_eq!(st["counters"]["joined_shared"], 1);
    // Each consumer gets the measured value; the second within the reuse
    // window gets the same measurement, aged, without a second board read.
    let measure = |token: &str, id: &str| {
        api.post(
            &format!("/fpaa/v1/leases/{id}/measure"),
            Some(token),
            json!({"chip": chip, "expected_hz": 8.0}),
        )
    };
    let (code, ma) = measure(NODE_A, &ida);
    assert_eq!(code, 200, "{ma}");
    let (code, mb) = measure(NODE_B, &idb);
    assert_eq!(code, 200, "{mb}");
    assert_eq!(ma["hz"], mb["hz"]);
    assert!(mb["cached_age_ms"].as_u64().is_some(), "{mb}");
    assert_eq!(pika.ops().iter().filter(|o| *o == "measure").count(), 1);
    // A change both accept is applied.
    let (code, r) = rhythm(NODE_B, &idb, 8.1);
    assert_eq!(code, 200, "{r}");
    assert!(r.get("kept_shared_setpoint").is_none());
    // One the other holder does not accept: refused, with a free CAB to
    // split onto.
    let (code, e) = rhythm(NODE_B, &idb, 12.0);
    assert_eq!(
        (code, e["error"].as_str()),
        (409, Some("share_conflict")),
        "{e}"
    );
    assert!(e["alternative"]["chip"].as_u64().is_some());
    // An exclusive lease cannot take a shared circuit.
    let (code, _) = api.lease(ADMIN, "cpu-d", &[chip as usize]);
    assert_eq!(code, 409);
    // Through the node-side board, in shared mode, two nodes end up on one
    // circuit too.
    let cfg = |node: &str, token: &str| RemoteBoardConfig {
        endpoint: gw.url(),
        node_id: node.into(),
        node_host: node.into(),
        kernel: "fpaa_rhythm".into(),
        client: client(token, 5.0),
        mode: LeaseMode::Shared,
        tolerance_pct: 2.0,
    };
    let other = (chip as usize + 1) % 4;
    let slot = FpaaSlot {
        chip: other,
        cab: 1,
    };
    let mut n1 = RemoteFpaaBoard::new(cfg("cpu-e", NODE_A));
    let mut n2 = RemoteFpaaBoard::new(cfg("cpu-f", NODE_B));
    n1.prepare(slot, 1.0, 100.0).unwrap();
    n1.set_rhythm(slot, 20.0).unwrap();
    n2.prepare(slot, 1.0, 100.0).unwrap();
    // 20.2 is within both tolerances: applied.
    n2.set_rhythm(slot, 20.2).unwrap();
    let m1 = n1.measure(slot, 20.2).unwrap();
    let m2 = n2.measure(slot, 20.2).unwrap();
    assert_eq!(m1.hz, m2.hz, "both consumers receive the measured value");
    assert!(m2.age_ms >= m1.age_ms.min(5.0));
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    let circ = st["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["chip"] == other)
        .unwrap()
        .clone();
    assert_eq!(circ["consumers"], 2, "{circ}");
    assert_eq!(circ["state"], "shared");
}

#[test]
fn packing_fills_free_cabs_and_time_division_is_explicit() {
    let pika = mock(61);
    let gw = gateway(&pika, "pika-host", |c| c.lease.max_slots_per_node = 4);
    let api = Api::new(&gw);
    let count = |token: &str, node: &str, n: usize, mode: &str| {
        api.post(
            "/fpaa/v1/leases",
            Some(token),
            json!({"node_id": node, "host": node, "count": n, "band_hz": [1.0, 100.0],
                   "kernel": "fpaa_rhythm", "mode": mode}),
        )
    };
    let (code, a) = count(NODE_A, "cpu-b", 3, "exclusive");
    assert_eq!(code, 201, "{a}");
    assert_eq!(a["slots"].as_array().unwrap().len(), 3);
    let (code, b) = count(NODE_B, "cpu-c", 1, "exclusive");
    assert_eq!(code, 201, "{b}");
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert_eq!(st["packing_efficiency"], 1.0, "every offered CAB in use");
    // Packing and sharing exhausted: unmet, and counted as capacity.
    let (code, e) = count(ADMIN, "cpu-d", 1, "exclusive");
    assert_eq!(
        (code, e["error"].as_str()),
        (409, Some("no_circuit")),
        "{e}"
    );
    let (_, st) = api.get("/fpaa/v1/status", Some(OBSERVER));
    assert!(st["counters"]["refused_capacity"].as_u64().unwrap() >= 1);
    // Time division is never implicit: off by default.
    let (code, e) = count(ADMIN, "cpu-d", 1, "time_shared");
    assert_eq!(
        (code, e["error"].as_str()),
        (409, Some("tdm_refused")),
        "{e}"
    );
    assert!(e["detail"].as_str().unwrap().contains("off"));
    // Enabled, it is still refused for a kernel without a TDM profile (a
    // continuous oscillator).
    let pika2 = mock(62);
    let gw2 = gateway(&pika2, "pika-host-2", |c| c.lease.tdm_enabled = true);
    let (code, e) = Api::new(&gw2).post(
        "/fpaa/v1/leases",
        Some(ADMIN),
        json!({"node_id": "cpu-d", "host": "cpu-d", "count": 1, "band_hz": [1.0, 100.0],
               "kernel": "fpaa_rhythm", "mode": "time_shared"}),
    );
    assert_eq!(code, 409, "{e}");
    assert!(
        e["detail"]
            .as_str()
            .unwrap()
            .contains("no time-division profile")
    );
}
