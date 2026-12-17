// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The experiment job service: validate, estimate, submit, status, list,
//! cancel, results and a progress stream, per tenant.
//!
//! This is the engine contract the audit calls PR-O: a declarative spec,
//! idempotency keys, CPU-second and wall-time quotas per run, fair share
//! across tenants, a dry-run estimate bound to the confirmation,
//! per-tenant accounting by node class and bounded result storage.
//!
//! Non-blocking by construction:
//! - no handler holds a lock across an `.await` (state sits behind a std
//!   mutex held only for short, allocation-light sections);
//! - runs execute through [`RunExecutor::execute`], which must keep engine
//!   work off the async workers (the local executor uses `spawn_blocking`
//!   in short chunks; a cluster executor runs on worker nodes);
//! - analyses run on the blocking pool;
//! - progress is published through `tokio::sync::watch`, so a slow reader
//!   never holds up a run.
//!
//! Where runs execute is the executor's business: the in-process executor
//! today, orchestrator-placed networks once tenant workspaces are
//! orchestrator networks (audit PR-N).

use crate::analysis::{self, AnalysisResult};
use crate::artefacts::{Provenance, RunArtefacts};
use crate::campaign::{self, ExpandedRun};
use crate::error::ExperimentError;
use crate::estimate::{self, Calibration, CostModel, Estimate, Quota};
use crate::network::{EngineCapabilities, NetworkDescriptor, NeuronLayout};
use crate::spec::{ExperimentSpec, NetworkRef};
use crate::validate::{self, ValidationPolicy, ValidationReport};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{Semaphore, watch};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A network resolved for a tenant.
#[derive(Clone, Debug)]
pub struct ResolvedNetwork {
    pub descriptor: NetworkDescriptor,
    pub layout: NeuronLayout,
}

/// One run handed to an executor.
#[derive(Clone, Debug)]
pub struct RunJob {
    pub tenant: String,
    pub experiment_id: String,
    pub network: NetworkRef,
    pub resolved: Arc<ResolvedNetwork>,
    pub run: ExpandedRun,
    pub quota: Quota,
    pub estimated_cpu_seconds: f64,
    /// Most bytes the run may record; executors stop the run with
    /// `QuotaExceeded` once [`crate::program::RunProgram`] reports it full.
    pub max_result_bytes: u64,
}

/// Cancel flag and progress counters shared with an executor.
#[derive(Clone, Debug, Default)]
pub struct RunControl {
    cancel: Arc<AtomicBool>,
    steps_done: Arc<AtomicU64>,
    steps_total: Arc<AtomicU64>,
}

impl RunControl {
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// Reports steps done out of the total (development included).
    pub fn progress(&self, done: u64, total: u64) {
        self.steps_total.store(total, Ordering::Relaxed);
        self.steps_done.store(done, Ordering::Relaxed);
    }

    fn snapshot(&self) -> (u64, u64) {
        (
            self.steps_done.load(Ordering::Relaxed),
            self.steps_total.load(Ordering::Relaxed),
        )
    }
}

/// What runs experiments. Implementations must not block the async
/// runtime: engine work belongs on blocking threads or remote nodes.
pub trait RunExecutor: Send + Sync + 'static {
    fn capabilities(&self) -> EngineCapabilities;

    /// The tenant's networks.
    fn list_networks<'a>(
        &'a self,
        tenant: &'a str,
    ) -> BoxFuture<'a, Result<Vec<NetworkDescriptor>, ExperimentError>>;

    /// Resolves a network reference for a tenant. Another tenant's network
    /// must resolve as not found.
    fn resolve<'a>(
        &'a self,
        tenant: &'a str,
        network: &'a NetworkRef,
    ) -> BoxFuture<'a, Result<ResolvedNetwork, ExperimentError>>;

    /// Runs one job to completion, honouring `control` (cancel at least
    /// once per chunk of steps) and the job's CPU quota.
    fn execute(
        &self,
        job: RunJob,
        control: RunControl,
    ) -> BoxFuture<'static, Result<RunArtefacts, ExperimentError>>;
}

/// Service limits.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct ServiceConfig {
    pub policy: ValidationPolicy,
    /// Runs one tenant may have executing at once.
    pub tenant_concurrency: usize,
    /// Experiments one tenant may have queued or running.
    pub tenant_active_experiments: usize,
    /// Finished experiments kept per tenant (oldest evicted first).
    pub tenant_retained_experiments: usize,
    /// Result bytes kept per tenant; beyond it the oldest raw data is
    /// dropped (analyses and summaries stay).
    pub tenant_result_bytes: usize,
    /// Most bytes one run may record while it runs (never above
    /// `tenant_result_bytes`).
    #[serde(default = "default_run_result_bytes")]
    pub run_result_bytes: usize,
    /// Finished experiments older than this are evicted.
    pub retention_seconds: u64,
}

fn default_run_result_bytes() -> usize {
    128 * 1024 * 1024
}

impl Default for ServiceConfig {
    fn default() -> Self {
        Self {
            policy: ValidationPolicy::default(),
            tenant_concurrency: 2,
            tenant_active_experiments: 8,
            tenant_retained_experiments: 64,
            tenant_result_bytes: 512 * 1024 * 1024,
            run_result_bytes: default_run_result_bytes(),
            retention_seconds: 7 * 24 * 3600,
        }
    }
}

impl ServiceConfig {
    pub fn from_env() -> Self {
        let read = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<usize>().ok())
                .filter(|v| *v > 0)
                .unwrap_or(default)
        };
        let base = Self::default();
        let tenant_result_bytes = read(
            "NM_EXPERIMENT_TENANT_RESULT_BYTES",
            base.tenant_result_bytes,
        );
        Self {
            policy: ValidationPolicy::from_env(),
            tenant_concurrency: read("NM_EXPERIMENT_TENANT_CONCURRENCY", base.tenant_concurrency),
            tenant_active_experiments: read(
                "NM_EXPERIMENT_TENANT_ACTIVE",
                base.tenant_active_experiments,
            ),
            tenant_retained_experiments: read(
                "NM_EXPERIMENT_TENANT_RETAINED",
                base.tenant_retained_experiments,
            ),
            tenant_result_bytes,
            run_result_bytes: read("NM_EXPERIMENT_RUN_RESULT_BYTES", base.run_result_bytes)
                .min(tenant_result_bytes),
            retention_seconds: read("NM_EXPERIMENT_RETENTION_S", base.retention_seconds as usize)
                as u64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExperimentState {
    Queued,
    Running,
    Analysing,
    Completed,
    Failed,
    Cancelled,
}

impl ExperimentState {
    pub fn is_final(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// Progress of one run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct RunProgress {
    pub index: u32,
    pub state: RunState,
    pub steps_done: u64,
    pub steps_total: u64,
    pub coordinates: BTreeMap<String, Value>,
    pub error: Option<String>,
}

/// Status of an experiment (also the progress stream's message).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentStatus {
    pub id: String,
    pub title: String,
    pub state: ExperimentState,
    pub runs_total: u32,
    pub runs_done: u32,
    pub fraction_done: f64,
    pub runs: Vec<RunProgress>,
    pub estimate_credits: f64,
    pub estimated_cpu_seconds: f64,
    pub used_cpu_seconds: f64,
    pub submitted_at_ms: u64,
    pub finished_at_ms: Option<u64>,
    pub error: Option<String>,
}

/// Results of an experiment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentResults {
    pub status: ExperimentStatus,
    pub summary: Option<String>,
    pub analyses: BTreeMap<String, AnalysisResult>,
    /// Per-run artefacts (raw recordings only when asked for).
    pub runs: Vec<RunArtefacts>,
    pub provenance: Provenance,
    pub raw_data_dropped: bool,
}

/// Submission.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct SubmitRequest {
    pub spec: ExperimentSpec,
    /// The digest of the estimate the person confirmed.
    pub estimate_digest: String,
    /// Retries with the same key return the first submission.
    pub idempotency_key: Option<String>,
    /// For a physical robot: the id of the human approval the caller layer
    /// verified for this session. Without it physical runs are refused.
    #[serde(default)]
    pub physical_approval: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SubmitReceipt {
    pub experiment_id: String,
    /// False when the idempotency key matched an earlier submission.
    pub created: bool,
    pub estimate: Estimate,
}

/// Usage of one tenant.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TenantUsage {
    pub runs_completed: u64,
    pub runs_failed: u64,
    pub experiments: u64,
    /// CPU seconds by node class.
    pub cpu_seconds: BTreeMap<String, f64>,
    pub credits_estimated: f64,
    pub result_bytes_retained: u64,
}

/// Validation plus estimate of a spec against its network.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Assessment {
    pub report: ValidationReport,
    pub network: Option<NetworkDescriptor>,
    pub estimate: Option<Estimate>,
    pub estimate_text: Option<String>,
}

struct Experiment {
    id: String,
    tenant: String,
    spec: ExperimentSpec,
    runs: Arc<Vec<ExpandedRun>>,
    estimate: Estimate,
    network_id: String,
    state: ExperimentState,
    run_state: Vec<RunState>,
    run_errors: Vec<Option<String>>,
    controls: Vec<RunControl>,
    /// Shared so readers copy them outside the service lock.
    artefacts: Vec<Arc<RunArtefacts>>,
    analyses: Arc<BTreeMap<String, AnalysisResult>>,
    summary: Option<String>,
    error: Option<String>,
    submitted_at_ms: u64,
    finished_at_ms: Option<u64>,
    progress: watch::Sender<ExperimentStatus>,
    raw_data_dropped: bool,
}

impl Experiment {
    fn status(&self) -> ExperimentStatus {
        let runs: Vec<RunProgress> = self
            .runs
            .iter()
            .enumerate()
            .map(|(i, run)| {
                let (done, total) = self.controls[i].snapshot();
                RunProgress {
                    index: run.index,
                    state: self.run_state[i],
                    steps_done: done,
                    steps_total: total,
                    coordinates: run.coordinates.clone(),
                    error: self.run_errors[i].clone(),
                }
            })
            .collect();
        let runs_done = self
            .run_state
            .iter()
            .filter(|s| {
                matches!(
                    s,
                    RunState::Completed | RunState::Failed | RunState::Cancelled
                )
            })
            .count() as u32;
        let fraction = if runs.is_empty() {
            1.0
        } else {
            runs.iter()
                .map(|r| match r.state {
                    RunState::Completed | RunState::Failed | RunState::Cancelled => 1.0,
                    _ if r.steps_total > 0 => r.steps_done as f64 / r.steps_total as f64,
                    _ => 0.0,
                })
                .sum::<f64>()
                / runs.len() as f64
        };
        ExperimentStatus {
            id: self.id.clone(),
            title: self.spec.info.title.clone(),
            state: self.state,
            runs_total: self.runs.len() as u32,
            runs_done,
            fraction_done: fraction,
            runs,
            estimate_credits: self.estimate.credits,
            estimated_cpu_seconds: self.estimate.cpu_seconds,
            used_cpu_seconds: self.artefacts.iter().map(|a| a.stats.cpu_seconds).sum(),
            submitted_at_ms: self.submitted_at_ms,
            finished_at_ms: self.finished_at_ms,
            error: self.error.clone(),
        }
    }

    fn result_bytes(&self) -> usize {
        self.artefacts.iter().map(|a| a.size_bytes()).sum()
    }
}

#[derive(Default)]
struct State {
    experiments: HashMap<String, Experiment>,
    /// Per tenant, experiment ids in submission order.
    order: HashMap<String, VecDeque<String>>,
    idempotency: HashMap<(String, String), (String, String)>,
    tenant_permits: HashMap<String, Arc<Semaphore>>,
    usage: HashMap<String, TenantUsage>,
    counter: u64,
}

/// The service. Cheap to clone.
#[derive(Clone)]
pub struct ExperimentService {
    executor: Arc<dyn RunExecutor>,
    config: Arc<ServiceConfig>,
    model: Arc<CostModel>,
    calibration: Arc<Calibration>,
    global: Arc<Semaphore>,
    state: Arc<Mutex<State>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl ExperimentService {
    pub fn new(executor: Arc<dyn RunExecutor>, config: ServiceConfig, model: CostModel) -> Self {
        let parallel = executor.capabilities().parallel_runs.max(1) as usize;
        Self {
            executor,
            config: Arc::new(config),
            model: Arc::new(model),
            calibration: Arc::new(Calibration::default()),
            global: Arc::new(Semaphore::new(parallel)),
            state: Arc::new(Mutex::new(State::default())),
        }
    }

    pub fn capabilities(&self) -> EngineCapabilities {
        self.executor.capabilities()
    }

    pub fn config(&self) -> &ServiceConfig {
        &self.config
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while holding the lock leaves plain data; keep serving.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub async fn list_networks(
        &self,
        tenant: &str,
    ) -> Result<Vec<NetworkDescriptor>, ExperimentError> {
        self.executor.list_networks(tenant).await
    }

    pub async fn describe_network(
        &self,
        tenant: &str,
        network: &NetworkRef,
    ) -> Result<NetworkDescriptor, ExperimentError> {
        Ok(self.executor.resolve(tenant, network).await?.descriptor)
    }

    /// Validates untrusted JSON fully (schema, semantics, network,
    /// capabilities) and estimates it when it is valid.
    pub async fn assess_value(&self, tenant: &str, value: &Value) -> Assessment {
        let policy = self.config.policy;
        let for_check = value.clone();
        let (spec, report) =
            tokio::task::spawn_blocking(move || validate::validate_value(&for_check, &policy))
                .await
                .unwrap_or_else(|e| {
                    (
                        None,
                        validate::ValidationReport::from_issues(vec![
                            validate::ValidationIssue::error(
                                "/",
                                validate::IssueKind::Schema,
                                format!("validation failed: {e}"),
                            ),
                        ]),
                    )
                });
        match spec {
            Some(spec) => self.assess(tenant, &spec, report).await,
            None => Assessment {
                report,
                network: None,
                estimate: None,
                estimate_text: None,
            },
        }
    }

    /// Validates (size, schema ranges, semantics) and estimates a typed
    /// spec.
    pub async fn assess_spec(&self, tenant: &str, spec: &ExperimentSpec) -> Assessment {
        let policy = self.config.policy;
        let for_check = spec.clone();
        let report =
            tokio::task::spawn_blocking(move || validate::validate_spec(&for_check, &policy))
                .await
                .unwrap_or_else(|e| {
                    validate::ValidationReport::from_issues(vec![validate::ValidationIssue::error(
                        "/",
                        validate::IssueKind::Schema,
                        format!("validation failed: {e}"),
                    )])
                });
        self.assess(tenant, spec, report).await
    }

    async fn assess(
        &self,
        tenant: &str,
        spec: &ExperimentSpec,
        mut report: ValidationReport,
    ) -> Assessment {
        let resolved = match self
            .executor
            .resolve(tenant, &spec.initialise.network)
            .await
        {
            Ok(resolved) => resolved,
            Err(error) => {
                report.extend([validate::ValidationIssue::error(
                    "/initialise/network",
                    validate::IssueKind::UnknownReference,
                    error.to_string(),
                )]);
                return Assessment {
                    report,
                    network: None,
                    estimate: None,
                    estimate_text: None,
                };
            }
        };
        let capabilities = self.executor.capabilities();
        // Set resolution can be large; keep it off the async workers.
        let spec_for_check = spec.clone();
        let resolved_for_check = resolved.clone();
        let caps_for_check = capabilities.clone();
        let network_issues = tokio::task::spawn_blocking(move || {
            validate::validate_for_network(
                &spec_for_check,
                &resolved_for_check.descriptor,
                &resolved_for_check.layout,
                &caps_for_check,
            )
        })
        .await
        .unwrap_or_default();
        report.extend(network_issues);
        let estimate = if report.valid
            && report
                .runs
                .is_some_and(|r| r as usize <= self.config.policy.max_runs)
        {
            // Expansion clones the spec per run and digests each one: keep
            // it off the async workers.
            let spec = spec.clone();
            let descriptor = resolved.descriptor.clone();
            let model = self.model.clone();
            let factor = self.calibration.factor(&capabilities.node_class);
            let max_runs = self.config.policy.max_runs;
            tokio::task::spawn_blocking(move || {
                campaign::expand(&spec, max_runs).ok().map(|runs| {
                    estimate::estimate(
                        &runs,
                        &descriptor,
                        &capabilities,
                        &model,
                        factor,
                        &campaign::digest_of(&spec),
                    )
                })
            })
            .await
            .ok()
            .flatten()
        } else {
            None
        };
        Assessment {
            estimate_text: estimate.as_ref().map(estimate::describe),
            report,
            network: Some(resolved.descriptor),
            estimate,
        }
    }

    /// Submits a confirmed campaign. Returns at once; runs proceed in the
    /// background.
    pub async fn submit(
        &self,
        tenant: &str,
        request: SubmitRequest,
    ) -> Result<SubmitReceipt, ExperimentError> {
        let for_digest = request.spec.clone();
        let spec_digest = tokio::task::spawn_blocking(move || campaign::digest_of(&for_digest))
            .await
            .map_err(|e| ExperimentError::Internal {
                message: e.to_string(),
            })?;
        if let Some(key) = &request.idempotency_key {
            let state = self.lock();
            if let Some((id, digest)) = state.idempotency.get(&(tenant.to_string(), key.clone())) {
                if *digest != spec_digest {
                    return Err(ExperimentError::IdempotencyConflict { key: key.clone() });
                }
                if let Some(existing) = state.experiments.get(id) {
                    return Ok(SubmitReceipt {
                        experiment_id: id.clone(),
                        created: false,
                        estimate: existing.estimate.clone(),
                    });
                }
            }
        }
        let assessment = self.assess_spec(tenant, &request.spec).await;
        if !assessment.report.valid {
            return Err(ExperimentError::InvalidSpec {
                report: assessment.report,
            });
        }
        let Some(estimate) = assessment.estimate else {
            return Err(ExperimentError::Internal {
                message: "no estimate for a valid spec".into(),
            });
        };
        if estimate.digest != request.estimate_digest {
            return Err(ExperimentError::EstimateChanged {
                confirmed: request.estimate_digest,
                current: estimate.digest,
            });
        }
        if request
            .spec
            .embodiment
            .as_ref()
            .is_some_and(|e| e.engine.is_physical())
            && request
                .physical_approval
                .as_deref()
                .is_none_or(str::is_empty)
        {
            return Err(ExperimentError::ApprovalRequired {
                message: "moving the real robot needs a fresh human approval for this session"
                    .into(),
            });
        }
        let for_expand = request.spec.clone();
        let max_runs = self.config.policy.max_runs;
        let runs = Arc::new(
            tokio::task::spawn_blocking(move || campaign::expand(&for_expand, max_runs))
                .await
                .map_err(|e| ExperimentError::Internal {
                    message: e.to_string(),
                })?
                .map_err(|e| ExperimentError::Internal {
                    message: e.to_string(),
                })?,
        );
        let network = assessment
            .network
            .ok_or_else(|| ExperimentError::Internal {
                message: "network vanished".into(),
            })?;
        let resolved = Arc::new(
            self.executor
                .resolve(tenant, &request.spec.initialise.network)
                .await?,
        );

        let (id, permits, status_rx) = {
            let mut state = self.lock();
            let active = state
                .order
                .get(tenant)
                .map(|ids| {
                    ids.iter()
                        .filter(|id| {
                            state
                                .experiments
                                .get(*id)
                                .is_some_and(|e| !e.state.is_final())
                        })
                        .count()
                })
                .unwrap_or(0);
            if active >= self.config.tenant_active_experiments {
                return Err(ExperimentError::TooBusy { active });
            }
            state.counter += 1;
            let id = format!(
                "exp-{}",
                &campaign::digest_value(&serde_json::json!([
                    tenant,
                    spec_digest,
                    now_ms(),
                    state.counter
                ]))[7..23]
            );
            let controls: Vec<RunControl> = runs.iter().map(|_| RunControl::default()).collect();
            let mut experiment = Experiment {
                id: id.clone(),
                tenant: tenant.to_string(),
                spec: request.spec.clone(),
                run_state: vec![RunState::Queued; runs.len()],
                run_errors: vec![None; runs.len()],
                controls,
                runs: runs.clone(),
                estimate: estimate.clone(),
                network_id: network.id.clone(),
                state: ExperimentState::Queued,
                artefacts: Vec::new(),
                analyses: Arc::new(BTreeMap::new()),
                summary: None,
                error: None,
                submitted_at_ms: now_ms(),
                finished_at_ms: None,
                progress: watch::channel(placeholder_status()).0,
                raw_data_dropped: false,
            };
            let (tx, rx) = watch::channel(experiment.status());
            experiment.progress = tx;
            state.experiments.insert(id.clone(), experiment);
            state
                .order
                .entry(tenant.to_string())
                .or_default()
                .push_back(id.clone());
            if let Some(key) = &request.idempotency_key {
                state.idempotency.insert(
                    (tenant.to_string(), key.clone()),
                    (id.clone(), spec_digest.clone()),
                );
            }
            let usage = state.usage.entry(tenant.to_string()).or_default();
            usage.experiments += 1;
            usage.credits_estimated += estimate.credits;
            let permits = state
                .tenant_permits
                .entry(tenant.to_string())
                .or_insert_with(|| Arc::new(Semaphore::new(self.config.tenant_concurrency.max(1))))
                .clone();
            Self::evict(&mut state, tenant, &self.config);
            (id, permits, rx)
        };
        drop(status_rx);
        tracing::info!(experiment = %id, tenant, runs = runs.len(), credits = estimate.credits, "experiment submitted");
        let service = self.clone();
        let supervisor_id = id.clone();
        let tenant_owned = tenant.to_string();
        let per_run = estimate.per_run.clone();
        let network_ref = request.spec.initialise.network.clone();
        tokio::spawn(async move {
            service
                .supervise(
                    supervisor_id,
                    tenant_owned,
                    network_ref,
                    resolved,
                    runs,
                    per_run,
                    permits,
                )
                .await;
        });
        Ok(SubmitReceipt {
            experiment_id: id,
            created: true,
            estimate,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn supervise(
        &self,
        id: String,
        tenant: String,
        network: NetworkRef,
        resolved: Arc<ResolvedNetwork>,
        runs: Arc<Vec<ExpandedRun>>,
        costs: Vec<estimate::RunCost>,
        tenant_permits: Arc<Semaphore>,
    ) {
        let mut tasks = tokio::task::JoinSet::new();
        for (slot, run) in runs.iter().cloned().enumerate() {
            let Some(control) = self.with_experiment(&id, |e| e.controls[slot].clone()) else {
                return;
            };
            let cost = costs.get(slot).cloned();
            let job = RunJob {
                tenant: tenant.clone(),
                experiment_id: id.clone(),
                network: network.clone(),
                resolved: resolved.clone(),
                run,
                quota: cost.as_ref().map(|c| c.quota).unwrap_or(Quota {
                    cpu_seconds: 60.0,
                    wall_seconds: 60.0,
                }),
                estimated_cpu_seconds: cost.as_ref().map(|c| c.cpu_seconds).unwrap_or(0.0),
                max_result_bytes: self
                    .config
                    .run_result_bytes
                    .min(self.config.tenant_result_bytes) as u64,
            };
            let executor = self.executor.clone();
            let global = self.global.clone();
            let tenant_permits = tenant_permits.clone();
            let service = self.clone();
            let id_for_task = id.clone();
            tasks.spawn(async move {
                // Tenant first, then the shared pool: one tenant cannot
                // take every executor slot, and the shared pool serves
                // waiting tenants in arrival order.
                let Ok(_tenant_permit) = tenant_permits.acquire_owned().await else {
                    return (slot, Err(ExperimentError::Cancelled), 0.0);
                };
                let Ok(_global_permit) = global.acquire_owned().await else {
                    return (slot, Err(ExperimentError::Cancelled), 0.0);
                };
                if control.cancelled() {
                    return (slot, Err(ExperimentError::Cancelled), 0.0);
                }
                service.set_run_state(&id_for_task, slot, RunState::Running);
                let wall = Duration::from_secs_f64(job.quota.wall_seconds.max(1.0));
                let index = job.run.index;
                let estimated = job.estimated_cpu_seconds;
                let outcome =
                    tokio::time::timeout(wall, executor.execute(job, control.clone())).await;
                let result = match outcome {
                    Ok(result) => result,
                    Err(_) => {
                        control.cancel();
                        Err(ExperimentError::QuotaExceeded {
                            run: index,
                            resource: "wall-time".into(),
                            limit: wall.as_secs_f64(),
                        })
                    }
                };
                (slot, result, estimated)
            });
        }
        let started = Instant::now();
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                joined = tasks.join_next() => {
                    let Some(joined) = joined else { break };
                    match joined {
                        Ok((slot, result, estimated)) => self.finish_run(&id, &tenant, slot, result, estimated),
                        Err(error) => tracing::warn!(experiment = %id, %error, "run task ended abnormally"),
                    }
                    self.publish(&id);
                }
                _ = ticker.tick() => self.publish(&id),
            }
        }
        // Analyses run on the blocking pool.
        let inputs = self.with_experiment(&id, |e| {
            e.state = if e.state == ExperimentState::Cancelled {
                ExperimentState::Cancelled
            } else {
                ExperimentState::Analysing
            };
            (e.spec.clone(), e.runs.clone(), e.artefacts.clone())
        });
        self.publish(&id);
        if let Some((spec, runs, artefacts)) = inputs {
            let analysed = tokio::task::spawn_blocking(move || {
                let analyses = analysis::analyse(&spec, &runs, &artefacts);
                let summary = analysis::summarise(&spec, &analyses, &artefacts);
                (analyses, summary)
            })
            .await;
            self.with_experiment(&id, |e| {
                match analysed {
                    Ok((analyses, summary)) => {
                        e.analyses = Arc::new(analyses);
                        e.summary = Some(summary);
                    }
                    Err(error) => e.error = Some(format!("analysis failed: {error}")),
                }
                let failed = e
                    .run_state
                    .iter()
                    .filter(|s| **s == RunState::Failed)
                    .count();
                e.state = if e.state == ExperimentState::Cancelled {
                    ExperimentState::Cancelled
                } else if failed == e.runs.len() && !e.runs.is_empty() {
                    ExperimentState::Failed
                } else {
                    ExperimentState::Completed
                };
                e.finished_at_ms = Some(now_ms());
            });
        }
        {
            let mut state = self.lock();
            Self::enforce_storage(&mut state, &tenant, &self.config);
        }
        self.publish(&id);
        tracing::info!(experiment = %id, seconds = started.elapsed().as_secs_f64(), "experiment finished");
    }

    fn set_run_state(&self, id: &str, slot: usize, run_state: RunState) {
        self.with_experiment(id, |e| {
            e.run_state[slot] = run_state;
            if e.state == ExperimentState::Queued && run_state == RunState::Running {
                e.state = ExperimentState::Running;
            }
        });
    }

    fn finish_run(
        &self,
        id: &str,
        tenant: &str,
        slot: usize,
        result: Result<RunArtefacts, ExperimentError>,
        estimated: f64,
    ) {
        let node_class = self.executor.capabilities().node_class;
        let mut state = self.lock();
        let mut cpu = 0.0;
        let mut ok = false;
        if let Some(e) = state.experiments.get_mut(id) {
            match result {
                Ok(mut artefacts) => {
                    cpu = artefacts.stats.cpu_seconds;
                    artefacts.stats.estimated_cpu_seconds = estimated;
                    e.run_state[slot] = RunState::Completed;
                    e.artefacts.push(Arc::new(artefacts));
                    e.artefacts.sort_by_key(|a| a.index);
                    ok = true;
                }
                Err(ExperimentError::Cancelled) => e.run_state[slot] = RunState::Cancelled,
                Err(error) => {
                    e.run_state[slot] = RunState::Failed;
                    e.run_errors[slot] = Some(error.to_string());
                }
            }
        }
        let usage = state.usage.entry(tenant.to_string()).or_default();
        if ok {
            usage.runs_completed += 1;
            *usage.cpu_seconds.entry(node_class.clone()).or_insert(0.0) += cpu;
        } else {
            usage.runs_failed += 1;
        }
        drop(state);
        if ok {
            self.calibration.record(&node_class, estimated, cpu);
        }
    }

    fn with_experiment<T>(&self, id: &str, f: impl FnOnce(&mut Experiment) -> T) -> Option<T> {
        let mut state = self.lock();
        state.experiments.get_mut(id).map(f)
    }

    fn publish(&self, id: &str) {
        let state = self.lock();
        if let Some(e) = state.experiments.get(id) {
            let status = e.status();
            e.progress.send_if_modified(|current| {
                if *current != status {
                    *current = status;
                    true
                } else {
                    false
                }
            });
        }
    }

    fn get_owned<T>(
        &self,
        tenant: &str,
        id: &str,
        f: impl FnOnce(&Experiment) -> T,
    ) -> Result<T, ExperimentError> {
        let state = self.lock();
        match state.experiments.get(id) {
            Some(e) if e.tenant == tenant => Ok(f(e)),
            // Another tenant's id reads as not found.
            _ => Err(ExperimentError::NotFound { id: id.to_string() }),
        }
    }

    pub fn status(&self, tenant: &str, id: &str) -> Result<ExperimentStatus, ExperimentError> {
        self.get_owned(tenant, id, Experiment::status)
    }

    pub fn list(&self, tenant: &str) -> Vec<ExperimentStatus> {
        let state = self.lock();
        state
            .order
            .get(tenant)
            .map(|ids| {
                ids.iter()
                    .rev()
                    .filter_map(|id| state.experiments.get(id))
                    .map(Experiment::status)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A progress stream; the receiver always holds the latest status.
    pub fn subscribe(
        &self,
        tenant: &str,
        id: &str,
    ) -> Result<watch::Receiver<ExperimentStatus>, ExperimentError> {
        self.get_owned(tenant, id, |e| e.progress.subscribe())
    }

    /// Cancels every queued and running run (each stops within one chunk).
    pub fn cancel(&self, tenant: &str, id: &str) -> Result<ExperimentStatus, ExperimentError> {
        let status = {
            let mut state = self.lock();
            match state.experiments.get_mut(id) {
                Some(e) if e.tenant == tenant => {
                    if !e.state.is_final() {
                        for control in &e.controls {
                            control.cancel();
                        }
                        e.state = ExperimentState::Cancelled;
                    }
                    e.status()
                }
                _ => return Err(ExperimentError::NotFound { id: id.to_string() }),
            }
        };
        self.publish(id);
        Ok(status)
    }

    /// Results; raw recordings only with `include_data`.
    ///
    /// Only `Arc` handles are taken under the service lock; copying the
    /// recordings and analyses happens on the blocking pool.
    pub async fn results(
        &self,
        tenant: &str,
        id: &str,
        include_data: bool,
    ) -> Result<ExperimentResults, ExperimentError> {
        let crate_version = env!("CARGO_PKG_VERSION").to_string();
        let executor = self.executor.capabilities().executor;
        let (status, summary, analyses, artefacts, provenance, raw_data_dropped) =
            self.get_owned(tenant, id, |e| {
                (
                    e.status(),
                    e.summary.clone(),
                    e.analyses.clone(),
                    e.artefacts.clone(),
                    Provenance {
                        experiment_id: e.id.clone(),
                        spec_digest: e.estimate.spec_digest.clone(),
                        network_id: e.network_id.clone(),
                        network_digest: e.estimate.network_digest.clone(),
                        estimate_digest: e.estimate.digest.clone(),
                        cost_model_version: e.estimate.cost_model_version.clone(),
                        executor,
                        crate_version,
                        submitted_at: e.submitted_at_ms.to_string(),
                        finished_at: e.finished_at_ms.map(|t| t.to_string()),
                    },
                    e.raw_data_dropped,
                )
            })?;
        let (analyses, runs) = tokio::task::spawn_blocking(move || {
            let runs = artefacts
                .iter()
                .map(|a| {
                    if include_data {
                        RunArtefacts::clone(a)
                    } else {
                        a.without_data()
                    }
                })
                .collect::<Vec<_>>();
            (BTreeMap::clone(&analyses), runs)
        })
        .await
        .map_err(|e| ExperimentError::Internal {
            message: e.to_string(),
        })?;
        Ok(ExperimentResults {
            status,
            summary,
            analyses,
            runs,
            provenance,
            raw_data_dropped,
        })
    }

    /// Runs one more analysis over a finished experiment's recordings.
    ///
    /// The analysis is validated like any spec (schema ranges, PSTH bin
    /// bounds), and the copy-free inputs are taken under the lock; the
    /// work runs on the blocking pool.
    pub async fn analyse_extra(
        &self,
        tenant: &str,
        id: &str,
        analysis: crate::spec::Analysis,
    ) -> Result<(AnalysisResult, String), ExperimentError> {
        let (mut spec, runs, artefacts) = self.get_owned(tenant, id, |e| {
            (e.spec.clone(), e.runs.clone(), e.artefacts.clone())
        })?;
        let policy = self.config.policy;
        tokio::task::spawn_blocking(move || {
            spec.analyses.clear();
            spec.analyses.insert("query".into(), analysis);
            let report = validate::validate_spec(&spec, &policy);
            if report.errors().any(|i| i.path.starts_with("/analyses")) {
                let issues = report
                    .issues
                    .into_iter()
                    .filter(|i| i.path.starts_with("/analyses"))
                    .collect();
                return Err(ExperimentError::InvalidSpec {
                    report: validate::ValidationReport::from_issues(issues),
                });
            }
            let mut analyses = analysis::analyse(&spec, &runs, &artefacts);
            let summary = analysis::summarise(&spec, &analyses, &artefacts);
            let result = analyses
                .remove("query")
                .unwrap_or(AnalysisResult::Unavailable {
                    reason: "no result".into(),
                });
            Ok((result, summary))
        })
        .await
        .map_err(|e| ExperimentError::Internal {
            message: e.to_string(),
        })?
    }

    /// The submitted spec of an experiment (for reruns and the logbook).
    pub fn spec(&self, tenant: &str, id: &str) -> Result<ExperimentSpec, ExperimentError> {
        self.get_owned(tenant, id, |e| e.spec.clone())
    }

    pub fn usage(&self, tenant: &str) -> TenantUsage {
        let state = self.lock();
        let mut usage = state.usage.get(tenant).cloned().unwrap_or_default();
        usage.result_bytes_retained = state
            .order
            .get(tenant)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| state.experiments.get(id))
                    .map(|e| e.result_bytes() as u64)
                    .sum()
            })
            .unwrap_or(0);
        usage
    }

    /// Active runs across tenants (for autoscaling metrics).
    pub fn active_runs(&self) -> usize {
        let state = self.lock();
        state
            .experiments
            .values()
            .map(|e| {
                e.run_state
                    .iter()
                    .filter(|s| **s == RunState::Running)
                    .count()
            })
            .sum()
    }

    /// Runs waiting for a slot across tenants.
    pub fn queued_runs(&self) -> usize {
        let state = self.lock();
        state
            .experiments
            .values()
            .filter(|e| !e.state.is_final())
            .map(|e| {
                e.run_state
                    .iter()
                    .filter(|s| **s == RunState::Queued)
                    .count()
            })
            .sum()
    }

    pub fn calibration(&self) -> BTreeMap<String, (f64, u64)> {
        self.calibration.snapshot()
    }

    fn evict(state: &mut State, tenant: &str, config: &ServiceConfig) {
        let now = now_ms();
        let Some(ids) = state.order.get(tenant).cloned() else {
            return;
        };
        let mut kept: VecDeque<String> = VecDeque::new();
        let mut finished = 0usize;
        for id in ids.iter().rev() {
            let Some(e) = state.experiments.get(id) else {
                continue;
            };
            let expired = e
                .finished_at_ms
                .is_some_and(|t| now.saturating_sub(t) > config.retention_seconds * 1000);
            if e.state.is_final() {
                finished += 1;
            }
            if e.state.is_final() && (expired || finished > config.tenant_retained_experiments) {
                state.experiments.remove(id);
                continue;
            }
            kept.push_front(id.clone());
        }
        state
            .idempotency
            .retain(|_, (id, _)| state.experiments.contains_key(id));
        state.order.insert(tenant.to_string(), kept);
    }

    fn enforce_storage(state: &mut State, tenant: &str, config: &ServiceConfig) {
        Self::evict(state, tenant, config);
        let Some(ids) = state.order.get(tenant).cloned() else {
            return;
        };
        let mut total: usize = ids
            .iter()
            .filter_map(|id| state.experiments.get(id))
            .map(Experiment::result_bytes)
            .sum();
        for id in ids.iter() {
            if total <= config.tenant_result_bytes {
                break;
            }
            if let Some(e) = state.experiments.get_mut(id) {
                if !e.state.is_final() {
                    continue;
                }
                let before = e.result_bytes();
                for artefacts in &mut e.artefacts {
                    *artefacts = Arc::new(artefacts.without_data());
                }
                e.raw_data_dropped = true;
                total = total.saturating_sub(before.saturating_sub(e.result_bytes()));
            }
        }
    }
}

fn placeholder_status() -> ExperimentStatus {
    ExperimentStatus {
        id: String::new(),
        title: String::new(),
        state: ExperimentState::Queued,
        runs_total: 0,
        runs_done: 0,
        fraction_done: 0.0,
        runs: Vec::new(),
        estimate_credits: 0.0,
        estimated_cpu_seconds: 0.0,
        used_cpu_seconds: 0.0,
        submitted_at_ms: 0,
        finished_at_ms: None,
        error: None,
    }
}
