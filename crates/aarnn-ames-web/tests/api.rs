// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! API tests against the contract (axum router driven with tower's
//! `ServiceExt::oneshot`): response shapes, auth on and off, the
//! pending-to-ready job flow, ingest validation, the fleet registry, the
//! capacity view and the metrics.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aarnn_ames_web::config::{AuthMode, Config};
use aarnn_ames_web::{App, router};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const HW: &str = "osc-c1-cab1-22b66ebc45c82ec5";
const SIM: &str = "osc-c1-cab1-740ab89de18315b0";

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ames-web-test-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn copy_dir(from: &Path, to: &Path) {
    for e in std::fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|x| x == "license") {
            continue;
        }
        let name = p.file_name().unwrap();
        if name == "index.jsonl" {
            let mut existing = std::fs::read(to.join(name)).unwrap_or_default();
            existing.extend(std::fs::read(&p).unwrap());
            std::fs::write(to.join(name), existing).unwrap();
        } else {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

struct Env {
    app: Arc<App>,
    router: Router,
    root: PathBuf,
}

impl Drop for Env {
    fn drop(&mut self) {
        self.app.begin_shutdown();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn env_with(tag: &str, f: impl FnOnce(&mut Config)) -> Env {
    let root = tempdir(tag);
    let circuits = root.join("circuits");
    std::fs::create_dir_all(&circuits).unwrap();
    copy_dir(&data().join("circuits-hw"), &circuits);
    copy_dir(&data().join("circuits-sim"), &circuits);
    let mut cfg = Config::local(circuits);
    cfg.results_dir = Some(data().join("results"));
    cfg.state_dir = Some(root.join("state"));
    cfg.workers = 2;
    f(&mut cfg);
    let app = App::new(cfg);
    app.scan_all();
    Env {
        router: router(app.clone()),
        app,
        root,
    }
}

fn env(tag: &str) -> Env {
    env_with(tag, |_| {})
}

async fn send(r: &Router, req: Request<Body>) -> (StatusCode, header::HeaderMap, Vec<u8>) {
    let res = r.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let headers = res.headers().clone();
    let body = res.into_body().collect().await.unwrap().to_bytes().to_vec();
    (status, headers, body)
}

async fn get(r: &Router, uri: &str) -> (StatusCode, Value) {
    let (s, _, b) = send(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

async fn get_raw(r: &Router, uri: &str) -> (StatusCode, String, String) {
    let (s, h, b) = send(r, Request::get(uri).body(Body::empty()).unwrap()).await;
    let ct = h
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    (s, ct, String::from_utf8_lossy(&b).into_owned())
}

async fn post_json(r: &Router, uri: &str, body: &Value) -> (StatusCode, Value) {
    let req = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    let (s, _, b) = send(r, req).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

/// Poll a job endpoint: the first answer must be 202 pending (or 200 when
/// a previous test warmed the cache); returns the ready body.
async fn until_ready(r: &Router, uri: &str) -> (bool, Value) {
    let (s, v) = get(r, uri).await;
    let saw_pending = s == StatusCode::ACCEPTED;
    if saw_pending {
        assert_eq!(v["status"], "pending", "{v}");
    }
    let mut v = v;
    let mut s = s;
    for _ in 0..600 {
        if s != StatusCode::ACCEPTED {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        (s, v) = get(r, uri).await;
    }
    assert_eq!(s, StatusCode::OK, "{uri}: {v}");
    (saw_pending, v)
}

fn ngspice() -> bool {
    std::process::Command::new("ngspice")
        .arg("-v")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn record(id: &str) -> Value {
    serde_json::from_slice(
        &std::fs::read(data().join("circuits-hw").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap()
}

// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn health_readiness_and_errors_are_json() {
    let e = env("health");
    let (s, v) = get(&e.router, "/healthz").await;
    assert_eq!((s, v), (StatusCode::OK, json!({"ok": true})));
    let (s, v) = get(&e.router, "/readyz").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["ok"], true);
    assert_eq!(v["circuits"], 6);
    let (s, v) = get(&e.router, "/nope").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["error"], "not_found");
    let (s, _, b) = send(
        &e.router,
        Request::delete("/api/ames/v1/circuits")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        serde_json::from_slice::<Value>(&b).unwrap()["error"],
        "method_not_allowed"
    );
    let (s, v) = get(&e.router, "/api/ames/v1/circuits/..").await;
    assert!(
        s == StatusCode::BAD_REQUEST || s == StatusCode::NOT_FOUND,
        "{s}"
    );
    assert!(v["error"].is_string());
    let (s, v) = get(&e.router, "/api/ames/v1/circuits/.hidden").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid_id");
    let (s, v) = get(&e.router, "/api/ames/v1/circuits/missing-id").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    assert_eq!(v["error"], "circuit_not_found");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn circuit_list_detail_and_netlist_follow_the_contract() {
    let e = env("list");
    let (s, v) = get(&e.router, "/api/ames/v1/circuits?sort=newest").await;
    assert_eq!(s, StatusCode::OK);
    let items = v.as_array().unwrap();
    assert_eq!(items.len(), 6);
    for it in items {
        for k in [
            "id",
            "title",
            "substrate",
            "logged_unix_s",
            "chip",
            "cab",
            "measured_hz",
            "layer",
            "demand",
            "reward",
        ] {
            assert!(it.get(k).is_some(), "{k} missing in {it}");
        }
    }
    let times: Vec<f64> = items
        .iter()
        .map(|i| i["logged_unix_s"].as_f64().unwrap())
        .collect();
    assert!(times.windows(2).all(|w| w[0] >= w[1]), "newest first");
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?substrate=fpaa_simulated").await;
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .all(|i| i["substrate"] == "fpaa_simulated")
    );
    assert_eq!(v.as_array().unwrap().len(), 2);
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?layer=1&limit=1").await;
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["layer"], 1);
    let (s, v) = get(&e.router, "/api/ames/v1/circuits?substrate=quantum").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid_substrate");
    let (s, _) = get(&e.router, "/api/ames/v1/circuits?limit=0").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let (s, v) = get(&e.router, &format!("/api/ames/v1/circuits/{HW}")).await;
    assert_eq!(s, StatusCode::OK);
    let rec: aarnn_fpaa_orchestrator::circuit::CircuitRecord = serde_json::from_value(v).unwrap();
    assert_eq!(rec.id, HW);
    let (s, ct, text) = get_raw(&e.router, &format!("/api/ames/v1/circuits/{HW}/netlist")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("text/plain"));
    assert!(text.contains(".tran") && text.contains("EU1A"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waveforms_go_pending_then_ready_and_match_the_record() {
    if !ngspice() {
        eprintln!("ngspice not installed; skipping the waveform test");
        return;
    }
    let e = env("wave");
    let uri = format!("/api/ames/v1/circuits/{HW}/waveforms?periods=8");
    // Concurrent identical requests share one job.
    let mut handles = Vec::new();
    for _ in 0..6 {
        let r = e.router.clone();
        let u = uri.clone();
        handles.push(tokio::spawn(async move { get(&r, &u).await.0 }));
    }
    for h in handles {
        assert_eq!(h.await.unwrap(), StatusCode::ACCEPTED);
    }
    let (_, w) = until_ready(&e.router, &uri).await;
    assert_eq!(w["status"], "ready");
    assert_eq!(w["source"], "ngspice");
    let n = w["t_s"].as_array().unwrap().len();
    assert!(n > 100 && n <= 2000, "{n} points");
    for t in ["V1", "V2", "V3"] {
        assert_eq!(w["traces"][t].as_array().unwrap().len(), n);
        assert!(w["vpp"][t].as_f64().unwrap() > 0.1);
    }
    let measured = record(HW)["behaviour"]["measured_hz"].as_f64().unwrap();
    let f = w["freq_hz"].as_f64().unwrap();
    assert!(
        (f / measured - 1.0).abs() < 0.01,
        "simulated {f} vs measured {measured}"
    );
    assert!(
        w["representation"]
            .as_str()
            .unwrap()
            .contains("not a capture")
    );
    let m = e.app.pool.metrics(aarnn_ames_web::jobs::JobKind::Waveform);
    assert_eq!(
        m.count.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "deduplicated"
    );
    // Validation.
    let (s, v) = get(
        &e.router,
        &format!("/api/ames/v1/circuits/{HW}/waveforms?periods=0"),
    )
    .await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid_periods");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn waveforms_can_be_disabled() {
    let e = env_with("nospice", |c| c.spice = None);
    let (s, v) = get(&e.router, &format!("/api/ames/v1/circuits/{HW}/waveforms")).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(v["error"], "spice_disabled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pcb_layout_svg_kicad_and_bom() {
    let e = env("pcb");
    let (saw_pending, l) = until_ready(&e.router, &format!("/api/ames/v1/circuits/{HW}/pcb")).await;
    assert!(
        saw_pending,
        "the first request must not block on the router"
    );
    for k in [
        "board",
        "components",
        "tracks",
        "vias",
        "unrouted",
        "drc",
        "stats",
    ] {
        assert!(l.get(k).is_some(), "{k}");
    }
    assert_eq!(l["board"]["layers"], 2);
    assert_eq!(l["stats"]["routed_pct"], 100.0);
    assert_eq!(l["drc"]["ok"], true);
    assert!(l["unrouted"].as_array().unwrap().is_empty());
    let c0 = &l["components"][0];
    for k in ["ref", "footprint", "value", "x", "y", "rot", "pads"] {
        assert!(c0.get(k).is_some(), "component {k}");
    }
    for k in ["name", "net", "x", "y", "w", "h", "layer"] {
        assert!(c0["pads"][0].get(k).is_some(), "pad {k}");
    }
    let t0 = &l["tracks"][0];
    for k in ["net", "layer", "width", "points"] {
        assert!(t0.get(k).is_some(), "track {k}");
    }
    let (s, ct, svg) = get_raw(&e.router, &format!("/api/ames/v1/circuits/{HW}/pcb.svg")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("image/svg+xml"));
    for id in ["layer-top", "layer-bottom", "pads", "silkscreen", "outline"] {
        assert!(svg.contains(&format!("id=\"{id}\"")), "{id}");
    }
    let (s, ct, net) = get_raw(
        &e.router,
        &format!("/api/ames/v1/circuits/{HW}/pcb.kicad.net"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("text/plain"));
    assert!(net.starts_with("(export (version \"E\")"));
    let (s, b) = get(&e.router, &format!("/api/ames/v1/circuits/{HW}/bom")).await;
    assert_eq!(s, StatusCode::OK);
    for line in b["lines"].as_array().unwrap() {
        for k in ["reference", "value", "part", "footprint", "qty"] {
            assert!(line.get(k).is_some(), "bom {k}");
        }
    }
    assert!(b["total_gbp"].as_f64().unwrap() > 0.0);
    assert!(b["price_basis"].as_str().unwrap().contains("not a quote"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn comparison_is_honest_and_shaped_like_the_contract() {
    let e = env("cmp");
    let (s, c) = get(&e.router, &format!("/api/ames/v1/circuits/{HW}/comparison")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(c["circuit"], HW);
    for k in [
        "measured_hz",
        "uncertainty_hz",
        "error_vs_requested_pct",
        "write_us",
        "reward",
        "substrate",
    ] {
        assert!(c["fpaa"].get(k).is_some(), "fpaa.{k}");
    }
    for k in ["reward", "cpu_ns_per_tick"] {
        assert!(c["software"].get(k).is_some(), "software.{k}");
    }
    assert_eq!(c["deltas"]["cpu"], 0.0);
    assert!(c["deltas"]["reward"].is_number());
    let obs: Vec<&str> = c["observations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o.as_str().unwrap())
        .collect();
    assert!(obs.iter().any(|o| o.starts_with("Frequency only")));
    assert!(
        c["verdicts"]["bio_fidelity"]
            .as_str()
            .unwrap()
            .starts_with("NOT ESTABLISHED")
    );
    assert!(
        c["verdicts"]["functional"]
            .as_str()
            .unwrap()
            .starts_with("PASS (hardware)")
    );
    // Same-seed arms from the experiment fixtures: c-pika and c-sim against c-software.
    let arms = c["arm_comparisons"].as_array().unwrap();
    assert!(
        arms.iter()
            .any(|a| a["fpaa"] == "c-pika" && a["software"] == "c-software")
    );
    assert!(arms.iter().all(|a| a["seed"] == 1));
    // A simulated record says so first.
    let (_, c) = get(
        &e.router,
        &format!("/api/ames/v1/circuits/{SIM}/comparison"),
    )
    .await;
    assert_eq!(c["substrate"], "fpaa_simulated");
    assert!(
        c["observations"][0]
            .as_str()
            .unwrap()
            .starts_with("SIMULATED BOARD")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn experiments_and_decision_logs() {
    let e = env("exp");
    let (s, v) = get(&e.router, "/api/ames/v1/experiments").await;
    assert_eq!(s, StatusCode::OK);
    let names: Vec<&str> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    for n in ["c-pika", "c-software", "aarnn-off-s1", "hil-decisions"] {
        assert!(names.contains(&n), "{n} in {names:?}");
    }
    let (s, d) = get(&e.router, "/api/ames/v1/experiments/c-pika").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(d["kind"], "loop");
    assert_eq!(d["data"]["arm"], "pika:127.0.0.1:17979");
    assert!(d["summary"]["mean_step_us"].is_number());
    let (s, d) = get(&e.router, "/api/ames/v1/experiments/hil-decisions").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(d["kind"], "decisions");
    assert!(d["summary"]["circuits_logged"].as_array().unwrap().len() >= 3);
    let (s, _) = get(&e.router, "/api/ames/v1/experiments/none-such").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capacity_and_metrics_from_records_and_decisions() {
    let e = env("cap");
    let (s, c) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(s, StatusCode::OK);
    for k in [
        "slots",
        "demand_unmet",
        "kernels_unavailable",
        "board_errors_total",
        "circuits",
        "pcb_candidates",
        "alternative_circuits",
        "bom_cost_gbp",
        "by_host",
        "by_node",
        "migration",
        "recommendations",
    ] {
        assert!(c.get(k).is_some(), "{k}");
    }
    assert_eq!(c["circuits"]["fpaa_hardware"], 4);
    assert_eq!(c["circuits"]["fpaa_simulated"], 2);
    // Two hardware contexts, each with an improving incumbent: two PCB candidates.
    let cands: Vec<&str> = c["pcb_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["circuit"].as_str().unwrap())
        .collect();
    assert_eq!(cands.len(), 2, "{cands:?}");
    assert!(cands.contains(&"osc-c1-cab1-3f2ef62018589a17"));
    assert!(cands.contains(&"osc-c1-cab1-d695ffca5bc158c1"));
    // Seven analogue kernels have no decoded routing.
    assert_eq!(c["kernels_unavailable"].as_array().unwrap().len(), 7);
    assert_eq!(c["slots"]["source"], "decision_log");
    assert!(
        c["recommendations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "dedicated_pcb")
    );
    let (s, ct, m) = get_raw(&e.router, "/metrics").await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("text/plain"));
    for name in [
        "ames_fpaa_slots_total{",
        "ames_fpaa_slots_in_use{",
        "ames_fpaa_demand_unmet{",
        "ames_fpaa_kernels_unavailable{kernel=\"active_dendrite\"} 1",
        "ames_fpaa_board_errors_total ",
        "ames_fpaa_circuits_total{substrate=\"fpaa_hardware\"} 4",
        "ames_fpaa_pcb_candidates 2",
        "ames_fpaa_alternative_circuits 0",
        "ames_fpaa_pcb_bom_cost_gbp{circuit=",
        "ames_web_jobs_inflight{kind=\"waveform\"}",
        "ames_web_job_seconds_bucket{kind=\"pcb\",le=\"+Inf\"}",
        "ames_fpaa_recommendation{kind=\"dedicated_pcb\"",
    ] {
        assert!(m.contains(name), "metrics missing {name}\n{m}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ingest_validates_and_stores_atomically() {
    let e = env("ingest");
    let mut rec = record(HW);
    rec["id"] = json!("osc-c9-cab1-0000000000000001");
    rec["logged_unix_s"] = json!(1_900_000_000.0);
    let (s, v) = post_json(&e.router, "/api/ames/v1/circuits", &rec).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["id"], "osc-c9-cab1-0000000000000001");
    assert!(
        e.app
            .store
            .dir()
            .join("osc-c9-cab1-0000000000000001.json")
            .exists()
    );
    assert!(
        e.app
            .store
            .dir()
            .join("osc-c9-cab1-0000000000000001.cir")
            .exists()
    );
    let index = std::fs::read_to_string(e.app.store.dir().join("index.jsonl")).unwrap();
    assert!(index.contains("osc-c9-cab1-0000000000000001"));
    let (_, list) = get(&e.router, "/api/ames/v1/circuits?sort=newest&limit=1").await;
    assert_eq!(list[0]["id"], "osc-c9-cab1-0000000000000001");
    // Same content again: idempotent.
    let (s, v) = post_json(&e.router, "/api/ames/v1/circuits", &rec).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["duplicate"], true);
    // The index tail does not report it twice.
    assert!(e.app.store.tail_index().is_empty());
    // The same event under its global id (a node pushing a record that was
    // backfilled by hand under its legacy id) is stored once.
    let mut typed: aarnn_fpaa_orchestrator::circuit::CircuitRecord =
        serde_json::from_value(rec.clone()).unwrap();
    aarnn_fpaa_orchestrator::circuit::assign_global_id(&mut typed, Some("cpu_b_mpi0"), None);
    assert_ne!(typed.id, "osc-c9-cab1-0000000000000001");
    let (s, v) = post_json(
        &e.router,
        "/api/ames/v1/circuits",
        &serde_json::to_value(&typed).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["duplicate"], true);
    assert_eq!(v["id"], "osc-c9-cab1-0000000000000001");
    // The same configuration logged by another node is another event.
    let mut other = rec.clone();
    other["logged_unix_s"] = json!(1_900_000_100.0);
    let mut other: aarnn_fpaa_orchestrator::circuit::CircuitRecord =
        serde_json::from_value(other).unwrap();
    aarnn_fpaa_orchestrator::circuit::assign_global_id(&mut other, Some("cpu_e_mpi0"), None);
    let (s, v) = post_json(
        &e.router,
        "/api/ames/v1/circuits",
        &serde_json::to_value(&other).unwrap(),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["id"], json!(other.id));
    let (_, got) = get(&e.router, &format!("/api/ames/v1/circuits/{}", other.id)).await;
    assert_eq!(got["origin"]["node_id"], "cpu_e_mpi0");
    // Refusals.
    let mut bad = rec.clone();
    bad["schema"] = json!(2);
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/circuits", &bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut bad = rec.clone();
    bad["id"] = json!("../../etc/passwd");
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/circuits", &bad).await.0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut bad = rec.clone();
    bad["id"] = json!("osc-shell");
    bad["spice"]["netlist"] = json!("R1 a b 1k\n.control\nshell touch /tmp/pwned\n.endc\n");
    let (s, v) = post_json(&e.router, "/api/ames/v1/circuits", &bad).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["message"].as_str().unwrap().contains(".control"));
    let (s, v) = post_json(&e.router, "/api/ames/v1/circuits", &json!({"schema": 1})).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid_record");
    let req = Request::post("/api/ames/v1/circuits")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("x"))
        .unwrap();
    assert_eq!(
        send(&e.router, req).await.0,
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    let req = Request::post("/api/ames/v1/circuits")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(vec![b' '; 2 * 1024 * 1024]))
        .unwrap();
    let (s, _, b) = send(&e.router, req).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        serde_json::from_slice::<Value>(&b).unwrap()["error"],
        "payload_too_large"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn index_tail_picks_up_new_records() {
    let e = env("tail");
    let dir = e.app.store.dir().to_path_buf();
    let mut rec = record(HW);
    rec["id"] = json!("osc-c7-cab1-00000000000000aa");
    std::fs::write(
        dir.join("osc-c7-cab1-00000000000000aa.json"),
        serde_json::to_vec(&rec).unwrap(),
    )
    .unwrap();
    let mut idx = std::fs::OpenOptions::new()
        .append(true)
        .open(dir.join("index.jsonl"))
        .unwrap();
    use std::io::Write;
    writeln!(
        idx,
        "{}",
        json!({"id": "osc-c7-cab1-00000000000000aa", "file": "osc-c7-cab1-00000000000000aa.json"})
    )
    .unwrap();
    // A partial line is left for the next read.
    write!(idx, "{{\"id\":\"partial").unwrap();
    let new = e.app.store.tail_index();
    assert_eq!(new.len(), 1);
    assert_eq!(new[0].id, "osc-c7-cab1-00000000000000aa");
    assert!(e.app.store.tail_index().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn base_path_serves_ui_and_api_with_and_without_prefix() {
    let e = env_with("base", |c| c.base_path = "/ames".into());
    let (s, ct, html) = get_raw(&e.router, "/ames/").await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("text/html"));
    assert!(html.contains(r#"<meta name="ames-base" content="/ames">"#));
    assert!(html.contains("/ames/assets/app.js?v="));
    assert!(html.contains("/ames/assets/app.css?v="));
    assert!(!html.contains("__ASSET_VERSION__"));
    assert_eq!(get_raw(&e.router, "/ames").await.0, StatusCode::OK);
    assert_eq!(
        get(&e.router, "/ames/api/ames/v1/circuits").await.0,
        StatusCode::OK
    );
    assert_eq!(
        get(&e.router, "/api/ames/v1/circuits").await.0,
        StatusCode::OK
    );
    let (s, ct, js) = get_raw(&e.router, "/ames/assets/app.js").await;
    assert_eq!(s, StatusCode::OK);
    assert!(ct.starts_with("text/javascript"));
    assert!(js.contains("ames-base"));
    let (s, ct, _) = get_raw(&e.router, "/assets/neuralmimicryicon512.png").await;
    assert_eq!((s, ct.as_str()), (StatusCode::OK, "image/png"));
    let (_, h, _) = send(
        &e.router,
        Request::get("/ames/").body(Body::empty()).unwrap(),
    )
    .await;
    assert!(
        h.get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("script-src 'self'")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn events_stream_says_hello() {
    let e = env("sse");
    let res = e
        .router
        .clone()
        .oneshot(
            Request::get("/api/ames/v1/events")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        res.headers()[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let mut body = res.into_body();
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert!(text.contains("event: hello"), "{text}");
    // A heartbeat is pushed as a fleet event.
    let r = e.router.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        post_json(
            &r,
            "/api/ames/v1/fpaa/boards/heartbeat",
            &heartbeat("pika-sse", "pika-host", 1),
        )
        .await;
    });
    let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert!(text.contains("event: fleet"), "{text}");
    // Shutdown ends the stream.
    e.app.begin_shutdown();
    let end = tokio::time::timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap();
    assert!(end.is_none());
}

// ---------------------------------------------------------------------------
// fleet (contract v1.1)

fn heartbeat(board: &str, host: &str, in_use: u32) -> Value {
    json!({
        "board_id": board, "host": host, "endpoint": format!("http://{host}:7980"),
        "chips": 4, "slots_total": 4, "slots_in_use": in_use,
        "leases": (0..in_use).map(|i| json!({"lease_id": format!("{board}-l{i}"), "node_id": "node-a", "chip": i, "cab": 1, "since_unix_s": 1.0e9, "ttl_s": 30.0})).collect::<Vec<_>>(),
        "kernels_available": ["fpaa_rhythm"], "healthy": true, "needs_heal": false,
        "interval_s": 10, "version": "0.1.0"
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fleet_registry_demand_capacity_and_metrics() {
    let e = env_with("fleet", |c| c.unmet_window_s = 0.0);
    let (s, v) = post_json(
        &e.router,
        "/api/ames/v1/fpaa/boards/heartbeat",
        &heartbeat("pika-board", "pika-host", 4),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["ok"], true);
    let (s, v) = get(&e.router, "/api/ames/v1/fpaa/boards").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["live"], 1);
    assert_eq!(v["boards"][0]["status"], "live");
    assert_eq!(v["boards"][0]["leases"].as_array().unwrap().len(), 4);
    let demand = json!({
        "node_id": "node-a", "host": "cpu-d", "network_id": "brain-7",
        "layers_total": 6, "layers_fpaa_served": 2, "layers_wanting_fpaa_unserved": 3,
        "kernels_wanted": {"fpaa_rhythm": 5, "active_dendrite": 4},
        "rtt_ms_to_boards": {"pika-board": 12.5}, "interval_s": 15
    });
    let (s, v) = post_json(&e.router, "/api/ames/v1/fpaa/demand", &demand).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(
        v["boards_with_free_slots"].as_array().unwrap().is_empty(),
        "the only board is full"
    );
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(c["slots"]["source"], "registry");
    assert_eq!(c["slots"]["total"], 4);
    assert_eq!(c["slots"]["in_use"], 4);
    assert_eq!(c["demand_unmet"], 3);
    let hosts: Vec<&str> = c["by_host"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["host"].as_str().unwrap())
        .collect();
    assert_eq!(hosts, vec!["cpu-d", "pika-host"]);
    assert_eq!(c["by_node"][0]["nearest_board"]["board_id"], "pika-board");
    let mig = c["migration"].as_array().unwrap();
    let rhythm = mig.iter().find(|m| m["kernel"] == "fpaa_rhythm").unwrap();
    assert_eq!(rhythm["hardware"], 2);
    assert_eq!(rhythm["wanted"], 5);
    let dend = mig
        .iter()
        .find(|m| m["kernel"] == "active_dendrite")
        .unwrap();
    assert_eq!(dend["hardware_share"], 0.0);
    assert_eq!(dend["available_in_hardware"], false);
    let recs = c["recommendations"].as_array().unwrap();
    let add = recs
        .iter()
        .find(|r| r["kind"] == "add_fpaa_board")
        .expect("add board");
    assert_eq!(add["where"], "cpu-d");
    assert!(add["why"].as_str().unwrap().contains("cpu-d"));
    let dec = recs
        .iter()
        .find(|r| r["kind"] == "decode_or_build_kernel")
        .expect("decode");
    assert_eq!(dec["where"], "active_dendrite");
    let pcb = recs
        .iter()
        .find(|r| r["kind"] == "dedicated_pcb")
        .expect("pcb");
    assert_eq!(pcb["where"], "cpu-d");
    for k in ["kind", "where", "why", "evidence"] {
        assert!(add.get(k).is_some());
    }
    let (_, _, m) = get_raw(&e.router, "/metrics").await;
    for line in [
        "ames_fpaa_slots_total{board=\"pika-board\",host=\"pika-host\"} 4",
        "ames_fpaa_slots_in_use{board=\"pika-board\",host=\"pika-host\"} 4",
        "ames_fpaa_board_up{board=\"pika-board\",host=\"pika-host\"} 1",
        "ames_fpaa_demand_unmet{node=\"node-a\",host=\"cpu-d\"} 3",
        "ames_fpaa_rtt_ms{node=\"node-a\",board=\"pika-board\"} 12.5",
        "ames_fpaa_kernel_demand{kernel=\"active_dendrite\",host=\"cpu-d\"} 4",
        "ames_hw_migration_share{kernel=\"fpaa_rhythm\"} 0.4",
        "ames_fpaa_recommendation{kind=\"add_fpaa_board\",where=\"cpu-d\"} 1",
        "ames_fpaa_recommendation{kind=\"decode_or_build_kernel\",where=\"active_dendrite\"} 1",
    ] {
        assert!(m.contains(line), "missing {line}\n{m}");
    }
    // Validation and caps.
    let mut bad = heartbeat("pika-x", "pika-host", 1);
    bad["slots_in_use"] = json!(9);
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &bad)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut bad = heartbeat("pika-x", "bad host!", 1);
    bad["host"] = json!("bad host!");
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &bad)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/demand", &json!({"host": "x"}))
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    let req = Request::post("/api/ames/v1/fpaa/demand")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(vec![b' '; 600 * 1024]))
        .unwrap();
    assert_eq!(send(&e.router, req).await.0, StatusCode::PAYLOAD_TOO_LARGE);
    // The registry survives a restart through its snapshot.
    assert!(e.app.fleet.save_if_dirty().unwrap());
    let again = aarnn_ames_web::fleet::Fleet::new(Some(e.root.join("state").join("fleet.json")));
    assert_eq!(again.boards().len(), 1);
    assert_eq!(again.nodes().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pack_or_share_before_adding_boards() {
    let e = env_with("pack", |c| c.unmet_window_s = 0.0);
    let mut hb = heartbeat("pika-a", "cpu-d", 2);
    hb["packing_efficiency"] = json!(0.5);
    hb["resources_total"] = json!({"cabs": 16, "opamps": 32});
    hb["resources_in_use"] = json!({"cabs": 8, "opamps": 10});
    hb["shared_leases"] = json!(1);
    hb["circuits"] = json!([
        {"chip": 0, "cab": 1, "kernel": "fpaa_rhythm", "consumers": ["node-x", "node-y"], "shared": true},
        {"chip": 1, "cab": 1, "kernel": "fpaa_rhythm", "consumers": 1, "shared": false}
    ]);
    let (s, v) = post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &hb).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let demand = json!({
        "node_id": "node-b", "host": "cpu-d", "layers_total": 4, "layers_fpaa_served": 0,
        "layers_wanting_fpaa_unserved": 2, "kernels_wanted": {"fpaa_rhythm": 2},
        "rtt_ms_to_boards": {"pika-a": 0.8}, "interval_s": 15
    });
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/demand", &demand)
            .await
            .0,
        StatusCode::OK
    );
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    let recs = c["recommendations"].as_array().unwrap();
    assert!(
        !recs.iter().any(|r| r["kind"] == "add_fpaa_board"),
        "{recs:?}"
    );
    let pack = recs
        .iter()
        .find(|r| r["kind"] == "pack_or_share")
        .expect("pack_or_share");
    assert_eq!(pack["where"], "pika-a");
    assert_eq!(
        pack["evidence"]["shareable_circuits"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(c["by_host"][0]["packing_efficiency"], 0.5);
    assert_eq!(c["circuits_in_use"].as_array().unwrap().len(), 2);
    let (_, b) = get(&e.router, "/api/ames/v1/fpaa/boards").await;
    assert_eq!(b["boards"][0]["circuits"][0]["consumers"], 2);
    assert_eq!(b["boards"][0]["shared_leases"], 1);
    let (_, _, m) = get_raw(&e.router, "/metrics").await;
    for line in [
        "ames_fpaa_packing_efficiency{board=\"pika-a\",host=\"cpu-d\"} 0.5",
        "ames_fpaa_circuit_consumers{board=\"pika-a\",circuit=\"chip0-cab1-fpaa_rhythm\"} 2",
        "ames_fpaa_circuit_consumers{board=\"pika-a\",circuit=\"chip1-cab1-fpaa_rhythm\"} 1",
        "ames_fpaa_recommendation{kind=\"pack_or_share\",where=\"pika-a\"} 1",
    ] {
        assert!(m.contains(line), "missing {line}\n{m}");
    }
    // Fully packed, nothing shareable for this kernel (consumers as a map):
    // now a board is recommended at the node's host.
    let mut full = heartbeat("pika-a", "cpu-d", 4);
    full["packing_efficiency"] = json!(0.95);
    full["consumers"] = json!({"chip0-cab1-active_dendrite": ["node-z"]});
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &full)
            .await
            .0,
        StatusCode::OK
    );
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    let recs = c["recommendations"].as_array().unwrap();
    assert!(
        !recs.iter().any(|r| r["kind"] == "pack_or_share"),
        "{recs:?}"
    );
    let add = recs
        .iter()
        .find(|r| r["kind"] == "add_fpaa_board")
        .expect("add board");
    assert_eq!(add["where"], "cpu-d");
    assert!(add["why"].as_str().unwrap().contains("packed"));
    // Invalid packing fields are refused.
    let mut bad = heartbeat("pika-b", "cpu-d", 1);
    bad["packing_efficiency"] = json!(1.4);
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &bad)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let mut bad = heartbeat("pika-b", "cpu-d", 1);
    bad["circuits"] = json!([{"chip": 0, "cab": 1, "kernel": "Bad Kernel", "consumers": 1}]);
    assert_eq!(
        post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &bad)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmet_demand_must_persist_before_a_board_is_recommended() {
    let e = env_with("window", |c| c.unmet_window_s = 3600.0);
    let mut full = heartbeat("pika-a", "cpu-d", 4);
    full["packing_efficiency"] = json!(1.0);
    post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &full).await;
    let demand = json!({
        "node_id": "node-b", "host": "cpu-d", "layers_total": 4, "layers_fpaa_served": 0,
        "layers_wanting_fpaa_unserved": 2, "rtt_ms_to_boards": {"pika-a": 0.8}, "interval_s": 15
    });
    post_json(&e.router, "/api/ames/v1/fpaa/demand", &demand).await;
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(c["demand_unmet"], 2);
    let recs = c["recommendations"].as_array().unwrap();
    assert!(
        !recs
            .iter()
            .any(|r| r["kind"] == "add_fpaa_board" || r["kind"] == "pack_or_share"),
        "{recs:?}"
    );
    assert!(c["by_node"][0]["unmet_for_s"].as_f64().unwrap() < 60.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demand_for_kernels_without_hardware_does_not_buy_boards() {
    let e = env_with("nohw", |c| c.unmet_window_s = 0.0);
    let mut full = heartbeat("pika-a", "cpu-d", 4);
    full["packing_efficiency"] = json!(1.0);
    post_json(&e.router, "/api/ames/v1/fpaa/boards/heartbeat", &full).await;
    let demand = json!({
        "node_id": "node-b", "host": "cpu-d", "layers_total": 4, "layers_fpaa_served": 0,
        "layers_wanting_fpaa_unserved": 2, "kernels_wanted": {"active_dendrite": 2},
        "rtt_ms_to_boards": {"pika-a": 0.8}, "interval_s": 15
    });
    post_json(&e.router, "/api/ames/v1/fpaa/demand", &demand).await;
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    let kinds: Vec<&str> = c["recommendations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert!(kinds.contains(&"decode_or_build_kernel"), "{kinds:?}");
    assert!(!kinds.contains(&"add_fpaa_board"), "{kinds:?}");
}

// ---------------------------------------------------------------------------
// auth (service_access through a mock Customers)

async fn mock_customers() -> (String, tokio::task::JoinHandle<()>) {
    use axum::http::HeaderMap;
    use axum::routing::get;
    async fn session(headers: HeaderMap) -> (StatusCode, axum::Json<Value>) {
        let auth = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let cookie = headers
            .get(header::COOKIE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let who = auth
            .strip_prefix("Bearer ")
            .or_else(|| cookie.strip_prefix("nm_customers_session_v2="))
            .unwrap_or("");
        let body = match who {
            "observer" => {
                json!({"authenticated": true, "user": "viewer@example.test", "identity_type": "person",
                "service_access": {"ames": {"can_observe": true, "can_use": false, "can_control": false}}})
            }
            "user" => {
                json!({"authenticated": true, "user": "owner@example.test", "identity_type": "person",
                "service_access": {"ames": {"can_observe": true, "can_use": true, "can_control": false}}})
            }
            "svc" => {
                json!({"authenticated": true, "user": "svc-orchestrator", "identity_type": "service_account",
                "service_access": {"ames": {"can_observe": true, "can_use": true}}})
            }
            "svc-none" => {
                json!({"authenticated": true, "user": "svc-other", "identity_type": "service_account",
                "service_access": {"gail": {"can_observe": true, "can_use": true}}})
            }
            "other" => json!({"authenticated": true, "user": "x@example.test",
                "service_access": {"gail_trading": {"can_observe": true}}}),
            "expired" => {
                return (
                    StatusCode::UNAUTHORIZED,
                    axum::Json(json!({"error": "unauthorized"})),
                );
            }
            _ => json!({"authenticated": false, "user": null}),
        };
        (StatusCode::OK, axum::Json(body))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().route("/api/session", get(session));
    let h = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), h)
}

async fn with_bearer(
    r: &Router,
    method: &str,
    uri: &str,
    tok: &str,
    body: Option<&Value>,
) -> StatusCode {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {tok}"));
    if body.is_some() {
        req = req.header(header::CONTENT_TYPE, "application/json");
    }
    let req = req
        .body(
            body.map(|b| Body::from(serde_json::to_vec(b).unwrap()))
                .unwrap_or_else(Body::empty),
        )
        .unwrap();
    send(r, req).await.0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_access_gates_observe_and_use() {
    let (base, server) = mock_customers().await;
    let e = env_with("auth", |c| {
        c.auth = AuthMode::ServiceAccess;
        c.customers_api_base = Some(base.clone());
        c.public_base_url = Some("https://api.neuralmimicry.ai".into());
        c.customers_login_url = Some("https://neuralmimicry.ai/login".into());
    });
    let r = &e.router;
    // Public endpoints need nothing.
    assert_eq!(get(r, "/healthz").await.0, StatusCode::OK);
    assert_eq!(get(r, "/metrics").await.0, StatusCode::OK);
    assert_eq!(get_raw(r, "/").await.0, StatusCode::OK);
    // No credential.
    let (s, v) = get(r, "/api/ames/v1/circuits").await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(v["error"], "login_required");
    assert_eq!(v["login_url"], "https://neuralmimicry.ai/login");
    let hb = heartbeat("pika-auth", "pika-host", 0);
    // observe: GET yes, POST no.
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/circuits", "observer", None).await,
        StatusCode::OK
    );
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/capacity", "observer", None).await,
        StatusCode::OK
    );
    assert_eq!(
        with_bearer(
            r,
            "POST",
            "/api/ames/v1/fpaa/boards/heartbeat",
            "observer",
            Some(&hb)
        )
        .await,
        StatusCode::FORBIDDEN
    );
    // use: POST yes.
    assert_eq!(
        with_bearer(
            r,
            "POST",
            "/api/ames/v1/fpaa/boards/heartbeat",
            "user",
            Some(&hb)
        )
        .await,
        StatusCode::OK
    );
    // Service account with an explicit grant: yes; without: no fallback.
    assert_eq!(
        with_bearer(
            r,
            "POST",
            "/api/ames/v1/fpaa/boards/heartbeat",
            "svc",
            Some(&hb)
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/circuits", "svc-none", None).await,
        StatusCode::FORBIDDEN
    );
    // Other services' grants do not count; unknown and expired sessions are 401.
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/circuits", "other", None).await,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/circuits", "nobody", None).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        with_bearer(r, "GET", "/api/ames/v1/circuits", "expired", None).await,
        StatusCode::UNAUTHORIZED
    );
    // Cookie sessions: GET works; POST needs the public origin.
    let cookie_req = |method: &str, origin: Option<&str>| {
        let mut b = Request::builder()
            .method(method)
            .uri(if method == "GET" {
                "/api/ames/v1/circuits"
            } else {
                "/api/ames/v1/fpaa/boards/heartbeat"
            })
            .header(header::COOKIE, "analytics=1; nm_customers_session_v2=user");
        if let Some(o) = origin {
            b = b.header(header::ORIGIN, o);
        }
        if method == "POST" {
            b = b.header(header::CONTENT_TYPE, "application/json");
            b.body(Body::from(serde_json::to_vec(&hb).unwrap()))
                .unwrap()
        } else {
            b.body(Body::empty()).unwrap()
        }
    };
    assert_eq!(send(r, cookie_req("GET", None)).await.0, StatusCode::OK);
    let (s, _, b) = send(r, cookie_req("POST", None)).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<Value>(&b).unwrap()["error"],
        "same_origin_required"
    );
    assert_eq!(
        send(r, cookie_req("POST", Some("https://evil.example")))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        send(r, cookie_req("POST", Some("https://api.neuralmimicry.ai")))
            .await
            .0,
        StatusCode::OK
    );
    // Customers down: fail closed with 503.
    server.abort();
    let _ = server.await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (s, v) = {
        let req = Request::get("/api/ames/v1/circuits")
            .header(header::AUTHORIZATION, "Bearer fresh-token")
            .body(Body::empty())
            .unwrap();
        let (s, _, b) = send(r, req).await;
        (s, serde_json::from_slice::<Value>(&b).unwrap())
    };
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(v["error"], "session_validation_unavailable");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn service_access_without_customers_fails_closed_and_off_needs_loopback() {
    let e = env_with("noauth", |c| c.auth = AuthMode::ServiceAccess);
    let req = Request::get("/api/ames/v1/circuits")
        .header(header::AUTHORIZATION, "Bearer x")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&e.router, req).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let mut c = Config::local(PathBuf::from("/tmp"));
    c.listen = "0.0.0.0:8096".parse().unwrap();
    c.auth = AuthMode::Off;
    assert!(c.validate().is_err());
}

/// A node process steps several networks and reports each under the same
/// node id: the hub keeps every network's report (keyed by node and
/// network) and sums them per node, instead of letting the last report
/// replace the others.
#[tokio::test]
async fn several_networks_on_one_node_are_all_counted() {
    let e = env_with("multinet", |c| c.unmet_window_s = 0.0);
    let (s, v) = post_json(
        &e.router,
        "/api/ames/v1/fpaa/boards/heartbeat",
        &heartbeat("pika-board", "pika-host", 4),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    for (network, unmet, wanted, rtt) in [("brain-a", 1, 2, 3.5), ("brain-b", 2, 3, 2.5)] {
        let demand = json!({
            "node_id": "native-cpu-b", "host": "cpu-b", "network_id": network,
            "layers_total": 4, "layers_fpaa_served": 0, "layers_wanting_fpaa_unserved": unmet,
            "kernels_wanted": {"fpaa_rhythm": unmet, "active_dendrite": wanted},
            "rtt_ms_to_boards": {"pika-board": rtt}, "interval_s": 15
        });
        let (s, v) = post_json(&e.router, "/api/ames/v1/fpaa/demand", &demand).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(c["demand_unmet"], 3, "both networks count: {c}");
    let nodes = c["by_node"].as_array().unwrap();
    assert_eq!(nodes.len(), 2, "one entry per network");
    let cpu_b = c["by_host"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["host"] == "cpu-b")
        .unwrap();
    assert_eq!(cpu_b["nodes_live"], 1, "one node");
    assert_eq!(cpu_b["demand_unmet"], 3);
    assert_eq!(cpu_b["kernel_demand"]["active_dendrite"], 5);
    let (_, _, m) = get_raw(&e.router, "/metrics").await;
    let unmet: Vec<&str> = m
        .lines()
        .filter(|l| l.starts_with("ames_fpaa_demand_unmet{"))
        .collect();
    assert_eq!(
        unmet,
        vec!["ames_fpaa_demand_unmet{node=\"native-cpu-b\",host=\"cpu-b\"} 3"],
        "one series per node"
    );
    let rtt: Vec<&str> = m
        .lines()
        .filter(|l| l.starts_with("ames_fpaa_rtt_ms{"))
        .collect();
    assert_eq!(
        rtt,
        vec!["ames_fpaa_rtt_ms{node=\"native-cpu-b\",board=\"pika-board\"} 2.5"],
        "one series per node and board, the lowest"
    );
    assert!(
        m.contains("ames_fpaa_kernel_demand{kernel=\"active_dendrite\",host=\"cpu-b\"} 5"),
        "{m}"
    );
    // A newer report for one network replaces only that network's entry.
    let again = json!({
        "node_id": "native-cpu-b", "host": "cpu-b", "network_id": "brain-a",
        "layers_total": 4, "layers_fpaa_served": 0, "layers_wanting_fpaa_unserved": 0,
        "kernels_wanted": {}, "rtt_ms_to_boards": {"pika-board": 3.0}, "interval_s": 15
    });
    let (s, _) = post_json(&e.router, "/api/ames/v1/fpaa/demand", &again).await;
    assert_eq!(s, StatusCode::OK);
    let (_, c) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(c["demand_unmet"], 2);
}
