// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Job lifecycle, tenancy, idempotency, cancellation, reproducibility and
//! non-blocking behaviour of the experiment service over the mock executor.

#![cfg(feature = "mock")]

use aarnn_experiment::analysis::AnalysisResult;
use aarnn_experiment::estimate::CostModel;
use aarnn_experiment::library;
use aarnn_experiment::mock::MockExecutor;
use aarnn_experiment::service::{ExperimentState, SubmitRequest};
use aarnn_experiment::{ExperimentError, ExperimentService, ServiceConfig};
use std::sync::Arc;
use std::time::{Duration, Instant};

fn service(executor: MockExecutor) -> ExperimentService {
    ExperimentService::new(
        Arc::new(executor),
        ServiceConfig::default(),
        CostModel::builtin(),
    )
}

fn example(id: &str) -> aarnn_experiment::ExperimentSpec {
    library::examples()
        .into_iter()
        .find(|e| e.id == id)
        .unwrap()
        .spec
}

async fn wait_final(service: &ExperimentService, tenant: &str, id: &str) -> ExperimentState {
    let mut rx = service.subscribe(tenant, id).unwrap();
    loop {
        let state = rx.borrow().state;
        if state.is_final() {
            return state;
        }
        if tokio::time::timeout(Duration::from_secs(60), rx.changed())
            .await
            .is_err()
        {
            panic!("experiment did not finish");
        }
    }
}

async fn submit(
    service: &ExperimentService,
    tenant: &str,
    spec: aarnn_experiment::ExperimentSpec,
    key: Option<&str>,
) -> Result<String, ExperimentError> {
    let assessment = service.assess_spec(tenant, &spec).await;
    assert!(assessment.report.valid, "{:#?}", assessment.report);
    let estimate = assessment.estimate.unwrap();
    service
        .submit(
            tenant,
            SubmitRequest {
                spec,
                estimate_digest: estimate.digest,
                idempotency_key: key.map(str::to_string),
                physical_approval: None,
            },
        )
        .await
        .map(|r| r.experiment_id)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn iv_curve_runs_and_is_hyperpolarised_below_rest() {
    let service = service(MockExecutor::default());
    let id = submit(&service, "alice", example("l5_iv_curve"), None)
        .await
        .unwrap();
    assert_eq!(
        wait_final(&service, "alice", &id).await,
        ExperimentState::Completed
    );
    let results = service.results("alice", &id, false).await.unwrap();
    let AnalysisResult::ScanCurve { points, .. } = &results.analyses["iv"] else {
        panic!("no IV curve")
    };
    assert_eq!(points.len(), 4);
    // Steady-state voltage rises with injected current.
    assert!(points.windows(2).all(|w| w[0].y < w[1].y), "{points:?}");
    assert!(results.summary.unwrap().contains("steady-state voltage"));
    assert!(
        results
            .runs
            .iter()
            .all(|r| r.spikes.is_empty() && r.traces.is_empty())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sugar_drive_example_reports_mn9() {
    let service = service(MockExecutor::default());
    let id = submit(&service, "alice", example("fly_sugar_mn9"), None)
        .await
        .unwrap();
    assert_eq!(
        wait_final(&service, "alice", &id).await,
        ExperimentState::Completed
    );
    let results = service.results("alice", &id, true).await.unwrap();
    assert!(results.summary.as_deref().unwrap().contains("mn9_response"));
    assert_eq!(results.runs.len(), 2);
    // Afferent spikes were recorded at about the commanded rates.
    let sugar = |run: usize| results.runs[run].spikes["sugar_spikes"].total() as f64 / 10.0;
    assert!((40.0..60.0).contains(&sugar(0)), "{}", sugar(0));
    assert!((120.0..170.0).contains(&sugar(1)), "{}", sugar(1));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reruns_give_identical_result_digests() {
    let service = service(MockExecutor::default());
    let a = submit(&service, "alice", example("fly_sugar_mn9"), None)
        .await
        .unwrap();
    let b = submit(&service, "alice", example("fly_sugar_mn9"), None)
        .await
        .unwrap();
    wait_final(&service, "alice", &a).await;
    wait_final(&service, "alice", &b).await;
    let mut digests = Vec::new();
    for id in [&a, &b] {
        digests.push(
            service
                .results("alice", id, false)
                .await
                .unwrap()
                .runs
                .iter()
                .map(|r| r.result_digest.clone())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(digests[0], digests[1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tenants_are_isolated_and_idempotency_holds() {
    let service = service(MockExecutor::default());
    let id = submit(&service, "alice", example("l5_iv_curve"), Some("k1"))
        .await
        .unwrap();
    let again = submit(&service, "alice", example("l5_iv_curve"), Some("k1"))
        .await
        .unwrap();
    assert_eq!(id, again);
    let mut different = example("l5_iv_curve");
    different.info.title = "other".into();
    assert!(matches!(
        submit(&service, "alice", different, Some("k1")).await,
        Err(ExperimentError::IdempotencyConflict { .. })
    ));
    assert!(matches!(
        service.status("bob", &id),
        Err(ExperimentError::NotFound { .. })
    ));
    assert!(matches!(
        service.results("bob", &id, true).await,
        Err(ExperimentError::NotFound { .. })
    ));
    assert!(matches!(
        service.cancel("bob", &id),
        Err(ExperimentError::NotFound { .. })
    ));
    assert!(service.list("bob").is_empty());
    assert_eq!(service.list("alice").len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_estimate_and_physical_runs_are_refused() {
    let service = service(MockExecutor::default());
    let spec = example("l5_iv_curve");
    let result = service
        .submit(
            "alice",
            SubmitRequest {
                spec,
                estimate_digest: "sha256:old".into(),
                idempotency_key: None,
                physical_approval: None,
            },
        )
        .await;
    assert!(matches!(
        result,
        Err(ExperimentError::EstimateChanged { .. })
    ));
    // The mock has no embodiment engines: real-robot specs do not validate.
    let assessment = service
        .assess_spec("alice", &example("hexapod_real_stand"))
        .await;
    assert!(!assessment.report.valid);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_stops_runs_within_a_chunk() {
    let service = service(MockExecutor {
        chunk_steps: 50,
        chunk_delay: Duration::from_millis(20),
        parallel_runs: 2,
    });
    let id = submit(&service, "alice", example("l5_iv_curve"), None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    service.cancel("alice", &id).unwrap();
    assert_eq!(
        wait_final(&service, "alice", &id).await,
        ExperimentState::Cancelled
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
}

/// The non-blocking proof: while several long runs execute, a 5 ms tick on
/// the async runtime (standing in for the simulation step loop's control
/// plane and the UI's repaint tick) stays on time, and status calls answer
/// immediately.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn long_runs_do_not_stall_the_runtime() {
    let service = service(MockExecutor {
        chunk_steps: 200,
        chunk_delay: Duration::ZERO,
        parallel_runs: 4,
    });
    let mut spec = example("l5_iv_curve");
    spec.initialise.duration_ms = aarnn_experiment::scan::Scan::One(200_000.0);
    spec.analyses.clear();
    let assessment = service.assess_spec("alice", &spec).await;
    let estimate = assessment.estimate.unwrap();
    let id = service
        .submit(
            "alice",
            SubmitRequest {
                spec,
                estimate_digest: estimate.digest,
                idempotency_key: None,
                physical_approval: None,
            },
        )
        .await
        .unwrap()
        .experiment_id;

    let ticker = tokio::spawn(async {
        let mut worst = Duration::ZERO;
        let mut interval = tokio::time::interval(Duration::from_millis(5));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last = Instant::now();
        for _ in 0..200 {
            interval.tick().await;
            let now = Instant::now();
            worst = worst.max(
                now.duration_since(last)
                    .saturating_sub(Duration::from_millis(5)),
            );
            last = now;
        }
        worst
    });
    let mut slowest_status = Duration::ZERO;
    let mut saw_running = false;
    for _ in 0..50 {
        let started = Instant::now();
        let status = service.status("alice", &id).unwrap();
        slowest_status = slowest_status.max(started.elapsed());
        saw_running |= status.state == ExperimentState::Running;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let worst_tick = ticker.await.unwrap();
    service.cancel("alice", &id).unwrap();
    assert!(saw_running);
    assert!(
        worst_tick < Duration::from_millis(50),
        "tick late by {worst_tick:?}"
    );
    assert!(
        slowest_status < Duration::from_millis(20),
        "status took {slowest_status:?}"
    );
    assert_eq!(
        wait_final(&service, "alice", &id).await,
        ExperimentState::Cancelled
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_that_records_past_its_budget_fails_cleanly() {
    // Review finding 8: recordings are bounded while the run runs, not
    // only after it.
    let service = ExperimentService::new(
        Arc::new(MockExecutor::default()),
        ServiceConfig {
            run_result_bytes: 2_000,
            ..ServiceConfig::default()
        },
        CostModel::builtin(),
    );
    let id = submit(&service, "alice", example("l5_iv_curve"), None)
        .await
        .unwrap();
    assert_eq!(
        wait_final(&service, "alice", &id).await,
        ExperimentState::Failed
    );
    let status = service.status("alice", &id).unwrap();
    assert!(
        status.runs.iter().any(|r| r
            .error
            .as_deref()
            .is_some_and(|e| e.contains("result bytes"))),
        "{status:#?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extra_analyses_are_bounded_like_specs() {
    // Review finding 1: an analysis request (the R0 `analytics_query`
    // tool) with a 1e-6 ms bin over a 1e9 ms window must be refused, not
    // allocate a billion counters.
    let service = service(MockExecutor::default());
    let id = submit(&service, "alice", example("fly_sugar_mn9"), None)
        .await
        .unwrap();
    wait_final(&service, "alice", &id).await;
    let hostile: aarnn_experiment::spec::Analysis = serde_json::from_value(serde_json::json!({
        "type": "psth", "recording": "mn9_spikes", "align_to": "onset",
        "bin_ms": 1e-6, "window": {"start_ms": 0.0, "end_ms": 1e9}
    }))
    .unwrap();
    let started = Instant::now();
    assert!(matches!(
        service.analyse_extra("alice", &id, hostile).await,
        Err(ExperimentError::InvalidSpec { .. })
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    let fine: aarnn_experiment::spec::Analysis = serde_json::from_value(serde_json::json!({
        "type": "psth", "recording": "mn9_spikes", "align_to": "onset",
        "bin_ms": 10.0, "window": {"start_ms": 0.0, "end_ms": 500.0}
    }))
    .unwrap();
    let (result, _) = service.analyse_extra("alice", &id, fine).await.unwrap();
    assert!(matches!(result, AnalysisResult::Psth { .. }), "{result:?}");
    // Another tenant cannot analyse it.
    let other: aarnn_experiment::spec::Analysis = serde_json::from_value(serde_json::json!({
        "type": "firing_rates", "recording": "mn9_spikes"
    }))
    .unwrap();
    assert!(matches!(
        service.analyse_extra("bob", &id, other).await,
        Err(ExperimentError::NotFound { .. })
    ));
}
