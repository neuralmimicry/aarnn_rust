// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Job lifecycle, tenancy, idempotency, cancellation, reproducibility and
//! non-blocking behaviour of the experiment service over the mock executor.

#![cfg(feature = "mock")]

use aarnn_experiment::analysis::AnalysisResult;
use aarnn_experiment::artefacts::RunArtefacts;
use aarnn_experiment::estimate::CostModel;
use aarnn_experiment::library;
use aarnn_experiment::mock::MockExecutor;
use aarnn_experiment::network::{EngineCapabilities, NetworkDescriptor};
use aarnn_experiment::service::{
    BoxFuture, ExperimentState, ResolvedNetwork, RunControl, RunJob, SubmitRequest,
};
use aarnn_experiment::spec::NetworkRef;
use aarnn_experiment::{ExperimentError, ExperimentService, RunExecutor, ServiceConfig};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The mock, but each tenant's runs report `ratio` times their estimated
/// CPU time (1 when the tenant is not listed).
struct Scaled {
    inner: MockExecutor,
    ratios: HashMap<String, f64>,
}

impl Scaled {
    fn new<const N: usize>(ratios: [(&str, f64); N]) -> Self {
        Self {
            inner: MockExecutor::default(),
            ratios: ratios.iter().map(|(t, r)| (t.to_string(), *r)).collect(),
        }
    }
}

impl RunExecutor for Scaled {
    fn capabilities(&self) -> EngineCapabilities {
        self.inner.capabilities()
    }

    fn list_networks<'a>(
        &'a self,
        tenant: &'a str,
    ) -> BoxFuture<'a, Result<Vec<NetworkDescriptor>, ExperimentError>> {
        self.inner.list_networks(tenant)
    }

    fn resolve<'a>(
        &'a self,
        tenant: &'a str,
        network: &'a NetworkRef,
    ) -> BoxFuture<'a, Result<ResolvedNetwork, ExperimentError>> {
        self.inner.resolve(tenant, network)
    }

    fn execute(
        &self,
        job: RunJob,
        control: RunControl,
    ) -> BoxFuture<'static, Result<RunArtefacts, ExperimentError>> {
        let actual =
            job.estimated_cpu_seconds * self.ratios.get(&job.tenant).copied().unwrap_or(1.0);
        let run = self.inner.execute(job, control);
        Box::pin(async move {
            let mut artefacts = run.await?;
            artefacts.stats.cpu_seconds = actual;
            Ok(artefacts)
        })
    }
}

/// Credits proportional to CPU time (no per-run minimum), so a change of
/// calibration shows in the price.
fn priced() -> CostModel {
    let mut model = CostModel::builtin();
    model.credits.minimum_per_run = 0.0;
    model.credits.per_cpu_hour = 3.6e6;
    model
}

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_tenants_runs_do_not_reprice_another() {
    // Review round 2, B: calibration is per tenant. Mallory's runs cost 50
    // times their estimate; Alice's price does not move.
    let service = ExperimentService::new(
        Arc::new(Scaled::new([("mallory", 50.0)])),
        ServiceConfig::default(),
        priced(),
    );
    let spec = example("l5_iv_curve");
    let before = service.assess_spec("alice", &spec).await.estimate.unwrap();
    let id = submit(&service, "mallory", spec.clone(), None)
        .await
        .unwrap();
    assert_eq!(
        wait_final(&service, "mallory", &id).await,
        ExperimentState::Completed
    );
    let mallory = service
        .assess_spec("mallory", &spec)
        .await
        .estimate
        .unwrap();
    let after = service.assess_spec("alice", &spec).await.estimate.unwrap();
    // Four runs, each step bounded to 1.25x: 1.25^4 = 2.44.
    assert!(
        mallory.calibration_factor > 2.0 && mallory.calibration_factor < 2.5,
        "{}",
        mallory.calibration_factor
    );
    assert_eq!(after.calibration_factor, 1.0);
    assert_eq!(after.credits, before.credits);
    assert_eq!(after.digest, before.digest);
    // One tenant alone does not move the shared factor new tenants start
    // from.
    assert!(service.calibration().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_confirmed_price_is_never_exceeded() {
    // Review round 2, C. Alice's runs cost 1.1x the estimate (her factor
    // ends near 1.06), Carol's 1.5x (near 1.30); both stay in the
    // calibration band of the estimate they confirmed, so the digest
    // still matches.
    let service = ExperimentService::new(
        Arc::new(Scaled::new([("alice", 1.1), ("carol", 1.5)])),
        ServiceConfig::default(),
        priced(),
    );
    let spec = example("l5_iv_curve");
    let mut confirmed = HashMap::new();
    for tenant in ["alice", "carol"] {
        let estimate = service.assess_spec(tenant, &spec).await.estimate.unwrap();
        confirmed.insert(tenant, estimate);
        let id = submit(&service, tenant, spec.clone(), None).await.unwrap();
        wait_final(&service, tenant, &id).await;
    }
    let request = |tenant: &str| SubmitRequest {
        spec: spec.clone(),
        estimate_digest: confirmed[tenant].digest.clone(),
        idempotency_key: None,
        physical_approval: None,
    };

    // Up to 10 % above: charged at the confirmed price. (The receipt
    // carries the fresh estimate, priced at what was confirmed.)
    let charged_before = service.usage("alice").credits_estimated;
    let receipt = service.submit("alice", request("alice")).await.unwrap();
    let factor = receipt.estimate.calibration_factor;
    assert!(factor > 1.03 && factor < 1.10, "{factor}");
    assert_eq!(receipt.estimate.digest, confirmed["alice"].digest);
    assert_eq!(receipt.estimate.credits, confirmed["alice"].credits);
    assert!(
        (service.usage("alice").credits_estimated - charged_before - confirmed["alice"].credits)
            .abs()
            < 1e-9
    );
    for (charged, shown) in receipt
        .estimate
        .per_run
        .iter()
        .zip(&confirmed["alice"].per_run)
    {
        // The CPU quota is scaled back to the confirmed price.
        assert!(charged.quota.cpu_seconds <= shown.quota.cpu_seconds * 1.0001);
    }

    // More than 10 % above: confirm again.
    match service.submit("carol", request("carol")).await {
        Err(ExperimentError::EstimateChanged { reason, .. }) => {
            assert!(reason.contains("rose"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
    // Estimating again shows the new price, which can then be confirmed.
    let fresh = service.assess_spec("carol", &spec).await.estimate.unwrap();
    assert_eq!(fresh.digest, confirmed["carol"].digest);
    assert!(fresh.credits > confirmed["carol"].credits * 1.10);
    let receipt = service.submit("carol", request("carol")).await.unwrap();
    assert_eq!(receipt.estimate.credits, fresh.credits);

    // An estimate never shown to this account (here: another account's)
    // cannot be confirmed.
    match service.submit("bob", request("alice")).await {
        Err(ExperimentError::EstimateChanged { reason, .. }) => {
            assert!(reason.contains("not on record"), "{reason}")
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_experiment_past_its_storage_budget_stops_cleanly() {
    // Review round 2, D: the per-experiment budget is enforced as each run
    // finishes, not only at the end.
    let measure = service(MockExecutor::default());
    let id = submit(&measure, "alice", example("l5_iv_curve"), None)
        .await
        .unwrap();
    wait_final(&measure, "alice", &id).await;
    let largest = measure
        .results("alice", &id, true)
        .await
        .unwrap()
        .runs
        .iter()
        .map(RunArtefacts::size_bytes)
        .max()
        .unwrap();

    // Room for any one run, never two.
    let budget = largest + 1;
    let service = ExperimentService::new(
        Arc::new(MockExecutor {
            parallel_runs: 1,
            ..MockExecutor::default()
        }),
        ServiceConfig {
            experiment_result_bytes: budget,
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
    let results = service.results("alice", &id, true).await.unwrap();
    let error = results.status.error.clone().unwrap_or_default();
    assert!(error.contains("storage budget"), "{error}");
    assert!(results.raw_data_dropped);
    let with_data: Vec<&RunArtefacts> = results
        .runs
        .iter()
        .filter(|r| !r.traces.is_empty() || !r.spikes.is_empty())
        .collect();
    assert_eq!(with_data.len(), 1, "{:#?}", results.status);
    assert!(with_data.iter().map(|r| r.size_bytes()).sum::<usize>() <= budget);
    // The runs done so far keep their analyses.
    assert!(results.summary.is_some());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn campaign_expansions_are_capped_per_account() {
    // Review round 2, H: queued and running experiments' expanded specs
    // count against a per-account budget; finished ones keep only the spec
    // and per-run digests (extra analyses re-expand it).
    let spec = example("l5_iv_curve");
    let one = aarnn_experiment::campaign::json_len_capped(
        &serde_json::to_value(&spec).unwrap(),
        usize::MAX,
    ) * 4;
    let service = ExperimentService::new(
        Arc::new(MockExecutor {
            chunk_steps: 50,
            chunk_delay: Duration::from_millis(20),
            parallel_runs: 2,
        }),
        ServiceConfig {
            tenant_expansion_bytes: one + one / 2,
            ..ServiceConfig::default()
        },
        CostModel::builtin(),
    );
    let first = submit(&service, "alice", spec.clone(), None).await.unwrap();
    assert!(matches!(
        submit(&service, "alice", spec.clone(), None).await,
        Err(ExperimentError::StorageFull { .. })
    ));
    // Another account has its own budget.
    let other = submit(&service, "bob", spec.clone(), None).await.unwrap();
    service.cancel("bob", &other).unwrap();
    service.cancel("alice", &first).unwrap();
    wait_final(&service, "alice", &first).await;
    let again = submit(&service, "alice", spec.clone(), None).await.unwrap();
    service.cancel("alice", &again).unwrap();
    wait_final(&service, "alice", &again).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previews_copy_only_the_kept_values() {
    // Review round 2, E: tools ask for a preview, so long series are cut
    // while copying, before anything is serialised.
    let service = service(MockExecutor::default());
    let id = submit(&service, "alice", example("l5_iv_curve"), None)
        .await
        .unwrap();
    wait_final(&service, "alice", &id).await;
    let (preview, cut) = service.results_preview("alice", &id, 100).await.unwrap();
    assert!(cut);
    let full = service.results("alice", &id, true).await.unwrap();
    for (short, long) in preview.runs.iter().zip(&full.runs) {
        let (short, long) = (&short.traces["soma_v"], &long.traces["soma_v"]);
        assert!(short.values.iter().all(|v| v.len() == 100));
        assert!(long.values.iter().all(|v| v.len() > 100));
        assert_eq!(short.values[0][..], long.values[0][..100]);
    }
    let (_, cut) = service
        .results_preview("alice", &id, 1_000_000)
        .await
        .unwrap();
    assert!(!cut);
}
