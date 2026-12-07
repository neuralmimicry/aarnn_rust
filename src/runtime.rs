// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use crate::distributed::proto::{
    StatusRequest, distributed_neuromorphic_client::DistributedNeuromorphicClient,
};
use crate::engine::{EnginePayloadKind, EngineSpec, RunnerEngine};
use crate::morphology_contract::{AxisAlignedBox, DisplayMode, DisplaySnapshot};
use crate::runtime_api::{
    AutoscalerReport, RuntimeStatusResponse, WorkspaceActivityResponse, WorkspaceAerInjectResponse,
    WorkspaceAerOutputResponse, WorkspaceControlAction, WorkspaceCreateRequest,
    WorkspaceDetailResponse, WorkspaceImportRequest, WorkspacePeripheralGrantsResponse,
    WorkspaceSnapshotResponse, WorkspaceSummary, WorkspaceTopologyResponse,
};
use crate::shared_fs::{FileLease, acquire_lease_with_timeout, try_acquire_lease};
use anyhow::{Context, anyhow};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, RwLock, Semaphore, watch};
use tokio::time::{Duration, MissedTickBehavior};
use tonic::Request;

const MANIFEST_FILE: &str = "manifest.json";
const BASELINE_SNAPSHOT_FILE: &str = "baseline.snapshot.json";
const LATEST_SNAPSHOT_FILE: &str = "latest.snapshot.json";
const WORKSPACE_LEASE_FILE: &str = ".runtime-lease.lock";
const COORDINATION_DIR: &str = "_coordination";
const AUTOSCALER_LOCK_FILE: &str = "continuum-autoscaler.lock";
const AUTOSCALER_STATE_FILE: &str = "continuum-autoscaler.json";
const WORKSPACE_DISPLAY_MAX_NODES: usize = 4096;
const WORKSPACE_DISPLAY_MAX_EDGES: usize = 8192;

#[derive(Debug, thiserror::Error)]
#[error("workspace display projection capacity is busy")]
pub struct WorkspaceDisplayProjectionBusy;

/// Bounded observer response built from an isolated persisted-state import.
/// `snapshot_json` contains dashboard metadata only, not neural state.
#[derive(Clone, Debug)]
pub struct WorkspaceDisplayProjection {
    pub workspace_id: String,
    pub saved_at_ms: Option<u64>,
    pub snapshot_bytes: u64,
    pub snapshot_json: String,
    pub display_snapshots: BTreeMap<String, DisplaySnapshot>,
}

fn default_root_dir() -> PathBuf {
    PathBuf::from("data/runtime")
}

fn default_worker_limit() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

/// Resolve the resident-engine cap once during runtime construction.
pub fn max_loaded_workspaces_from_env() -> usize {
    std::env::var("NM_RUNTIME_MAX_LOADED_WORKSPACES")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(usize::MAX)
        .max(1)
}

fn default_resume_existing_workspaces() -> bool {
    true
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

/// Steps between full workspace snapshots (`NM_RUNTIME_AUTOSAVE_STEPS`, default 50).
fn autosave_steps_from_env() -> u64 {
    env_u64("NM_RUNTIME_AUTOSAVE_STEPS").unwrap_or(50).max(1)
}

/// Minimum wall time between full snapshots of one workspace
/// (`NM_RUNTIME_AUTOSAVE_MIN_INTERVAL_SECS`, default 300). A large brain's
/// snapshot is hundreds of MB; on shared NFS, saving it every 50 steps
/// (about every 27 s for the production shared brain on 30 Nov 2026) kept
/// the export saturated and starved other tenants' reads. 0 disables the
/// time floor and keeps the step count alone.
pub fn autosave_min_interval_ms_from_env() -> u64 {
    env_u64("NM_RUNTIME_AUTOSAVE_MIN_INTERVAL_SECS")
        .unwrap_or(300)
        .saturating_mul(1000)
}

/// Minimum wall time between manifest writes on steps that do not take a
/// snapshot (`NM_RUNTIME_MANIFEST_PERSIST_INTERVAL_MS`, default 5000). The
/// manifest only carries progress metadata; writing and syncing it on every
/// step is pure IO load.
pub fn manifest_persist_interval_ms_from_env() -> u64 {
    env_u64("NM_RUNTIME_MANIFEST_PERSIST_INTERVAL_MS").unwrap_or(5000)
}

/// Whether a step should write a full snapshot: on the step cadence, and
/// only once the minimum interval since the last save has passed.
fn should_autosave(
    step: u64,
    autosave_steps: u64,
    last_saved_at_ms: Option<u64>,
    min_interval_ms: u64,
    now_ms: u64,
) -> bool {
    let autosave_steps = autosave_steps.max(1);
    if autosave_steps != 1 && step % autosave_steps != 0 {
        return false;
    }
    match last_saved_at_ms {
        Some(last) if min_interval_ms > 0 => now_ms.saturating_sub(last) >= min_interval_ms,
        _ => true,
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn div_ceil(lhs: usize, rhs: usize) -> usize {
    if rhs == 0 {
        return 0;
    }
    lhs.saturating_add(rhs - 1) / rhs
}

fn sanitize_segment(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let normalized = cleaned
        .trim_matches(|ch| ch == '-' || ch == '.')
        .to_lowercase();
    if normalized.is_empty() {
        fallback.to_string()
    } else {
        normalized
    }
}

fn display_snapshots_for_engine(
    engine: &RunnerEngine,
) -> anyhow::Result<BTreeMap<String, crate::morphology_contract::DisplaySnapshot>> {
    let step = engine.status().step.saturating_add(1);
    let mut snapshots = BTreeMap::new();
    snapshots.insert(
        "synthetic_columns".to_owned(),
        engine.display_snapshot(DisplayMode::SyntheticColumns, step, 512, 4096)?,
    );
    snapshots.insert(
        "anatomical".to_owned(),
        engine.display_snapshot(DisplayMode::Anatomical, step, 512, 4096)?,
    );
    Ok(snapshots)
}

fn display_snapshots_for_json(
    snapshot_json: &str,
) -> anyhow::Result<BTreeMap<String, crate::morphology_contract::DisplaySnapshot>> {
    let mut engine = RunnerEngine::new(EngineSpec::default())?;
    engine.import_snapshot_json(snapshot_json)?;
    display_snapshots_for_engine(&engine)
}

fn normalize_grpc_addr(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("http://{}", trimmed)
    }
}

fn generate_workspace_id(name: Option<&str>) -> String {
    let base = name
        .map(|value| sanitize_segment(value, "workspace"))
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "workspace".to_string());
    format!("{}-{:08x}", base, fastrand::u32(..))
}

fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent dir '{}'", parent.display()))?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", fastrand::u32(..)));
    let mut file = std::fs::File::create(&tmp_path)
        .with_context(|| format!("failed to create temp file '{}'", tmp_path.display()))?;
    std::io::Write::write_all(&mut file, bytes)
        .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
    file.sync_all()
        .with_context(|| format!("failed to flush temp file '{}'", tmp_path.display()))?;
    std::fs::rename(&tmp_path, path).with_context(|| {
        format!(
            "failed to rename temp file '{}' to '{}'",
            tmp_path.display(),
            path.display()
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::File::open(parent)
            .with_context(|| format!("failed to open parent '{}'", parent.display()))?
            .sync_all()
            .with_context(|| format!("failed to flush parent '{}'", parent.display()))?;
    }
    Ok(())
}

fn read_if_exists(path: &Path) -> anyhow::Result<Option<String>> {
    if !path.exists() {
        return Ok(None);
    }
    let data = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read '{}'", path.display()))?;
    Ok(Some(data))
}

fn open_file_if_exists(path: &Path) -> anyhow::Result<Option<std::fs::File>> {
    match std::fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("failed to open '{}'", path.display())),
    }
}

fn read_dir_paths(root: &Path, label: &str) -> anyhow::Result<Vec<PathBuf>> {
    let entries =
        std::fs::read_dir(root).with_context(|| format!("failed to scan '{}'", root.display()))?;
    let mut paths = Vec::new();
    for entry in entries {
        match entry {
            Ok(entry) => paths.push(entry.path()),
            Err(err) => {
                nm_err!(
                    "[warn] failed reading {} dir entry from '{}': {}",
                    label,
                    root.display(),
                    err
                );
            }
        }
    }
    Ok(paths)
}

fn cleanup_stale_atomic_temps(root: &Path, max_age: Duration) -> anyhow::Result<usize> {
    let cutoff = std::time::SystemTime::now()
        .checked_sub(max_age)
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let mut removed = 0usize;
    for entry in std::fs::read_dir(root)
        .with_context(|| format!("failed to scan atomic temp dir '{}'", root.display()))?
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                nm_err!(
                    "[warn] failed reading atomic temp dir '{}': {}",
                    root.display(),
                    err
                );
                continue;
            }
        };
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.contains(".tmp-") {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(err) => {
                nm_err!(
                    "[warn] failed stating atomic temp '{}': {}",
                    entry.path().display(),
                    err
                );
                continue;
            }
        };
        if metadata
            .modified()
            .ok()
            .is_some_and(|modified| modified < cutoff)
            && std::fs::remove_file(entry.path()).is_ok()
        {
            removed = removed.saturating_add(1);
        }
    }
    Ok(removed)
}

fn file_modified_ms(path: &Path) -> anyhow::Result<Option<u64>> {
    if !path.exists() {
        return Ok(None);
    }
    let modified = std::fs::metadata(path)
        .with_context(|| format!("failed to stat '{}'", path.display()))?
        .modified()
        .with_context(|| format!("failed to read mtime for '{}'", path.display()))?;
    Ok(Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
    ))
}

#[derive(Clone, Debug)]
pub struct RuntimeMetrics {
    pub total_users: usize,
    pub total_workspaces: usize,
    pub running_workspaces: usize,
    pub local_worker_limit: usize,
    pub local_cpu_usage_pct: f32,
    pub local_memory_usage_pct: f32,
    pub local_avg_step_time_ms: f32,
    pub demand_ratio: f32,
}

#[derive(Clone, Debug, Default)]
struct ClusterTelemetry {
    nodes: usize,
    avg_cpu_usage_pct: f32,
    avg_step_time_ms: f32,
    load_skew: f32,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ContinuumAutoscalerState {
    #[serde(default)]
    recruited_hosts: Vec<String>,
}

type AutoscalerFuture<'a> =
    Pin<Box<dyn Future<Output = anyhow::Result<AutoscalerReport>> + Send + 'a>>;

pub trait RuntimeAutoscaler: Send + Sync {
    fn evaluate<'a>(&'a self, metrics: RuntimeMetrics) -> AutoscalerFuture<'a>;
}

#[derive(Debug)]
struct NoopAutoscaler {
    local_worker_limit: usize,
}

impl RuntimeAutoscaler for NoopAutoscaler {
    fn evaluate<'a>(&'a self, _metrics: RuntimeMetrics) -> AutoscalerFuture<'a> {
        Box::pin(async move {
            Ok(AutoscalerReport {
                provider: "local".to_string(),
                enabled: false,
                local_worker_limit: self.local_worker_limit,
                requested_remote_nodes: 0,
                active_remote_nodes: 0,
                active_remote_host_ids: Vec::new(),
                last_action: None,
                controller_role: None,
                pressure_signals: Vec::new(),
                local_cpu_usage_pct: None,
                local_memory_usage_pct: None,
                local_avg_step_time_ms: None,
                cluster_nodes: None,
                cluster_avg_cpu_usage_pct: None,
                cluster_avg_step_time_ms: None,
                cluster_load_skew: None,
            })
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContinuumAutoscalerConfig {
    pub base_url: String,
    #[serde(default)]
    pub bearer_token: Option<String>,
    pub recruit_hosts: Vec<String>,
    #[serde(default = "default_recruit_user")]
    pub recruit_user: String,
    #[serde(default)]
    pub ssh_key_path: Option<String>,
    #[serde(default = "default_node_type")]
    pub node_type: String,
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub tenant_name: Option<String>,
    #[serde(default)]
    pub tenant_environment: Option<String>,
    #[serde(default)]
    pub recruit_token: Option<String>,
    #[serde(default = "default_tracey_agent_prefix")]
    pub tracey_agent_prefix: String,
    #[serde(default)]
    pub tracey_status_addr: Option<String>,
    #[serde(default = "default_tracey_auto_discovery")]
    pub tracey_auto_discovery: bool,
    #[serde(default = "default_worker_capacity_per_node")]
    pub worker_capacity_per_node: usize,
    #[serde(default = "default_auto_configure")]
    pub auto_configure: bool,
    #[serde(default = "default_dry_run")]
    pub dry_run: bool,
    #[serde(default = "default_scale_out_load_ratio")]
    pub scale_out_load_ratio: f32,
    #[serde(default = "default_scale_out_cpu_usage_pct")]
    pub scale_out_cpu_usage_pct: f32,
    #[serde(default = "default_scale_out_memory_usage_pct")]
    pub scale_out_memory_usage_pct: f32,
    #[serde(default = "default_scale_out_step_time_ms")]
    pub scale_out_step_time_ms: f32,
    #[serde(default = "default_cluster_cpu_usage_pct")]
    pub cluster_cpu_usage_pct: f32,
    #[serde(default = "default_cluster_step_time_ms")]
    pub cluster_step_time_ms: f32,
    #[serde(default = "default_cluster_load_skew")]
    pub cluster_load_skew: f32,
    #[serde(default = "default_max_recruits_per_tick")]
    pub max_recruits_per_tick: usize,
    /// Bound on one `/node/recruit` call. Continuum provisions the host over
    /// SSH inside that request, so this is minutes, not seconds.
    #[serde(default = "default_recruit_timeout_secs")]
    pub recruit_timeout_secs: u64,
}

fn default_recruit_user() -> String {
    "ubuntu".to_string()
}

fn default_node_type() -> String {
    "bare-metal".to_string()
}

fn default_worker_capacity_per_node() -> usize {
    4
}

fn default_tracey_agent_prefix() -> String {
    "aarnn".to_string()
}

fn default_tracey_auto_discovery() -> bool {
    true
}

fn default_auto_configure() -> bool {
    false
}

fn default_dry_run() -> bool {
    true
}

fn default_scale_out_load_ratio() -> f32 {
    1.0
}

fn default_scale_out_cpu_usage_pct() -> f32 {
    75.0
}

fn default_scale_out_memory_usage_pct() -> f32 {
    78.0
}

fn default_scale_out_step_time_ms() -> f32 {
    18.0
}

fn default_cluster_cpu_usage_pct() -> f32 {
    70.0
}

fn default_cluster_step_time_ms() -> f32 {
    16.0
}

fn default_cluster_load_skew() -> f32 {
    1.4
}

fn default_max_recruits_per_tick() -> usize {
    1
}

fn default_recruit_timeout_secs() -> u64 {
    900
}

/// Bound on opening a TCP connection to the Continuum API or the orchestrator.
const AUTOSCALER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Bound on one orchestrator status read for autoscaler telemetry.
const AUTOSCALER_TELEMETRY_TIMEOUT: Duration = Duration::from_secs(15);

impl ContinuumAutoscalerConfig {
    pub fn from_env() -> Option<Self> {
        let base_url = std::env::var("NM_RUNTIME_CONTINUUM_URL").ok()?;
        let hosts_raw = std::env::var("NM_RUNTIME_CONTINUUM_HOSTS").ok()?;
        let recruit_hosts: Vec<String> = hosts_raw
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if recruit_hosts.is_empty() {
            return None;
        }
        Some(Self {
            base_url,
            bearer_token: std::env::var("NM_RUNTIME_CONTINUUM_TOKEN").ok(),
            recruit_hosts,
            recruit_user: std::env::var("NM_RUNTIME_CONTINUUM_USER")
                .unwrap_or_else(|_| default_recruit_user()),
            ssh_key_path: std::env::var("NM_RUNTIME_CONTINUUM_SSH_KEY").ok(),
            node_type: std::env::var("NM_RUNTIME_CONTINUUM_NODE_TYPE")
                .unwrap_or_else(|_| default_node_type()),
            region: std::env::var("NM_RUNTIME_CONTINUUM_REGION").ok(),
            tenant_id: std::env::var("NM_RUNTIME_CONTINUUM_TENANT_ID").ok(),
            tenant_name: std::env::var("NM_RUNTIME_CONTINUUM_TENANT_NAME").ok(),
            tenant_environment: std::env::var("NM_RUNTIME_CONTINUUM_TENANT_ENV").ok(),
            recruit_token: std::env::var("NM_RUNTIME_CONTINUUM_RECRUIT_TOKEN").ok(),
            tracey_agent_prefix: std::env::var("NM_RUNTIME_CONTINUUM_TRACEY_AGENT_PREFIX")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .unwrap_or_else(default_tracey_agent_prefix),
            tracey_status_addr: std::env::var("NM_RUNTIME_CONTINUUM_TRACEY_STATUS_ADDR")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            tracey_auto_discovery: std::env::var("NM_RUNTIME_CONTINUUM_TRACEY_AUTO_DISCOVERY")
                .ok()
                .map(|value| !matches!(value.as_str(), "0" | "false" | "FALSE" | "no" | "off"))
                .unwrap_or_else(default_tracey_auto_discovery),
            worker_capacity_per_node: std::env::var("NM_RUNTIME_CONTINUUM_WORKERS_PER_NODE")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or_else(default_worker_capacity_per_node),
            auto_configure: std::env::var("NM_RUNTIME_CONTINUUM_AUTO_CONFIGURE")
                .ok()
                .map(|value| matches!(value.as_str(), "1" | "true" | "TRUE" | "yes" | "on"))
                .unwrap_or_else(default_auto_configure),
            dry_run: std::env::var("NM_RUNTIME_CONTINUUM_DRY_RUN")
                .ok()
                .map(|value| !matches!(value.as_str(), "0" | "false" | "FALSE" | "no" | "off"))
                .unwrap_or_else(default_dry_run),
            scale_out_load_ratio: std::env::var("NM_RUNTIME_CONTINUUM_SCALE_OUT_LOAD_RATIO")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_scale_out_load_ratio),
            scale_out_cpu_usage_pct: std::env::var("NM_RUNTIME_CONTINUUM_SCALE_OUT_CPU_PCT")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_scale_out_cpu_usage_pct),
            scale_out_memory_usage_pct: std::env::var("NM_RUNTIME_CONTINUUM_SCALE_OUT_MEMORY_PCT")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_scale_out_memory_usage_pct),
            scale_out_step_time_ms: std::env::var("NM_RUNTIME_CONTINUUM_SCALE_OUT_STEP_MS")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_scale_out_step_time_ms),
            cluster_cpu_usage_pct: std::env::var("NM_RUNTIME_CONTINUUM_CLUSTER_CPU_PCT")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_cluster_cpu_usage_pct),
            cluster_step_time_ms: std::env::var("NM_RUNTIME_CONTINUUM_CLUSTER_STEP_MS")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_cluster_step_time_ms),
            cluster_load_skew: std::env::var("NM_RUNTIME_CONTINUUM_CLUSTER_LOAD_SKEW")
                .ok()
                .and_then(|value| value.parse::<f32>().ok())
                .filter(|value| value.is_finite() && *value > 0.0)
                .unwrap_or_else(default_cluster_load_skew),
            max_recruits_per_tick: std::env::var("NM_RUNTIME_CONTINUUM_MAX_RECRUITS_PER_TICK")
                .ok()
                .and_then(|value| value.parse::<usize>().ok())
                .filter(|value| *value > 0)
                .unwrap_or_else(default_max_recruits_per_tick),
            recruit_timeout_secs: env_u64("NM_RUNTIME_CONTINUUM_RECRUIT_TIMEOUT_SECS")
                .filter(|value| *value > 0)
                .unwrap_or_else(default_recruit_timeout_secs),
        })
    }
}

#[derive(Debug)]
struct ContinuumAutoscaler {
    config: ContinuumAutoscalerConfig,
    local_worker_limit: usize,
    orchestrator_addr: Option<String>,
    coordination_dir: PathBuf,
    client: reqwest::Client,
    last_action: RwLock<Option<String>>,
}

impl ContinuumAutoscaler {
    fn new(
        config: ContinuumAutoscalerConfig,
        local_worker_limit: usize,
        root_dir: &Path,
        orchestrator_addr: Option<String>,
    ) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(AUTOSCALER_CONNECT_TIMEOUT)
            .timeout(Duration::from_secs(config.recruit_timeout_secs.max(1)))
            .build()
            .unwrap_or_else(|err| {
                nm_err!("[warn] Continuum autoscaler HTTP client without timeouts: {err}");
                reqwest::Client::new()
            });
        Self {
            config,
            local_worker_limit,
            orchestrator_addr,
            coordination_dir: root_dir.join(COORDINATION_DIR),
            client,
            last_action: RwLock::new(None),
        }
    }

    fn controller_lock_path(&self) -> PathBuf {
        self.coordination_dir.join(AUTOSCALER_LOCK_FILE)
    }

    fn state_path(&self) -> PathBuf {
        self.coordination_dir.join(AUTOSCALER_STATE_FILE)
    }

    fn load_state(&self) -> anyhow::Result<ContinuumAutoscalerState> {
        let Some(raw) = read_if_exists(&self.state_path())? else {
            return Ok(ContinuumAutoscalerState::default());
        };
        serde_json::from_str(&raw).context("failed to parse autoscaler state")
    }

    fn save_state(&self, state: &ContinuumAutoscalerState) -> anyhow::Result<()> {
        let bytes =
            serde_json::to_vec_pretty(state).context("failed to encode autoscaler state")?;
        atomic_write(&self.state_path(), &bytes)
    }

    fn build_recruit_payload(&self, host: &str) -> serde_json::Value {
        let node_name = format!("aarnn-{}", sanitize_segment(host, "remote-node"));
        let tracey_agent_id = format!(
            "{}-{}",
            sanitize_segment(self.config.tracey_agent_prefix.as_str(), "aarnn"),
            sanitize_segment(host, "remote-node").replace('.', "-")
        );

        let mut body = serde_json::json!({
            "host": host,
            "user": self.config.recruit_user,
            "node_type": self.config.node_type,
            "name": node_name,
            "dry_run": self.config.dry_run,
            "auto_configure": self.config.auto_configure,
            // Continuum-managed environments can enforce Tracey metadata for
            // recruit operations, so always provide a deterministic agent ID.
            "tracey": {
                "agent_id": tracey_agent_id,
                "auto_discovery": self.config.tracey_auto_discovery,
            },
        });

        if let Some(path) = self.config.ssh_key_path.as_deref() {
            body["ssh_key_path"] = serde_json::Value::String(path.to_string());
        }
        if let Some(region) = self.config.region.as_deref() {
            body["region"] = serde_json::Value::String(region.to_string());
        }
        if let Some(tenant_id) = self.config.tenant_id.as_deref() {
            body["tenant_id"] = serde_json::Value::String(tenant_id.to_string());
        }
        if let Some(tenant_name) = self.config.tenant_name.as_deref() {
            body["tenant_name"] = serde_json::Value::String(tenant_name.to_string());
        }
        if let Some(tenant_environment) = self.config.tenant_environment.as_deref() {
            body["tenant_environment"] = serde_json::Value::String(tenant_environment.to_string());
        }
        if let Some(recruit_token) = self.config.recruit_token.as_deref() {
            body["recruit_token"] = serde_json::Value::String(recruit_token.to_string());
        }
        if let Some(status_addr) = self.config.tracey_status_addr.as_deref() {
            body["tracey"]["status_addr"] = serde_json::Value::String(status_addr.to_string());
        }
        body
    }

    async fn recruit_host(&self, host: &str) -> anyhow::Result<()> {
        let url = format!(
            "{}/node/recruit",
            self.config.base_url.trim_end_matches('/')
        );
        let mut request = self
            .client
            .post(url)
            .header(CONTENT_TYPE, "application/json");
        if let Some(token) = self.config.bearer_token.as_deref() {
            request = request.header(AUTHORIZATION, format!("Bearer {}", token));
        }

        let body = self.build_recruit_payload(host);

        let response = request
            .json(&body)
            .send()
            .await
            .with_context(|| format!("failed to recruit Continuum host '{}'", host))?;
        if !response.status().is_success() {
            let text = response
                .text()
                .await
                .unwrap_or_else(|_| "recruit failed".to_string());
            return Err(anyhow!("Continuum recruit failed for '{}': {}", host, text));
        }
        Ok(())
    }

    async fn fetch_cluster_telemetry(&self) -> anyhow::Result<Option<ClusterTelemetry>> {
        let Some(addr) = self
            .orchestrator_addr
            .as_ref()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
        else {
            return Ok(None);
        };

        let endpoint = crate::management::grpc_client_endpoint(&normalize_grpc_addr(addr))
            .map_err(|error| anyhow!(error))
            .context("invalid orchestrator endpoint for autoscaler telemetry")?
            .connect_timeout(AUTOSCALER_CONNECT_TIMEOUT)
            .timeout(AUTOSCALER_TELEMETRY_TIMEOUT);
        let mut client = DistributedNeuromorphicClient::connect(endpoint)
            .await
            .context("failed to connect to orchestrator for autoscaler telemetry")?;
        let mut request = Request::new(StatusRequest {});
        if let Some(token) = std::env::var("NM_ORCHESTRATOR_BEARER_TOKEN")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .map(|value| {
                value
                    .strip_prefix("Bearer ")
                    .or_else(|| value.strip_prefix("bearer "))
                    .unwrap_or(&value)
                    .to_owned()
            })
        {
            let metadata = format!("Bearer {token}")
                .parse()
                .map_err(|error| anyhow::anyhow!("invalid orchestrator bearer token: {error}"))?;
            request.metadata_mut().insert("authorization", metadata);
        }
        let status = client
            .get_system_status(request)
            .await
            .context("failed to query orchestrator status")?
            .into_inner();
        if status.nodes.is_empty() {
            return Ok(None);
        }

        let mut cpu_sum = 0.0f32;
        let mut step_sum = 0.0f32;
        let mut counted = 0usize;
        let mut load_scores = Vec::new();

        for node in status.nodes {
            if let Some(resources) = node.resources {
                counted += 1;
                cpu_sum += resources.cpu_usage.max(0.0);
                step_sum += resources.avg_step_time_ms.max(0.0);
                let capacity = resources.capacity_score.max(0.1);
                let cpu_load = (resources.cpu_usage / 100.0).clamp(0.0, 4.0);
                let network_load = node.active_networks.len() as f32 / capacity;
                load_scores.push(cpu_load.max(network_load).max(0.01));
            }
        }

        if counted == 0 {
            return Ok(None);
        }

        let max_load = load_scores.iter().copied().fold(0.0f32, f32::max);
        let min_load = load_scores.iter().copied().fold(f32::MAX, f32::min);
        let load_skew = if max_load <= 0.0 {
            0.0
        } else {
            max_load / min_load.max(0.05)
        };

        Ok(Some(ClusterTelemetry {
            nodes: counted,
            avg_cpu_usage_pct: cpu_sum / counted as f32,
            avg_step_time_ms: step_sum / counted as f32,
            load_skew,
        }))
    }

    fn build_report(
        &self,
        controller_role: &str,
        state: &ContinuumAutoscalerState,
        metrics: &RuntimeMetrics,
        cluster: Option<&ClusterTelemetry>,
        requested_remote_nodes: usize,
        last_action: Option<String>,
        pressure_signals: Vec<String>,
    ) -> AutoscalerReport {
        AutoscalerReport {
            provider: "continuum".to_string(),
            enabled: true,
            local_worker_limit: self.local_worker_limit,
            requested_remote_nodes,
            active_remote_nodes: state.recruited_hosts.len().max(
                cluster
                    .map(|value| value.nodes.saturating_sub(1))
                    .unwrap_or(0),
            ),
            active_remote_host_ids: state.recruited_hosts.clone(),
            last_action,
            controller_role: Some(controller_role.to_string()),
            pressure_signals,
            local_cpu_usage_pct: Some(metrics.local_cpu_usage_pct),
            local_memory_usage_pct: Some(metrics.local_memory_usage_pct),
            local_avg_step_time_ms: Some(metrics.local_avg_step_time_ms),
            cluster_nodes: cluster.map(|value| value.nodes),
            cluster_avg_cpu_usage_pct: cluster.map(|value| value.avg_cpu_usage_pct),
            cluster_avg_step_time_ms: cluster.map(|value| value.avg_step_time_ms),
            cluster_load_skew: cluster.map(|value| value.load_skew),
        }
    }
}

fn clear_stale_cluster_telemetry_error(last_action: &mut Option<String>) {
    // Avoid surfacing stale transient connectivity warnings after telemetry has recovered.
    if last_action
        .as_deref()
        .is_some_and(|value| value.starts_with("cluster telemetry unavailable:"))
    {
        *last_action = None;
    }
}

impl RuntimeAutoscaler for ContinuumAutoscaler {
    fn evaluate<'a>(&'a self, metrics: RuntimeMetrics) -> AutoscalerFuture<'a> {
        Box::pin(async move {
            let controller_lock_path = self.controller_lock_path();
            let controller_lock =
                tokio::task::spawn_blocking(move || -> anyhow::Result<Option<FileLease>> {
                    try_acquire_lease(&controller_lock_path)
                })
                .await
                .context("autoscaler controller lease task failed")??;

            let cluster = match self.fetch_cluster_telemetry().await {
                Ok(cluster) => {
                    let mut last_action = self.last_action.write().await;
                    clear_stale_cluster_telemetry_error(&mut last_action);
                    cluster
                }
                Err(err) => {
                    let mut last_action = self.last_action.write().await;
                    *last_action = Some(format!("cluster telemetry unavailable: {}", err));
                    None
                }
            };

            let mut state = match self.load_state() {
                Ok(state) => state,
                Err(err) => {
                    let mut last_action = self.last_action.write().await;
                    *last_action = Some(format!("failed loading autoscaler state: {}", err));
                    ContinuumAutoscalerState::default()
                }
            };

            let demand_nodes = div_ceil(
                metrics
                    .running_workspaces
                    .saturating_sub(metrics.local_worker_limit),
                self.config.worker_capacity_per_node.max(1),
            );
            let mut pressure_signals = Vec::new();
            if metrics.demand_ratio >= self.config.scale_out_load_ratio {
                pressure_signals.push(format!(
                    "local load ratio {:.2} >= {:.2}",
                    metrics.demand_ratio, self.config.scale_out_load_ratio
                ));
            }
            if metrics.local_cpu_usage_pct >= self.config.scale_out_cpu_usage_pct {
                pressure_signals.push(format!(
                    "local cpu {:.1}% >= {:.1}%",
                    metrics.local_cpu_usage_pct, self.config.scale_out_cpu_usage_pct
                ));
            }
            if metrics.local_memory_usage_pct >= self.config.scale_out_memory_usage_pct {
                pressure_signals.push(format!(
                    "local memory {:.1}% >= {:.1}%",
                    metrics.local_memory_usage_pct, self.config.scale_out_memory_usage_pct
                ));
            }
            if metrics.local_avg_step_time_ms >= self.config.scale_out_step_time_ms {
                pressure_signals.push(format!(
                    "local step {:.2}ms >= {:.2}ms",
                    metrics.local_avg_step_time_ms, self.config.scale_out_step_time_ms
                ));
            }
            if let Some(cluster) = cluster.as_ref() {
                if cluster.avg_cpu_usage_pct >= self.config.cluster_cpu_usage_pct {
                    pressure_signals.push(format!(
                        "cluster cpu {:.1}% >= {:.1}%",
                        cluster.avg_cpu_usage_pct, self.config.cluster_cpu_usage_pct
                    ));
                }
                if cluster.avg_step_time_ms >= self.config.cluster_step_time_ms {
                    pressure_signals.push(format!(
                        "cluster step {:.2}ms >= {:.2}ms",
                        cluster.avg_step_time_ms, self.config.cluster_step_time_ms
                    ));
                }
                if cluster.load_skew >= self.config.cluster_load_skew {
                    pressure_signals.push(format!(
                        "cluster load skew {:.2} >= {:.2}",
                        cluster.load_skew, self.config.cluster_load_skew
                    ));
                }
            }

            let telemetry_nodes = if pressure_signals.is_empty() {
                0
            } else {
                1 + pressure_signals.len().saturating_sub(1) / 2
            };
            let desired_remote_nodes = demand_nodes
                .max(telemetry_nodes)
                .min(self.config.recruit_hosts.len());
            let controller_role = if controller_lock.is_some() {
                "controller"
            } else {
                "standby"
            };

            if controller_lock.is_none() {
                let last_action = self.last_action.read().await.clone().or_else(|| {
                    Some(
                        "standby: autoscaler controller lease held by another runtime pod"
                            .to_string(),
                    )
                });
                return Ok(self.build_report(
                    controller_role,
                    &state,
                    &metrics,
                    cluster.as_ref(),
                    desired_remote_nodes,
                    last_action,
                    pressure_signals,
                ));
            }
            let _controller_lock = controller_lock;

            let mut last_action = self.last_action.write().await;
            let mut recruited_this_tick = 0usize;
            while state.recruited_hosts.len() < desired_remote_nodes
                && recruited_this_tick < self.config.max_recruits_per_tick.max(1)
            {
                let Some(next_host) = self
                    .config
                    .recruit_hosts
                    .iter()
                    .find(|host| !state.recruited_hosts.iter().any(|entry| entry == *host))
                    .cloned()
                else {
                    *last_action = Some(format!(
                        "remote capacity requested for {} extra nodes, but no unused Continuum hosts remain",
                        desired_remote_nodes.saturating_sub(state.recruited_hosts.len())
                    ));
                    break;
                };

                match self.recruit_host(&next_host).await {
                    Ok(_) => {
                        state.recruited_hosts.push(next_host.clone());
                        state.recruited_hosts.sort();
                        state.recruited_hosts.dedup();
                        self.save_state(&state)?;
                        recruited_this_tick += 1;
                        let reason = if pressure_signals.is_empty() {
                            format!(
                                "local demand {} running workspaces over {} local workers",
                                metrics.running_workspaces, metrics.local_worker_limit
                            )
                        } else {
                            pressure_signals.join(", ")
                        };
                        *last_action = Some(format!(
                            "recruited Continuum host '{}' due to {}",
                            next_host, reason
                        ));
                    }
                    Err(err) => {
                        *last_action = Some(format!(
                            "failed recruiting Continuum host '{}': {}",
                            next_host, err
                        ));
                        break;
                    }
                }
            }

            Ok(self.build_report(
                controller_role,
                &state,
                &metrics,
                cluster.as_ref(),
                desired_remote_nodes,
                last_action.clone(),
                pressure_signals,
            ))
        })
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeConfig {
    pub root_dir: PathBuf,
    pub tick_interval_ms: u64,
    /// Time to let the owning service bind its health/API listener before the
    /// scheduler imports persisted workspaces on a cold start.
    pub initial_reconcile_delay_ms: u64,
    pub local_worker_limit: usize,
    /// Hard cap on memory-resident neural workspace engines.
    pub max_loaded_workspaces: usize,
    pub resume_existing_workspaces: bool,
    pub autosave_steps: u64,
    /// See `autosave_min_interval_ms_from_env`.
    pub autosave_min_interval_ms: u64,
    /// See `manifest_persist_interval_ms_from_env`.
    pub manifest_persist_interval_ms: u64,
    pub continuum: Option<ContinuumAutoscalerConfig>,
    pub reconcile_interval_ms: u64,
    pub autoscaler_interval_ms: u64,
    pub orchestrator_addr: Option<String>,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            root_dir: default_root_dir(),
            tick_interval_ms: 25,
            initial_reconcile_delay_ms: 10_000,
            local_worker_limit: default_worker_limit(),
            max_loaded_workspaces: max_loaded_workspaces_from_env(),
            resume_existing_workspaces: default_resume_existing_workspaces(),
            autosave_steps: autosave_steps_from_env(),
            autosave_min_interval_ms: autosave_min_interval_ms_from_env(),
            manifest_persist_interval_ms: manifest_persist_interval_ms_from_env(),
            continuum: ContinuumAutoscalerConfig::from_env(),
            reconcile_interval_ms: 1000,
            autoscaler_interval_ms: 2000,
            orchestrator_addr: None,
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct WorkspaceKey {
    user_id: String,
    workspace_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WorkspaceManifest {
    version: u32,
    user_id: String,
    workspace_id: String,
    name: String,
    created_at_ms: u64,
    updated_at_ms: u64,
    last_saved_at_ms: Option<u64>,
    desired_running: bool,
    autosave_steps: u64,
    engine: EngineSpec,
    /// Principals (device service accounts) the owner allowed to send AER
    /// input to, and read AER output from, this workspace.
    #[serde(default)]
    peripheral_principals: Vec<String>,
}

/// Limits a hosted plan places on one workspace.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkspaceLimits {
    /// Upper bound on total neurons, including neurons grown later. Zero
    /// leaves the network's own limit unchanged.
    pub max_total_neurons: u64,
}

/// Sensory frames queued for a workspace beyond this are refused, so a
/// device that sends faster than the network steps gets back-pressure instead
/// of unbounded memory growth.
pub const MAX_PENDING_SENSORY_FRAMES: usize = 256;

impl WorkspaceManifest {
    fn summary(&self, status: &crate::engine::EngineStatus, running: bool) -> WorkspaceSummary {
        WorkspaceSummary {
            owner_id: self.user_id.clone(),
            workspace_id: self.workspace_id.clone(),
            network_id: self.workspace_id.clone(),
            name: self.name.clone(),
            running,
            step: status.step,
            sim_time_ms: status.sim_time_ms,
            num_sensory_neurons: status.num_sensory_neurons,
            num_hidden_layers: status.num_hidden_layers,
            num_output_neurons: status.num_output_neurons,
            total_neurons: status.total_neurons,
            desired_aarnn_depth: status.desired_aarnn_depth,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            last_saved_at_ms: self.last_saved_at_ms,
            distributed_node_count: 0,
            distributed_node_ids: Vec::new(),
            distributed_distribution: Vec::new(),
        }
    }
}

/// Longest a control action or save waits for an in-flight step to finish.
const STEP_PAUSE_TIMEOUT: Duration = Duration::from_secs(30);

/// Holds a workspace's `stepping` flag, so the scheduler starts no new step
/// for it until the guard drops.
///
/// The scheduler takes the workspace lease on every tick it steps. Without
/// this pause, a save polling for the lease can lose every race to the next
/// tick and time out while the workspace keeps running: on a slow disk a
/// step plus its autosave holds the lease for nearly the whole tick.
struct StepPause {
    handle: Arc<WorkspaceHandle>,
}

impl StepPause {
    async fn claim(
        handle: &Arc<WorkspaceHandle>,
        timeout: Duration,
        retry: Duration,
    ) -> anyhow::Result<Self> {
        let started = tokio::time::Instant::now();
        loop {
            if handle
                .stepping
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return Ok(Self {
                    handle: handle.clone(),
                });
            }
            if started.elapsed() >= timeout {
                return Err(anyhow!(
                    "timed out waiting for workspace '{}' to finish its current step",
                    handle.key.workspace_id
                ));
            }
            tokio::time::sleep(retry).await;
        }
    }
}

impl Drop for StepPause {
    fn drop(&mut self) {
        self.handle.stepping.store(false, Ordering::SeqCst);
    }
}

/// A workspace lease taken outside the scheduler. Fields drop in order:
/// the lease file unlocks before stepping resumes.
struct WorkspaceLease {
    _lease: FileLease,
    _pause: StepPause,
}

struct WorkspaceHandle {
    key: WorkspaceKey,
    dir: PathBuf,
    manifest: RwLock<WorkspaceManifest>,
    engine: Mutex<RunnerEngine>,
    running: AtomicBool,
    resume_suppressed: AtomicBool,
    stepping: AtomicBool,
    avg_step_time_micros: AtomicU64,
    /// Wall time (ms) of the last manifest write on a non-snapshot step.
    last_manifest_persist_ms: AtomicU64,
    status_cache: RwLock<crate::engine::EngineStatus>,
    activity_cache: RwLock<crate::engine::EngineActivity>,
    /// AER input frames waiting for the scheduler, applied one per step.
    pending_sensory: Mutex<VecDeque<Vec<i8>>>,
}

impl WorkspaceHandle {
    fn take_pending_sensory(&self) -> Option<Vec<i8>> {
        self.pending_sensory
            .lock()
            .ok()
            .and_then(|mut queue| queue.pop_front())
    }

    fn pending_sensory_len(&self) -> usize {
        self.pending_sensory
            .lock()
            .map(|queue| queue.len())
            .unwrap_or(0)
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join(MANIFEST_FILE)
    }

    fn baseline_snapshot_path(&self) -> PathBuf {
        self.dir.join(BASELINE_SNAPSHOT_FILE)
    }

    fn latest_snapshot_path(&self) -> PathBuf {
        self.dir.join(LATEST_SNAPSHOT_FILE)
    }

    fn lease_path(&self) -> PathBuf {
        self.dir.join(WORKSPACE_LEASE_FILE)
    }

    fn avg_step_time_ms(&self) -> f32 {
        self.avg_step_time_micros.load(Ordering::SeqCst) as f32 / 1000.0
    }

    fn record_step_time(&self, elapsed: Duration) {
        let sample_micros = elapsed.as_micros().min(u64::MAX as u128) as u64;
        let current = self.avg_step_time_micros.load(Ordering::SeqCst);
        let next = if current == 0 {
            sample_micros
        } else {
            current.saturating_mul(9) / 10 + sample_micros / 10
        };
        self.avg_step_time_micros.store(next, Ordering::SeqCst);
    }

    async fn detail(&self) -> WorkspaceDetailResponse {
        let manifest = self.manifest.read().await.clone();
        let status = self.status_cache.read().await.clone();
        WorkspaceDetailResponse {
            summary: manifest.summary(&status, self.running.load(Ordering::SeqCst)),
            status,
        }
    }
}

/// Clears `RuntimeManager::autoscaler_in_flight` when an evaluation task
/// ends, including by panic or abort.
struct AutoscalerInFlight(Arc<AtomicBool>);

impl Drop for AutoscalerInFlight {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub struct RuntimeManager {
    config: RuntimeConfig,
    workspaces: RwLock<HashMap<WorkspaceKey, Arc<WorkspaceHandle>>>,
    semaphore: Arc<Semaphore>,
    autoscaler: Arc<dyn RuntimeAutoscaler>,
    /// Written by the autoscaler task, read by status endpoints.
    autoscaler_report: Arc<RwLock<AutoscalerReport>>,
    /// Set while an autoscaler evaluation runs off the scheduler tick, so a
    /// slow Continuum or orchestrator call never stacks evaluations.
    autoscaler_in_flight: Arc<AtomicBool>,
    load_existing_lock: AsyncMutex<()>,
    display_projection_slot: Arc<Semaphore>,
    scheduler_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    last_reconcile_ms: AtomicU64,
    last_autoscaler_ms: AtomicU64,
    #[cfg(feature = "sysinfo")]
    system: tokio::sync::Mutex<sysinfo::System>,
    stop_tx: watch::Sender<bool>,
}

impl RuntimeManager {
    pub async fn new(config: RuntimeConfig) -> anyhow::Result<Arc<Self>> {
        std::fs::create_dir_all(config.root_dir.join("users")).with_context(|| {
            format!(
                "failed to create runtime root '{}'",
                config.root_dir.join("users").display()
            )
        })?;
        std::fs::create_dir_all(config.root_dir.join(COORDINATION_DIR)).with_context(|| {
            format!(
                "failed to create runtime coordination dir '{}'",
                config.root_dir.join(COORDINATION_DIR).display()
            )
        })?;

        let autoscaler: Arc<dyn RuntimeAutoscaler> =
            if let Some(continuum) = config.continuum.clone() {
                Arc::new(ContinuumAutoscaler::new(
                    continuum,
                    config.local_worker_limit.max(1),
                    &config.root_dir,
                    config.orchestrator_addr.clone(),
                ))
            } else {
                Arc::new(NoopAutoscaler {
                    local_worker_limit: config.local_worker_limit.max(1),
                })
            };

        let (stop_tx, stop_rx) = watch::channel(false);
        let manager = Arc::new(Self {
            autoscaler_report: Arc::new(RwLock::new(AutoscalerReport {
                provider: if config.continuum.is_some() {
                    "continuum".to_string()
                } else {
                    "local".to_string()
                },
                enabled: config.continuum.is_some(),
                local_worker_limit: config.local_worker_limit.max(1),
                requested_remote_nodes: 0,
                active_remote_nodes: 0,
                active_remote_host_ids: Vec::new(),
                last_action: None,
                controller_role: None,
                pressure_signals: Vec::new(),
                local_cpu_usage_pct: None,
                local_memory_usage_pct: None,
                local_avg_step_time_ms: None,
                cluster_nodes: None,
                cluster_avg_cpu_usage_pct: None,
                cluster_avg_step_time_ms: None,
                cluster_load_skew: None,
            })),
            autoscaler_in_flight: Arc::new(AtomicBool::new(false)),
            semaphore: Arc::new(Semaphore::new(config.local_worker_limit.max(1))),
            workspaces: RwLock::new(HashMap::new()),
            autoscaler,
            load_existing_lock: AsyncMutex::new(()),
            display_projection_slot: Arc::new(Semaphore::new(1)),
            scheduler_task: Mutex::new(None),
            last_reconcile_ms: AtomicU64::new(0),
            last_autoscaler_ms: AtomicU64::new(0),
            #[cfg(feature = "sysinfo")]
            system: tokio::sync::Mutex::new(sysinfo::System::new()),
            config,
            stop_tx,
        });

        // Do not import persisted neural snapshots before the HTTP listener
        // starts. Shared workspaces can have snapshots hundreds of MB in
        // size, and synchronous engine construction here made the web UI
        // appear unavailable for the entire restore. The scheduler performs
        // the same reconciliation in the background after the manager is
        // returned; workspace APIs also reconcile on demand.
        manager.spawn_scheduler(stop_rx);
        Ok(manager)
    }

    pub fn root_dir(&self) -> &Path {
        &self.config.root_dir
    }

    fn max_loaded_workspaces(&self) -> usize {
        self.config.max_loaded_workspaces.max(1)
    }

    /// Stop the scheduler, then write a final snapshot of every running
    /// workspace. Background autosaves are bounded by
    /// `autosave_min_interval_ms`, so without this a restart could lose up to
    /// that much progress. Each save is bounded by
    /// `NM_RUNTIME_SHUTDOWN_SAVE_TIMEOUT_SECS` (default 20) so a slow
    /// filesystem cannot hold the process past its termination grace period.
    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        let scheduler_task = self
            .scheduler_task
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(task) = scheduler_task {
            let _ = task.await;
        }
        self.flush_running_workspaces().await;
    }

    async fn flush_running_workspaces(&self) {
        let timeout =
            Duration::from_secs(env_u64("NM_RUNTIME_SHUTDOWN_SAVE_TIMEOUT_SECS").unwrap_or(20));
        let handles: Vec<Arc<WorkspaceHandle>> = self
            .workspaces
            .read()
            .await
            .values()
            .filter(|handle| handle.running.load(Ordering::SeqCst))
            .cloned()
            .collect();
        for handle in handles {
            match tokio::time::timeout(timeout, self.save_workspace_handle(handle)).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    nm_err!(
                        "[warn] runtime shutdown: final workspace save failed: {}",
                        err
                    )
                }
                Err(_) => nm_err!(
                    "[warn] runtime shutdown: final workspace save exceeded {:?}",
                    timeout
                ),
            }
        }
    }

    pub async fn runtime_status(&self, user_id: &str) -> anyhow::Result<RuntimeStatusResponse> {
        self.runtime_status_for_users(user_id, [user_id]).await
    }

    pub async fn runtime_status_for_users<I, S>(
        &self,
        user_id: &str,
        user_ids: I,
    ) -> anyhow::Result<RuntimeStatusResponse>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let user = sanitize_segment(user_id, "anonymous");
        let mut visible_users = Vec::new();
        let mut seen_users = HashSet::new();
        for owner in user_ids {
            let owner_id = sanitize_segment(owner.as_ref(), "anonymous");
            if seen_users.insert(owner_id.clone()) {
                visible_users.push(owner_id);
            }
        }
        if visible_users.is_empty() {
            visible_users.push("anonymous".to_string());
        }
        let total_users = visible_users.len();
        let workspaces = self
            .list_workspaces_for_users(visible_users.iter().map(String::as_str))
            .await?;
        let running_workspaces = workspaces
            .iter()
            .filter(|workspace| workspace.running)
            .count();
        let total_workspaces = workspaces.len();

        Ok(RuntimeStatusResponse {
            user_id: user,
            tick_interval_ms: self.config.tick_interval_ms,
            local_worker_limit: self.config.local_worker_limit.max(1),
            total_users,
            total_workspaces,
            running_workspaces,
            autoscaler: self.autoscaler_report.read().await.clone(),
            workspaces,
        })
    }

    pub async fn autoscaler_report(&self) -> AutoscalerReport {
        self.autoscaler_report.read().await.clone()
    }

    pub async fn list_workspaces(&self, user_id: &str) -> anyhow::Result<Vec<WorkspaceSummary>> {
        self.list_workspaces_for_users([user_id]).await
    }

    pub async fn list_workspaces_for_users<I, S>(
        &self,
        user_ids: I,
    ) -> anyhow::Result<Vec<WorkspaceSummary>>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.load_existing_workspaces().await?;
        let mut owner_order = Vec::new();
        let mut owner_filter = HashSet::new();
        for user_id in user_ids {
            let owner_id = sanitize_segment(user_id.as_ref(), "anonymous");
            if owner_filter.insert(owner_id.clone()) {
                owner_order.push(owner_id);
            }
        }
        if owner_order.is_empty() {
            owner_order.push("anonymous".to_string());
            owner_filter.insert("anonymous".to_string());
        }
        let handles = {
            let guard = self.workspaces.read().await;
            guard
                .iter()
                .filter(|(key, _)| owner_filter.contains(&key.user_id))
                .map(|(_, handle)| handle.clone())
                .collect::<Vec<_>>()
        };
        let owner_rank = owner_order
            .iter()
            .enumerate()
            .map(|(idx, owner)| (owner.clone(), idx))
            .collect::<HashMap<_, _>>();

        let mut summaries = Vec::with_capacity(handles.len());
        for handle in handles {
            self.maybe_refresh_workspace_from_disk(&handle).await?;
            let manifest = handle.manifest.read().await.clone();
            let status = handle.status_cache.read().await.clone();
            summaries.push(manifest.summary(&status, handle.running.load(Ordering::SeqCst)));
        }
        summaries.sort_by(|lhs, rhs| {
            owner_rank
                .get(&lhs.owner_id)
                .copied()
                .unwrap_or(usize::MAX)
                .cmp(&owner_rank.get(&rhs.owner_id).copied().unwrap_or(usize::MAX))
                .then(lhs.workspace_id.cmp(&rhs.workspace_id))
        });
        Ok(summaries)
    }

    pub async fn workspace_detail(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        Ok(handle.detail().await)
    }

    pub async fn create_workspace(
        &self,
        user_id: &str,
        req: WorkspaceCreateRequest,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        self.create_workspace_with_limits(user_id, req, WorkspaceLimits::default())
            .await
    }

    /// Create a workspace whose network is bounded by a hosted plan. The
    /// request is refused before anything is persisted when the initial
    /// network already exceeds the plan's neuron cap.
    pub async fn create_workspace_with_limits(
        &self,
        user_id: &str,
        req: WorkspaceCreateRequest,
        limits: WorkspaceLimits,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        let sanitized_user = sanitize_segment(user_id, "anonymous");
        let requested_id = req
            .workspace_id
            .as_deref()
            .map(|id| sanitize_segment(id, "workspace"))
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| generate_workspace_id(req.name.as_deref()));
        let key = WorkspaceKey {
            user_id: sanitized_user.clone(),
            workspace_id: requested_id.clone(),
        };

        {
            let guard = self.workspaces.read().await;
            if guard.contains_key(&key) {
                return Err(anyhow!("workspace '{}' already exists", requested_id));
            }
            if guard.len() >= self.max_loaded_workspaces() {
                return Err(anyhow!(
                    "runtime workspace memory limit reached ({} loaded)",
                    guard.len()
                ));
            }
        }

        let dir = self.workspace_dir(&sanitized_user, &requested_id);
        if dir.exists() {
            return Err(anyhow!(
                "workspace directory '{}' already exists",
                dir.display()
            ));
        }

        // Refuse an oversized hosted brain before allocating it.
        if let Some(config_json) = req.config_json.as_deref() {
            crate::engine::check_config_neuron_cap(config_json, limits.max_total_neurons)?;
        }

        let mut spec = EngineSpec::default();
        if let Some(model) = req.neuron_model.as_deref() {
            spec.neuron_model = model.to_string();
        }
        if let Some(learning_rule) = req.learning_rule.as_deref() {
            spec.learning_rule = learning_rule.to_string();
        }

        let mut engine = RunnerEngine::new(spec)?;
        if let Some(config_json) = req.config_json.as_deref() {
            engine.import_config_json(config_json)?;
        }
        if let Some(snapshot_json) = req.snapshot_json.as_deref() {
            engine.import_snapshot_json(snapshot_json)?;
        }
        engine.apply_neuron_cap(limits.max_total_neurons)?;

        let status = engine.status();
        let activity = engine.activity();
        let snapshot_json = engine.export_snapshot_json()?;
        let created_at_ms = now_ms();
        let manifest = WorkspaceManifest {
            version: 1,
            user_id: sanitized_user.clone(),
            workspace_id: requested_id.clone(),
            name: req.name.unwrap_or_else(|| requested_id.clone()),
            created_at_ms,
            updated_at_ms: created_at_ms,
            last_saved_at_ms: Some(created_at_ms),
            desired_running: req.auto_start.unwrap_or(false),
            autosave_steps: self.config.autosave_steps.max(1),
            engine: engine.spec().clone(),
            peripheral_principals: Vec::new(),
        };

        let handle = Arc::new(WorkspaceHandle {
            key: key.clone(),
            dir,
            manifest: RwLock::new(manifest),
            engine: Mutex::new(engine),
            running: AtomicBool::new(req.auto_start.unwrap_or(false)),
            resume_suppressed: AtomicBool::new(false),
            stepping: AtomicBool::new(false),
            avg_step_time_micros: AtomicU64::new(0),
            last_manifest_persist_ms: AtomicU64::new(0),
            status_cache: RwLock::new(status),
            activity_cache: RwLock::new(activity),
            pending_sensory: Mutex::new(VecDeque::new()),
        });

        self.persist_workspace_files(&handle, &snapshot_json, true)
            .await
            .context("failed to persist new workspace")?;

        self.workspaces.write().await.insert(key, handle.clone());
        Ok(handle.detail().await)
    }

    pub async fn delete_workspace(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<serde_json::Value> {
        let key = WorkspaceKey {
            user_id: sanitize_segment(user_id, "anonymous"),
            workspace_id: sanitize_segment(workspace_id, "workspace"),
        };
        let handle = self
            .workspaces
            .read()
            .await
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow!("workspace '{}' was not found", workspace_id))?;
        {
            let mut manifest = handle.manifest.write().await;
            manifest.desired_running = false;
            manifest.updated_at_ms = now_ms();
        }
        handle.running.store(false, Ordering::SeqCst);
        self.persist_manifest_only(&handle).await?;
        let lease = self
            .acquire_workspace_lease(&handle, Duration::from_secs(5))
            .await?;
        self.workspaces.write().await.remove(&key);
        // The lease is an open, locked file inside the workspace directory.
        // Removing the directory while it is open fails on NFS (the client
        // keeps a silly-renamed .nfs file, so the directory is never empty).
        // Move the workspace out of the namespace under the lease, release
        // it, then remove the moved directory; anything NFS still holds is
        // left in trash, which is not a workspace and is safe to sweep later.
        // These are blocking filesystem calls on (often NFS) storage, and a
        // large workspace takes a while to remove: keep them off the async
        // executor.
        let trash_dir = self.config.root_dir.join("trash");
        let tombstone = trash_dir.join(format!(
            "{}--{}--{}",
            key.user_id,
            key.workspace_id,
            now_ms()
        ));
        let workspace_dir = handle.dir.clone();
        let tombstone_for_move = tombstone.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            std::fs::create_dir_all(&trash_dir)
                .with_context(|| format!("failed to create '{}'", trash_dir.display()))?;
            std::fs::rename(&workspace_dir, &tombstone_for_move)
                .with_context(|| format!("failed to delete '{}'", workspace_dir.display()))
        })
        .await
        .context("workspace delete task failed")??;
        drop(lease);
        let removed = tokio::task::spawn_blocking({
            let tombstone = tombstone.clone();
            move || std::fs::remove_dir_all(&tombstone)
        })
        .await
        .context("workspace removal task failed")?;
        if let Err(err) = removed {
            nm_err!(
                "[warn] deleted workspace left in '{}' for a later sweep: {}",
                tombstone.display(),
                err
            );
        }
        Ok(serde_json::json!({ "ok": true, "workspace_id": workspace_id }))
    }

    pub async fn workspace_snapshot(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<WorkspaceSnapshotResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let workspace_id = handle.key.workspace_id.clone();
        let saved_at_ms = {
            let manifest = handle.manifest.read().await;
            manifest.last_saved_at_ms.or(Some(manifest.updated_at_ms))
        };
        let handle_for_export = handle.clone();
        let (snapshot_json, display_snapshots) = tokio::task::spawn_blocking(move || {
            let engine = handle_for_export
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            Ok::<_, anyhow::Error>((
                engine.export_snapshot_json()?,
                display_snapshots_for_engine(&engine).unwrap_or_default(),
            ))
        })
        .await
        .context("workspace snapshot task failed")??;

        Ok(WorkspaceSnapshotResponse {
            workspace_id,
            saved_at_ms,
            snapshot_json,
            display_snapshots,
        })
    }

    pub async fn workspace_saved_snapshot(
        &self,
        user_id: &str,
        workspace_id: &str,
        if_saved_after_ms: Option<u64>,
    ) -> anyhow::Result<Option<WorkspaceSnapshotResponse>> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let workspace_id = handle.key.workspace_id.clone();
        let saved_at_ms = {
            let manifest = handle.manifest.read().await;
            manifest.last_saved_at_ms.or(Some(manifest.updated_at_ms))
        };

        if let (Some(if_saved_after_ms), Some(saved_at_ms)) = (if_saved_after_ms, saved_at_ms) {
            if saved_at_ms <= if_saved_after_ms {
                return Ok(None);
            }
        }

        let snapshot_path = handle.latest_snapshot_path();
        let snapshot_json = tokio::task::spawn_blocking(move || read_if_exists(&snapshot_path))
            .await
            .context("workspace saved snapshot task failed")??;

        if let Some(snapshot_json) = snapshot_json {
            let display_snapshots = display_snapshots_for_json(&snapshot_json).unwrap_or_default();
            return Ok(Some(WorkspaceSnapshotResponse {
                workspace_id,
                saved_at_ms,
                snapshot_json,
                display_snapshots,
            }));
        }

        self.workspace_snapshot(user_id, workspace_id.as_str())
            .await
            .map(Some)
    }

    /// Build a bounded observer projection from the persisted workspace state.
    /// Rendering is deliberately kept out of the live engine lock. Admission
    /// allows only one temporary snapshot import at a time per web-ui process.
    pub async fn workspace_display_projection(
        &self,
        user_id: &str,
        workspace_id: &str,
        if_saved_after_ms: Option<u64>,
        requested_mode: Option<DisplayMode>,
        requested_max_nodes: usize,
        requested_max_edges: usize,
        region: Option<AxisAlignedBox>,
    ) -> anyhow::Result<Option<WorkspaceDisplayProjection>> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let workspace_id = handle.key.workspace_id.clone();
        let saved_at_ms = {
            let manifest = handle.manifest.read().await;
            manifest.last_saved_at_ms.or(Some(manifest.updated_at_ms))
        };
        if let (Some(if_saved_after_ms), Some(saved_at_ms)) = (if_saved_after_ms, saved_at_ms) {
            if saved_at_ms <= if_saved_after_ms {
                return Ok(None);
            }
        }

        let max_nodes = if requested_max_nodes == 0 {
            512
        } else {
            requested_max_nodes.min(WORKSPACE_DISPLAY_MAX_NODES)
        };
        let max_edges = if requested_max_edges == 0 {
            4096
        } else {
            requested_max_edges.min(WORKSPACE_DISPLAY_MAX_EDGES)
        };
        let permit = self
            .display_projection_slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| anyhow::Error::new(WorkspaceDisplayProjectionBusy))?;
        let snapshot_path = handle.latest_snapshot_path();
        let projection = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let _permit = permit;
            let snapshot_file = open_file_if_exists(&snapshot_path)?
                .ok_or_else(|| anyhow!("workspace snapshot is not available for projection"))?;
            let snapshot_bytes = snapshot_file.metadata()?.len();
            let mut engine = RunnerEngine::new(EngineSpec::default())?;
            engine.import_snapshot_reader(&mut std::io::BufReader::new(snapshot_file))?;
            let status = engine.status();
            let snapshot_json = serde_json::to_string(&serde_json::json!({
                "net": &engine.spec().net,
                "t": status.step,
                "t_ms": status.sim_time_ms,
            }))?;
            let modes: Vec<(&str, DisplayMode)> = match requested_mode {
                Some(DisplayMode::Anatomical) => {
                    vec![("anatomical", DisplayMode::Anatomical)]
                }
                Some(DisplayMode::SyntheticColumns) => {
                    vec![("synthetic_columns", DisplayMode::SyntheticColumns)]
                }
                None => vec![
                    ("synthetic_columns", DisplayMode::SyntheticColumns),
                    ("anatomical", DisplayMode::Anatomical),
                ],
            };
            let mut display_snapshots = BTreeMap::new();
            for (key, mode) in modes {
                let snapshot = engine.display_snapshot_in_region(
                    mode,
                    status.step.saturating_add(1),
                    max_nodes,
                    max_edges,
                    region,
                )?;
                display_snapshots.insert(key.to_owned(), snapshot);
            }
            Ok(WorkspaceDisplayProjection {
                workspace_id,
                saved_at_ms,
                snapshot_bytes,
                snapshot_json,
                display_snapshots,
            })
        })
        .await
        .context("workspace display projection task failed")??;
        Ok(Some(projection))
    }

    pub async fn workspace_activity(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<WorkspaceActivityResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let activity = handle.activity_cache.read().await.clone();
        Ok(WorkspaceActivityResponse {
            workspace_id: handle.key.workspace_id.clone(),
            activity,
        })
    }

    /// Number of sensory neurons a frame for this workspace must address.
    pub async fn workspace_sensory_len(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<usize> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        Ok(handle.status_cache.read().await.num_sensory_neurons)
    }

    /// Queue one sensory frame (one value per sensory neuron, non-zero
    /// spikes). The scheduler applies queued frames one per step, in order;
    /// a stopped workspace applies them when it is started or stepped.
    pub async fn queue_workspace_sensory(
        &self,
        user_id: &str,
        workspace_id: &str,
        frame: Vec<i8>,
    ) -> anyhow::Result<WorkspaceAerInjectResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let status = handle.status_cache.read().await.clone();
        anyhow::ensure!(
            status.num_sensory_neurons > 0,
            "workspace '{}' has no sensory neurons to receive input",
            workspace_id
        );
        anyhow::ensure!(
            frame.len() == status.num_sensory_neurons,
            "frame addresses {} sensory neurons; workspace '{}' has {}",
            frame.len(),
            workspace_id,
            status.num_sensory_neurons
        );
        let accepted_spikes = frame.iter().filter(|value| **value != 0).count();
        let queued_frames = {
            let mut queue = handle
                .pending_sensory
                .lock()
                .map_err(|_| anyhow!("workspace input queue lock poisoned"))?;
            anyhow::ensure!(
                queue.len() < MAX_PENDING_SENSORY_FRAMES,
                "workspace '{}' input queue is full ({} frames); slow down or start the workspace",
                workspace_id,
                MAX_PENDING_SENSORY_FRAMES
            );
            queue.push_back(frame);
            queue.len()
        };
        Ok(WorkspaceAerInjectResponse {
            workspace_id: handle.key.workspace_id.clone(),
            owner_id: handle.key.user_id.clone(),
            accepted_spikes,
            queued_frames,
            num_sensory_neurons: status.num_sensory_neurons,
            step: status.step,
            running: handle.running.load(Ordering::SeqCst),
        })
    }

    /// Output spikes for a polling device: the latest step's output and the
    /// bounded history after `since_step`.
    pub async fn workspace_aer_output(
        &self,
        user_id: &str,
        workspace_id: &str,
        since_step: Option<u64>,
    ) -> anyhow::Result<WorkspaceAerOutputResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let status = handle.status_cache.read().await.clone();
        let activity = handle.activity_cache.read().await.clone();
        let output_history = activity
            .output_history
            .into_iter()
            .filter(|frame| since_step.is_none_or(|since| frame.step > since))
            .collect();
        Ok(WorkspaceAerOutputResponse {
            workspace_id: handle.key.workspace_id.clone(),
            owner_id: handle.key.user_id.clone(),
            step: activity.step,
            sim_time_ms: activity.sim_time_ms,
            running: handle.running.load(Ordering::SeqCst),
            num_output_neurons: status.num_output_neurons,
            output: activity.output,
            output_history,
            pending_input_frames: handle.pending_sensory_len(),
        })
    }

    pub async fn workspace_peripheral_principals(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<WorkspacePeripheralGrantsResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let manifest = handle.manifest.read().await;
        Ok(WorkspacePeripheralGrantsResponse {
            workspace_id: handle.key.workspace_id.clone(),
            owner_id: handle.key.user_id.clone(),
            principals: manifest.peripheral_principals.clone(),
        })
    }

    /// Allow `principal` to send AER input to, and read AER output from, the
    /// owner's workspace. Granting twice is harmless.
    pub async fn grant_workspace_principal(
        &self,
        user_id: &str,
        workspace_id: &str,
        principal: &str,
    ) -> anyhow::Result<WorkspacePeripheralGrantsResponse> {
        let principal = normalize_principal(principal)?;
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        {
            let mut manifest = handle.manifest.write().await;
            if !manifest
                .peripheral_principals
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&principal))
            {
                manifest.peripheral_principals.push(principal);
                manifest.peripheral_principals.sort();
            }
            manifest.updated_at_ms = now_ms();
        }
        self.persist_manifest_only(&handle).await?;
        self.workspace_peripheral_principals(user_id, workspace_id)
            .await
    }

    pub async fn revoke_workspace_principal(
        &self,
        user_id: &str,
        workspace_id: &str,
        principal: &str,
    ) -> anyhow::Result<WorkspacePeripheralGrantsResponse> {
        let principal = normalize_principal(principal)?;
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        {
            let mut manifest = handle.manifest.write().await;
            manifest
                .peripheral_principals
                .retain(|existing| !existing.eq_ignore_ascii_case(&principal));
            manifest.updated_at_ms = now_ms();
        }
        self.persist_manifest_only(&handle).await?;
        self.workspace_peripheral_principals(user_id, workspace_id)
            .await
    }

    /// True when the owner granted `principal` access to the workspace.
    pub async fn workspace_grants_principal(
        &self,
        owner_id: &str,
        workspace_id: &str,
        principal: &str,
    ) -> bool {
        let Ok(principal) = normalize_principal(principal) else {
            return false;
        };
        match self
            .workspace_peripheral_principals(owner_id, workspace_id)
            .await
        {
            Ok(grants) => grants
                .principals
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&principal)),
            Err(_) => false,
        }
    }

    /// Distinct principals the owner granted across all their workspaces.
    pub async fn owner_peripheral_principals(&self, owner_id: &str) -> anyhow::Result<Vec<String>> {
        self.load_existing_workspaces().await?;
        let owner = sanitize_segment(owner_id, "anonymous");
        let handles = {
            let guard = self.workspaces.read().await;
            guard
                .iter()
                .filter(|(key, _)| key.user_id == owner)
                .map(|(_, handle)| handle.clone())
                .collect::<Vec<_>>()
        };
        let mut principals = Vec::new();
        for handle in handles {
            self.maybe_refresh_workspace_from_disk(&handle).await?;
            for principal in handle.manifest.read().await.peripheral_principals.iter() {
                if !principals
                    .iter()
                    .any(|existing: &String| existing.eq_ignore_ascii_case(principal))
                {
                    principals.push(principal.clone());
                }
            }
        }
        principals.sort();
        Ok(principals)
    }

    /// Whether `owner_id` holds a workspace whose network ID is `network_id`
    /// and no other owner does.
    ///
    /// A workspace's network ID is its workspace ID, and two owners may pick
    /// the same ID, so a match is only proof of ownership when it is unique.
    /// Hosted tenancy uses this before letting a tenant read the cluster
    /// network of that ID through the legacy cluster routes. The comparison
    /// is exact: a network ID that differs only in case or punctuation from
    /// the stored workspace ID does not match.
    pub async fn network_owned_exclusively_by(
        &self,
        owner_id: &str,
        network_id: &str,
    ) -> anyhow::Result<bool> {
        let network_id = network_id.trim();
        if network_id.is_empty() {
            return Ok(false);
        }
        self.load_existing_workspaces().await?;
        let owner = sanitize_segment(owner_id, "anonymous");
        let guard = self.workspaces.read().await;
        let mut owned = false;
        for key in guard.keys().filter(|key| key.workspace_id == network_id) {
            if key.user_id != owner {
                return Ok(false);
            }
            owned = true;
        }
        Ok(owned)
    }

    pub async fn workspace_topology(
        &self,
        user_id: &str,
        workspace_id: &str,
        max_nodes: usize,
        max_edges: usize,
    ) -> anyhow::Result<WorkspaceTopologyResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        self.maybe_refresh_workspace_from_disk(&handle).await?;
        let workspace_id = handle.key.workspace_id.clone();
        let handle_for_topology = handle.clone();
        let topology = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let engine = handle_for_topology
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            Ok(engine.topology_snapshot(max_nodes, max_edges))
        })
        .await
        .context("workspace topology task failed")??;
        Ok(WorkspaceTopologyResponse {
            workspace_id,
            topology,
        })
    }

    pub async fn import_workspace_json(
        &self,
        user_id: &str,
        workspace_id: &str,
        req: WorkspaceImportRequest,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        self.import_workspace_json_with_limits(
            user_id,
            workspace_id,
            req,
            WorkspaceLimits::default(),
        )
        .await
    }

    /// Import a config or snapshot, keeping the network within a hosted
    /// plan's neuron cap. A refused import restores the last persisted state.
    pub async fn import_workspace_json_with_limits(
        &self,
        user_id: &str,
        workspace_id: &str,
        req: WorkspaceImportRequest,
        limits: WorkspaceLimits,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        if req.kind != Some(EnginePayloadKind::Snapshot) {
            crate::engine::check_config_neuron_cap(&req.payload_json, limits.max_total_neurons)?;
        }
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        let _lease = self
            .acquire_workspace_lease(&handle, Duration::from_secs(2))
            .await?;
        let handle_for_import = handle.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let mut engine = handle_for_import
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            let previous_spec = engine.spec().clone();
            if let Some(model) = req.neuron_model.as_deref() {
                engine.set_neuron_model_name(model)?;
            }
            if let Some(learning_rule) = req.learning_rule.as_deref() {
                engine.set_learning_rule_name(learning_rule)?;
            }
            engine.import_payload_json(
                &req.payload_json,
                req.kind.unwrap_or(EnginePayloadKind::Auto),
            )?;
            if let Err(err) = engine.apply_neuron_cap(limits.max_total_neurons) {
                *engine = restore_persisted_engine(&handle_for_import, previous_spec)?;
                return Err(err);
            }

            let snapshot_json = engine.export_snapshot_json()?;
            {
                let status = engine.status();
                let activity = engine.activity();
                *handle_for_import.status_cache.blocking_write() = status;
                *handle_for_import.activity_cache.blocking_write() = activity;
            }
            {
                let mut manifest = handle_for_import.manifest.blocking_write();
                manifest.updated_at_ms = now_ms();
                manifest.engine = engine.spec().clone();
                if req.auto_start.unwrap_or(false) {
                    manifest.desired_running = true;
                } else {
                    manifest.desired_running = false;
                }
                manifest.last_saved_at_ms = Some(now_ms());
            }

            handle_for_import
                .running
                .store(req.auto_start.unwrap_or(false), Ordering::SeqCst);
            persist_handle_files(
                &handle_for_import,
                &snapshot_json,
                req.replace_baseline.unwrap_or(false),
            )
        })
        .await
        .context("workspace import task failed")??;

        Ok(handle.detail().await)
    }

    pub async fn control_workspace(
        &self,
        user_id: &str,
        workspace_id: &str,
        action: WorkspaceControlAction,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        match action {
            WorkspaceControlAction::Start => {
                {
                    let mut manifest = handle.manifest.write().await;
                    manifest.desired_running = true;
                    manifest.updated_at_ms = now_ms();
                }
                handle.resume_suppressed.store(false, Ordering::SeqCst);
                handle.running.store(true, Ordering::SeqCst);
                self.persist_manifest_only(&handle).await?;
            }
            WorkspaceControlAction::Stop => {
                {
                    let mut manifest = handle.manifest.write().await;
                    manifest.desired_running = false;
                    manifest.updated_at_ms = now_ms();
                }
                handle.resume_suppressed.store(false, Ordering::SeqCst);
                handle.running.store(false, Ordering::SeqCst);
                self.persist_manifest_only(&handle).await?;
            }
            WorkspaceControlAction::Repeat => {
                let _lease = self
                    .acquire_workspace_lease(&handle, Duration::from_secs(2))
                    .await?;
                let handle_for_reset = handle.clone();
                tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    let baseline_path = handle_for_reset.baseline_snapshot_path();
                    let mut engine = handle_for_reset
                        .engine
                        .lock()
                        .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                    if let Some(baseline_file) = open_file_if_exists(&baseline_path)? {
                        engine
                            .import_snapshot_reader(&mut std::io::BufReader::new(baseline_file))?;
                    } else {
                        engine.reset_from_spec()?;
                    }
                    let snapshot_json = engine.export_snapshot_json()?;
                    *handle_for_reset.status_cache.blocking_write() = engine.status();
                    *handle_for_reset.activity_cache.blocking_write() = engine.activity();
                    {
                        let mut manifest = handle_for_reset.manifest.blocking_write();
                        manifest.desired_running = true;
                        manifest.updated_at_ms = now_ms();
                        manifest.last_saved_at_ms = Some(now_ms());
                        manifest.engine = engine.spec().clone();
                    }
                    handle_for_reset
                        .resume_suppressed
                        .store(false, Ordering::SeqCst);
                    handle_for_reset.running.store(true, Ordering::SeqCst);
                    persist_handle_files(&handle_for_reset, &snapshot_json, false)
                })
                .await
                .context("workspace repeat task failed")??;
            }
            WorkspaceControlAction::Reset => {
                let _lease = self
                    .acquire_workspace_lease(&handle, Duration::from_secs(2))
                    .await?;
                let handle_for_reset = handle.clone();
                tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    let baseline_path = handle_for_reset.baseline_snapshot_path();
                    let mut engine = handle_for_reset
                        .engine
                        .lock()
                        .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                    if let Some(baseline_file) = open_file_if_exists(&baseline_path)? {
                        engine
                            .import_snapshot_reader(&mut std::io::BufReader::new(baseline_file))?;
                    } else {
                        engine.reset_from_spec()?;
                    }
                    let snapshot_json = engine.export_snapshot_json()?;
                    *handle_for_reset.status_cache.blocking_write() = engine.status();
                    *handle_for_reset.activity_cache.blocking_write() = engine.activity();
                    {
                        let mut manifest = handle_for_reset.manifest.blocking_write();
                        manifest.desired_running = false;
                        manifest.updated_at_ms = now_ms();
                        manifest.last_saved_at_ms = Some(now_ms());
                        manifest.engine = engine.spec().clone();
                    }
                    handle_for_reset
                        .resume_suppressed
                        .store(false, Ordering::SeqCst);
                    handle_for_reset.running.store(false, Ordering::SeqCst);
                    persist_handle_files(&handle_for_reset, &snapshot_json, false)
                })
                .await
                .context("workspace reset task failed")??;
            }
            WorkspaceControlAction::New => {
                let _lease = self
                    .acquire_workspace_lease(&handle, Duration::from_secs(2))
                    .await?;
                let handle_for_new = handle.clone();
                tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    let existing = handle_for_new.manifest.blocking_read().clone();
                    let mut spec = existing.engine.clone();
                    let mut fresh_cfg = crate::config::NetworkConfig::default();
                    fresh_cfg.aarnn_layer_depth = existing.engine.net.aarnn_layer_depth;
                    spec.net = fresh_cfg;
                    let engine = RunnerEngine::new(spec)?;
                    let snapshot_json = engine.export_snapshot_json()?;
                    let status = engine.status();
                    let activity = engine.activity();
                    {
                        let mut manifest = handle_for_new.manifest.blocking_write();
                        manifest.desired_running = false;
                        manifest.updated_at_ms = now_ms();
                        manifest.last_saved_at_ms = Some(now_ms());
                        manifest.engine = engine.spec().clone();
                    }
                    *handle_for_new
                        .engine
                        .lock()
                        .map_err(|_| anyhow!("workspace engine lock poisoned"))? = engine;
                    *handle_for_new.status_cache.blocking_write() = status;
                    *handle_for_new.activity_cache.blocking_write() = activity;
                    handle_for_new
                        .resume_suppressed
                        .store(false, Ordering::SeqCst);
                    handle_for_new.running.store(false, Ordering::SeqCst);
                    persist_handle_files(&handle_for_new, &snapshot_json, true)
                })
                .await
                .context("workspace new task failed")??;
            }
            WorkspaceControlAction::Save => {
                self.save_workspace_handle(handle.clone()).await?;
            }
            WorkspaceControlAction::Step => {
                self.step_workspace_once(handle.clone()).await?;
            }
        }
        Ok(handle.detail().await)
    }

    fn spawn_scheduler(self: &Arc<Self>, mut stop_rx: watch::Receiver<bool>) {
        let manager = self.clone();
        let task = tokio::spawn(async move {
            let interval = Duration::from_millis(manager.config.tick_interval_ms.max(1));
            let first_tick = tokio::time::Instant::now()
                + Duration::from_millis(manager.config.initial_reconcile_delay_ms);
            let mut ticker = tokio::time::interval_at(first_tick, interval);
            ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        if let Err(err) = manager.scheduler_tick().await {
                            nm_err!("[warn] runtime scheduler tick failed: {}", err);
                        }
                    }
                }
            }
        });
        if let Ok(mut guard) = self.scheduler_task.lock() {
            *guard = Some(task);
        }
    }

    async fn scheduler_tick(&self) -> anyhow::Result<()> {
        let now = now_ms();
        if now.saturating_sub(self.last_reconcile_ms.load(Ordering::SeqCst))
            >= self.config.reconcile_interval_ms.max(100)
        {
            self.load_existing_workspaces().await?;
            self.last_reconcile_ms.store(now, Ordering::SeqCst);
        }

        let handles = {
            let guard = self.workspaces.read().await;
            guard.values().cloned().collect::<Vec<_>>()
        };
        for handle in &handles {
            self.maybe_refresh_workspace_from_disk(handle).await?;
        }

        let total_users = handles
            .iter()
            .map(|handle| handle.key.user_id.clone())
            .collect::<HashSet<_>>()
            .len();
        let running_handles = handles
            .iter()
            .filter(|handle| handle.running.load(Ordering::SeqCst))
            .cloned()
            .collect::<Vec<_>>();
        let running_workspaces = running_handles.len();
        let step_samples = running_handles
            .iter()
            .map(|handle| handle.avg_step_time_ms())
            .filter(|value| *value > 0.0)
            .collect::<Vec<_>>();
        let local_avg_step_time_ms = if step_samples.is_empty() {
            0.0
        } else {
            step_samples.iter().copied().sum::<f32>() / step_samples.len() as f32
        };

        if now.saturating_sub(self.last_autoscaler_ms.load(Ordering::SeqCst))
            >= self.config.autoscaler_interval_ms.max(250)
            && !self.autoscaler_in_flight.swap(true, Ordering::SeqCst)
        {
            let in_flight = AutoscalerInFlight(self.autoscaler_in_flight.clone());
            #[cfg(feature = "sysinfo")]
            let (local_cpu_usage_pct, local_memory_usage_pct) = {
                let mut system = self.system.lock().await;
                system.refresh_cpu_usage();
                system.refresh_memory();
                let cpu = system.global_cpu_usage();
                let memory = if system.total_memory() > 0 {
                    100.0
                        * (1.0 - (system.available_memory() as f32 / system.total_memory() as f32))
                } else {
                    0.0
                };
                (cpu, memory)
            };
            #[cfg(not(feature = "sysinfo"))]
            let (local_cpu_usage_pct, local_memory_usage_pct) = (0.0, 0.0);

            let metrics = RuntimeMetrics {
                total_users,
                total_workspaces: handles.len(),
                running_workspaces,
                local_worker_limit: self.config.local_worker_limit.max(1),
                local_cpu_usage_pct,
                local_memory_usage_pct,
                local_avg_step_time_ms,
                demand_ratio: running_workspaces as f32
                    / self.config.local_worker_limit.max(1) as f32,
            };

            // Evaluate off the tick: a recruit provisions a host inside one
            // Continuum request (minutes), and awaiting it here stopped every
            // hosted workspace from stepping until it returned.
            self.last_autoscaler_ms.store(now, Ordering::SeqCst);
            let autoscaler = self.autoscaler.clone();
            let report_slot = self.autoscaler_report.clone();
            let local_worker_limit = self.config.local_worker_limit.max(1);
            tokio::spawn(async move {
                let _in_flight = in_flight;
                let report =
                    autoscaler
                        .evaluate(metrics)
                        .await
                        .unwrap_or_else(|err| AutoscalerReport {
                            provider: "runtime-error".to_string(),
                            enabled: false,
                            local_worker_limit,
                            requested_remote_nodes: 0,
                            active_remote_nodes: 0,
                            active_remote_host_ids: Vec::new(),
                            last_action: Some(format!("autoscaler failed: {}", err)),
                            controller_role: None,
                            pressure_signals: Vec::new(),
                            local_cpu_usage_pct: Some(local_cpu_usage_pct),
                            local_memory_usage_pct: Some(local_memory_usage_pct),
                            local_avg_step_time_ms: Some(local_avg_step_time_ms),
                            cluster_nodes: None,
                            cluster_avg_cpu_usage_pct: None,
                            cluster_avg_step_time_ms: None,
                            cluster_load_skew: None,
                        });
                *report_slot.write().await = report;
            });
        }

        for handle in handles {
            if !handle.running.load(Ordering::SeqCst) {
                continue;
            }
            if handle
                .stepping
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                continue;
            }
            let lease = match self.try_acquire_workspace_lease(&handle).await? {
                Some(lease) => lease,
                None => {
                    handle.stepping.store(false, Ordering::SeqCst);
                    continue;
                }
            };

            let permit = match self.semaphore.clone().acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => {
                    handle.stepping.store(false, Ordering::SeqCst);
                    break;
                }
            };
            let handle_for_step = handle.clone();
            let autosave_steps = self.config.autosave_steps.max(1);
            let autosave_min_interval_ms = self.config.autosave_min_interval_ms;
            let manifest_persist_interval_ms = self.config.manifest_persist_interval_ms;
            tokio::spawn(async move {
                let _permit = permit;
                let _lease = lease;
                let handle_for_worker = handle_for_step.clone();
                let result = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                    let step_started = std::time::Instant::now();
                    let mut engine = handle_for_worker
                        .engine
                        .lock()
                        .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                    let sensory = handle_for_worker.take_pending_sensory();
                    engine.step(sensory.as_deref());
                    let activity = engine.activity();
                    let status = engine.status();
                    handle_for_worker.record_step_time(step_started.elapsed());
                    let last_saved_at_ms =
                        handle_for_worker.manifest.blocking_read().last_saved_at_ms;
                    let step_now_ms = now_ms();
                    let should_persist = should_autosave(
                        status.step,
                        autosave_steps,
                        last_saved_at_ms,
                        autosave_min_interval_ms,
                        step_now_ms,
                    );
                    *handle_for_worker.status_cache.blocking_write() = status.clone();
                    *handle_for_worker.activity_cache.blocking_write() = activity;

                    {
                        let mut manifest = handle_for_worker.manifest.blocking_write();
                        manifest.updated_at_ms = now_ms();
                        manifest.engine = engine.spec().clone();
                    }

                    if should_persist {
                        let snapshot_json = engine.export_snapshot_json()?;
                        {
                            let mut manifest = handle_for_worker.manifest.blocking_write();
                            manifest.last_saved_at_ms = Some(now_ms());
                        }
                        persist_handle_files(&handle_for_worker, &snapshot_json, false)?;
                        handle_for_worker
                            .last_manifest_persist_ms
                            .store(step_now_ms, Ordering::Relaxed);
                    } else {
                        let last = handle_for_worker
                            .last_manifest_persist_ms
                            .load(Ordering::Relaxed);
                        if step_now_ms.saturating_sub(last) >= manifest_persist_interval_ms {
                            persist_manifest(&handle_for_worker)?;
                            handle_for_worker
                                .last_manifest_persist_ms
                                .store(step_now_ms, Ordering::Relaxed);
                        }
                    }
                    Ok(())
                })
                .await;

                if let Err(join_err) = result {
                    nm_err!("[warn] runtime workspace step join failed: {}", join_err);
                } else if let Ok(Err(step_err)) = result {
                    nm_err!("[warn] runtime workspace step failed: {}", step_err);
                }
                handle_for_step.stepping.store(false, Ordering::SeqCst);
            });
        }

        Ok(())
    }

    async fn step_workspace_once(&self, handle: Arc<WorkspaceHandle>) -> anyhow::Result<()> {
        let _lease = self
            .acquire_workspace_lease(&handle, Duration::from_secs(2))
            .await?;
        let handle_for_step = handle.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let step_started = std::time::Instant::now();
            let mut engine = handle_for_step
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            let sensory = handle_for_step.take_pending_sensory();
            engine.step(sensory.as_deref());
            let activity = engine.activity();
            let status = engine.status();
            handle_for_step.record_step_time(step_started.elapsed());
            *handle_for_step.status_cache.blocking_write() = status;
            *handle_for_step.activity_cache.blocking_write() = activity;
            {
                let mut manifest = handle_for_step.manifest.blocking_write();
                manifest.updated_at_ms = now_ms();
                manifest.engine = engine.spec().clone();
            }
            let snapshot_json = engine.export_snapshot_json()?;
            {
                let mut manifest = handle_for_step.manifest.blocking_write();
                manifest.last_saved_at_ms = Some(now_ms());
            }
            persist_handle_files(&handle_for_step, &snapshot_json, false)
        })
        .await
        .context("workspace step task failed")??;
        Ok(())
    }

    async fn save_workspace_handle(&self, handle: Arc<WorkspaceHandle>) -> anyhow::Result<()> {
        let _lease = self
            .acquire_workspace_lease(&handle, Duration::from_secs(2))
            .await?;
        let handle_for_save = handle.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let engine = handle_for_save
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            let snapshot_json = engine.export_snapshot_json()?;
            {
                let mut manifest = handle_for_save.manifest.blocking_write();
                manifest.updated_at_ms = now_ms();
                manifest.last_saved_at_ms = Some(now_ms());
                manifest.engine = engine.spec().clone();
            }
            persist_handle_files(&handle_for_save, &snapshot_json, false)
        })
        .await
        .context("workspace save task failed")??;
        Ok(())
    }

    async fn try_acquire_workspace_lease(
        &self,
        handle: &Arc<WorkspaceHandle>,
    ) -> anyhow::Result<Option<FileLease>> {
        let lease_path = handle.lease_path();
        tokio::task::spawn_blocking(move || -> anyhow::Result<Option<FileLease>> {
            try_acquire_lease(&lease_path)
        })
        .await
        .context("workspace lease task failed")?
    }

    /// Take a workspace's lease for a control action or save.
    ///
    /// It first pauses the scheduler for this workspace (see [`StepPause`]),
    /// waiting at most [`STEP_PAUSE_TIMEOUT`] for an in-flight step, so
    /// `timeout` only bounds the wait for another holder of the lease file.
    async fn acquire_workspace_lease(
        &self,
        handle: &Arc<WorkspaceHandle>,
        timeout: Duration,
    ) -> anyhow::Result<WorkspaceLease> {
        let retry = Duration::from_millis(self.config.tick_interval_ms.max(5));
        let pause = StepPause::claim(handle, STEP_PAUSE_TIMEOUT.max(timeout), retry).await?;
        let lease = acquire_lease_with_timeout(handle.lease_path(), timeout, retry).await?;
        Ok(WorkspaceLease {
            _lease: lease,
            _pause: pause,
        })
    }

    async fn maybe_refresh_workspace_from_disk(
        &self,
        handle: &Arc<WorkspaceHandle>,
    ) -> anyhow::Result<()> {
        if handle.stepping.load(Ordering::SeqCst) {
            return Ok(());
        }

        let manifest_path = handle.manifest_path();
        let disk_manifest = tokio::task::spawn_blocking({
            let manifest_path = manifest_path.clone();
            move || -> anyhow::Result<Option<WorkspaceManifest>> {
                let Some(raw) = read_if_exists(&manifest_path)? else {
                    return Ok(None);
                };
                let manifest =
                    serde_json::from_str::<WorkspaceManifest>(&raw).with_context(|| {
                        format!(
                            "failed to parse workspace manifest '{}'",
                            manifest_path.display()
                        )
                    })?;
                Ok(Some(manifest))
            }
        })
        .await
        .context("workspace manifest refresh task failed")??;
        let Some(disk_manifest) = disk_manifest else {
            return Ok(());
        };

        let (current_manifest_snapshot_ms, manifest_changed, memory_updated_at_ms) = {
            let manifest = handle.manifest.read().await;
            (
                manifest
                    .last_saved_at_ms
                    .unwrap_or(manifest.updated_at_ms)
                    .max(manifest.updated_at_ms),
                manifest.updated_at_ms != disk_manifest.updated_at_ms
                    || manifest.last_saved_at_ms != disk_manifest.last_saved_at_ms
                    || manifest.desired_running != disk_manifest.desired_running
                    || manifest.name != disk_manifest.name,
                manifest.updated_at_ms,
            )
        };
        let snapshot_path = handle.latest_snapshot_path();
        let snapshot_mtime = tokio::task::spawn_blocking({
            let snapshot_path = snapshot_path.clone();
            move || file_modified_ms(&snapshot_path)
        })
        .await
        .context("workspace refresh stat task failed")??;

        // The disk manifest was read without holding the manifest lock. If the
        // in-memory manifest changed meanwhile (a device grant, a rename, a
        // start), it is newer than what was read: replacing it would lose
        // that update, and the next persist would write the loss to disk.
        let Some(snapshot_mtime) = snapshot_mtime else {
            let mut manifest = handle.manifest.write().await;
            if manifest.updated_at_ms == memory_updated_at_ms {
                *manifest = disk_manifest.clone();
                handle.running.store(
                    disk_manifest.desired_running
                        && !handle.resume_suppressed.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
            }
            return Ok(());
        };
        if snapshot_mtime <= current_manifest_snapshot_ms && !manifest_changed {
            return Ok(());
        }
        if snapshot_mtime <= current_manifest_snapshot_ms {
            let mut manifest = handle.manifest.write().await;
            if manifest.updated_at_ms == memory_updated_at_ms {
                *manifest = disk_manifest.clone();
                handle.running.store(
                    disk_manifest.desired_running
                        && !handle.resume_suppressed.load(Ordering::SeqCst),
                    Ordering::SeqCst,
                );
            }
            return Ok(());
        }

        let handle_for_refresh = handle.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let snapshot_path = handle_for_refresh.latest_snapshot_path();
            let Some(snapshot_file) = open_file_if_exists(&snapshot_path)? else {
                return Ok(());
            };

            let mut engine = handle_for_refresh
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            engine.import_snapshot_reader(&mut std::io::BufReader::new(snapshot_file))?;
            let status = engine.status();
            let activity = engine.activity();
            *handle_for_refresh.status_cache.blocking_write() = status;
            *handle_for_refresh.activity_cache.blocking_write() = activity;
            {
                let mut manifest = handle_for_refresh.manifest.blocking_write();
                if manifest.updated_at_ms == memory_updated_at_ms {
                    *manifest = disk_manifest.clone();
                    manifest.updated_at_ms = manifest.updated_at_ms.max(snapshot_mtime);
                    handle_for_refresh.running.store(
                        disk_manifest.desired_running
                            && !handle_for_refresh.resume_suppressed.load(Ordering::SeqCst),
                        Ordering::SeqCst,
                    );
                }
                // Either way the snapshot on disk is now the loaded state.
                manifest.last_saved_at_ms = Some(snapshot_mtime);
                manifest.engine = engine.spec().clone();
            }
            Ok(())
        })
        .await
        .context("workspace refresh task failed")??;

        Ok(())
    }

    async fn persist_workspace_files(
        &self,
        handle: &Arc<WorkspaceHandle>,
        snapshot_json: &str,
        write_baseline: bool,
    ) -> anyhow::Result<()> {
        let handle = handle.clone();
        let snapshot_json = snapshot_json.to_string();
        tokio::task::spawn_blocking(move || {
            persist_handle_files(&handle, &snapshot_json, write_baseline)
        })
        .await
        .context("workspace persist task failed")??;
        Ok(())
    }

    async fn persist_manifest_only(&self, handle: &Arc<WorkspaceHandle>) -> anyhow::Result<()> {
        let handle = handle.clone();
        tokio::task::spawn_blocking(move || persist_manifest(&handle))
            .await
            .context("workspace manifest persist task failed")??;
        Ok(())
    }

    async fn workspace_handle(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<Arc<WorkspaceHandle>> {
        let key = WorkspaceKey {
            user_id: sanitize_segment(user_id, "anonymous"),
            workspace_id: sanitize_segment(workspace_id, "workspace"),
        };
        if let Some(handle) = self.workspaces.read().await.get(&key).cloned() {
            return Ok(handle);
        }
        self.load_existing_workspaces().await?;
        self.workspaces
            .read()
            .await
            .get(&key)
            .cloned()
            .ok_or_else(|| anyhow!("workspace '{}' was not found", workspace_id))
    }

    fn workspace_dir(&self, user_id: &str, workspace_id: &str) -> PathBuf {
        self.config
            .root_dir
            .join("users")
            .join(user_id)
            .join("workspaces")
            .join(workspace_id)
    }

    async fn load_existing_workspaces(&self) -> anyhow::Result<()> {
        let _load_guard = self.load_existing_lock.lock().await;
        let users_root = self.config.root_dir.join("users");
        if !users_root.exists() {
            return Ok(());
        }

        // Listing/status endpoints call this reconciler frequently. Reusing
        // existing handles avoids rebuilding and importing every large neural
        // snapshot into a temporary second Runner on every poll.
        let existing = self.workspaces.read().await.clone();
        let max_loaded = self.max_loaded_workspaces();
        let mut loaded = HashMap::new();
        for user_dir in read_dir_paths(&users_root, "runtime user")? {
            let workspaces_root = user_dir.join("workspaces");
            if !workspaces_root.exists() {
                continue;
            }
            for workspace_dir in match read_dir_paths(&workspaces_root, "runtime workspace") {
                Ok(paths) => paths,
                Err(err) => {
                    nm_err!(
                        "[warn] failed reading runtime workspaces dir '{}': {}",
                        workspaces_root.display(),
                        err
                    );
                    continue;
                }
            } {
                match cleanup_stale_atomic_temps(&workspace_dir, Duration::from_secs(600)) {
                    Ok(removed) if removed > 0 => nm_log!(
                        "[runtime] removed {} stale atomic temp files from '{}'",
                        removed,
                        workspace_dir.display()
                    ),
                    Ok(_) => {}
                    Err(err) => nm_err!(
                        "[warn] failed cleaning stale atomic temps in '{}': {}",
                        workspace_dir.display(),
                        err
                    ),
                }
                let manifest_path = workspace_dir.join(MANIFEST_FILE);
                if !manifest_path.exists() {
                    continue;
                }

                let manifest_raw = match std::fs::read_to_string(&manifest_path) {
                    Ok(raw) => raw,
                    Err(err) => {
                        nm_err!(
                            "[warn] failed reading workspace manifest '{}': {}",
                            manifest_path.display(),
                            err
                        );
                        continue;
                    }
                };
                let mut manifest: WorkspaceManifest = match serde_json::from_str(&manifest_raw) {
                    Ok(manifest) => manifest,
                    Err(err) => {
                        nm_err!(
                            "[warn] failed parsing workspace manifest '{}': {}",
                            manifest_path.display(),
                            err
                        );
                        continue;
                    }
                };

                let key = WorkspaceKey {
                    user_id: manifest.user_id.clone(),
                    workspace_id: manifest.workspace_id.clone(),
                };
                if let Some(handle) = existing.get(&key) {
                    loaded.insert(key, handle.clone());
                    continue;
                }
                if loaded.len() >= max_loaded {
                    nm_err!(
                        "[warn] runtime workspace '{}' not loaded: NM_RUNTIME_MAX_LOADED_WORKSPACES={} reached",
                        manifest.workspace_id,
                        max_loaded
                    );
                    continue;
                }
                let latest_snapshot_path = workspace_dir.join(LATEST_SNAPSHOT_FILE);
                let snapshot_path_for_load = latest_snapshot_path.clone();
                let load_result = tokio::task::spawn_blocking(move || {
                    let mut manifest = manifest;
                    let mut engine = RunnerEngine::new(manifest.engine.clone())?;
                    let mut migrated_snapshot_json = None;
                    let mut import_error = None;
                    match open_file_if_exists(&snapshot_path_for_load) {
                        Ok(Some(snapshot_file)) => {
                            let mut snapshot_file = std::io::BufReader::new(snapshot_file);
                            if let Err(err) = engine.import_snapshot_reader(&mut snapshot_file) {
                                import_error = Some(err.to_string());
                            } else if engine.spec().net.deployment != manifest.engine.net.deployment
                            {
                                // Loading a legacy workspace is itself an import. Save
                                // the canonical distributed policy immediately so the
                                // next load does not repeat the migration.
                                manifest.engine = engine.spec().clone();
                                manifest.updated_at_ms = now_ms();
                                manifest.last_saved_at_ms = Some(manifest.updated_at_ms);
                                migrated_snapshot_json = Some(engine.export_snapshot_json()?);
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            import_error = Some(err.to_string());
                        }
                    }
                    let status = engine.status();
                    let activity = engine.activity();
                    Ok::<_, anyhow::Error>((
                        manifest,
                        engine,
                        migrated_snapshot_json,
                        import_error,
                        status,
                        activity,
                    ))
                })
                .await
                .context("runtime workspace snapshot load task failed")?;
                let (manifest, engine, migrated_snapshot_json, import_error, status, activity) =
                    match load_result {
                        Ok(loaded) => loaded,
                        Err(err) => {
                            nm_err!(
                                "[warn] failed constructing runtime engine for '{}': {}",
                                key.workspace_id,
                                err
                            );
                            continue;
                        }
                    };
                if let Some(err) = import_error {
                    nm_err!(
                        "[warn] failed importing latest runtime snapshot '{}': {}",
                        latest_snapshot_path.display(),
                        err
                    );
                }
                let resume_suppressed =
                    !self.config.resume_existing_workspaces && manifest.desired_running;
                let loaded_key = key.clone();
                let handle = Arc::new(WorkspaceHandle {
                    key,
                    dir: workspace_dir.clone(),
                    manifest: RwLock::new(manifest.clone()),
                    engine: Mutex::new(engine),
                    running: AtomicBool::new(manifest.desired_running && !resume_suppressed),
                    resume_suppressed: AtomicBool::new(resume_suppressed),
                    stepping: AtomicBool::new(false),
                    avg_step_time_micros: AtomicU64::new(0),
                    last_manifest_persist_ms: AtomicU64::new(0),
                    status_cache: RwLock::new(status),
                    activity_cache: RwLock::new(activity),
                    pending_sensory: Mutex::new(VecDeque::new()),
                });
                if let Some(snapshot_json) = migrated_snapshot_json {
                    let handle_for_persist = handle.clone();
                    let workspace_id = manifest.workspace_id.clone();
                    tokio::task::spawn_blocking(move || {
                        persist_handle_files(&handle_for_persist, &snapshot_json, false)
                    })
                    .await
                    .context("converted workspace persistence task failed")?
                    .with_context(|| {
                        format!("failed publishing converted workspace '{workspace_id}'")
                    })?;
                }
                loaded.insert(loaded_key, handle);
            }
        }

        let mut guard = self.workspaces.write().await;
        guard.retain(|key, _| loaded.contains_key(key));
        for (key, handle) in loaded {
            guard.entry(key).or_insert(handle);
        }
        Ok(())
    }
}

impl Drop for RuntimeManager {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
    }
}

/// A principal is a Customers username: bounded, without whitespace or path
/// separators.
fn normalize_principal(principal: &str) -> anyhow::Result<String> {
    let principal = principal.trim();
    anyhow::ensure!(!principal.is_empty(), "principal is required");
    anyhow::ensure!(principal.len() <= 128, "principal is too long");
    anyhow::ensure!(
        principal
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '@' | '+')),
        "principal contains unsupported characters"
    );
    Ok(principal.to_string())
}

/// Rebuild a workspace engine from its last persisted snapshot, used when an
/// import has to be rolled back.
fn restore_persisted_engine(
    handle: &WorkspaceHandle,
    spec: EngineSpec,
) -> anyhow::Result<RunnerEngine> {
    let mut engine = RunnerEngine::new(spec)?;
    let latest = handle.latest_snapshot_path();
    let path = if latest.exists() {
        latest
    } else {
        handle.baseline_snapshot_path()
    };
    let file = std::fs::File::open(&path)
        .with_context(|| format!("failed to reopen '{}' for rollback", path.display()))?;
    let mut reader = std::io::BufReader::new(file);
    engine.import_snapshot_reader(&mut reader)?;
    Ok(engine)
}

fn persist_manifest(handle: &WorkspaceHandle) -> anyhow::Result<()> {
    let manifest = handle.manifest.blocking_read().clone();
    let bytes =
        serde_json::to_vec_pretty(&manifest).context("failed to encode workspace manifest")?;
    atomic_write(&handle.manifest_path(), &bytes)
}

fn persist_handle_files(
    handle: &WorkspaceHandle,
    snapshot_json: &str,
    write_baseline: bool,
) -> anyhow::Result<()> {
    std::fs::create_dir_all(&handle.dir)
        .with_context(|| format!("failed to create '{}'", handle.dir.display()))?;
    if write_baseline {
        atomic_write(
            handle.baseline_snapshot_path().as_path(),
            snapshot_json.as_bytes(),
        )?;
    }
    atomic_write(
        handle.latest_snapshot_path().as_path(),
        snapshot_json.as_bytes(),
    )?;
    persist_manifest(handle)?;
    Ok(())
}

#[cfg(test)]
mod autosave_cadence_tests {
    use super::should_autosave;

    #[test]
    fn saves_only_on_the_step_cadence() {
        assert!(!should_autosave(49, 50, None, 0, 1_000));
        assert!(should_autosave(50, 50, None, 0, 1_000));
        assert!(should_autosave(7, 1, None, 0, 1_000));
    }

    #[test]
    fn honours_the_minimum_interval_since_the_last_save() {
        // On the cadence, but only 30 s after the last save with a 300 s floor.
        assert!(!should_autosave(
            100,
            50,
            Some(1_000_000),
            300_000,
            1_030_000
        ));
        // Past the floor.
        assert!(should_autosave(
            150,
            50,
            Some(1_000_000),
            300_000,
            1_300_000
        ));
        // A floor of 0 keeps the step cadence alone.
        assert!(should_autosave(100, 50, Some(1_000_000), 0, 1_000_001));
        // Never saved: save on the cadence.
        assert!(should_autosave(50, 50, None, 300_000, 5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn queued_sensory_frames_reach_the_engine_in_order() {
        let root =
            std::env::temp_dir().join(format!("aarnn-runtime-aer-queue-{:08x}", fastrand::u32(..)));
        let runtime = RuntimeManager::new(RuntimeConfig {
            root_dir: root.clone(),
            initial_reconcile_delay_ms: 0,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap();
        let config = crate::config::NetworkConfig {
            num_sensory_neurons: 4,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 4,
            num_output_neurons: 2,
            ..crate::config::NetworkConfig::default()
        };
        runtime
            .create_workspace(
                "alice",
                WorkspaceCreateRequest {
                    workspace_id: Some("robot".to_string()),
                    config_json: Some(serde_json::to_string(&config).unwrap()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
        runtime
            .queue_workspace_sensory("alice", "robot", vec![1, 0, 1, 0])
            .await
            .unwrap();
        runtime
            .queue_workspace_sensory("alice", "robot", vec![0, 1, 0, 0])
            .await
            .unwrap();
        let handle = runtime.workspace_handle("alice", "robot").await.unwrap();

        runtime.step_workspace_once(handle.clone()).await.unwrap();
        assert_eq!(handle.activity_cache.read().await.sensory, vec![0, 2]);
        runtime.step_workspace_once(handle.clone()).await.unwrap();
        assert_eq!(handle.activity_cache.read().await.sensory, vec![1]);
        runtime.step_workspace_once(handle.clone()).await.unwrap();
        assert!(handle.activity_cache.read().await.sensory.is_empty());
        assert_eq!(handle.pending_sensory_len(), 0);

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn startup_reconciliation_waits_for_service_startup_delay() {
        let root = std::env::temp_dir().join(format!(
            "aarnn-runtime-startup-delay-{:08x}",
            fastrand::u32(..)
        ));
        let initial = RuntimeManager::new(RuntimeConfig {
            root_dir: root.clone(),
            initial_reconcile_delay_ms: 0,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap();
        initial
            .create_workspace(
                "system",
                WorkspaceCreateRequest {
                    workspace_id: Some("neuralmimicry-shared-snn".to_string()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
        initial.shutdown().await;
        drop(initial);

        let resumed = RuntimeManager::new(RuntimeConfig {
            root_dir: root.clone(),
            initial_reconcile_delay_ms: 500,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap();
        assert!(resumed.workspaces.read().await.is_empty());

        // Generous bound: on a loaded CI runner the first reconcile tick and
        // the workspace import can take several seconds (main failed at 3 s
        // on sm00, 1 Dec 2026). The test asserts that reconcile happens after
        // the delay, not how fast the host is.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            if resumed.workspaces.read().await.contains_key(&WorkspaceKey {
                user_id: "system".to_string(),
                workspace_id: "neuralmimicry-shared-snn".to_string(),
            }) {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "scheduler did not reconcile the persisted workspace after its startup delay"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        resumed.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    fn test_autoscaler_config() -> ContinuumAutoscalerConfig {
        ContinuumAutoscalerConfig {
            base_url: "http://127.0.0.1:8080".to_string(),
            bearer_token: None,
            recruit_hosts: vec!["192.168.1.60".to_string()],
            recruit_user: "pbisaacs".to_string(),
            ssh_key_path: Some("/opt/nmc/.nmc/recruit_id_ed25519".to_string()),
            node_type: "kubernetes".to_string(),
            region: Some("eu-west-2".to_string()),
            tenant_id: Some("aarnn-tenant".to_string()),
            tenant_name: Some("AARNN Tenant".to_string()),
            tenant_environment: Some("prod".to_string()),
            recruit_token: Some("recruit-token".to_string()),
            tracey_agent_prefix: default_tracey_agent_prefix(),
            tracey_status_addr: None,
            tracey_auto_discovery: default_tracey_auto_discovery(),
            worker_capacity_per_node: default_worker_capacity_per_node(),
            auto_configure: default_auto_configure(),
            dry_run: default_dry_run(),
            scale_out_load_ratio: default_scale_out_load_ratio(),
            scale_out_cpu_usage_pct: default_scale_out_cpu_usage_pct(),
            scale_out_memory_usage_pct: default_scale_out_memory_usage_pct(),
            scale_out_step_time_ms: default_scale_out_step_time_ms(),
            cluster_cpu_usage_pct: default_cluster_cpu_usage_pct(),
            cluster_step_time_ms: default_cluster_step_time_ms(),
            cluster_load_skew: default_cluster_load_skew(),
            max_recruits_per_tick: default_max_recruits_per_tick(),
            recruit_timeout_secs: default_recruit_timeout_secs(),
        }
    }

    /// A Continuum API that accepts the recruit request and never answers
    /// must not stop the scheduler from stepping hosted workspaces.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_hung_continuum_api_does_not_stop_workspace_stepping() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (accepted_tx, mut accepted_rx) = tokio::sync::mpsc::unbounded_channel();
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                let _ = accepted_tx.send(());
                held.push(socket);
            }
        });

        let mut continuum = test_autoscaler_config();
        continuum.base_url = base_url;
        // Always under pressure, so the first evaluation recruits.
        continuum.scale_out_load_ratio = 0.0;
        let root = std::env::temp_dir().join(format!(
            "aarnn-runtime-hung-autoscaler-{:08x}",
            fastrand::u32(..)
        ));
        let runtime = RuntimeManager::new(RuntimeConfig {
            root_dir: root.clone(),
            tick_interval_ms: 5,
            initial_reconcile_delay_ms: 0,
            autosave_steps: u64::MAX,
            autosave_min_interval_ms: 0,
            continuum: Some(continuum),
            autoscaler_interval_ms: 250,
            orchestrator_addr: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(60), accepted_rx.recv())
            .await
            .expect("the autoscaler never called the Continuum API");

        let config = crate::config::NetworkConfig {
            num_sensory_neurons: 3,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 4,
            num_output_neurons: 2,
            growth_enabled: false,
            use_morphology: false,
            ..crate::config::NetworkConfig::default()
        };
        runtime
            .create_workspace(
                "alice",
                WorkspaceCreateRequest {
                    workspace_id: Some("busy".to_string()),
                    config_json: Some(serde_json::to_string(&config).unwrap()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
        runtime
            .control_workspace("alice", "busy", WorkspaceControlAction::Start)
            .await
            .unwrap();
        let handle = runtime.workspace_handle("alice", "busy").await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while handle.status_cache.read().await.step < 20 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "workspace stopped stepping behind the hung autoscaler (step {})",
                handle.status_cache.read().await.step
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            runtime.autoscaler_in_flight.load(Ordering::SeqCst),
            "the recruit call should still be waiting on the silent API"
        );

        tokio::time::timeout(Duration::from_secs(30), runtime.shutdown())
            .await
            .expect("shutdown must not wait for the hung autoscaler");
        silent.abort();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recruit_payload_includes_tracey_defaults() {
        let autoscaler = ContinuumAutoscaler::new(
            test_autoscaler_config(),
            8,
            Path::new("/tmp/aarnn-runtime-tests"),
            None,
        );

        let payload = autoscaler.build_recruit_payload("192.168.1.60");
        assert_eq!(payload["tracey"]["agent_id"], "aarnn-192-168-1-60");
        assert_eq!(payload["tracey"]["auto_discovery"], true);
        assert!(payload["tracey"]["status_addr"].is_null());
    }

    #[test]
    fn recruit_payload_respects_tracey_overrides() {
        let mut config = test_autoscaler_config();
        config.tracey_agent_prefix = "tenant-edge".to_string();
        config.tracey_status_addr = Some("http://192.168.1.60:48000".to_string());
        config.tracey_auto_discovery = false;
        let autoscaler =
            ContinuumAutoscaler::new(config, 8, Path::new("/tmp/aarnn-runtime-tests"), None);

        let payload = autoscaler.build_recruit_payload("192.168.1.60");
        assert_eq!(payload["tracey"]["agent_id"], "tenant-edge-192-168-1-60");
        assert_eq!(
            payload["tracey"]["status_addr"],
            "http://192.168.1.60:48000"
        );
        assert_eq!(payload["tracey"]["auto_discovery"], false);
    }

    #[test]
    fn clear_stale_cluster_telemetry_error_clears_telemetry_unavailable_message() {
        let mut last_action = Some(
            "cluster telemetry unavailable: failed to connect to orchestrator for autoscaler telemetry"
                .to_string(),
        );

        clear_stale_cluster_telemetry_error(&mut last_action);

        assert_eq!(last_action, None);
    }

    #[test]
    fn clear_stale_cluster_telemetry_error_preserves_non_telemetry_messages() {
        let mut last_action =
            Some("recruited Continuum host '192.168.1.60' due to local load ratio".to_string());

        clear_stale_cluster_telemetry_error(&mut last_action);

        assert_eq!(
            last_action,
            Some("recruited Continuum host '192.168.1.60' due to local load ratio".to_string())
        );
    }
}
