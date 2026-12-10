// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Only working circuits leave AMES: every consumer path refuses failing,
//! partial and design-rule-violating circuits by default, and the
//! AMES-internal views list them only when asked (`include=all`). Also the
//! circuit table's usefulness order (PROPOSED) and the storage pass end to
//! end with a simulated filesystem.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use aarnn_ames_web::config::Config;
use aarnn_ames_web::discovery::{self, Mode, ProviderKind};
use aarnn_ames_web::storage::{FsStat, FsUsage};
use aarnn_ames_web::{App, router};
use aarnn_fpaa_orchestrator::working::{Use, accept_best_known};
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
        "ames-web-gate-{tag}-{}-{}",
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
        std::fs::copy(&p, to.join(p.file_name().unwrap())).unwrap();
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

fn cand(name: &str, f: usize, b: usize, violations: usize, ratio: f64) -> Value {
    json!({"name": name, "description": "test", "devices": 8, "functional_pass": f,
        "biological_pass": b, "worst_ratio_max": ratio, "worst_ratio_median": ratio,
        "violations": violations, "opamps": 2, "per_chip": 4, "limited_by": "opamps",
        "host_writes_per_step": 1, "host_reads_per_step": 1, "notes": []})
}

fn digest(kernel: &str, seed: u64, candidates: Vec<Value>) -> Value {
    json!({"schema": "ames.kernel-digest/1", "kernel": kernel, "harness": kernel,
        "status": "SIMULATED", "device": "AN231E04", "device_profile": "pika-measured",
        "seed": seed, "params": {}, "train_suite_hash": "t", "heldout_suite_hash": "h",
        "verdict_reference": "engine", "candidates": candidates})
}

/// Records from the test data, and digests imported in plan mode: stp has
/// a working design (both verdicts), a partial one and a violating one;
/// nmda_gate only a partial and a violating one; synaptic_filter a
/// functional-only one.
async fn env(tag: &str, f: impl FnOnce(&mut Config)) -> Env {
    let root = tempdir(tag);
    let circuits = root.join("circuits");
    std::fs::create_dir_all(&circuits).unwrap();
    copy_dir(&data().join("circuits-hw"), &circuits);
    copy_dir(&data().join("circuits-sim"), &circuits);
    let imports = root.join("imports");
    for (dir, dg) in [
        (
            "a",
            digest(
                "stp",
                1,
                vec![
                    cand("two/both", 8, 8, 0, 0.4),
                    cand("one/partial", 5, 0, 0, 2.0),
                    cand("three/violating", 8, 8, 2, 0.2),
                ],
            ),
        ),
        (
            "b",
            digest(
                "nmda_gate",
                1,
                vec![
                    cand("x/partial", 7, 0, 0, 1.5),
                    cand("y/violating", 8, 8, 1, 0.3),
                ],
            ),
        ),
        (
            "c",
            digest(
                "synaptic_filter",
                1,
                vec![cand("f/functional", 8, 2, 0, 0.5)],
            ),
        ),
    ] {
        std::fs::create_dir_all(imports.join(dir)).unwrap();
        std::fs::write(imports.join(dir).join("digest.json"), dg.to_string()).unwrap();
    }
    let mut cfg = Config::local(circuits);
    cfg.state_dir = Some(root.join("state"));
    cfg.workers = 2;
    cfg.discovery.mode = Mode::Plan;
    cfg.discovery.provider = ProviderKind::None;
    cfg.discovery.import_dirs = vec![imports];
    cfg.discovery.require_signals = false;
    f(&mut cfg);
    let app = App::new(cfg);
    app.scan_all();
    discovery::tick(&app).await;
    Env {
        router: router(app.clone()),
        app,
        root,
    }
}

async fn send(r: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Vec<u8>) {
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
    (
        status,
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
}

async fn get(r: &Router, uri: &str) -> (StatusCode, Value) {
    let (s, b) = send(r, "GET", uri, None).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

fn record(id: &str) -> Value {
    let dir = if id == SIM {
        "circuits-sim"
    } else {
        "circuits-hw"
    };
    serde_json::from_slice(&std::fs::read(data().join(dir).join(format!("{id}.json"))).unwrap())
        .unwrap()
}

/// A copy of a test record, changed by `f` and ingested under `id`.
async fn ingest_variant(e: &Env, base: &str, id: &str, f: impl FnOnce(&mut Value)) {
    let mut r = record(base);
    r["id"] = json!(id);
    f(&mut r);
    let (s, b) = send(&e.router, "POST", "/api/ames/v1/circuits", Some(r)).await;
    assert_eq!(s, StatusCode::CREATED, "{}", String::from_utf8_lossy(&b));
}

fn ids(v: &Value) -> Vec<String> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn best_known_publishes_only_working_designs_and_nodes_recheck() {
    let e = env("best", |_| {}).await;
    let kernels = |v: &Value| -> Vec<(String, String)> {
        v["kernels"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| {
                (
                    k["kernel"].as_str().unwrap().to_string(),
                    k["candidate"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    // Functional use (the default): the working design of stp and the
    // functional-only design; nmda_gate (partial and violating only) is
    // withheld with its reasons.
    let (s, best) = get(&e.router, "/api/ames/v1/discovery/best").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(best["use"], "functional");
    let ks = kernels(&best);
    assert!(ks.contains(&("stp".into(), "two/both".into())), "{ks:?}");
    assert!(ks.contains(&("synaptic_filter".into(), "f/functional".into())));
    assert!(ks.iter().all(|(k, _)| k != "nmda_gate"), "{ks:?}");
    let withheld = best["withheld"].as_array().unwrap();
    let w = withheld
        .iter()
        .find(|w| w["kernel"] == "nmda_gate")
        .unwrap();
    assert!(!w["why"].as_array().unwrap().is_empty());
    for k in best["kernels"].as_array().unwrap() {
        for f in [
            "devices",
            "functional_pass",
            "biological_pass",
            "violations",
        ] {
            assert!(k[f].is_u64(), "{f} missing in {k}");
        }
        assert_eq!(k["status"], "SIMULATED");
        assert_eq!(k["usefulness"]["label"], "PROPOSED");
    }
    // A node accepts all of it; hardware entries carry their evidence.
    let ok = accept_best_known(&best, Use::Functional);
    assert!(ok.refused.is_empty(), "{:?}", ok.refused);
    assert_eq!(ok.kernels.len(), 2);
    assert!(!ok.hardware.is_empty());
    assert!(ok.hardware.iter().all(|h| h["evidence"].is_object()));

    // Biomimetic use needs the biological verdict on every instance.
    let (_, bio) = get(&e.router, "/api/ames/v1/discovery/best?use=biological").await;
    let ks = kernels(&bio);
    assert_eq!(ks, vec![("stp".to_string(), "two/both".to_string())]);
    assert!(
        bio["withheld"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["kernel"] == "synaptic_filter")
    );
    // No rhythm circuit has a biological verdict.
    assert!(bio["hardware"].as_array().unwrap().is_empty());

    // Physical FPAAs: no SIMULATED design qualifies; measured circuits do.
    let (_, hw) = get(&e.router, "/api/ames/v1/discovery/best?use=hardware").await;
    assert!(hw["kernels"].as_array().unwrap().is_empty());
    let ok = accept_best_known(&hw, Use::Hardware);
    assert!(ok.refused.is_empty(), "{:?}", ok.refused);
    assert!(!ok.hardware.is_empty());

    // The internal view lists the best-ranked candidate whatever its
    // verdict, and a node refuses what is not working (defence in depth).
    let (_, all) = get(&e.router, "/api/ames/v1/discovery/best?include=all").await;
    assert!(kernels(&all).iter().any(|(k, _)| k == "nmda_gate"));
    let checked = accept_best_known(&all, Use::Functional);
    assert!(
        checked
            .refused
            .iter()
            .any(|r| r.what.starts_with("nmda_gate")),
        "{:?}",
        checked.refused
    );
    assert!(checked.kernels.iter().all(|k| k["kernel"] != "nmda_gate"));
    // A forged label does not get past the node: counts decide.
    let mut forged = best.clone();
    forged["kernels"][0]["functional_pass"] = json!(3);
    forged["kernels"][0]["verdict"] = json!("biological");
    assert_eq!(accept_best_known(&forged, Use::Functional).refused.len(), 1);

    let (s, v) = get(&e.router, "/api/ames/v1/discovery/best?use=psychic").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert_eq!(v["error"], "invalid_use");
    let (s, _) = get(&e.router, "/api/ames/v1/discovery/best?include=some").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fronts_and_promotions_hold_only_working_designs() {
    let e = env("fronts", |_| {}).await;
    let group = |v: &Value, k: &str| -> Vec<String> {
        v["groups"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["kernel"] == k)
            .unwrap()["ranked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["candidate"]["name"].as_str().unwrap().to_string())
            .collect()
    };
    let (_, fr) = get(&e.router, "/api/ames/v1/discovery/fronts").await;
    assert_eq!(group(&fr, "stp"), vec!["two/both"]);
    assert!(group(&fr, "nmda_gate").is_empty());
    let (_, fr) = get(&e.router, "/api/ames/v1/discovery/fronts?include=all").await;
    assert_eq!(group(&fr, "stp").len(), 3);
    assert_eq!(group(&fr, "nmda_gate").len(), 2);
    // Promotion is the gate's: never a partial or violating design.
    let (_, ov) = get(&e.router, "/api/ames/v1/discovery").await;
    let promos = ov["promotions"].as_array().unwrap();
    let promoted: Vec<&str> = promos
        .iter()
        .map(|p| p["candidate"].as_str().unwrap())
        .collect();
    assert!(promoted.contains(&"two/both"), "{promoted:?}");
    assert!(promoted.contains(&"f/functional"), "{promoted:?}");
    for bad in ["one/partial", "three/violating", "x/partial", "y/violating"] {
        assert!(!promoted.contains(&bad), "{bad} promoted");
    }
    assert!(
        promos
            .iter()
            .all(|p| !p["working_for"].as_array().unwrap().is_empty())
    );
    // HIL windows come from promotions only: none for nmda_gate.
    assert!(
        ov["approvals"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["kernel"] != "nmda_gate")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn circuit_paths_refuse_failing_records_unless_asked_for_all() {
    let e = env("circuits", |_| {}).await;
    ingest_variant(&e, HW, "osc-bad-silent", |r| {
        r["evidence"]["fitness"]["health"] = json!("silent");
    })
    .await;
    ingest_variant(&e, HW, "osc-bad-off-tolerance", |r| {
        r["behaviour"]["error_vs_requested_pct"] = json!(5.0);
    })
    .await;
    ingest_variant(&e, HW, "osc-bad-no-gain", |r| {
        r["evidence"]["reward"] = r["evidence"]["baseline_reward"].clone();
    })
    .await;
    let bad = ["osc-bad-silent", "osc-bad-off-tolerance", "osc-bad-no-gain"];

    // The list: working only by default; everything with include=all.
    let (s, v) = get(&e.router, "/api/ames/v1/circuits").await;
    assert_eq!(s, StatusCode::OK);
    let listed = ids(&v);
    assert_eq!(listed.len(), 6, "{listed:?}");
    assert!(bad.iter().all(|b| !listed.contains(&b.to_string())));
    for it in v.as_array().unwrap() {
        assert!(!it["working_for"].as_array().unwrap().is_empty());
        assert_eq!(it["circuit_type"], "sine_oscillator");
        assert_eq!(it["usefulness"]["label"], "PROPOSED");
    }
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?include=all").await;
    assert_eq!(ids(&v).len(), 9);
    // Hardware use lists measured circuits only.
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?use=hardware").await;
    assert!(
        v.as_array()
            .unwrap()
            .iter()
            .all(|i| i["substrate"] == "fpaa_hardware")
    );
    assert!(!ids(&v).contains(&SIM.to_string()));
    // Biomimetic use: a rhythm oscillator has no biological verdict.
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?use=biological").await;
    assert!(v.as_array().unwrap().is_empty());

    // Every per-circuit path refuses a failing record with the reasons.
    for b in bad {
        for path in [
            "",
            "/netlist",
            "/waveforms",
            "/comparison",
            "/pcb",
            "/pcb.svg",
            "/pcb.kicad.net",
            "/bom",
        ] {
            let (s, v) = get(&e.router, &format!("/api/ames/v1/circuits/{b}{path}")).await;
            assert_eq!(s, StatusCode::CONFLICT, "{b}{path}: {v}");
            assert_eq!(v["error"], "not_working");
            assert!(!v["reasons"].as_array().unwrap().is_empty(), "{v}");
        }
        let (s, _) = get(&e.router, &format!("/api/ames/v1/circuits/{b}?include=all")).await;
        assert_eq!(s, StatusCode::OK);
    }
    // A simulated circuit works for functional use but is never fabricated
    // or put on a physical FPAA.
    let (s, _) = get(&e.router, &format!("/api/ames/v1/circuits/{SIM}/netlist")).await;
    assert_eq!(s, StatusCode::OK);
    for path in ["/bom", "/pcb.kicad.net", "?use=hardware"] {
        let (s, v) = get(&e.router, &format!("/api/ames/v1/circuits/{SIM}{path}")).await;
        assert_eq!(s, StatusCode::CONFLICT, "{path}: {v}");
    }
    // Asking for a weaker use does not unlock fabrication.
    let (s, _) = get(
        &e.router,
        &format!("/api/ames/v1/circuits/{SIM}/bom?use=functional"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, _) = get(&e.router, &format!("/api/ames/v1/circuits/{HW}/bom")).await;
    assert_eq!(s, StatusCode::OK);
    let (s, v) = get(
        &e.router,
        &format!("/api/ames/v1/circuits/{HW}?use=biological"),
    )
    .await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v["message"].as_str().unwrap().contains("biological"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn capacity_recommends_only_working_circuits() {
    let e = env("capacity", |_| {}).await;
    // Older circuits in the context of HW with a far better reward: one
    // working, one whose layer was silent.
    ingest_variant(&e, HW, "osc-alt-working", |r| {
        r["logged_unix_s"] = json!(1.0);
        r["evidence"]["reward"] = json!(5.0);
    })
    .await;
    ingest_variant(&e, HW, "osc-alt-silent", |r| {
        r["logged_unix_s"] = json!(2.0);
        r["evidence"]["reward"] = json!(5.0);
        r["evidence"]["fitness"]["health"] = json!("silent");
    })
    .await;
    // The newest circuit of two new contexts: one working, one off its
    // tolerance (otherwise a dedicated PCB candidate).
    ingest_variant(&e, HW, "osc-pcb-working", |r| {
        r["logged_unix_s"] = json!(2_000_000_000.0);
        r["aarnn"]["context"] = json!("Context { kind: Organise, band: 7, size: 9 }");
        r["evidence"]["reward"] = json!(5.0);
    })
    .await;
    ingest_variant(&e, HW, "osc-pcb-off-tolerance", |r| {
        r["logged_unix_s"] = json!(2_000_000_000.0);
        r["aarnn"]["context"] = json!("Context { kind: Organise, band: 8, size: 9 }");
        r["evidence"]["reward"] = json!(5.0);
        r["behaviour"]["error_vs_requested_pct"] = json!(-4.0);
    })
    .await;
    let (s, cap) = get(&e.router, "/api/ames/v1/capacity").await;
    assert_eq!(s, StatusCode::OK);
    let alts: Vec<&str> = cap["alternative_circuits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["circuit"].as_str().unwrap())
        .collect();
    assert!(alts.contains(&"osc-alt-working"), "{alts:?}");
    assert!(!alts.contains(&"osc-alt-silent"), "{alts:?}");
    let pcbs: Vec<&str> = cap["pcb_candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["circuit"].as_str().unwrap())
        .collect();
    assert!(pcbs.contains(&"osc-pcb-working"), "{pcbs:?}");
    assert!(!pcbs.contains(&"osc-pcb-off-tolerance"), "{pcbs:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_circuit_table_is_ordered_by_usefulness_across_kernels_and_types() {
    let e = env("table", |_| {}).await;
    let (s, t) = get(&e.router, "/api/ames/v1/usefulness?include=all").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(t["label"], "PROPOSED");
    assert_eq!(t["order"], "usefulness_interleaved");
    let rows = t["rows"].as_array().unwrap();
    // 6 records and 6 designs.
    assert_eq!(rows.len(), 12);
    let types: std::collections::BTreeSet<&str> = rows
        .iter()
        .map(|r| r["circuit_type"].as_str().unwrap())
        .collect();
    for ty in ["sine_oscillator", "two", "one", "three", "x", "y", "f"] {
        assert!(types.contains(ty), "{ty} missing from {types:?}");
    }
    // Round one gives every kernel its best circuit before any kernel's
    // second: the first four rows are four different kernels.
    let first: std::collections::BTreeSet<&str> = rows[..4]
        .iter()
        .map(|r| r["kernel"].as_str().unwrap())
        .collect();
    assert_eq!(first.len(), 4, "{first:?}");
    // Within stp the types alternate before a type repeats.
    let stp: Vec<&str> = rows
        .iter()
        .filter(|r| r["kernel"] == "stp")
        .map(|r| r["circuit_type"].as_str().unwrap())
        .collect();
    assert_eq!(stp.len(), 3);
    // Default: only working circuits.
    let (_, w) = get(&e.router, "/api/ames/v1/usefulness").await;
    let wr = w["rows"].as_array().unwrap();
    assert!(
        wr.iter()
            .all(|r| !r["working_for"].as_array().unwrap().is_empty())
    );
    assert_eq!(wr.len(), 8, "6 records + two/both + f/functional");
    // The plain global sort, and filters.
    let (_, g) = get(&e.router, "/api/ames/v1/usefulness?include=all&sort=global").await;
    let scores: Vec<f64> = g["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["usefulness"]["score"].as_f64().unwrap())
        .collect();
    assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
    let (_, k) = get(&e.router, "/api/ames/v1/usefulness?include=all&kernel=stp").await;
    assert!(
        k["rows"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["kernel"] == "stp")
    );
    let (_, k) = get(
        &e.router,
        "/api/ames/v1/usefulness?include=all&kind=record&type=sine_oscillator",
    )
    .await;
    assert_eq!(k["rows"].as_array().unwrap().len(), 6);
    let (s, _) = get(&e.router, "/api/ames/v1/usefulness?sort=random").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

struct FakeFs {
    avail: std::sync::Mutex<u64>,
}

impl FsUsage for FakeFs {
    fn stat(&self, _path: &Path) -> Option<FsStat> {
        Some(FsStat {
            id: 7,
            total_bytes: 1_000_000_000,
            avail_bytes: *self.avail.lock().unwrap(),
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn storage_pass_accounts_and_prunes_only_under_pressure() {
    let e = env("storage", |c| {
        c.storage.keep_per_kernel = 0;
        c.storage.keep_per_type = 0;
        c.storage.grace = Duration::ZERO;
    })
    .await;
    ingest_variant(&e, SIM, "osc-sim-silent", |r| {
        r["evidence"]["fitness"]["health"] = json!("silent");
    })
    .await;
    let fs = Arc::new(FakeFs {
        avail: std::sync::Mutex::new(500_000_000),
    });
    e.app.storage.set_fs(fs.clone());
    let app = e.app.clone();
    let r = tokio::task::spawn_blocking(move || aarnn_ames_web::storage_pass(&app))
        .await
        .unwrap();
    assert!(r.actions.is_empty(), "{:#?}", r.actions);
    assert!(!r.pressure_before.as_ref().unwrap().tight);
    assert!(r.accounting.by_kind["record"].bytes > 0);
    let (s, v) = get(&e.router, "/api/ames/v1/storage").await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["ready"], true);
    let (_, b) = send(&e.router, "GET", "/metrics", None).await;
    let m = String::from_utf8(b).unwrap();
    for line in [
        "ames_storage_bytes{area=\"store\",kind=\"record\"",
        "ames_storage_pressure_tight 0",
        "ames_storage_pruning 0",
        "ames_storage_fs_free_ratio{area=\"store\"} 0.5",
        "ames_circuit_usefulness_best{kernel=\"stp\"",
        "ames_circuits_working{kernel=\"fpaa_rhythm\",use=\"functional\"} 6",
    ] {
        assert!(m.contains(line), "{line} missing in\n{m}");
    }

    // 1 % free: tight. Only the failing simulated record goes, its
    // netlist copy first; measured, working and imported circuits stay.
    *fs.avail.lock().unwrap() = 10_000_000;
    let app = e.app.clone();
    let r = tokio::task::spawn_blocking(move || aarnn_ames_web::storage_pass(&app))
        .await
        .unwrap();
    assert!(r.pressure_before.as_ref().unwrap().tight);
    let acts: Vec<(&str, &str)> = r
        .actions
        .iter()
        .map(|a| (a.action.as_str(), a.unit.as_str()))
        .collect();
    assert_eq!(
        acts,
        vec![
            ("delete_artefact", "osc-sim-silent"),
            ("delete_record", "osc-sim-silent")
        ],
        "{:#?}",
        r.actions
    );
    assert!(r.protected["hardware"] >= 4);
    assert!(r.protected["working"] >= 2);
    assert_eq!(r.pruned_records, vec!["osc-sim-silent".to_string()]);
    let (_, v) = get(&e.router, "/api/ames/v1/circuits?include=all").await;
    assert!(!ids(&v).contains(&"osc-sim-silent".to_string()));
    let audit = std::fs::read_to_string(e.root.join("state").join("storage-audit.jsonl")).unwrap();
    assert_eq!(audit.lines().count(), 2);
    assert!(audit.contains("\"usefulness\""));
    let (_, b) = send(&e.router, "GET", "/metrics", None).await;
    let m = String::from_utf8(b).unwrap();
    assert!(m.contains("ames_storage_pressure_tight 1"));
    assert!(m.contains("ames_storage_prune_actions_total{action=\"delete_record\"} 1"));
}
