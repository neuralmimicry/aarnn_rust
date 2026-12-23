// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Interwoven merging end to end through the hub: a pass over the store,
//! the published decisions, the overview section, the metrics, and in run
//! mode (with ngspice) a verified combined record that is stored once and
//! leaves its members untouched.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aarnn_ames_web::config::Config;
use aarnn_ames_web::discovery::{Mode, interweave};
use aarnn_ames_web::{App, router};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;

const SIM_LO: &str = "osc-c1-cab1-740ab89de18315b0";
const SIM_HI: &str = "osc-c0-cab1-aef623372a3f3557";

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn tempdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "ames-web-iw-{tag}-{}-{}",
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

fn app(tag: &str, dirs: &[&str], f: impl FnOnce(&mut Config)) -> Arc<App> {
    let root = tempdir(tag);
    let circuits = root.join("circuits");
    std::fs::create_dir_all(&circuits).unwrap();
    for d in dirs {
        copy_dir(&data().join(d), &circuits);
    }
    let mut cfg = Config::local(circuits);
    cfg.state_dir = Some(root.join("state"));
    cfg.workers = 1;
    f(&mut cfg);
    let app = App::new(cfg);
    app.scan_all();
    app
}

async fn get(app: &Arc<App>, uri: &str) -> (StatusCode, Value, String) {
    let resp = router(app.clone())
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        text,
    )
}

fn ngspice() -> bool {
    std::process::Command::new("ngspice")
        .arg("-v")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[tokio::test]
async fn plan_mode_publishes_every_decision_and_stores_nothing() {
    let app = app("plan", &["circuits-hw", "circuits-sim"], |c| {
        c.discovery.mode = Mode::Plan;
    });
    let before = app.store.len();
    let mut events = app.events.subscribe();
    let s = interweave::pass(&app, Mode::Plan).await.unwrap();
    assert_eq!((s.candidates, s.excluded), (4, 2), "{s:?}");
    assert_eq!(s.groups.len(), 2);
    assert_eq!(s.evaluated, 2);
    assert!(!s.cancelled);
    assert_eq!(app.store.len(), before, "plan mode never stores");
    // Every evaluation event names its evaluation.
    let mut ids = Vec::new();
    while let Ok(e) = events.try_recv() {
        if e.name == "discovery" && e.data["kind"] == "interweave_evaluation" {
            ids.push(e.data["evaluation"].as_str().unwrap().to_string());
        }
    }
    assert_eq!(ids, vec!["iw-1", "iw-2"]);

    let (st, v, _) = get(&app, "/api/ames/v1/discovery/interweave").await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(v["mode"], "plan");
    assert_eq!(v["verifying"], false);
    let evs = v["evaluations"].as_array().unwrap();
    assert_eq!(evs.len(), 2);
    for ev in evs {
        assert_eq!(ev["mode"], "plan");
        assert!(ev["verification"].is_null(), "plan mode never simulates");
        assert!(ev["design"]["separable"].as_bool().unwrap(), "{ev}");
        // Separable, but not worth one board at the default 15 %.
        assert_eq!(ev["verdict"], "not_beneficial", "{}", ev["summary"]);
        assert!(ev["benefit"]["area_saved_pct"].is_number());
        assert!(ev["benefit"]["parts_saved_pct"].is_number());
    }
    let excluded = v["last_pass"]["exclusions"].as_array().unwrap();
    assert!(
        excluded
            .iter()
            .all(|x| x["reason"].as_str().unwrap().contains("superseded"))
    );
    assert_eq!(v["verdicts"]["not_beneficial"], 2);

    // The same memberships are not evaluated again.
    let s2 = interweave::pass(&app, Mode::Plan).await.unwrap();
    assert_eq!((s2.evaluated, s2.skipped), (0, 2));

    let (_, overview, _) = get(&app, "/api/ames/v1/discovery").await;
    assert_eq!(overview["interweave"]["passes"], 2);
    let decisions = overview["decisions"].as_array().unwrap();
    assert_eq!(
        decisions
            .iter()
            .filter(|d| d["kind"] == "interweave")
            .count(),
        2
    );
    let (_, _, metrics) = get(&app, "/metrics").await;
    assert!(metrics.contains("ames_interweave_passes_total 2"));
    assert!(metrics.contains("ames_interweave_memberships{verdict=\"not_beneficial\"} 2"));
}

#[tokio::test]
async fn run_mode_stores_a_verified_board_once_and_keeps_its_members() {
    if !ngspice() {
        eprintln!("ngspice not installed; skipping the run-mode interweave test");
        return;
    }
    let app = app("run", &["circuits-sim"], |c| {
        c.discovery.mode = Mode::Run;
        // The test pair saves no area or parts (see the plan-mode test):
        // accept any saving to reach verification and the record.
        c.discovery.interweave.min_benefit_pct = -100.0;
    });
    // A simulated board is working only for functional use, so its record and BOM
    // leave AMES only to AMES-internal views (`include=all`).
    let (_, lo_before, _) = get(&app, &format!("/api/ames/v1/circuits/{SIM_LO}?include=all")).await;
    let before = app.store.len();
    let s = interweave::pass(&app, Mode::Run).await.unwrap();
    assert!(s.verifying);
    assert_eq!(s.evaluated, 1);
    assert_eq!(app.store.len(), before + 1);

    let (_, v, _) = get(&app, "/api/ames/v1/discovery/interweave").await;
    let ev = &v["evaluations"][0];
    assert_eq!(ev["verdict"], "merged", "{ev}");
    assert!(ev["verification"]["passed"].as_bool().unwrap());
    let id = ev["record"].as_str().unwrap().to_string();
    assert_eq!(v["merged"][0]["id"], id);
    assert_eq!(v["merged_total"], 1);

    let (st, rec, _) = get(&app, &format!("/api/ames/v1/circuits/{id}?include=all")).await;
    assert_eq!(st, StatusCode::OK, "{rec}");
    let text = rec.to_string();
    assert!(text.contains("\"interwoven\"") && text.contains(SIM_LO) && text.contains(SIM_HI));
    let (st, bom, _) = get(&app, &format!("/api/ames/v1/circuits/{id}/bom?include=all")).await;
    assert_eq!(st, StatusCode::OK, "{bom}");
    assert!(bom.to_string().contains("shared stimulus input IN"));

    // Members are untouched.
    let (_, lo_after, _) = get(&app, &format!("/api/ames/v1/circuits/{SIM_LO}?include=all")).await;
    assert_eq!(lo_before, lo_after);

    // The next pass sees the combined record and the decision: nothing to do.
    let s2 = interweave::pass(&app, Mode::Run).await.unwrap();
    assert_eq!((s2.evaluated, s2.skipped), (0, 1));
    assert_eq!(app.store.len(), before + 1);
    // The combined board is never a member of another.
    assert!(
        s2.exclusions
            .iter()
            .any(|x| x.id == id && x.reason.contains("combined board itself"))
    );
}

#[tokio::test]
async fn a_pass_cut_short_by_a_shutdown_runs_again_on_the_next_start() {
    use std::sync::atomic::Ordering;
    let app = app("cancel", &["circuits-hw", "circuits-sim"], |c| {
        c.discovery.mode = Mode::Plan;
    });
    app.pool.cancel.store(true, Ordering::SeqCst);
    let s = interweave::pass(&app, Mode::Plan).await.unwrap();
    assert!(s.cancelled);
    assert_eq!((s.evaluated, s.deferred), (0, 2), "{s:?}");
    assert!(s.groups.iter().all(|g| g.status.contains("shutting down")));
    let (_, v, _) = get(&app, "/api/ames/v1/discovery/interweave").await;
    assert_eq!(v["passes"], 1);
    assert_eq!(
        v["last_pass_unix_s"], 0.0,
        "not counted towards the interval"
    );
    assert_eq!(v["last_pass"]["cancelled"], true);
    assert!(v["evaluations"].as_array().unwrap().is_empty());

    // The next start evaluates the groups the shutdown cut off.
    app.pool.cancel.store(false, Ordering::SeqCst);
    let s = interweave::pass(&app, Mode::Plan).await.unwrap();
    assert!(!s.cancelled);
    assert_eq!((s.evaluated, s.deferred), (2, 0), "{s:?}");
    let (_, v, _) = get(&app, "/api/ames/v1/discovery/interweave").await;
    assert!(v["last_pass_unix_s"].as_f64().unwrap() > 0.0);
}
