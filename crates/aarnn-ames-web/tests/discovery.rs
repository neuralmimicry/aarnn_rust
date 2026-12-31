// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The discovery loop end to end: live demand from a node, the loop queues
//! harness runs, runs them through the local provider (a fake `ames` that
//! writes a digest), ranks what comes back, promotes a best-known design,
//! asks for a hardware window a person must approve, and publishes the
//! best-known registry. Approval needs `ames:control`, which auth-off mode
//! never grants.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use aarnn_ames_web::config::Config;
use aarnn_ames_web::discovery::{self, Mode, ProviderKind};
use aarnn_ames_web::fleet::DemandReport;
use aarnn_ames_web::{App, router};
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ames-web-disc-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A stand-in for the harness: parses the arguments the loop passes and
/// writes a digest with one candidate passing both verdicts and one that
/// fails, echoing the parameters it was given.
const FAKE_AMES: &str = r#"#!/bin/sh
dev=; out=; seed=; harness=; params=
while [ $# -gt 0 ]; do
  case "$1" in
    --device) dev=$2; shift 2 ;;
    kernel) harness=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --seed) seed=$2; shift 2 ;;
    --threads|--device-seeds) shift 2 ;;
    --*) name=$(printf '%s' "${1#--}" | tr - _); params="$params${params:+,}\"$name\":[$2]"; shift 2 ;;
    *) shift ;;
  esac
done
kernel=$(printf '%s' "$harness" | tr - _)
mkdir -p "$out"
cat > "$out/digest.json.tmp" <<EOF
{"schema":"ames.kernel-digest/1","kernel":"$kernel","harness":"$harness","status":"SIMULATED",
 "device":"AN231E04","device_profile":"$dev","seed":$seed,"params":{$params},
 "train_suite_hash":"t","heldout_suite_hash":"h","verdict_reference":"engine",
 "candidates":[
  {"name":"good","description":"two sections","devices":8,"functional_pass":8,"biological_pass":8,
   "worst_ratio_max":0.4,"worst_ratio_median":0.3,"violations":0,"opamps":2,"per_chip":4,
   "limited_by":"opamps","host_writes_per_step":1,"host_reads_per_step":1,"notes":[]},
  {"name":"bad","description":"one section","devices":8,"functional_pass":2,"biological_pass":0,
   "worst_ratio_max":3.0,"worst_ratio_median":2.0,"violations":0,"opamps":1,"per_chip":8,
   "limited_by":"opamps","host_writes_per_step":0,"host_reads_per_step":0,"notes":[]}]}
EOF
mv "$out/digest.json.tmp" "$out/digest.json"
"#;

async fn call(
    r: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(b) => {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let resp = r.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn the_loop_queues_runs_ranks_promotes_and_asks_for_approval() {
    let root = tempdir("loop");
    let circuits = root.join("circuits");
    std::fs::create_dir_all(&circuits).unwrap();
    let fake = root.join("ames");
    std::fs::write(&fake, FAKE_AMES).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut cfg = Config::local(circuits);
    cfg.state_dir = Some(root.join("state"));
    let d = &mut cfg.discovery;
    d.mode = Mode::Run;
    d.provider = ProviderKind::Local;
    d.ames_bin = fake.display().to_string();
    d.work_dir = Some(root.join("jobs"));
    d.require_signals = false;
    d.queue_max = 4;
    d.max_jobs_per_day = 50;
    let app: Arc<App> = App::new(cfg);
    let r = router(app.clone());

    // A node wants short-term plasticity on hardware.
    let report: DemandReport = serde_json::from_value(json!({
        "node_id": "node-a", "host": "cpu-b", "interval_s": 30.0,
        "layers_total": 4, "layers_wanting_fpaa_unserved": 2,
        "kernels_wanted": {"short_term_plasticity": 6},
    }))
    .unwrap();
    app.fleet.demand(report).unwrap();

    for _ in 0..60 {
        discovery::tick(&app).await;
        let done = app.discovery.state.lock().unwrap().approvals.len();
        if done > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let (st, ov) = call(&r, "GET", "/api/ames/v1/discovery", None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(ov["mode"], "run");
    // Demanded kernel without any design came first.
    assert_eq!(
        ov["priorities"][0]["kernel"], "stp",
        "{:#}",
        ov["priorities"]
    );
    let decisions = ov["decisions"].as_array().unwrap();
    assert!(decisions.iter().any(|d| {
        d["kind"] == "queued"
            && d["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x.as_str().unwrap().contains("nodes want 6"))
    }));
    assert!(decisions.iter().any(|d| d["kind"] == "submitted"));
    assert!(decisions.iter().any(|d| d["kind"] == "promotion"));

    // The first run was the measured device model, and its best design
    // asked for a hardware window.
    let approvals = ov["approvals"].as_array().unwrap();
    assert_eq!(approvals.len(), 1, "{approvals:#?}");
    let a = &approvals[0];
    assert_eq!(a["state"], "awaiting_approval");
    assert_eq!(a["kernel"], "stp");
    assert_eq!(a["device"], "pika-measured");
    assert_eq!(a["candidate"], "good");
    assert!(a["window_max_min"].as_u64().unwrap() <= 45);
    assert!(
        a["safety"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x.as_str().unwrap().contains("one decoded byte"))
    );
    assert_eq!(a["conductor"]["state"], "off", "no Conductor configured");

    // Ranking: the failing candidate never outranks the passing one (the
    // research view lists every candidate).
    let (_, fr) = call(&r, "GET", "/api/ames/v1/discovery/fronts?include=all", None).await;
    let g = fr["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["kernel"] == "stp" && g["device"] == "pika-measured")
        .unwrap();
    assert_eq!(g["ranked"][0]["candidate"]["name"], "good");
    assert_eq!(g["ranked"][0]["verdict"], "biological");
    assert_eq!(g["ranked"][1]["verdict"], "fails");
    // By default only working candidates leave AMES.
    let (_, fr) = call(&r, "GET", "/api/ames/v1/discovery/fronts", None).await;
    let g = fr["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["kernel"] == "stp" && g["device"] == "pika-measured")
        .unwrap();
    let shown = g["ranked"].as_array().unwrap();
    assert_eq!(shown.len(), 1, "{shown:#?}");
    assert_eq!(shown[0]["candidate"]["name"], "good");
    assert_eq!(shown[0]["working_for"], json!(["functional", "biological"]));
    // Every promotion is of a working design.
    let promos = ov["promotions"].as_array().unwrap();
    assert!(!promos.is_empty());
    assert!(
        promos.iter().all(|p| p["candidate"] == "good"
            && p["working_for"].as_array().is_some_and(|w| !w.is_empty()))
    );

    // Published best-known registry: simulated, labelled so.
    let (_, best) = call(&r, "GET", "/api/ames/v1/discovery/best", None).await;
    let k = best["kernels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kernel"] == "stp")
        .unwrap();
    assert_eq!(k["substrate"], "simulated");
    assert_eq!(k["candidate"], "good");
    // A node rechecks every entry from the counts before using it.
    let checked = aarnn_fpaa_orchestrator::working::accept_best_known(
        &best,
        aarnn_fpaa_orchestrator::working::Use::Functional,
    );
    assert!(checked.refused.is_empty(), "{:?}", checked.refused);
    assert!(checked.kernels.iter().any(|k| k["kernel"] == "stp"));

    // Approval needs ames:control; auth-off mode never has it.
    let id = a["id"].as_str().unwrap();
    let (st, _) = call(
        &r,
        "POST",
        &format!("/api/ames/v1/discovery/approvals/{id}"),
        Some(json!({"decision": "approve"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // The library call a control-holder's request makes.
    let ok = discovery::decide_approval(
        &app.discovery,
        id,
        true,
        "operator",
        Some("Thursday".into()),
    )
    .unwrap();
    assert_eq!(ok.state, "approved");
    assert!(
        discovery::decide_approval(&app.discovery, id, false, "operator", None).is_err(),
        "decided once"
    );

    // Metrics and persistence.
    let (st, _) = call(&r, "GET", "/api/ames/v1/discovery/registry", None).await;
    assert_eq!(st, StatusCode::OK);
    discovery::tick(&app).await;
    let saved: Value =
        serde_json::from_slice(&std::fs::read(root.join("state/discovery.json")).unwrap()).unwrap();
    assert!(!saved["results"].as_array().unwrap().is_empty());
    let text = aarnn_ames_web::discovery::metrics(&app);
    assert!(text.contains("ames_discovery_mode{mode=\"run\"} 1"));
    assert!(text.contains("ames_discovery_kernel_tier{kernel=\"stp\"}"));

    app.begin_shutdown();
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn plan_mode_queues_but_never_submits() {
    let root = tempdir("plan");
    let circuits = root.join("circuits");
    std::fs::create_dir_all(&circuits).unwrap();
    let mut cfg = Config::local(circuits);
    cfg.discovery.mode = Mode::Plan;
    cfg.discovery.provider = ProviderKind::Local;
    cfg.discovery.ames_bin = "/nonexistent/ames".into();
    cfg.discovery.work_dir = Some(root.join("jobs"));
    let app = App::new(cfg);
    discovery::tick(&app).await;
    let s = app.discovery.state.lock().unwrap();
    assert!(!s.tasks.is_empty());
    assert!(
        s.tasks
            .iter()
            .all(|t| t.state == discovery::TaskState::Queued)
    );
    assert!(s.decisions.iter().all(|d| d.kind != "submitted"));
    drop(s);
    app.begin_shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
