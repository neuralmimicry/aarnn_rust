// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use crate::distributed::proto::{
    StatusRequest, StatusResponse, distributed_neuromorphic_client::DistributedNeuromorphicClient,
};
use crate::engine::{EnginePayloadKind, EngineSpec, RunnerEngine};
use crate::morphology_contract::{AxisAlignedBox, DisplayMode, DisplaySnapshot};
use crate::runtime_api::{
    AutoscalerReport, RuntimeStatusResponse, WorkspaceActivityResponse, WorkspaceAerInjectResponse,
    WorkspaceAerOutputResponse, WorkspaceControlAction, WorkspaceCreateRequest,
    WorkspaceDetailResponse, WorkspaceImportKind, WorkspaceImportOutcome, WorkspaceImportRequest,
    WorkspaceImportStatus, WorkspacePeripheralGrantsResponse, WorkspaceSnapshotResponse,
    WorkspaceSummary, WorkspaceTopologyResponse,
};
use crate::shared_fs::{
    FileLease, acquire_lease_with_timeout, try_acquire_existing_lease, try_acquire_lease,
};
use anyhow::{Context, anyhow};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, RwLock, Semaphore, TryAcquireError, watch};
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
    crate::affinity::process_parallelism().max(1)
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

/// No longer used: plain steps do not write the manifest at all (it is
/// written with autosaves and lifecycle changes). Kept, with
/// `NM_RUNTIME_MANIFEST_PERSIST_INTERVAL_MS`, so existing configs and callers
/// still build.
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

/// Write `path` atomically (temporary file, fsync, rename, fsync the
/// directory) and return the identity of the file written, taken from the
/// temporary file's descriptor: a rename keeps the inode, size and mtime, so
/// no later stat by path (which could see another writer's file) is needed.
fn atomic_write(path: &Path, bytes: &[u8]) -> anyhow::Result<FileIdentity> {
    atomic_write_streamed(path, |out| {
        std::io::Write::write_all(out, bytes)?;
        Ok(())
    })
}

/// [`atomic_write`] of what `write` writes into the (buffered) temporary
/// file: a snapshot serialised as it is written, never held in memory. A
/// failed write removes the temporary file.
fn atomic_write_streamed<F>(path: &Path, write: F) -> anyhow::Result<FileIdentity>
where
    F: FnOnce(&mut std::io::BufWriter<std::fs::File>) -> anyhow::Result<()>,
{
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create parent dir '{}'", parent.display()))?;
    }
    let tmp_path = path.with_extension(format!("tmp-{}", fastrand::u32(..)));
    let written = (|| {
        let file = std::fs::File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file '{}'", tmp_path.display()))?;
        let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
        write(&mut out)
            .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))?;
        out.into_inner()
            .map_err(|error| error.into_error())
            .with_context(|| format!("failed to write temp file '{}'", tmp_path.display()))
    })();
    let file = match written {
        Ok(file) => file,
        Err(error) => {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(error);
        }
    };
    file.sync_all()
        .with_context(|| format!("failed to flush temp file '{}'", tmp_path.display()))?;
    let identity = FileIdentity::of(
        &file
            .metadata()
            .with_context(|| format!("failed to stat temp file '{}'", tmp_path.display()))?,
    );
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
    Ok(identity)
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
        atomic_write(&self.state_path(), &bytes).map(|_| ())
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
    /// Unused; see `manifest_persist_interval_ms_from_env`.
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
            lease_errors_total: 0,
            lease_error: None,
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
    /// Claim without waiting: `None` while a step or another claim holds
    /// the flag. The scheduler's step task owns the claim, so the flag is
    /// reset on every way the task ends (error, panic or abort).
    fn try_claim(handle: &Arc<WorkspaceHandle>) -> Option<Self> {
        handle
            .stepping
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| Self {
                handle: handle.clone(),
            })
    }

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

/// First retry after a failed step lease; it doubles per consecutive
/// failure up to [`LEASE_RETRY_MAX_MS`].
const LEASE_RETRY_BASE_MS: u64 = 50;
const LEASE_RETRY_MAX_MS: u64 = 5_000;

/// Failed attempts to take a workspace's lease for a scheduled step.
///
/// An I/O error on the shared root (NFS `EIO` or `ENOLCK`, a failed
/// `create_dir_all`) skips only this workspace's step and backs it off; the
/// other workspaces keep stepping and this one is retried after the backoff.
/// The fault shows in the workspace summary until a lease attempt succeeds.
#[derive(Default)]
struct LeaseFault {
    consecutive: AtomicU64,
    total: AtomicU64,
    retry_at_ms: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl LeaseFault {
    fn backing_off(&self, now_ms: u64) -> bool {
        now_ms < self.retry_at_ms.load(Ordering::SeqCst)
    }

    /// Count a failure and set its backoff. Returns the consecutive count
    /// and the backoff in milliseconds.
    fn record(&self, now_ms: u64, error: &anyhow::Error) -> (u64, u64) {
        let consecutive = self.consecutive.fetch_add(1, Ordering::SeqCst) + 1;
        self.total.fetch_add(1, Ordering::SeqCst);
        let doublings = consecutive.saturating_sub(1).min(16) as u32;
        let backoff_ms = (LEASE_RETRY_BASE_MS << doublings).min(LEASE_RETRY_MAX_MS);
        self.retry_at_ms
            .store(now_ms.saturating_add(backoff_ms), Ordering::SeqCst);
        *lock_ignoring_poison(&self.last_error) = Some(format!("{error:#}"));
        (consecutive, backoff_ms)
    }

    /// The lease file answered: end the fault. Returns how many consecutive
    /// failures it ended (0 when there was none).
    fn clear(&self) -> u64 {
        let ended = self.consecutive.swap(0, Ordering::SeqCst);
        if ended > 0 {
            self.retry_at_ms.store(0, Ordering::SeqCst);
            *lock_ignoring_poison(&self.last_error) = None;
        }
        ended
    }

    fn annotate(&self, summary: &mut WorkspaceSummary) {
        summary.lease_errors_total = self.total.load(Ordering::SeqCst);
        summary.lease_error = lock_ignoring_poison(&self.last_error).clone();
    }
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
    /// Failed step leases (see [`LeaseFault`]).
    lease_fault: LeaseFault,
    /// The scheduler's dispatch sequence number of this workspace's last
    /// step; the least recently dispatched workspace goes first.
    last_dispatch: AtomicU64,
    /// Writes of this workspace's files and what this process last wrote.
    persist: PersistState,
    status_cache: RwLock<crate::engine::EngineStatus>,
    activity_cache: RwLock<crate::engine::EngineActivity>,
    /// AER input frames waiting for the scheduler, applied one per step.
    pending_sensory: Mutex<VecDeque<Vec<i8>>>,
    /// The orchestrator runs this workspace's network (D7): the cluster's
    /// owners hold its state and the central owner backups save it, so this
    /// process neither steps its own copy nor writes `latest.snapshot.json`
    /// from it (see [`RuntimeManager::refresh_cluster_networks`]).
    cluster_run: AtomicBool,
    /// The cluster-run note has been logged since the flag last changed.
    cluster_run_logged: AtomicBool,
    /// The cluster's networks, checked before every snapshot write (see
    /// [`WorkspaceHandle::write_refusal`]).
    cluster: Arc<ClusterGate>,
    /// Imports being prepared for this workspace, oldest first, with what
    /// they are for (see [`ImportRegistration`]).
    imports: Mutex<Vec<(WorkspaceImportKind, crate::runner::ImportControl)>>,
    /// How the last finished user import ended.
    last_import: Mutex<Option<WorkspaceImportOutcome>>,
    /// Changes whenever the live engine is replaced or reconfigured. An
    /// import records it before it builds and refuses to install over a
    /// newer engine ([`WorkspaceImportConflict`]).
    engine_generation: AtomicU64,
    /// Tests: hold an import between its build and its install.
    #[cfg(test)]
    import_gate: Mutex<Option<Arc<ImportGate>>>,
}

/// Tests: an import notifies `prepared` once built, then waits for `release`.
#[cfg(test)]
#[derive(Default)]
struct ImportGate {
    prepared: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

/// An import registered with its workspace, so its progress shows in the
/// workspace detail and a user import can be cancelled. Dropping it (also on
/// panic or a dropped task) removes the registration.
struct ImportRegistration {
    handle: Arc<WorkspaceHandle>,
    control: crate::runner::ImportControl,
}

impl ImportRegistration {
    /// Register an import of `kind`. A user import cancels older user
    /// imports still being prepared (the newer one replaces the network
    /// anyway); Repeat/Reset baselines and disk refreshes never cancel
    /// anything and are never cancelled by the cancel route.
    fn begin(handle: &Arc<WorkspaceHandle>, kind: WorkspaceImportKind) -> Self {
        let control = crate::runner::ImportControl::new();
        let mut imports = lock_ignoring_poison(&handle.imports);
        if kind == WorkspaceImportKind::User {
            for (other, previous) in imports.iter() {
                if *other == WorkspaceImportKind::User {
                    previous.cancel();
                }
            }
        }
        imports.push((kind, control.clone()));
        Self {
            handle: handle.clone(),
            control,
        }
    }

    fn control(&self) -> &crate::runner::ImportControl {
        &self.control
    }
}

impl Drop for ImportRegistration {
    fn drop(&mut self) {
        lock_ignoring_poison(&self.handle.imports)
            .retain(|(_, control)| !control.ptr_eq(&self.control));
    }
}

impl WorkspaceHandle {
    /// The imports being prepared, newest first.
    fn import_statuses(&self) -> Vec<WorkspaceImportStatus> {
        lock_ignoring_poison(&self.imports)
            .iter()
            .rev()
            .map(|(kind, control)| WorkspaceImportStatus {
                kind: *kind,
                progress: control.progress(),
            })
            .collect()
    }

    /// Cancel the user imports being prepared. Returns whether one was
    /// cancelled before it committed: then the running network is never
    /// replaced by it. Repeat/Reset and disk refreshes are not affected.
    fn cancel_user_imports(&self) -> bool {
        let mut cancelled = false;
        for (kind, control) in lock_ignoring_poison(&self.imports).iter() {
            if *kind == WorkspaceImportKind::User && control.cancel() {
                cancelled = true;
            }
        }
        cancelled
    }

    fn engine_generation(&self) -> u64 {
        self.engine_generation.load(Ordering::SeqCst)
    }

    /// Note that the live engine was replaced or reconfigured; call it with
    /// the engine lock held.
    fn note_engine_changed(&self) {
        self.engine_generation.fetch_add(1, Ordering::SeqCst);
    }

    /// Tests: wait at the import gate, if one is set.
    #[cfg(test)]
    async fn pass_import_gate(&self) {
        let gate = lock_ignoring_poison(&self.import_gate).clone();
        if let Some(gate) = gate {
            gate.prepared.notify_one();
            gate.release.notified().await;
        }
    }

    fn runs_in_cluster(&self) -> bool {
        self.cluster_run.load(Ordering::SeqCst)
    }

    /// Why this process must not write this workspace's snapshot files, if
    /// it must not (checked by every write: creation, controls, imports,
    /// autosaves and migrations).
    fn write_refusal(&self) -> Option<&'static str> {
        if self.runs_in_cluster() {
            return Some("its network runs in the cluster");
        }
        self.cluster.write_refusal(&self.key.workspace_id)
    }

    /// [`Self::write_refusal`] as an error.
    fn ensure_writable(&self) -> anyhow::Result<()> {
        match self.write_refusal() {
            Some(reason) => Err(anyhow!(
                "workspace '{}' is not written here: {reason}",
                self.key.workspace_id
            )),
            None => Ok(()),
        }
    }

    /// A workspace that is not stepped here (paused, or run by the cluster)
    /// drops a given-back GPU manager now instead of at its next step, which
    /// may be hours away: the GPU lease is given back only once every
    /// holder has dropped it.
    fn release_stale_device(&self) {
        if let Ok(mut engine) = self.engine.try_lock() {
            engine.release_stale_device();
        }
    }

    /// Log once per change why this copy's snapshot is not written.
    fn note_not_written(&self, reason: &str) {
        if !self.cluster_run_logged.swap(true, Ordering::SeqCst) {
            nm_log!(
                "[info] runtime workspace '{}' is not written to latest.snapshot.json: {}",
                self.key.workspace_id,
                reason
            );
        }
    }

    /// Log once per change why this copy is not stepped or saved.
    fn note_cluster_run(&self, what: &str) {
        if !self.cluster_run_logged.swap(true, Ordering::SeqCst) {
            nm_log!(
                "[info] runtime workspace '{}' runs in the cluster: its local copy is {} (the cluster's owner backups save it)",
                self.key.workspace_id,
                what
            );
        }
    }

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

    /// Try the workspace lease once on a blocking thread: `None` while
    /// another holder has it.
    async fn try_take_lease(&self) -> anyhow::Result<Option<FileLease>> {
        let lease_path = self.lease_path();
        tokio::task::spawn_blocking(move || try_acquire_lease(&lease_path))
            .await
            .context("workspace lease task failed")?
    }

    fn summary(
        &self,
        manifest: &WorkspaceManifest,
        status: &crate::engine::EngineStatus,
    ) -> WorkspaceSummary {
        let mut summary = manifest.summary(status, self.running.load(Ordering::SeqCst));
        self.lease_fault.annotate(&mut summary);
        summary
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
            summary: self.summary(&manifest, &status),
            status,
            imports: self.import_statuses(),
            last_import: lock_ignoring_poison(&self.last_import).clone(),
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
    workspaces: Arc<RwLock<HashMap<WorkspaceKey, Arc<WorkspaceHandle>>>>,
    semaphore: Arc<Semaphore>,
    /// Memory admission and the one-large-import-at-a-time slot.
    import_admission: Arc<ImportAdmission>,
    autoscaler: Arc<dyn RuntimeAutoscaler>,
    /// Written by the autoscaler task, read by status endpoints.
    autoscaler_report: Arc<RwLock<AutoscalerReport>>,
    /// Set while an autoscaler evaluation runs off the scheduler tick, so a
    /// slow Continuum or orchestrator call never stacks evaluations.
    autoscaler_in_flight: Arc<AtomicBool>,
    load_existing_lock: AsyncMutex<()>,
    display_projection_slot: Arc<Semaphore>,
    scheduler_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// When the reconciler last removed stale atomic-write temporaries.
    last_temp_cleanup_ms: AtomicU64,
    last_autoscaler_ms: AtomicU64,
    /// Counts scheduler dispatches (see `WorkspaceHandle::last_dispatch`).
    dispatch_seq: AtomicU64,
    #[cfg(feature = "sysinfo")]
    system: tokio::sync::Mutex<sysinfo::System>,
    stop_tx: watch::Sender<bool>,
    /// Networks the orchestrator runs (D7, see
    /// [`Self::refresh_cluster_networks`]).
    cluster_networks: Arc<Mutex<ClusterNetworkSet>>,
    /// The same set, as every workspace handle checks it before a write.
    cluster_gate: Arc<ClusterGate>,
}

/// What a workspace needs of the cluster's networks to know whether this
/// process may write its snapshot files (shared by every handle).
#[derive(Debug)]
struct ClusterGate {
    /// An orchestrator is configured: its networks are left to it.
    orchestrator_configured: bool,
    set: Arc<Mutex<ClusterNetworkSet>>,
}

impl ClusterGate {
    /// Whether this runtime leaves the orchestrator's networks to it.
    fn enabled(&self) -> bool {
        self.orchestrator_configured && !step_cluster_networks_locally()
    }

    /// Whether the orchestrator owns `workspace_id`'s network (as far as
    /// is known yet).
    fn owns(&self, workspace_id: &str) -> bool {
        self.enabled()
            && lock_ignoring_poison(&self.set).owns(workspace_id, &released_local_networks())
    }

    /// Why this process must not write `workspace_id`'s snapshot files, if
    /// it must not: the cluster runs its network, or the cluster's networks
    /// are not known yet (any copy may be one of them).
    fn write_refusal(&self, workspace_id: &str) -> Option<&'static str> {
        if !self.enabled() {
            return None;
        }
        let set = lock_ignoring_poison(&self.set);
        if set.owns(workspace_id, &released_local_networks()) {
            Some("its network runs in the cluster")
        } else if !set.decided() {
            Some("the orchestrator has not said yet which networks it runs")
        } else {
            None
        }
    }
}

/// File (under the coordination directory) remembering the networks the
/// orchestrator runs, so a restarted web UI that cannot reach the
/// orchestrator yet still leaves them alone.
const CLUSTER_NETWORKS_FILE: &str = "cluster-networks.json";
/// How often the runtime asks the orchestrator which networks it runs.
const CLUSTER_NETWORKS_REFRESH_MS: u64 = 30_000;

/// From an orchestrator that does not say whether its startup networks are
/// known yet (a release before `startup_networks_known`), an answer that
/// runs no network decides the set only once it has kept giving it this
/// long: a restarting orchestrator answers with an empty registry at first.
const CLUSTER_NETWORKS_EMPTY_CONFIRM_MS: u64 = 120_000;
/// [`ClusterNetworkSet::format`] this release writes. A file without it
/// was written by a release that replaced the ids on every answer (an
/// orchestrator restarting gave it an empty or partial set): its ids are
/// kept, but it decides nothing.
const CLUSTER_NETWORKS_FORMAT: u32 = 2;
/// `NM_RUNTIME_LOCAL_NETWORKS`: comma-separated network ids the operator
/// releases to local stepping, even though the orchestrator ran (or
/// retired) them. The only way a cluster network becomes local again.
const LOCAL_NETWORKS_ENV: &str = "NM_RUNTIME_LOCAL_NETWORKS";

/// What one orchestrator status says about its networks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ClusterView {
    /// Registered, still being built at its start (startup pending), or
    /// backed up (it registers when a worker reports it).
    running: std::collections::BTreeSet<String>,
    retired: std::collections::BTreeSet<String>,
    /// Whether every startup network is registered or pending, so that
    /// `running` names them all (`None`: an orchestrator that predates it).
    startup_networks_known: Option<bool>,
}

/// The networks the orchestrator owns, as this runtime has learnt them,
/// remembered on disk ([`CLUSTER_NETWORKS_FILE`]). Ids only ever join: an
/// orchestrator that restarts reports an empty or partial registry and one
/// that cannot be reached reports nothing, and neither makes a cluster
/// network (the shared brain's included) a local one. Only the operator
/// releases an id ([`LOCAL_NETWORKS_ENV`]).
#[derive(Debug, Default, Serialize, Deserialize)]
struct ClusterNetworkSet {
    /// [`CLUSTER_NETWORKS_FORMAT`]; absent (0) in an older release's file.
    #[serde(default)]
    format: u32,
    ids: std::collections::BTreeSet<String>,
    #[serde(default)]
    retired: std::collections::BTreeSet<String>,
    /// When the set was decided (0: not yet).
    refreshed_at_ms: u64,
    #[serde(skip)]
    refresh_in_flight: bool,
    #[serde(skip)]
    last_attempt_ms: u64,
    /// A refresh failed while nothing is known: logged once.
    #[serde(skip)]
    failed_once: bool,
    /// When an older orchestrator first answered running nothing, while
    /// the set is not decided (see [`CLUSTER_NETWORKS_EMPTY_CONFIRM_MS`]).
    #[serde(skip)]
    empty_since_ms: Option<u64>,
}

impl ClusterNetworkSet {
    /// The set remembered in `bytes` (the file's contents). An older
    /// release's file seeds the ids but leaves the set undecided.
    fn remembered(bytes: &[u8]) -> Self {
        let Ok(mut set) = serde_json::from_slice::<Self>(bytes) else {
            return Self::default();
        };
        if set.format != CLUSTER_NETWORKS_FORMAT {
            if set.refreshed_at_ms > 0 {
                nm_log!(
                    "[info] runtime: {} is from an older release: its {} networks stay the cluster's, and no workspace is stepped until the orchestrator answers",
                    CLUSTER_NETWORKS_FILE,
                    set.ids.len() + set.retired.len()
                );
            }
            set.refreshed_at_ms = 0;
        }
        set.format = CLUSTER_NETWORKS_FORMAT;
        set
    }

    /// Whether this runtime knows which networks the orchestrator owns: it
    /// has answered (now, or before a restart, remembered on disk). Until
    /// then nothing is stepped, so a web UI that starts while the
    /// orchestrator is unreachable or restarting never steps or writes a
    /// cluster network's copy.
    fn decided(&self) -> bool {
        self.refreshed_at_ms > 0
    }

    /// Whether `network_id` is the orchestrator's (never stepped or saved
    /// here), unless the operator released it.
    fn owns(&self, network_id: &str, released: &std::collections::BTreeSet<String>) -> bool {
        (self.ids.contains(network_id) || self.retired.contains(network_id))
            && !released.contains(network_id)
    }

    /// Take in one answer: its ids always join. It decides the set only
    /// when the orchestrator says its startup networks are known, or, from
    /// an older orchestrator, when it runs a network or has run none for
    /// [`CLUSTER_NETWORKS_EMPTY_CONFIRM_MS`]. Returns whether the
    /// remembered set changed.
    fn merge(&mut self, view: ClusterView, now_ms: u64) -> bool {
        // Written from here on in this release's format.
        self.format = CLUSTER_NETWORKS_FORMAT;
        let before = (self.ids.len(), self.retired.len(), self.decided());
        let decides = match view.startup_networks_known {
            Some(known) => {
                self.empty_since_ms = None;
                known
            }
            None if view.running.is_empty() => {
                let since = *self.empty_since_ms.get_or_insert(now_ms);
                now_ms.saturating_sub(since) >= CLUSTER_NETWORKS_EMPTY_CONFIRM_MS
            }
            None => {
                self.empty_since_ms = None;
                true
            }
        };
        self.ids.extend(view.running);
        self.retired.extend(view.retired);
        if decides || self.decided() {
            self.refreshed_at_ms = now_ms.max(1);
        }
        before != (self.ids.len(), self.retired.len(), self.decided())
    }

    /// A refresh failed: an empty run of answers starts again.
    fn refresh_failed(&mut self) {
        self.empty_since_ms = None;
        self.failed_once = true;
    }
}

/// The ids released by the operator ([`LOCAL_NETWORKS_ENV`]).
fn released_local_networks() -> std::collections::BTreeSet<String> {
    std::env::var(LOCAL_NETWORKS_ENV)
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

/// `NM_RUNTIME_STEP_CLUSTER_NETWORKS=1`: step and save the local copy of
/// cluster networks as before D7 (rollback only).
fn step_cluster_networks_locally() -> bool {
    std::env::var("NM_RUNTIME_STEP_CLUSTER_NETWORKS").is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// The networks the orchestrator at `addr` runs, is building and retired.
async fn orchestrator_network_ids(addr: &str) -> anyhow::Result<ClusterView> {
    let endpoint = crate::management::grpc_client_endpoint(&normalize_grpc_addr(addr))
        .map_err(|error| anyhow!(error))
        .context("invalid orchestrator endpoint")?
        .connect_timeout(AUTOSCALER_CONNECT_TIMEOUT)
        .timeout(AUTOSCALER_TELEMETRY_TIMEOUT);
    let mut client = DistributedNeuromorphicClient::connect(endpoint)
        .await
        .context("failed to connect to the orchestrator")?;
    let mut request = Request::new(StatusRequest {});
    // The same token the web UI's own orchestrator calls use.
    if let Some(token) = std::env::var("NM_ORCHESTRATOR_BEARER_TOKEN")
        .ok()
        .or_else(|| std::env::var("NM_MANAGEMENT_BEARER_TOKEN").ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        let token = token
            .strip_prefix("Bearer ")
            .or_else(|| token.strip_prefix("bearer "))
            .unwrap_or(&token)
            .to_owned();
        let metadata = format!("Bearer {token}")
            .parse()
            .map_err(|error| anyhow!("invalid orchestrator bearer token: {error}"))?;
        request.metadata_mut().insert("authorization", metadata);
    }
    let status = client
        .get_system_status(request)
        .await
        .context("failed to query orchestrator status")?
        .into_inner();
    Ok(cluster_network_ids(status))
}

/// The networks a web UI leaves to the orchestrator: those it runs, those
/// it is still building at its start, those it holds owner backups of (a
/// worker reporting one registers it later), and those it retired. A network
/// that only ever registers from a worker's report and has no backup yet is
/// not known until it registers. A retired
/// network's local copy is never stepped or saved either, so it cannot come
/// back from the web UI's workspace file.
fn cluster_network_ids(status: StatusResponse) -> ClusterView {
    let named = |ids: Vec<String>| {
        ids.into_iter()
            .filter(|network_id| !network_id.trim().is_empty())
            .collect::<std::collections::BTreeSet<_>>()
    };
    ClusterView {
        running: named(
            status
                .networks
                .into_iter()
                .map(|network| network.network_id)
                .chain(
                    status
                        .startup_pending
                        .into_iter()
                        .map(|pending| pending.network_id),
                )
                .chain(status.backed_up_networks)
                .collect(),
        ),
        retired: named(status.retired_networks),
        startup_networks_known: status.startup_networks_known,
    }
}

impl RuntimeManager {
    /// Ask the orchestrator which networks it runs, at most every
    /// [`CLUSTER_NETWORKS_REFRESH_MS`], off the scheduler tick. Failures
    /// keep the last known set (also remembered on disk).
    fn refresh_cluster_networks(&self, now: u64) {
        if step_cluster_networks_locally() {
            return;
        }
        let Some(addr) = self
            .config
            .orchestrator_addr
            .as_ref()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        else {
            return;
        };
        {
            let mut set = lock_ignoring_poison(&self.cluster_networks);
            if set.refresh_in_flight
                || now.saturating_sub(set.last_attempt_ms) < CLUSTER_NETWORKS_REFRESH_MS
            {
                return;
            }
            set.refresh_in_flight = true;
            set.last_attempt_ms = now;
        }
        let shared = self.cluster_networks.clone();
        let path = self
            .config
            .root_dir
            .join(COORDINATION_DIR)
            .join(CLUSTER_NETWORKS_FILE);
        tokio::spawn(async move {
            let fetched = orchestrator_network_ids(&addr).await;
            let changed = {
                let mut set = lock_ignoring_poison(&shared);
                set.refresh_in_flight = false;
                match fetched {
                    Ok(view) => set
                        .merge(view, now_ms())
                        .then(|| serde_json::to_vec_pretty(&*set)),
                    Err(error) => {
                        if !set.decided() && !set.failed_once {
                            nm_err!(
                                "[warn] runtime: the orchestrator cannot be reached and no cluster networks are remembered: no workspace is stepped until it answers ({}=1 steps every copy locally)",
                                "NM_RUNTIME_STEP_CLUSTER_NETWORKS"
                            );
                        }
                        set.refresh_failed();
                        nm_err!(
                            "[warn] runtime: orchestrator networks not refreshed (keeping {} known): {:#}",
                            set.ids.len() + set.retired.len(),
                            error
                        );
                        None
                    }
                }
            };
            if let Some(Ok(bytes)) = changed {
                let _ = tokio::task::spawn_blocking(move || atomic_write(&path, &bytes)).await;
            }
        });
    }

    /// Mark the workspaces whose network the orchestrator runs. Returns
    /// whether the set is known (see [`ClusterNetworkSet::decided`]).
    fn apply_cluster_networks(&self, handles: &[Arc<WorkspaceHandle>]) -> bool {
        let enabled = self.cluster_set_enabled();
        let released = released_local_networks();
        let set = lock_ignoring_poison(&self.cluster_networks);
        for handle in handles {
            let cluster_run = enabled && set.owns(&handle.key.workspace_id, &released);
            if handle.cluster_run.swap(cluster_run, Ordering::SeqCst) != cluster_run {
                handle.cluster_run_logged.store(false, Ordering::SeqCst);
                if !cluster_run {
                    nm_log!(
                        "[info] runtime workspace '{}' is stepped and saved locally ({} or the cluster's own rollback switch)",
                        handle.key.workspace_id,
                        LOCAL_NETWORKS_ENV
                    );
                }
            }
        }
        !enabled || set.decided()
    }

    /// Whether this runtime leaves the orchestrator's networks to it.
    fn cluster_set_enabled(&self) -> bool {
        self.cluster_gate.enabled()
    }

    /// Refuse to step or write a copy while the cluster's networks are not
    /// known yet: any copy may be one of the orchestrator's (the shutdown
    /// flush included).
    fn ensure_cluster_networks_known(&self, workspace_id: &str) -> anyhow::Result<()> {
        if self.cluster_set_enabled() && !lock_ignoring_poison(&self.cluster_networks).decided() {
            return Err(anyhow!(
                "workspace '{workspace_id}' is not stepped or written until the orchestrator says which networks it runs"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    fn set_cluster_networks_for_test(&self, ids: &[&str]) {
        let mut set = lock_ignoring_poison(&self.cluster_networks);
        set.ids = ids.iter().map(|id| (*id).to_owned()).collect();
        set.refreshed_at_ms = now_ms();
        set.last_attempt_ms = u64::MAX;
    }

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

        let cluster_networks = Arc::new(Mutex::new(
            std::fs::read(
                config
                    .root_dir
                    .join(COORDINATION_DIR)
                    .join(CLUSTER_NETWORKS_FILE),
            )
            .map(|bytes| ClusterNetworkSet::remembered(&bytes))
            .unwrap_or_default(),
        ));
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
            workspaces: Arc::new(RwLock::new(HashMap::new())),
            import_admission: Arc::new(ImportAdmission::from_env()),
            autoscaler,
            load_existing_lock: AsyncMutex::new(()),
            display_projection_slot: Arc::new(Semaphore::new(1)),
            scheduler_task: Mutex::new(None),
            last_temp_cleanup_ms: AtomicU64::new(0),
            last_autoscaler_ms: AtomicU64::new(0),
            dispatch_seq: AtomicU64::new(0),
            #[cfg(feature = "sysinfo")]
            system: tokio::sync::Mutex::new(sysinfo::System::new()),
            cluster_networks: cluster_networks.clone(),
            cluster_gate: Arc::new(ClusterGate {
                orchestrator_configured: config
                    .orchestrator_addr
                    .as_deref()
                    .is_some_and(|addr| !addr.trim().is_empty()),
                set: cluster_networks,
            }),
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
            summaries.push(handle.summary(&manifest, &status));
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
        if let Some(reason) = self.cluster_gate.write_refusal(&requested_id) {
            return Err(anyhow!(
                "workspace '{requested_id}' is not created here: {reason}"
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
            lease_fault: LeaseFault::default(),
            last_dispatch: AtomicU64::new(0),
            persist: PersistState::default(),
            status_cache: RwLock::new(status),
            activity_cache: RwLock::new(activity),
            pending_sensory: Mutex::new(VecDeque::new()),
            cluster_run: AtomicBool::new(self.cluster_gate.owns(&key.workspace_id)),
            cluster_run_logged: AtomicBool::new(false),
            cluster: self.cluster_gate.clone(),
            imports: Mutex::new(Vec::new()),
            last_import: Mutex::new(None),
            engine_generation: AtomicU64::new(0),
            #[cfg(test)]
            import_gate: Mutex::new(None),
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
        // A cluster network's workspace (the shared brain's, say), or any
        // while the cluster's networks are not known yet, is not deleted
        // here: nothing of it is changed.
        handle.ensure_writable()?;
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
        // Stepping is paused. Stop all writes: wait for one in progress and
        // drop a queued autosave, so nothing recreates the directory after it
        // moves to trash.
        let handle_for_close = handle.clone();
        tokio::task::spawn_blocking(move || handle_for_close.persist.close())
            .await
            .context("workspace close task failed")?;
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
    ///
    /// The import runs as a task of its own ([`WorkspaceImportJob`]): it
    /// builds the new engine without the workspace lease or its engine lock,
    /// then swaps it in and persists it under the lease. This future only
    /// waits for that task, so a dropped request (a client or proxy timeout)
    /// does not throw away a finished build; the workspace detail shows the
    /// import's progress and, once it ends, its outcome (`last_import`).
    pub async fn import_workspace_json_with_limits(
        &self,
        user_id: &str,
        workspace_id: &str,
        req: WorkspaceImportRequest,
        limits: WorkspaceLimits,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        self.import_workspace_json_charged(user_id, workspace_id, req, limits, None)
            .await
    }

    /// [`Self::import_workspace_json_with_limits`], paid for by `charge`.
    /// The import job charges once, when the import commits under the
    /// lease ([`ImportCharge`]), whether or not this request is still
    /// waiting. A cancelled, conflicting, memory-refused or deleted-workspace
    /// import is not charged. A failed charge is [`ImportChargeFailed`] and
    /// installs nothing.
    pub async fn import_workspace_json_charged(
        &self,
        user_id: &str,
        workspace_id: &str,
        mut req: WorkspaceImportRequest,
        limits: WorkspaceLimits,
        charge: Option<Arc<dyn ImportCharge>>,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        if req.kind == Some(EnginePayloadKind::Sonata) {
            // Read and map the circuit on a blocking thread before taking the
            // workspace lease: a large circuit never holds up a running
            // network. Paths are confined to the operator's SONATA root.
            let request = std::mem::take(&mut req.payload_json);
            let converted = tokio::task::spawn_blocking(move || {
                crate::sonata::convert_from_request_json(&request)
            })
            .await
            .context("SONATA conversion task failed")??;
            req.payload_json = converted.snapshot_json;
            req.kind = Some(EnginePayloadKind::Snapshot);
        }
        if req.kind != Some(EnginePayloadKind::Snapshot) {
            crate::engine::check_config_neuron_cap(&req.payload_json, limits.max_total_neurons)?;
        }
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        // Nothing is built for a copy that would never be written.
        handle.ensure_writable()?;
        let job_id = new_import_job_id();
        let job = WorkspaceImportJob {
            handle: handle.clone(),
            workspaces: self.workspaces.clone(),
            admission: self.import_admission.clone(),
            req: Arc::new(req),
            limits,
            retry: Duration::from_millis(self.config.tick_interval_ms.max(5)),
            charge: charge.map(|hook| JobCharge::new(hook, job_id.clone())),
            job_id,
        };
        tokio::spawn(job.run())
            .await
            .context("workspace import task failed")??;
        Ok(handle.detail().await)
    }

    /// Cancel the user imports being prepared for a workspace. Returns
    /// whether one was cancelled; then the running network is never replaced
    /// by it. Returns `false` when there is none or it already committed.
    /// Repeat, Reset and disk refreshes are not cancelled.
    pub async fn cancel_workspace_import(
        &self,
        user_id: &str,
        workspace_id: &str,
    ) -> anyhow::Result<bool> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        Ok(handle.cancel_user_imports())
    }

    /// Repeat or Reset: the baseline snapshot imported into a new engine
    /// without the workspace lease or its engine lock, then installed under
    /// the lease. The baseline is checked again under the lease: if it was
    /// replaced (an import with `replace_baseline`) or the engine changed
    /// while it was built, it is built again from the current file, so the
    /// installed engine is the baseline as it is under the lease.
    async fn reset_to_baseline(
        &self,
        handle: &Arc<WorkspaceHandle>,
        run_after: bool,
    ) -> anyhow::Result<()> {
        const ATTEMPTS: usize = 3;
        let retry = Duration::from_millis(self.config.tick_interval_ms.max(5));
        let registration = ImportRegistration::begin(handle, WorkspaceImportKind::Baseline);
        let control = registration.control().clone();
        for attempt in 1..=ATTEMPTS {
            let generation = handle.engine_generation();
            let baseline_path = handle.baseline_snapshot_path();
            let estimate = {
                let path = baseline_path.clone();
                tokio::task::spawn_blocking(move || estimate_snapshot_file_import_bytes(&path))
                    .await
                    .context("workspace baseline estimate task failed")?
            };
            let permit = match estimate {
                Some(bytes) => {
                    self.import_admission
                        .admit(
                            &format!("baseline of workspace '{}'", handle.key.workspace_id),
                            bytes,
                            &control,
                        )
                        .await?
                }
                None => None,
            };
            let prepared = {
                let handle = handle.clone();
                let control = control.clone();
                tokio::task::spawn_blocking(move || prepare_workspace_baseline(&handle, &control))
                    .await
                    .context("workspace baseline import task failed")??
            };
            let lease = acquire_import_lease(handle, &control, retry).await?;
            let current = {
                let path = baseline_path.clone();
                tokio::task::spawn_blocking(move || FileIdentity::of_path(&path))
                    .await
                    .context("workspace baseline check task failed")??
            };
            let baseline_id = prepared.as_ref().and_then(|(_, id)| *id);
            if current != baseline_id || handle.engine_generation() != generation {
                drop(lease);
                drop_off_lock(prepared.map(|(engine, _)| engine)).await;
                drop(permit);
                if attempt == ATTEMPTS {
                    return Err(WorkspaceImportConflict(format!(
                        "the baseline or the network of workspace '{}' kept changing during Reset/Repeat; try again",
                        handle.key.workspace_id
                    ))
                    .into());
                }
                continue;
            }
            let handle_for_reset = handle.clone();
            let control_for_reset = control.clone();
            let replaced =
                tokio::task::spawn_blocking(move || -> anyhow::Result<Option<RunnerEngine>> {
                    let mut engine = handle_for_reset
                        .engine
                        .lock()
                        .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                    control_for_reset.commit()?;
                    let replaced = match prepared {
                        Some((prepared, _)) => Some(engine.install(prepared)),
                        None => {
                            engine.reset_from_spec()?;
                            None
                        }
                    };
                    handle_for_reset.note_engine_changed();
                    *handle_for_reset.status_cache.blocking_write() = engine.status();
                    *handle_for_reset.activity_cache.blocking_write() = engine.activity();
                    {
                        let mut manifest = handle_for_reset.manifest.blocking_write();
                        manifest.desired_running = run_after;
                        manifest.updated_at_ms = now_ms();
                        manifest.last_saved_at_ms = Some(now_ms());
                        manifest.engine = engine.spec().clone();
                    }
                    handle_for_reset
                        .resume_suppressed
                        .store(false, Ordering::SeqCst);
                    handle_for_reset.running.store(run_after, Ordering::SeqCst);
                    // Written from the engine, held here, as it is serialised.
                    let persisted = persist_handle_files(
                        &handle_for_reset,
                        SnapshotSource::Engine(&engine),
                        false,
                    );
                    drop(engine);
                    persisted.map(|()| replaced)
                })
                .await
                .context("workspace reset task failed")??;
            // Stepping resumes before the replaced network is freed.
            drop(lease);
            drop_off_lock(replaced).await;
            drop(permit);
            return Ok(());
        }
        unreachable!("the last attempt returns")
    }

    pub async fn control_workspace(
        &self,
        user_id: &str,
        workspace_id: &str,
        action: WorkspaceControlAction,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        let handle = self.workspace_handle(user_id, workspace_id).await?;
        if handle.runs_in_cluster()
            && !matches!(
                action,
                WorkspaceControlAction::Start | WorkspaceControlAction::Stop
            )
        {
            // Reset, New, Repeat, Save and Step would only change (and
            // write) this process's unused copy of a cluster network.
            return Err(anyhow!(
                "workspace '{}' runs in the cluster: use the cluster controls ({:?} is refused for the local copy)",
                handle.key.workspace_id,
                action
            ));
        }
        if !matches!(
            action,
            WorkspaceControlAction::Start | WorkspaceControlAction::Stop
        ) {
            self.ensure_cluster_networks_known(&handle.key.workspace_id)?;
        }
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
                // The baseline is built into a new engine before the lease
                // is taken, so the workspace keeps stepping meanwhile.
                self.reset_to_baseline(&handle, true).await?;
            }
            WorkspaceControlAction::Reset => {
                self.reset_to_baseline(&handle, false).await?;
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
                    {
                        let mut live = handle_for_new
                            .engine
                            .lock()
                            .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                        *live = engine;
                        handle_for_new.note_engine_changed();
                    }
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
            // Filesystem work on its own task, at its own pace.
            let maintenance = {
                let manager = manager.clone();
                let mut stop_rx = stop_rx.clone();
                tokio::spawn(async move {
                    let every =
                        Duration::from_millis(manager.config.reconcile_interval_ms.max(100));
                    let mut ticker = tokio::time::interval_at(first_tick, every);
                    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
                    loop {
                        tokio::select! {
                            _ = stop_rx.changed() => {
                                if *stop_rx.borrow() {
                                    break;
                                }
                            }
                            _ = ticker.tick() => manager.maintenance_pass().await,
                        }
                    }
                })
            };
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
            let _ = maintenance.await;
        });
        if let Ok(mut guard) = self.scheduler_task.lock() {
            *guard = Some(task);
        }
    }

    /// Reconcile the workspace directories and pick up files other writers
    /// replaced. It runs on its own task (see [`Self::spawn_scheduler`]) so
    /// that no step dispatch ever waits for the filesystem (an NFS root in
    /// production).
    async fn maintenance_pass(&self) {
        if let Err(err) = self.load_existing_workspaces().await {
            nm_err!("[warn] runtime workspace reconcile failed: {}", err);
        }
        let handles = {
            let guard = self.workspaces.read().await;
            guard.values().cloned().collect::<Vec<_>>()
        };
        for handle in &handles {
            if let Err(err) = self.maybe_refresh_workspace_from_disk(handle).await {
                nm_err!(
                    "[warn] runtime workspace '{}' disk refresh failed: {}",
                    handle.key.workspace_id,
                    err
                );
            }
        }
    }

    /// Dispatch steps and the autoscaler. Reconciling and disk refreshes run
    /// in [`Self::maintenance_pass`] and autosaves in the workspace's
    /// background writer. The tick does no file work and never waits: each
    /// step task takes its own workspace lease on a blocking thread, and a
    /// workspace with no free permit is tried again next tick.
    async fn scheduler_tick(&self) -> anyhow::Result<()> {
        let now = now_ms();
        let handles = {
            let guard = self.workspaces.read().await;
            guard.values().cloned().collect::<Vec<_>>()
        };
        self.refresh_cluster_networks(now);
        let cluster_networks_known = self.apply_cluster_networks(&handles);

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

        // Least recently dispatched first. Permits are never waited for
        // below, so a fixed order would hand every free permit to the same
        // workspaces on every tick.
        let mut handles = handles;
        handles.sort_by_key(|handle| handle.last_dispatch.load(Ordering::SeqCst));
        for handle in handles {
            // Every handle, every pass (paused, run by the cluster, waiting
            // for the cluster view or a lease): a given-back GPU manager is
            // dropped as soon as its engine is free (try-lock, never waits).
            handle.release_stale_device();
            if !handle.running.load(Ordering::SeqCst) {
                continue;
            }
            if !cluster_networks_known {
                continue;
            }
            if handle.runs_in_cluster() {
                handle.note_cluster_run("neither stepped nor written to latest.snapshot.json");
                continue;
            }
            if handle.lease_fault.backing_off(now) {
                continue;
            }
            // Held by the step task and reset when it ends, however it ends.
            let Some(claim) = StepPause::try_claim(&handle) else {
                continue;
            };
            // Never wait for a permit here: a ready workspace must not queue
            // behind another. With every permit in use this workspace is
            // tried again next tick (the claim drops and resets `stepping`).
            let permit = match self.semaphore.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(TryAcquireError::NoPermits) => continue,
                Err(TryAcquireError::Closed) => break,
            };
            handle.last_dispatch.store(
                self.dispatch_seq.fetch_add(1, Ordering::SeqCst) + 1,
                Ordering::SeqCst,
            );
            let handle_for_step = handle.clone();
            let autosave_steps = self.config.autosave_steps.max(1);
            let autosave_min_interval_ms = self.config.autosave_min_interval_ms;
            tokio::spawn(async move {
                // Dropped in reverse order: the lease unlocks, the permit is
                // returned, then the claim lets the next step start.
                let _claim = claim;
                let _permit = permit;
                // The lease is taken here, not in the tick, so lease file
                // I/O (NFS in production) never holds up other workspaces.
                let _lease = match handle_for_step.try_take_lease().await {
                    Ok(lease) => {
                        let ended = handle_for_step.lease_fault.clear();
                        if ended > 0 {
                            nm_log!(
                                "[info] runtime workspace '{}' lease recovered after {} failed attempts",
                                handle_for_step.key.workspace_id,
                                ended
                            );
                        }
                        match lease {
                            Some(lease) => lease,
                            // Another holder (a save or control action).
                            None => return,
                        }
                    }
                    Err(err) => {
                        let (consecutive, backoff_ms) =
                            handle_for_step.lease_fault.record(now_ms(), &err);
                        // 1st, 2nd, 4th, 8th... consecutive failure.
                        if consecutive.is_power_of_two() {
                            nm_err!(
                                "[warn] runtime workspace '{}' step skipped: lease failed ({} in a row, {} in total; retry in {} ms): {:#}",
                                handle_for_step.key.workspace_id,
                                consecutive,
                                handle_for_step.lease_fault.total.load(Ordering::SeqCst),
                                backoff_ms,
                                err
                            );
                        }
                        return;
                    }
                };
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
                    // The cadence counts from the newest autosave handed to the
                    // writer, which may not be on disk yet.
                    let last_saved_at_ms = handle_for_worker
                        .manifest
                        .blocking_read()
                        .last_saved_at_ms
                        .max(Some(
                            handle_for_worker
                                .persist
                                .last_queued_ms
                                .load(Ordering::SeqCst),
                        ))
                        .filter(|ms| *ms > 0);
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

                    // A plain step writes nothing: progress lives in memory and
                    // reaches disk with the next autosave. An autosave only
                    // captures the state here; the workspace's background
                    // writer serialises and writes it while stepping goes on.
                    if should_persist {
                        let snapshot = engine.capture_snapshot();
                        // Ordered against imports and saves while the engine
                        // lock is still held.
                        let generation = handle_for_worker.persist.next_generation();
                        drop(engine);
                        queue_autosave(&handle_for_worker, generation, step_now_ms, snapshot);
                    }
                    Ok(())
                })
                .await;

                if let Err(join_err) = result {
                    nm_err!("[warn] runtime workspace step join failed: {}", join_err);
                } else if let Ok(Err(step_err)) = result {
                    nm_err!("[warn] runtime workspace step failed: {}", step_err);
                }
            });
        }

        Ok(())
    }

    async fn step_workspace_once(&self, handle: Arc<WorkspaceHandle>) -> anyhow::Result<()> {
        if handle.runs_in_cluster() {
            return Err(anyhow!(
                "workspace '{}' runs in the cluster: step it through the cluster controls",
                handle.key.workspace_id
            ));
        }
        self.ensure_cluster_networks_known(&handle.key.workspace_id)?;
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
            {
                let mut manifest = handle_for_step.manifest.blocking_write();
                manifest.last_saved_at_ms = Some(now_ms());
            }
            persist_handle_files(&handle_for_step, SnapshotSource::Engine(&engine), false)
        })
        .await
        .context("workspace step task failed")??;
        Ok(())
    }

    async fn save_workspace_handle(&self, handle: Arc<WorkspaceHandle>) -> anyhow::Result<()> {
        if handle.runs_in_cluster() {
            // Nothing of this process's to save (shutdown flush included).
            handle.note_cluster_run("neither stepped nor written to latest.snapshot.json");
            return Ok(());
        }
        self.ensure_cluster_networks_known(&handle.key.workspace_id)?;
        let _lease = self
            .acquire_workspace_lease(&handle, Duration::from_secs(2))
            .await?;
        let handle_for_save = handle.clone();
        tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
            let engine = handle_for_save
                .engine
                .lock()
                .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
            {
                let mut manifest = handle_for_save.manifest.blocking_write();
                manifest.updated_at_ms = now_ms();
                manifest.last_saved_at_ms = Some(now_ms());
                manifest.engine = engine.spec().clone();
            }
            persist_handle_files(&handle_for_save, SnapshotSource::Engine(&engine), false)
        })
        .await
        .context("workspace save task failed")??;
        Ok(())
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

    /// Pick up files another writer replaced (see
    /// [`refresh_from_disk_blocking`]); all file work runs on a blocking
    /// thread and costs two stats when nothing changed.
    async fn maybe_refresh_workspace_from_disk(
        &self,
        handle: &Arc<WorkspaceHandle>,
    ) -> anyhow::Result<()> {
        if handle.stepping.load(Ordering::SeqCst) {
            return Ok(());
        }
        let memory_updated_at_ms = handle.manifest.read().await.updated_at_ms;
        let handle = handle.clone();
        tokio::task::spawn_blocking(move || {
            refresh_from_disk_blocking(&handle, memory_updated_at_ms)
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

        // Listing/status endpoints call this reconciler frequently. Reusing
        // existing handles avoids rebuilding and importing every large neural
        // snapshot into a temporary second Runner on every poll; a loaded
        // workspace's directory is recognised without rereading its manifest.
        let existing = self.workspaces.read().await.clone();
        let known_dirs: HashMap<PathBuf, WorkspaceKey> = existing
            .iter()
            .map(|(key, handle)| (handle.dir.clone(), key.clone()))
            .collect();
        let now = now_ms();
        let clean_temps = now.saturating_sub(self.last_temp_cleanup_ms.load(Ordering::SeqCst))
            >= STALE_TEMP_CLEANUP_INTERVAL_MS;
        if clean_temps {
            self.last_temp_cleanup_ms.store(now, Ordering::SeqCst);
        }
        // All directory and manifest I/O on a blocking thread.
        let scanned = tokio::task::spawn_blocking(move || {
            scan_workspace_dirs(&users_root, &known_dirs, clean_temps)
        })
        .await
        .context("runtime workspace scan task failed")?;

        let max_loaded = self.max_loaded_workspaces();
        let mut loaded = HashMap::new();
        for found in scanned {
            let (workspace_dir, manifest, manifest_id) = match found {
                ScannedWorkspace::Known(key) => {
                    if let Some(handle) = existing.get(&key) {
                        loaded.insert(key, handle.clone());
                    }
                    continue;
                }
                ScannedWorkspace::New {
                    dir,
                    manifest,
                    manifest_id,
                } => (dir, manifest, manifest_id),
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
                let mut snapshot_id = None;
                match open_file_if_exists(&snapshot_path_for_load) {
                    Ok(Some(snapshot_file)) => {
                        snapshot_id = snapshot_file.metadata().ok().map(|m| FileIdentity::of(&m));
                        let mut snapshot_file = std::io::BufReader::new(snapshot_file);
                        if let Err(err) = engine.import_snapshot_reader(&mut snapshot_file) {
                            import_error = Some(err.to_string());
                        } else if engine.spec().net.deployment != manifest.engine.net.deployment {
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
                    snapshot_id,
                ))
            })
            .await
            .context("runtime workspace snapshot load task failed")?;
            let (
                manifest,
                engine,
                migrated_snapshot_json,
                import_error,
                status,
                activity,
                snapshot_id,
            ) = match load_result {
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
            // Known from the first request on, not from the next scheduler
            // tick: a control or import right after a restart is refused.
            let cluster_run = self.cluster_gate.owns(&key.workspace_id);
            let handle = Arc::new(WorkspaceHandle {
                key,
                dir: workspace_dir.clone(),
                manifest: RwLock::new(manifest.clone()),
                engine: Mutex::new(engine),
                running: AtomicBool::new(manifest.desired_running && !resume_suppressed),
                resume_suppressed: AtomicBool::new(resume_suppressed),
                stepping: AtomicBool::new(false),
                avg_step_time_micros: AtomicU64::new(0),
                lease_fault: LeaseFault::default(),
                last_dispatch: AtomicU64::new(0),
                persist: PersistState::default(),
                status_cache: RwLock::new(status),
                activity_cache: RwLock::new(activity),
                pending_sensory: Mutex::new(VecDeque::new()),
                cluster_run: AtomicBool::new(cluster_run),
                cluster_run_logged: AtomicBool::new(false),
                cluster: self.cluster_gate.clone(),
                imports: Mutex::new(Vec::new()),
                last_import: Mutex::new(None),
                engine_generation: AtomicU64::new(0),
                #[cfg(test)]
                import_gate: Mutex::new(None),
            });
            // The files as loaded are this process's own from now on.
            *lock_ignoring_poison(&handle.persist.own_snapshot) = snapshot_id;
            *lock_ignoring_poison(&handle.persist.own_manifest) = manifest_id;
            let migrated_snapshot_json = match (migrated_snapshot_json, handle.write_refusal()) {
                (Some(_), Some(reason)) => {
                    // Migrated in memory only: the next load repeats it.
                    handle.note_not_written(reason);
                    None
                }
                (migrated, _) => migrated,
            };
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

        let mut guard = self.workspaces.write().await;
        // Drop only workspaces that were loaded when the scan began and are
        // gone from disk: one created while the scan ran is kept.
        guard.retain(|key, _| loaded.contains_key(key) || !existing.contains_key(key));
        for (key, handle) in loaded {
            guard.entry(key).or_insert(handle);
        }
        Ok(())
    }
}

/// How often the reconciler removes stale atomic-write temporaries.
const STALE_TEMP_CLEANUP_INTERVAL_MS: u64 = 600_000;

/// One workspace directory found by [`scan_workspace_dirs`].
enum ScannedWorkspace {
    /// Already loaded (its manifest is still there): not reread.
    Known(WorkspaceKey),
    New {
        dir: PathBuf,
        manifest: WorkspaceManifest,
        manifest_id: Option<FileIdentity>,
    },
}

/// List the workspace directories under `users_root` (blocking I/O). A
/// directory in `known_dirs` is only checked for its manifest; a new one has
/// its manifest read. With `clean_temps`, stale atomic-write temporaries are
/// removed too.
fn scan_workspace_dirs(
    users_root: &Path,
    known_dirs: &HashMap<PathBuf, WorkspaceKey>,
    clean_temps: bool,
) -> Vec<ScannedWorkspace> {
    let mut found = Vec::new();
    if !users_root.exists() {
        return found;
    }
    let user_dirs = match read_dir_paths(users_root, "runtime user") {
        Ok(paths) => paths,
        Err(err) => {
            nm_err!(
                "[warn] failed reading runtime users dir '{}': {}",
                users_root.display(),
                err
            );
            return found;
        }
    };
    for user_dir in user_dirs {
        let workspaces_root = user_dir.join("workspaces");
        if !workspaces_root.exists() {
            continue;
        }
        let workspace_dirs = match read_dir_paths(&workspaces_root, "runtime workspace") {
            Ok(paths) => paths,
            Err(err) => {
                nm_err!(
                    "[warn] failed reading runtime workspaces dir '{}': {}",
                    workspaces_root.display(),
                    err
                );
                continue;
            }
        };
        for workspace_dir in workspace_dirs {
            if clean_temps {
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
            }
            let manifest_path = workspace_dir.join(MANIFEST_FILE);
            if !manifest_path.exists() {
                continue;
            }
            if let Some(key) = known_dirs.get(&workspace_dir) {
                found.push(ScannedWorkspace::Known(key.clone()));
                continue;
            }
            let manifest_id = FileIdentity::of_path(&manifest_path).ok().flatten();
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
            match serde_json::from_str::<WorkspaceManifest>(&manifest_raw) {
                Ok(manifest) => found.push(ScannedWorkspace::New {
                    dir: workspace_dir,
                    manifest,
                    manifest_id,
                }),
                Err(err) => nm_err!(
                    "[warn] failed parsing workspace manifest '{}': {}",
                    manifest_path.display(),
                    err
                ),
            }
        }
    }
    found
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

/// Why a workspace snapshot import was not prepared.
enum PrepareError {
    /// The payload does not import as a snapshot; an `auto` import then
    /// tries it as a config.
    NotASnapshot(anyhow::Error),
    /// The workspace refuses it (unknown model or rule, neuron cap), or the
    /// import was cancelled.
    Refused(anyhow::Error),
}

/// The workspace's network changed (another import, Reset, Repeat, New or a
/// disk refresh) while an import was being built, so the import was not
/// installed over it.
#[derive(Debug)]
pub struct WorkspaceImportConflict(pub String);

impl std::fmt::Display for WorkspaceImportConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for WorkspaceImportConflict {}

/// The workspace was deleted while an import was being built.
#[derive(Debug)]
pub struct WorkspaceDeleted(pub String);

impl std::fmt::Display for WorkspaceDeleted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "workspace '{}' was deleted during the import", self.0)
    }
}

impl std::error::Error for WorkspaceDeleted {}

/// An import refused because the host has no memory for the new engine
/// next to the running one.
#[derive(Debug)]
pub struct ImportMemoryRefused(pub String);

impl std::fmt::Display for ImportMemoryRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImportMemoryRefused {}

/// An import that committed but could not be charged: nothing was
/// installed.
#[derive(Debug)]
pub struct ImportChargeFailed(pub String);

impl std::fmt::Display for ImportChargeFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the import could not be charged: {}", self.0)
    }
}

impl std::error::Error for ImportChargeFailed {}

/// How a workspace import is paid for
/// ([`RuntimeManager::import_workspace_json_charged`]).
///
/// The import job charges at most once, after the import commits under the
/// workspace lease and before anything is installed. So a cancelled,
/// conflicting, memory-refused or deleted-workspace import is never charged,
/// and an import whose request was dropped is charged like any other.
/// `job_id` is unique per import job: use it as the billing request id, so
/// that a repeated call for the same job cannot charge twice.
pub trait ImportCharge: Send + Sync {
    /// Charge import job `job_id`.
    fn charge(&self, job_id: &str) -> futures_util::future::BoxFuture<'static, anyhow::Result<()>>;

    /// Give back the charge of job `job_id`: it committed and was charged,
    /// but did not install (a config that failed to apply).
    fn refund(&self, job_id: &str) -> futures_util::future::BoxFuture<'static, ()>;
}

/// The state of one import job's charge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargeState {
    Uncharged,
    Charged,
    Refunded,
}

/// One import job's charge: made at most once, refunded at most once.
struct JobCharge {
    hook: Arc<dyn ImportCharge>,
    job_id: String,
    state: tokio::sync::Mutex<ChargeState>,
}

impl JobCharge {
    fn new(hook: Arc<dyn ImportCharge>, job_id: String) -> Self {
        Self {
            hook,
            job_id,
            state: tokio::sync::Mutex::new(ChargeState::Uncharged),
        }
    }

    /// Charge the job unless it was charged already.
    async fn charge(&self) -> anyhow::Result<()> {
        let mut state = self.state.lock().await;
        match *state {
            ChargeState::Charged => Ok(()),
            ChargeState::Refunded => Err(anyhow!(
                "import job {} was refunded; it is not charged again",
                self.job_id
            )),
            ChargeState::Uncharged => {
                self.hook
                    .charge(&self.job_id)
                    .await
                    .map_err(|err| ImportChargeFailed(format!("{err:#}")))?;
                *state = ChargeState::Charged;
                Ok(())
            }
        }
    }

    /// Refund the job if it was charged and not refunded yet.
    async fn refund(&self) {
        let mut state = self.state.lock().await;
        if *state == ChargeState::Charged {
            self.hook.refund(&self.job_id).await;
            *state = ChargeState::Refunded;
        }
    }

    async fn charged(&self) -> bool {
        *self.state.lock().await == ChargeState::Charged
    }
}

/// A new import job id, unique across the process and its restarts.
fn new_import_job_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        now_ms(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// An import builds its engine next to the running one, so its memory peak
/// adds to the host's. Imports are admitted against the host's memory
/// headroom, and large ones (at least `NM_IMPORT_LARGE_MB`, default 256 MB
/// estimated) run one at a time per process; the others queue.
struct ImportAdmission {
    large: Arc<Semaphore>,
    large_bytes: u64,
    /// Tests: the headroom to admit against instead of the host's.
    #[cfg(test)]
    headroom_override: Mutex<Option<u64>>,
}

impl ImportAdmission {
    fn from_env() -> Self {
        let large_mb = std::env::var("NM_IMPORT_LARGE_MB")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(256);
        Self {
            large: Arc::new(Semaphore::new(1)),
            large_bytes: large_mb.saturating_mul(1024 * 1024),
            #[cfg(test)]
            headroom_override: Mutex::new(None),
        }
    }

    /// Admit an import whose build needs about `bytes`: wait (cancellably)
    /// for the large-import slot if it is large, then check the memory
    /// headroom. Keep the returned permit until the replaced engine is freed.
    async fn admit(
        &self,
        what: &str,
        bytes: u64,
        control: &crate::runner::ImportControl,
    ) -> anyhow::Result<Option<tokio::sync::OwnedSemaphorePermit>> {
        let permit = if bytes >= self.large_bytes {
            let acquire = self.large.clone().acquire_owned();
            tokio::pin!(acquire);
            loop {
                control.check()?;
                tokio::select! {
                    permit = &mut acquire => break Some(permit.context("import slot closed")?),
                    () = tokio::time::sleep(Duration::from_millis(50)) => {}
                }
            }
        } else {
            None
        };
        self.check_memory(what, bytes)?;
        Ok(permit)
    }

    fn check_memory(&self, what: &str, bytes: u64) -> anyhow::Result<()> {
        #[cfg(test)]
        if let Some(headroom) = *lock_ignoring_poison(&self.headroom_override) {
            if bytes > headroom {
                return Err(ImportMemoryRefused(format!(
                    "{what}: needs ~{} MB but only {} MB of memory headroom remain",
                    bytes >> 20,
                    headroom >> 20
                ))
                .into());
            }
            return Ok(());
        }
        crate::monitor::admit_allocation(what, bytes)
            .map(drop)
            .map_err(|message| ImportMemoryRefused(message).into())
    }
}

/// Memory (bytes) importing a snapshot of `payload_bytes` adds: the decoded
/// snapshot and the new engine at its peak, from the snapshot's metadata.
/// `None` when the payload is not a snapshot (a config import).
fn estimate_snapshot_import_bytes(payload: &[u8]) -> Option<u64> {
    let meta = crate::runner::decode_snapshot_metadata_from_slice(payload).ok()?;
    Some(crate::runner::estimate_runner_memory(&meta, payload.len() as u64).import_peak)
}

/// [`estimate_snapshot_import_bytes`] for a snapshot file (`None` without
/// one), reading its metadata only.
fn estimate_snapshot_file_import_bytes(path: &Path) -> Option<u64> {
    let bytes = std::fs::metadata(path).ok()?.len();
    let meta = crate::runner::decode_snapshot_metadata_from_path(path).ok()?;
    Some(crate::runner::estimate_runner_memory(&meta, bytes).import_peak)
}

/// Free a replaced engine on a blocking thread, after every lock is released.
async fn drop_off_lock(engine: Option<RunnerEngine>) {
    if let Some(engine) = engine {
        let _ = tokio::task::spawn_blocking(move || drop(engine)).await;
    }
}

/// The longest an import waits for the workspace lease after its build:
/// a busy workspace delays the install but does not discard the build.
const IMPORT_LEASE_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest pause between attempts to take the lease for an import.
const IMPORT_LEASE_MAX_BACKOFF: Duration = Duration::from_millis(250);

/// Take the workspace lease to install a built import: retries with backoff
/// for up to [`IMPORT_LEASE_TIMEOUT`], stops when the import is cancelled,
/// and never creates the workspace directory (a workspace deleted meanwhile
/// stays deleted: [`WorkspaceDeleted`]).
async fn acquire_import_lease(
    handle: &Arc<WorkspaceHandle>,
    control: &crate::runner::ImportControl,
    retry: Duration,
) -> anyhow::Result<WorkspaceLease> {
    let started = tokio::time::Instant::now();
    let mut wait = retry;
    loop {
        control.check()?;
        if handle.persist.closed.load(Ordering::SeqCst) {
            return Err(WorkspaceDeleted(handle.key.workspace_id.clone()).into());
        }
        if let Some(pause) = StepPause::try_claim(handle) {
            let path = handle.lease_path();
            let lease = tokio::task::spawn_blocking(move || try_acquire_existing_lease(&path))
                .await
                .context("lease acquisition task failed")?;
            match lease {
                Ok(Some(lease)) => {
                    return Ok(WorkspaceLease {
                        _lease: lease,
                        _pause: pause,
                    });
                }
                Ok(None) => drop(pause),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(WorkspaceDeleted(handle.key.workspace_id.clone()).into());
                }
                Err(err) => {
                    return Err(anyhow!(
                        "failed to acquire lease '{}': {}",
                        handle.lease_path().display(),
                        err
                    ));
                }
            }
        }
        if started.elapsed() >= IMPORT_LEASE_TIMEOUT {
            return Err(anyhow!(
                "timed out after {} s waiting for workspace '{}' to pause for the import",
                IMPORT_LEASE_TIMEOUT.as_secs(),
                handle.key.workspace_id
            ));
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(IMPORT_LEASE_MAX_BACKOFF);
    }
}

/// A workspace import, owning everything it needs so it runs as a task of
/// its own: dropping the request that started it does not stop it (see
/// [`RuntimeManager::import_workspace_json_with_limits`]).
struct WorkspaceImportJob {
    handle: Arc<WorkspaceHandle>,
    workspaces: Arc<RwLock<HashMap<WorkspaceKey, Arc<WorkspaceHandle>>>>,
    admission: Arc<ImportAdmission>,
    req: Arc<WorkspaceImportRequest>,
    limits: WorkspaceLimits,
    retry: Duration,
    job_id: String,
    /// Charged when the import commits ([`ImportCharge`]).
    charge: Option<JobCharge>,
}

impl WorkspaceImportJob {
    async fn run(self) -> anyhow::Result<()> {
        let registration = ImportRegistration::begin(&self.handle, WorkspaceImportKind::User);
        let control = registration.control().clone();
        let result = self.import(&control).await;
        let (outcome, error) = match &result {
            Ok(()) => ("installed", None),
            Err(err) if err.is::<crate::runner::ImportCancelled>() => ("cancelled", None),
            Err(err) => ("failed", Some(format!("{err:#}"))),
        };
        let charged = match &self.charge {
            Some(charge) => charge.charged().await,
            None => false,
        };
        *lock_ignoring_poison(&self.handle.last_import) = Some(WorkspaceImportOutcome {
            result: outcome.to_string(),
            finished_at_ms: now_ms(),
            error,
            job_id: self.job_id.clone(),
            charged,
        });
        drop(registration);
        result
    }

    async fn import(&self, control: &crate::runner::ImportControl) -> anyhow::Result<()> {
        let handle = &self.handle;
        let req = &self.req;
        let limits = self.limits;
        let kind = req.kind.unwrap_or(EnginePayloadKind::Auto);
        // The engine this import replaces: installing over a newer one would
        // lose what changed it (see `WorkspaceImportConflict`).
        let generation = handle.engine_generation();
        let mut permit = None;
        let prepared = if kind == EnginePayloadKind::Config {
            None
        } else {
            let estimate = {
                let req = req.clone();
                tokio::task::spawn_blocking(move || {
                    estimate_snapshot_import_bytes(req.payload_json.as_bytes())
                })
                .await
                .context("workspace import estimate task failed")?
            };
            if let Some(bytes) = estimate {
                permit = self
                    .admission
                    .admit(
                        &format!("import into workspace '{}'", handle.key.workspace_id),
                        bytes,
                        control,
                    )
                    .await?;
            }
            // Built holding neither the workspace lease nor its engine lock:
            // the workspace keeps stepping while a large network rebuilds
            // its anatomy, and a refused, failed or cancelled import leaves
            // the running network untouched. A payload that is not a
            // snapshot (`auto`) imports as a config below, as before.
            let handle = handle.clone();
            let req = req.clone();
            let control = control.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<Option<RunnerEngine>> {
                match prepare_workspace_snapshot(&handle, &req, limits.max_total_neurons, &control)
                {
                    Ok(engine) => Ok(Some(engine)),
                    Err(PrepareError::Refused(err)) => Err(err),
                    Err(PrepareError::NotASnapshot(err)) => {
                        if kind == EnginePayloadKind::Snapshot {
                            Err(err)
                        } else {
                            Ok(None)
                        }
                    }
                }
            })
            .await
            .context("workspace import task failed")??
        };
        #[cfg(test)]
        handle.pass_import_gate().await;

        let lease = acquire_import_lease(handle, control, self.retry).await?;
        let registered = self
            .workspaces
            .read()
            .await
            .get(&handle.key)
            .is_some_and(|current| Arc::ptr_eq(current, handle));
        if !registered || handle.persist.closed.load(Ordering::SeqCst) {
            return Err(WorkspaceDeleted(handle.key.workspace_id.clone()).into());
        }
        // Commit: from here a cancel no longer stops the import, and before
        // here nothing was charged or changed.
        {
            let handle = handle.clone();
            let control = control.clone();
            tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let _engine = handle
                    .engine
                    .lock()
                    .map_err(|_| anyhow!("workspace engine lock poisoned"))?;
                ensure_engine_generation(&handle, generation)?;
                control.commit()?;
                Ok(())
            })
            .await
            .context("workspace import task failed")??;
        }
        // Charged once, still under the lease and before anything is
        // installed: a failed charge installs nothing.
        if let Some(charge) = &self.charge {
            charge.charge().await?;
        }
        let handle_for_import = handle.clone();
        let req = req.clone();
        let installed = tokio::task::spawn_blocking(move || {
            install_workspace_import(&handle_for_import, &req, limits, generation, prepared)
        })
        .await
        .context("workspace import task failed")?;
        if !installed.installed
            && let Some(charge) = &self.charge
        {
            charge.refund().await;
        }
        // Stepping resumes before the replaced network is freed.
        drop(lease);
        drop_off_lock(installed.replaced).await;
        drop(permit);
        installed.result
    }
}

/// What installing a committed import did.
struct ImportInstall {
    /// Whether the workspace now runs the import (even if persisting it
    /// failed): a charged import that did not install is refunded.
    installed: bool,
    /// The engine the import replaced, to free off the lock.
    replaced: Option<RunnerEngine>,
    result: anyhow::Result<()>,
}

/// The workspace's engine is still the one an import started from.
fn ensure_engine_generation(handle: &WorkspaceHandle, generation: u64) -> anyhow::Result<()> {
    if handle.engine_generation() == generation {
        return Ok(());
    }
    Err(WorkspaceImportConflict(format!(
        "workspace '{}' changed during the import (another import, Reset, Repeat, \
         New or a newer snapshot on disk); the import was not installed",
        handle.key.workspace_id
    ))
    .into())
}

/// Install a committed import under the workspace lease: the prepared
/// engine, or the config applied to the running one, then persist it.
fn install_workspace_import(
    handle: &WorkspaceHandle,
    req: &WorkspaceImportRequest,
    limits: WorkspaceLimits,
    generation: u64,
    prepared: Option<RunnerEngine>,
) -> ImportInstall {
    let not_installed = |err: anyhow::Error| ImportInstall {
        installed: false,
        replaced: None,
        result: Err(err),
    };
    let mut engine = match handle.engine.lock() {
        Ok(engine) => engine,
        Err(_) => return not_installed(anyhow!("workspace engine lock poisoned")),
    };
    // The lease kept other installs out since the commit; a change that
    // did not take it still wins.
    if let Err(err) = ensure_engine_generation(handle, generation) {
        return not_installed(err);
    }
    // The cluster's networks may have changed while it was built.
    if let Err(err) = handle.ensure_writable() {
        return not_installed(err);
    }
    let mut replaced = None;
    if let Some(prepared) = prepared {
        replaced = Some(engine.install(prepared));
    } else {
        let previous_spec = engine.spec().clone();
        let applied = (|| -> anyhow::Result<()> {
            if let Some(model) = req.neuron_model.as_deref() {
                engine.set_neuron_model_name(model)?;
            }
            if let Some(learning_rule) = req.learning_rule.as_deref() {
                engine.set_learning_rule_name(learning_rule)?;
            }
            let imported = engine.import_payload_json(&req.payload_json, EnginePayloadKind::Config);
            handle.note_engine_changed();
            imported?;
            if let Err(err) = engine.apply_neuron_cap(limits.max_total_neurons) {
                *engine = restore_persisted_engine(handle, previous_spec)?;
                return Err(err);
            }
            Ok(())
        })();
        if let Err(err) = applied {
            return not_installed(err);
        }
    }
    handle.note_engine_changed();

    let result = (|| -> anyhow::Result<()> {
        {
            let status = engine.status();
            let activity = engine.activity();
            *handle.status_cache.blocking_write() = status;
            *handle.activity_cache.blocking_write() = activity;
        }
        {
            let mut manifest = handle.manifest.blocking_write();
            manifest.updated_at_ms = now_ms();
            manifest.engine = engine.spec().clone();
            manifest.desired_running = req.auto_start.unwrap_or(false);
            manifest.last_saved_at_ms = Some(now_ms());
        }
        handle
            .running
            .store(req.auto_start.unwrap_or(false), Ordering::SeqCst);
        persist_handle_files(
            handle,
            SnapshotSource::Engine(&engine),
            req.replace_baseline.unwrap_or(false),
        )
    })();
    drop(engine);
    ImportInstall {
        installed: true,
        replaced,
        result,
    }
}

/// Import a workspace snapshot into a new engine without holding the
/// workspace lease or its engine lock (the engine settings are read in a
/// moment's lock). The result replaces the running engine under the lease.
fn prepare_workspace_snapshot(
    handle: &WorkspaceHandle,
    req: &WorkspaceImportRequest,
    max_total_neurons: u64,
    control: &crate::runner::ImportControl,
) -> Result<RunnerEngine, PrepareError> {
    let mut spec = handle
        .engine
        .lock()
        .map_err(|_| PrepareError::Refused(anyhow!("workspace engine lock poisoned")))?
        .spec()
        .clone();
    if let Some(model) = req.neuron_model.as_deref() {
        let parsed = crate::sim::NeuronModel::from_str(model).ok_or_else(|| {
            PrepareError::Refused(anyhow!("unsupported neuron model '{}'", model))
        })?;
        spec.neuron_model = parsed.to_str().to_string();
    }
    if let Some(learning_rule) = req.learning_rule.as_deref() {
        let parsed = crate::sim::Learning::from_str(learning_rule).ok_or_else(|| {
            PrepareError::Refused(anyhow!("unsupported learning rule '{}'", learning_rule))
        })?;
        spec.learning_rule = parsed.to_str().to_string();
    }
    let mut engine = RunnerEngine::prepare_snapshot_json(spec, &req.payload_json, control)
        .map_err(|err| {
            if err.is::<crate::runner::ImportCancelled>() {
                PrepareError::Refused(err)
            } else {
                PrepareError::NotASnapshot(err)
            }
        })?;
    engine
        .apply_neuron_cap(max_total_neurons)
        .map_err(PrepareError::Refused)?;
    control
        .check()
        .map_err(|cancelled| PrepareError::Refused(cancelled.into()))?;
    Ok(engine)
}

/// The workspace's baseline snapshot imported into a new engine (with the
/// baseline file's identity) without the workspace lease or its engine lock;
/// `None` without a baseline.
fn prepare_workspace_baseline(
    handle: &WorkspaceHandle,
    control: &crate::runner::ImportControl,
) -> anyhow::Result<Option<(RunnerEngine, Option<FileIdentity>)>> {
    let Some(baseline_file) = open_file_if_exists(&handle.baseline_snapshot_path())? else {
        return Ok(None);
    };
    let id = baseline_file.metadata().ok().map(|m| FileIdentity::of(&m));
    let spec = handle
        .engine
        .lock()
        .map_err(|_| anyhow!("workspace engine lock poisoned"))?
        .spec()
        .clone();
    let prepared = RunnerEngine::prepare_snapshot_reader(
        spec,
        &mut std::io::BufReader::new(baseline_file),
        control,
    )?;
    Ok(Some((prepared, id)))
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

/// One version of a file. [`atomic_write`] replaces a file by renaming a new
/// one over it, which always gives it a new inode, so an equal identity means
/// "the very file this process wrote or loaded". Nothing compares clocks: the
/// NFS server stamps mtimes, each writer stamps its own manifest times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    len: u64,
    modified_ns: i128,
    inode: u64,
}

impl FileIdentity {
    fn of(metadata: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                len: metadata.len(),
                modified_ns: i128::from(metadata.mtime()) * 1_000_000_000
                    + i128::from(metadata.mtime_nsec()),
                inode: metadata.ino(),
            }
        }
        #[cfg(not(unix))]
        {
            let modified_ns = metadata
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos() as i128)
                .unwrap_or(0);
            Self {
                len: metadata.len(),
                modified_ns,
                inode: 0,
            }
        }
    }

    fn of_path(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(metadata) => Ok(Some(Self::of(&metadata))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                Err(error).with_context(|| format!("failed to stat '{}'", path.display()))
            }
        }
    }
}

/// A workspace's file writes. One writer at a time; autosaves are serialised
/// and written by a background task so stepping never waits for them; each
/// captured state carries a generation so an older state never overwrites a
/// newer one; and the identity of the files this process last wrote or
/// loaded tells its own files from another writer's.
#[derive(Default)]
struct PersistState {
    /// Held while writing the files, and while deciding whether the files on
    /// disk are this process's own.
    writer: Mutex<()>,
    /// The newest autosave not written yet (a newer one replaces it):
    /// generation, capture time (ms) and state.
    pending: Mutex<Option<(u64, u64, crate::engine::EngineSnapshot)>>,
    /// Set (with `writer` held) when the workspace is deleted: nothing is
    /// written any more, so a late autosave cannot recreate it.
    closed: AtomicBool,
    /// Capture time (ms) of the newest autosave handed to the writer. The
    /// autosave cadence counts from it; `last_saved_at_ms` in the manifest is
    /// set only once that snapshot is on disk.
    last_queued_ms: AtomicU64,
    /// A background writer runs; changed only with `pending` locked.
    in_flight: AtomicBool,
    /// Generation of the newest captured state (autosave or save).
    generation: AtomicU64,
    /// Generation on disk; changed only with `writer` held.
    written: AtomicU64,
    own_snapshot: Mutex<Option<FileIdentity>>,
    own_manifest: Mutex<Option<FileIdentity>>,
    #[cfg(test)]
    manifest_writes: AtomicU64,
    #[cfg(test)]
    snapshot_writes: AtomicU64,
    /// Tests: hold each background autosave this long before writing.
    #[cfg(test)]
    autosave_delay_ms: AtomicU64,
}

impl PersistState {
    fn next_generation(&self) -> u64 {
        self.generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Stop all further writes (workspace deleted): waits for a write in
    /// progress, drops a queued autosave.
    fn close(&self) {
        let _writer = lock_ignoring_poison(&self.writer);
        self.closed.store(true, Ordering::SeqCst);
        lock_ignoring_poison(&self.pending).take();
    }

    fn own(&self) -> (Option<FileIdentity>, Option<FileIdentity>) {
        (
            *lock_ignoring_poison(&self.own_snapshot),
            *lock_ignoring_poison(&self.own_manifest),
        )
    }
}

fn lock_ignoring_poison<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Write the manifest; the caller holds `persist.writer`.
fn write_manifest_locked(handle: &WorkspaceHandle) -> anyhow::Result<()> {
    if handle.persist.closed.load(Ordering::SeqCst) {
        return Ok(());
    }
    let manifest = handle.manifest.blocking_read().clone();
    let bytes =
        serde_json::to_vec_pretty(&manifest).context("failed to encode workspace manifest")?;
    let identity = atomic_write(&handle.manifest_path(), &bytes)?;
    *lock_ignoring_poison(&handle.persist.own_manifest) = Some(identity);
    #[cfg(test)]
    handle
        .persist
        .manifest_writes
        .fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// What a workspace snapshot file is written from.
#[derive(Clone, Copy)]
enum SnapshotSource<'a> {
    /// Text already in memory.
    Text(&'a str),
    /// The live engine, whose lock the caller holds: serialised from its
    /// state as the file is written (no copy, no text in memory).
    Engine(&'a RunnerEngine),
    /// A captured state (an autosave), serialised as the file is written.
    Captured(&'a crate::engine::EngineSnapshot),
}

impl<'a> From<&'a str> for SnapshotSource<'a> {
    fn from(text: &'a str) -> Self {
        Self::Text(text)
    }
}

impl<'a> From<&'a String> for SnapshotSource<'a> {
    fn from(text: &'a String) -> Self {
        Self::Text(text)
    }
}

impl SnapshotSource<'_> {
    /// The snapshot file's bytes (pretty JSON, as every source wrote it).
    fn write_to(self, out: &mut std::io::BufWriter<std::fs::File>) -> anyhow::Result<()> {
        let style = crate::runner::SnapshotJsonStyle::Pretty;
        match self {
            Self::Text(text) => std::io::Write::write_all(out, text.as_bytes())?,
            Self::Engine(engine) => engine.write_snapshot_json(&mut *out, style)?,
            Self::Captured(snapshot) => snapshot.write_json(&mut *out, style)?,
        }
        Ok(())
    }
}

/// Write the snapshot of `generation` unless a newer one is on disk; the
/// caller holds `persist.writer`. Returns whether it wrote.
fn write_snapshot_locked<'a>(
    handle: &WorkspaceHandle,
    generation: u64,
    snapshot: impl Into<SnapshotSource<'a>>,
    write_baseline: bool,
    create_dir: bool,
) -> anyhow::Result<bool> {
    let snapshot = snapshot.into();
    if handle.persist.closed.load(Ordering::SeqCst)
        || generation <= handle.persist.written.load(Ordering::SeqCst)
    {
        return Ok(false);
    }
    if let Some(reason) = handle.write_refusal() {
        // The local copy may not be the network's state: never overwrite
        // the canonical file (or the baseline) with it (D7). Every write
        // passes here, so none of them is missed.
        handle.note_not_written(reason);
        return Ok(false);
    }
    // Only creation makes the directory: a background autosave must never
    // recreate a workspace that is being deleted.
    if create_dir {
        std::fs::create_dir_all(&handle.dir)
            .with_context(|| format!("failed to create '{}'", handle.dir.display()))?;
    }
    if write_baseline {
        atomic_write_streamed(handle.baseline_snapshot_path().as_path(), |out| {
            snapshot.write_to(out)
        })?;
    }
    let identity =
        atomic_write_streamed(&handle.latest_snapshot_path(), |out| snapshot.write_to(out))?;
    *lock_ignoring_poison(&handle.persist.own_snapshot) = Some(identity);
    handle.persist.written.store(generation, Ordering::SeqCst);
    #[cfg(test)]
    handle
        .persist
        .snapshot_writes
        .fetch_add(1, Ordering::SeqCst);
    Ok(true)
}

fn persist_manifest(handle: &WorkspaceHandle) -> anyhow::Result<()> {
    let _writer = lock_ignoring_poison(&handle.persist.writer);
    write_manifest_locked(handle)
}

/// Write the snapshot and the manifest now (creation, lifecycle changes,
/// explicit saves). The caller exported the snapshot text from the current
/// state, or holds the engine (`SnapshotSource::Engine`), with stepping
/// paused, so it is newer than any queued autosave, which is dropped.
fn persist_handle_files<'a>(
    handle: &WorkspaceHandle,
    snapshot: impl Into<SnapshotSource<'a>>,
    write_baseline: bool,
) -> anyhow::Result<()> {
    // An explicit write that is refused is an error (an autosave is only
    // skipped, in `write_snapshot_locked`).
    handle.ensure_writable()?;
    let generation = handle.persist.next_generation();
    lock_ignoring_poison(&handle.persist.pending).take();
    let _writer = lock_ignoring_poison(&handle.persist.writer);
    write_snapshot_locked(handle, generation, snapshot, write_baseline, true)?;
    write_manifest_locked(handle)
}

/// Hand an autosave to the workspace's background writer and return at once:
/// serialising and writing a large network (the shared brain's snapshot is
/// over 1 GB, on NFS) would otherwise pause stepping for seconds. A newer
/// autosave replaces one still waiting.
/// `generation` must be taken while the engine lock that guarded the capture
/// is still held, so it orders the state against imports and saves.
fn queue_autosave(
    handle: &Arc<WorkspaceHandle>,
    generation: u64,
    captured_ms: u64,
    snapshot: crate::engine::EngineSnapshot,
) {
    handle
        .persist
        .last_queued_ms
        .fetch_max(captured_ms, Ordering::SeqCst);
    let start_writer = {
        let mut pending = lock_ignoring_poison(&handle.persist.pending);
        *pending = Some((generation, captured_ms, snapshot));
        !handle.persist.in_flight.swap(true, Ordering::SeqCst)
    };
    if start_writer {
        let handle = handle.clone();
        tokio::task::spawn_blocking(move || drain_autosaves(&handle));
    }
}

/// Clears `in_flight` if the writer panics, so autosaves and disk refreshes
/// are not disabled for good.
struct InFlightGuard<'a>(&'a PersistState);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.in_flight.store(false, Ordering::SeqCst);
        }
    }
}

fn drain_autosaves(handle: &WorkspaceHandle) {
    let _guard = InFlightGuard(&handle.persist);
    loop {
        let (generation, captured_ms, snapshot) = {
            let mut pending = lock_ignoring_poison(&handle.persist.pending);
            match pending.take() {
                Some(job) => job,
                None => {
                    handle.persist.in_flight.store(false, Ordering::SeqCst);
                    return;
                }
            }
        };
        #[cfg(test)]
        std::thread::sleep(Duration::from_millis(
            handle.persist.autosave_delay_ms.load(Ordering::SeqCst),
        ));
        // Serialised straight into the file: no text beside the capture.
        let written = (|| -> anyhow::Result<()> {
            let _writer = lock_ignoring_poison(&handle.persist.writer);
            let source = SnapshotSource::Captured(&snapshot);
            if write_snapshot_locked(handle, generation, source, false, false)? {
                // The snapshot of this time is on disk now.
                {
                    let mut manifest = handle.manifest.blocking_write();
                    manifest.last_saved_at_ms =
                        Some(manifest.last_saved_at_ms.unwrap_or(0).max(captured_ms));
                }
                write_manifest_locked(handle)?;
            }
            Ok(())
        })();
        drop(snapshot);
        if let Err(error) = written {
            nm_err!(
                "[warn] runtime workspace '{}' autosave failed: {}",
                handle.key.workspace_id,
                error
            );
        }
    }
}

/// Load another writer's files into a workspace: another runtime process,
/// a repair or import tool, a cluster node's final snapshot. This process's
/// own writes are recognised by [`FileIdentity`], never by comparing
/// timestamps, so its own autosave is never reloaded over newer steps. When
/// nothing changed it costs two stats. Skipped while this process is writing
/// the files, and backs off (to the next pass) rather than wait for the
/// engine while holding the writer lock: control saves take the engine lock
/// first and the writer lock second. `memory_updated_at_ms` is the in-memory
/// manifest's `updated_at_ms` read before the check: if it changed since,
/// the in-memory manifest is newer and the disk one is retried next pass.
fn refresh_from_disk_blocking(
    handle: &Arc<WorkspaceHandle>,
    memory_updated_at_ms: u64,
) -> anyhow::Result<()> {
    if handle.persist.in_flight.load(Ordering::SeqCst)
        || handle.persist.closed.load(Ordering::SeqCst)
    {
        return Ok(());
    }
    let _writer = match handle.persist.writer.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
    };
    let (own_snapshot, own_manifest) = handle.persist.own();
    let manifest_path = handle.manifest_path();
    let snapshot_path = handle.latest_snapshot_path();
    let snapshot_foreign =
        FileIdentity::of_path(&snapshot_path)?.is_some_and(|id| Some(id) != own_snapshot);
    let manifest_foreign =
        FileIdentity::of_path(&manifest_path)?.is_some_and(|id| Some(id) != own_manifest);
    if !snapshot_foreign && !manifest_foreign {
        return Ok(());
    }

    // The manifest is identified and read through one open file, so the
    // identity recorded is the content that was read.
    let disk_manifest = match open_file_if_exists(&manifest_path)? {
        Some(mut file) => {
            let id = FileIdentity::of(
                &file
                    .metadata()
                    .with_context(|| format!("failed to stat '{}'", manifest_path.display()))?,
            );
            let mut raw = String::new();
            std::io::Read::read_to_string(&mut file, &mut raw)
                .with_context(|| format!("failed to read '{}'", manifest_path.display()))?;
            let manifest = serde_json::from_str::<WorkspaceManifest>(&raw).with_context(|| {
                format!(
                    "failed to parse workspace manifest '{}'",
                    manifest_path.display()
                )
            })?;
            Some((id, manifest))
        }
        None => None,
    };

    let mut loaded = None;
    if snapshot_foreign && let Some(file) = open_file_if_exists(&snapshot_path)? {
        let id = FileIdentity::of(
            &file
                .metadata()
                .with_context(|| format!("failed to stat '{}'", snapshot_path.display()))?,
        );
        // Import into a new engine without the engine lock (the scheduler
        // keeps stepping), then swap it in under the lock.
        let spec = match handle.engine.try_lock() {
            Ok(engine) => engine.spec().clone(),
            Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(anyhow!("workspace engine lock poisoned"));
            }
        };
        // Registered as a disk refresh: it shows in the workspace detail,
        // never cancels a user import and the cancel route never cancels it.
        let registration = ImportRegistration::begin(handle, WorkspaceImportKind::DiskRefresh);
        let prepared = RunnerEngine::prepare_snapshot_reader(
            spec,
            &mut std::io::BufReader::new(file),
            registration.control(),
        )?;
        let mut engine = match handle.engine.try_lock() {
            Ok(engine) => engine,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            Err(std::sync::TryLockError::Poisoned(_)) => {
                return Err(anyhow!("workspace engine lock poisoned"));
            }
        };
        registration.control().commit()?;
        let replaced = engine.install(prepared);
        handle.note_engine_changed();
        drop(registration);
        *handle.status_cache.blocking_write() = engine.status();
        *handle.activity_cache.blocking_write() = engine.activity();
        // Taken under the engine lock: an autosave captured before the
        // import has a lower generation and can no longer overwrite it.
        let generation = handle.persist.next_generation();
        handle.persist.written.store(generation, Ordering::SeqCst);
        lock_ignoring_poison(&handle.persist.pending).take();
        loaded = Some((id, engine.spec().clone()));
        // Free the replaced network after releasing the lock.
        drop(engine);
        drop(replaced);
    }

    let mut manifest_applied = false;
    {
        let mut manifest = handle.manifest.blocking_write();
        if let Some((_, disk)) = &disk_manifest
            && manifest.updated_at_ms == memory_updated_at_ms
        {
            *manifest = disk.clone();
            handle.running.store(
                disk.desired_running && !handle.resume_suppressed.load(Ordering::SeqCst),
                Ordering::SeqCst,
            );
            manifest_applied = true;
        }
        if let Some((_, spec)) = &loaded {
            // The loaded snapshot is now the saved state.
            let now = now_ms();
            manifest.updated_at_ms = manifest.updated_at_ms.max(now);
            manifest.last_saved_at_ms = Some(now);
            manifest.engine = spec.clone();
        }
    }
    if let Some((id, _)) = loaded {
        *lock_ignoring_poison(&handle.persist.own_snapshot) = Some(id);
    }
    // Only a manifest that was applied counts as seen: one skipped because
    // the in-memory manifest changed meanwhile is tried again next pass.
    if manifest_applied && let Some((id, _)) = disk_manifest {
        *lock_ignoring_poison(&handle.persist.own_manifest) = Some(id);
    }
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

#[cfg(test)]
mod persistence_tests {
    use super::*;

    async fn runtime(root: &Path, tick_ms: u64, autosave_steps: u64) -> Arc<RuntimeManager> {
        runtime_with_background(root, tick_ms, autosave_steps, 0, 100).await
    }

    /// For tests that drive the workspace by hand and call
    /// `maybe_refresh_workspace_from_disk` themselves. The maintenance pass
    /// makes the same call every reconcile interval, and both back off on
    /// contention (writer `try_lock`, engine `try_lock`). When they collide,
    /// both skip that pass, and a test that asserts right after its own call
    /// sees nothing loaded; a loaded CI runner widens that window. Here the
    /// first scheduler tick and maintenance pass are an hour away, so neither
    /// runs during the test.
    async fn runtime_without_background(
        root: &Path,
        tick_ms: u64,
        autosave_steps: u64,
    ) -> Arc<RuntimeManager> {
        runtime_with_background(root, tick_ms, autosave_steps, 3_600_000, 3_600_000).await
    }

    async fn runtime_with_background(
        root: &Path,
        tick_ms: u64,
        autosave_steps: u64,
        initial_reconcile_delay_ms: u64,
        reconcile_interval_ms: u64,
    ) -> Arc<RuntimeManager> {
        RuntimeManager::new(RuntimeConfig {
            root_dir: root.to_path_buf(),
            tick_interval_ms: tick_ms,
            reconcile_interval_ms,
            initial_reconcile_delay_ms,
            autosave_steps,
            autosave_min_interval_ms: 0,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap()
    }

    async fn workspace(runtime: &RuntimeManager, id: &str) -> Arc<WorkspaceHandle> {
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
                    workspace_id: Some(id.to_string()),
                    config_json: Some(serde_json::to_string(&config).unwrap()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
        runtime.workspace_handle("alice", id).await.unwrap()
    }

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("aarnn-runtime-{tag}-{:08x}", fastrand::u32(..)))
    }

    async fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while !ok() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {what}"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn engine_step(handle: &WorkspaceHandle) -> u64 {
        handle.engine.lock().unwrap().status().step
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn plain_steps_write_nothing() {
        let root = temp_root("plain");
        let runtime = runtime(&root, 5, u64::MAX).await;
        let handle = workspace(&runtime, "quiet").await;
        runtime
            .control_workspace("alice", "quiet", WorkspaceControlAction::Start)
            .await
            .unwrap();
        let (manifests, snapshots) = (
            handle.persist.manifest_writes.load(Ordering::SeqCst),
            handle.persist.snapshot_writes.load(Ordering::SeqCst),
        );
        let disk = std::fs::read(handle.manifest_path()).unwrap();
        wait_for("20 steps", || engine_step(&handle) >= 20).await;
        assert_eq!(
            handle.persist.manifest_writes.load(Ordering::SeqCst),
            manifests
        );
        assert_eq!(
            handle.persist.snapshot_writes.load(Ordering::SeqCst),
            snapshots
        );
        assert_eq!(std::fs::read(handle.manifest_path()).unwrap(), disk);
        // The listing still follows the steps (in memory).
        let detail = runtime.workspace_detail("alice", "quiet").await.unwrap();
        let on_disk: WorkspaceManifest = serde_json::from_slice(&disk).unwrap();
        assert!(detail.summary.updated_at_ms >= on_disk.updated_at_ms);
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn stepping_goes_on_while_an_autosave_is_written() {
        let root = temp_root("bg-autosave");
        let runtime = runtime(&root, 2, 10).await;
        let handle = workspace(&runtime, "busy").await;
        handle
            .persist
            .autosave_delay_ms
            .store(1500, Ordering::SeqCst);
        let written_before = handle.persist.snapshot_writes.load(Ordering::SeqCst);
        runtime
            .control_workspace("alice", "busy", WorkspaceControlAction::Start)
            .await
            .unwrap();
        wait_for("an autosave in flight", || {
            handle.persist.in_flight.load(Ordering::SeqCst)
        })
        .await;
        let step_at_autosave = engine_step(&handle);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(
            handle.persist.in_flight.load(Ordering::SeqCst),
            "the autosave is still being written"
        );
        let step_now = engine_step(&handle);
        assert!(
            step_now >= step_at_autosave + 10,
            "stepping waited for the autosave: {step_at_autosave} -> {step_now}"
        );
        wait_for("the autosave on disk", || {
            handle.persist.snapshot_writes.load(Ordering::SeqCst) > written_before
        })
        .await;
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn own_files_are_not_reloaded_whatever_the_clocks_say() {
        let root = temp_root("own");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "own").await;
        runtime.step_workspace_once(handle.clone()).await.unwrap();
        let saved = engine_step(&handle);
        // Steps after the save exist only in memory.
        for _ in 0..5 {
            handle.engine.lock().unwrap().step(None);
        }
        // Timestamps that made the old mtime comparison reload the file.
        {
            let mut manifest = handle.manifest.write().await;
            manifest.updated_at_ms = 0;
            manifest.last_saved_at_ms = Some(0);
        }
        runtime
            .maybe_refresh_workspace_from_disk(&handle)
            .await
            .unwrap();
        assert_eq!(engine_step(&handle), saved + 5, "own snapshot reloaded");
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn another_writers_files_are_loaded_once() {
        let root = temp_root("foreign");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "shared").await;
        runtime.step_workspace_once(handle.clone()).await.unwrap();
        let foreign_json = handle
            .engine
            .lock()
            .unwrap()
            .export_snapshot_json()
            .unwrap();
        let foreign_step = engine_step(&handle);
        for _ in 0..7 {
            handle.engine.lock().unwrap().step(None);
        }
        // Another writer replaces the snapshot (write, then rename over it).
        let path = handle.latest_snapshot_path();
        let tmp = path.with_extension("foreign");
        std::fs::write(&tmp, &foreign_json).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        runtime
            .maybe_refresh_workspace_from_disk(&handle)
            .await
            .unwrap();
        assert_eq!(
            engine_step(&handle),
            foreign_step,
            "foreign snapshot loaded"
        );
        handle.engine.lock().unwrap().step(None);
        runtime
            .maybe_refresh_workspace_from_disk(&handle)
            .await
            .unwrap();
        assert_eq!(engine_step(&handle), foreign_step + 1, "loaded only once");

        // Another writer stops the workspace through its manifest.
        handle.running.store(true, Ordering::SeqCst);
        let mut manifest = handle.manifest.read().await.clone();
        manifest.desired_running = false;
        let manifest_path = handle.manifest_path();
        let tmp = manifest_path.with_extension("foreign");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        std::fs::rename(&tmp, &manifest_path).unwrap();
        runtime
            .maybe_refresh_workspace_from_disk(&handle)
            .await
            .unwrap();
        assert!(!handle.running.load(Ordering::SeqCst));
        assert_eq!(engine_step(&handle), foreign_step + 1, "manifest only");
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// D7: a network the orchestrator runs is neither stepped nor saved by
    /// this process, so its copy never overwrites `latest.snapshot.json`;
    /// a network that is genuinely local still steps and autosaves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_web_ui_never_writes_a_cluster_networks_canonical_file() {
        let root = temp_root("cluster-run");
        let runtime = RuntimeManager::new(RuntimeConfig {
            root_dir: root.clone(),
            tick_interval_ms: 5,
            reconcile_interval_ms: 100,
            initial_reconcile_delay_ms: 0,
            autosave_steps: 5,
            autosave_min_interval_ms: 0,
            continuum: None,
            // Never contacted: the set is given below.
            orchestrator_addr: Some("127.0.0.1:9".to_owned()),
            ..RuntimeConfig::default()
        })
        .await
        .unwrap();
        // Created while the orchestrator ran neither; then it runs
        // "shared-brain" and retired "retired": the retired one is left
        // alone the same way (see
        // `a_retired_network_is_left_to_the_orchestrator`).
        runtime.set_cluster_networks_for_test(&["retired"]);
        let cluster = workspace(&runtime, "shared-brain").await;
        let local = workspace(&runtime, "local").await;
        runtime.set_cluster_networks_for_test(&["shared-brain", "retired"]);
        wait_for("the cluster flag", || cluster.runs_in_cluster()).await;
        assert!(!local.runs_in_cluster());
        let canonical = std::fs::read(cluster.latest_snapshot_path()).unwrap();
        let manifest = std::fs::read(cluster.manifest_path()).unwrap();
        let cluster_writes = cluster.persist.snapshot_writes.load(Ordering::SeqCst);
        let cluster_step = engine_step(&cluster);
        let local_writes = local.persist.snapshot_writes.load(Ordering::SeqCst);
        for id in ["shared-brain", "local"] {
            runtime
                .control_workspace("alice", id, WorkspaceControlAction::Start)
                .await
                .unwrap();
        }
        let manifest = {
            // Start only records the desired state.
            let started = std::fs::read(cluster.manifest_path()).unwrap();
            assert_ne!(started, manifest);
            started
        };
        wait_for("the local network to step and autosave", || {
            engine_step(&local) >= 20
                && local.persist.snapshot_writes.load(Ordering::SeqCst) > local_writes
        })
        .await;
        assert_eq!(engine_step(&cluster), cluster_step, "cluster copy stepped");
        for action in [
            WorkspaceControlAction::Step,
            WorkspaceControlAction::Save,
            WorkspaceControlAction::Reset,
            WorkspaceControlAction::New,
            WorkspaceControlAction::Repeat,
        ] {
            assert!(
                runtime
                    .control_workspace("alice", "shared-brain", action)
                    .await
                    .is_err(),
                "{action:?} accepted for a cluster network"
            );
        }
        // The shutdown flush saves every running workspace: not this one.
        runtime
            .save_workspace_handle(cluster.clone())
            .await
            .unwrap();
        runtime.shutdown().await;
        assert_eq!(engine_step(&cluster), cluster_step);
        assert_eq!(
            cluster.persist.snapshot_writes.load(Ordering::SeqCst),
            cluster_writes
        );
        assert_eq!(
            std::fs::read(cluster.latest_snapshot_path()).unwrap(),
            canonical,
            "latest.snapshot.json overwritten from the local copy"
        );
        assert_eq!(std::fs::read(cluster.manifest_path()).unwrap(), manifest);
        let _ = std::fs::remove_dir_all(root);
    }

    /// A retired network is no longer in the orchestrator's `networks`: it
    /// is still left to the orchestrator (never stepped, never saved), so
    /// the web UI's copy cannot come back as `latest.snapshot.json`; so is
    /// a network still being built at the orchestrator's start.
    #[test]
    fn a_retired_network_is_left_to_the_orchestrator() {
        use crate::distributed::proto::{NetworkStatus, StartupPendingNetwork};
        let view = cluster_network_ids(StatusResponse {
            networks: vec![
                NetworkStatus {
                    network_id: "shared-brain".to_owned(),
                    ..Default::default()
                },
                NetworkStatus::default(),
            ],
            startup_pending: vec![StartupPendingNetwork {
                network_id: "fly".to_owned(),
                ..Default::default()
            }],
            retired_networks: vec!["drosophila_banc_0".to_owned(), " ".to_owned()],
            startup_networks_known: Some(true),
            backed_up_networks: vec!["backed-up".to_owned()],
            ..Default::default()
        });
        let ids = |list: &[&str]| -> std::collections::BTreeSet<String> {
            list.iter().map(|id| (*id).to_owned()).collect()
        };
        assert_eq!(view.running, ids(&["backed-up", "fly", "shared-brain"]));
        assert_eq!(view.retired, ids(&["drosophila_banc_0"]));
        assert_eq!(view.startup_networks_known, Some(true));
        let mut set = ClusterNetworkSet::default();
        assert!(set.merge(view, 1_000));
        let none = std::collections::BTreeSet::new();
        assert!(set.owns("drosophila_banc_0", &none) && set.owns("fly", &none));
        assert!(
            set.owns("backed-up", &none),
            "a backed-up network registers later"
        );
    }

    /// The cluster set only ever grows: an orchestrator that restarts (an
    /// empty or partial registry) or cannot be reached never turns a
    /// cluster network, the shared brain's included, into a local one. An
    /// empty answer decides nothing until it has held for two minutes; only
    /// the operator releases an id; the set survives a restart on disk.
    #[test]
    fn cluster_networks_never_turn_local_by_themselves() {
        let ids = |list: &[&str]| -> std::collections::BTreeSet<String> {
            list.iter().map(|id| (*id).to_owned()).collect()
        };
        let none = std::collections::BTreeSet::new();
        let answer = |running: &[&str], retired: &[&str], known: Option<bool>| ClusterView {
            running: ids(running),
            retired: ids(retired),
            startup_networks_known: known,
        };

        // An orchestrator that says whether its startup networks are known:
        // while it starts (its tombstones read early, nothing registered),
        // nothing is decided however long it takes, yet its ids join.
        let mut starting = ClusterNetworkSet::default();
        starting.merge(answer(&[], &["drosophila_banc_0"], Some(false)), 1_000);
        starting.merge(
            answer(&[], &["drosophila_banc_0"], Some(false)),
            1_000 + 10 * CLUSTER_NETWORKS_EMPTY_CONFIRM_MS,
        );
        assert!(!starting.decided(), "decided before the startup networks");
        assert!(starting.owns("drosophila_banc_0", &none));
        assert!(starting.merge(answer(&["shared-brain"], &[], Some(true)), 2_000_000));
        assert!(starting.decided());
        // One that truly runs nothing says so at once.
        let mut idle = ClusterNetworkSet::default();
        assert!(idle.merge(answer(&[], &[], Some(true)), 1_000));
        assert!(idle.decided());

        // An older orchestrator: an answer running nothing decides only once
        // it has held for the confirm window, which a failed refresh starts
        // again; one running a network decides at once.
        let mut old = ClusterNetworkSet::default();
        assert!(!old.merge(answer(&[], &[], None), 10_000));
        assert!(!old.merge(answer(&[], &[], None), 10_000 + 60_000));
        old.refresh_failed();
        assert!(!old.merge(
            answer(&[], &[], None),
            10_000 + CLUSTER_NETWORKS_EMPTY_CONFIRM_MS
        ));
        assert!(!old.decided(), "the failure started the window again");
        assert!(old.merge(
            answer(&[], &[], None),
            10_000 + 2 * CLUSTER_NETWORKS_EMPTY_CONFIRM_MS
        ));
        assert!(old.decided(), "an older orchestrator that runs nothing");
        let mut old = ClusterNetworkSet::default();
        assert!(old.merge(answer(&["shared-brain"], &[], None), 1_000));
        assert!(old.decided());

        // Once decided, ids only join.
        let mut set = ClusterNetworkSet::default();
        assert!(set.merge(
            answer(&["shared-brain"], &["drosophila_banc_0"], Some(true)),
            1_000
        ));
        for restart in [
            // The orchestrator restarted: nothing registered yet.
            answer(&[], &[], Some(false)),
            answer(&[], &[], None),
            // Part of its registry back.
            answer(&["fly"], &[], Some(true)),
        ] {
            set.merge(restart, 2_000);
            assert!(set.decided());
            assert!(set.owns("shared-brain", &none), "never turned local");
            assert!(set.owns("drosophila_banc_0", &none));
        }
        assert!(set.owns("fly", &none));
        assert!(!set.owns("local", &none));
        // Only the operator releases one.
        assert!(!set.owns("shared-brain", &ids(&["shared-brain"])));

        // Remembered across a restart in this release's format.
        let restored = ClusterNetworkSet::remembered(&serde_json::to_vec(&set).unwrap());
        assert!(restored.decided());
        assert_eq!(restored.ids, ids(&["fly", "shared-brain"]));
        assert_eq!(restored.retired, ids(&["drosophila_banc_0"]));
        // An older release's file (it replaced the ids on every answer, so
        // an orchestrator restart left it empty or partial): its ids stay
        // the cluster's, but it decides nothing.
        for file in [
            r#"{"ids":["shared-brain"],"refreshed_at_ms":5}"#,
            r#"{"ids":[],"refreshed_at_ms":5}"#,
        ] {
            let old = ClusterNetworkSet::remembered(file.as_bytes());
            assert!(!old.decided(), "{file}");
            assert_eq!(old.format, CLUSTER_NETWORKS_FORMAT);
        }
        let old = ClusterNetworkSet::remembered(br#"{"ids":["shared-brain"],"refreshed_at_ms":5}"#);
        assert!(old.owns("shared-brain", &none));
        assert!(!ClusterNetworkSet::remembered(b"not json").decided());
    }

    fn unreachable_orchestrator() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        address
    }

    /// A runtime with an orchestrator configured. `first_tick_ms`: when the
    /// scheduler (and the maintenance pass) first runs.
    async fn runtime_reaching(
        root: &std::path::Path,
        orchestrator: String,
        first_tick_ms: u64,
    ) -> Arc<RuntimeManager> {
        RuntimeManager::new(RuntimeConfig {
            root_dir: root.to_path_buf(),
            tick_interval_ms: 5,
            reconcile_interval_ms: 100,
            initial_reconcile_delay_ms: first_tick_ms,
            autosave_steps: 5,
            autosave_min_interval_ms: 0,
            continuum: None,
            orchestrator_addr: Some(orchestrator),
            ..RuntimeConfig::default()
        })
        .await
        .unwrap()
    }

    /// Workspaces `ids` of alice on disk under `root`, written by a runtime
    /// without an orchestrator (as before a restart). Returns each one's
    /// `latest.snapshot.json` and baseline.
    async fn workspaces_on_disk(root: &Path, ids: &[&str]) -> BTreeMap<String, [Vec<u8>; 2]> {
        let before = runtime(root, 1000, u64::MAX).await;
        let mut files = BTreeMap::new();
        for id in ids {
            let handle = workspace(&before, id).await;
            files.insert((*id).to_owned(), snapshot_files(&handle));
        }
        before.shutdown().await;
        files
    }

    fn snapshot_files(handle: &WorkspaceHandle) -> [Vec<u8>; 2] {
        [
            std::fs::read(handle.latest_snapshot_path()).unwrap(),
            std::fs::read(handle.baseline_snapshot_path()).unwrap(),
        ]
    }

    fn remember_cluster_networks(root: &Path, file: &str) {
        std::fs::create_dir_all(root.join(COORDINATION_DIR)).unwrap();
        std::fs::write(
            root.join(COORDINATION_DIR).join(CLUSTER_NETWORKS_FILE),
            file,
        )
        .unwrap();
    }

    /// Every way a request writes a workspace's snapshot files, each refused.
    async fn every_write_is_refused(runtime: &RuntimeManager, handle: &WorkspaceHandle) {
        let id = handle.key.workspace_id.clone();
        for action in [
            WorkspaceControlAction::Step,
            WorkspaceControlAction::Save,
            WorkspaceControlAction::Reset,
            WorkspaceControlAction::New,
            WorkspaceControlAction::Repeat,
        ] {
            assert!(
                runtime
                    .control_workspace("alice", &id, action)
                    .await
                    .is_err(),
                "{action:?} of {id} accepted"
            );
        }
        let payload = handle
            .engine
            .lock()
            .unwrap()
            .export_snapshot_json()
            .unwrap();
        for replace_baseline in [false, true] {
            let import = WorkspaceImportRequest {
                payload_json: payload.clone(),
                kind: Some(EnginePayloadKind::Snapshot),
                replace_baseline: Some(replace_baseline),
                auto_start: None,
                neuron_model: None,
                learning_rule: None,
            };
            assert!(
                runtime
                    .import_workspace_json("alice", &id, import)
                    .await
                    .is_err(),
                "an import into {id} accepted (replace_baseline {replace_baseline})"
            );
        }
        assert!(
            runtime.delete_workspace("alice", &id).await.is_err(),
            "{id} deleted"
        );
        assert!(
            handle.dir.join(MANIFEST_FILE).exists(),
            "{id} left in place"
        );
    }

    /// A web UI that starts while the orchestrator is unreachable steps and
    /// writes nothing until it knows the cluster's networks: with nothing
    /// remembered, or only an older release's file, not even a local
    /// network; with the set remembered by this release (a restart window),
    /// the local network steps and the shared brain's copy is never stepped
    /// or written.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_unreachable_orchestrator_never_makes_the_shared_brain_local() {
        let orchestrator = unreachable_orchestrator();
        for remembered in [
            None,
            // An older release replaced the ids on every answer: its file
            // decides nothing.
            Some(r#"{"ids":["shared-brain"],"refreshed_at_ms":1}"#),
            Some(r#"{"ids":[],"refreshed_at_ms":1}"#),
        ] {
            let root = temp_root("unreachable");
            let files = workspaces_on_disk(&root, &["shared-brain", "local"]).await;
            if let Some(file) = remembered {
                remember_cluster_networks(&root, file);
            }
            let runtime = runtime_reaching(&root, orchestrator.clone(), 0).await;
            let mut handles = Vec::new();
            for id in ["shared-brain", "local"] {
                let handle = runtime.workspace_handle("alice", id).await.unwrap();
                runtime
                    .control_workspace("alice", id, WorkspaceControlAction::Start)
                    .await
                    .unwrap();
                handles.push((handle.clone(), engine_step(&handle)));
            }
            wait_for("a refresh to fail", || {
                lock_ignoring_poison(&runtime.cluster_networks).failed_once
            })
            .await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            for (handle, step) in &handles {
                assert_eq!(
                    engine_step(handle),
                    *step,
                    "{} stepped before the cluster's networks were known ({remembered:?})",
                    handle.key.workspace_id
                );
                every_write_is_refused(&runtime, handle).await;
            }
            assert!(
                runtime
                    .create_workspace(
                        "alice",
                        WorkspaceCreateRequest {
                            workspace_id: Some("fresh".to_owned()),
                            ..WorkspaceCreateRequest::default()
                        },
                    )
                    .await
                    .is_err(),
                "a workspace created before the cluster's networks were known"
            );
            // The shutdown flush writes nothing either.
            runtime.shutdown().await;
            for (handle, step) in &handles {
                assert_eq!(engine_step(handle), *step);
                assert_eq!(
                    snapshot_files(handle),
                    files[&handle.key.workspace_id],
                    "{} written before the cluster's networks were known ({remembered:?})",
                    handle.key.workspace_id
                );
            }
            let _ = std::fs::remove_dir_all(root);
        }

        // Remembered by this release: the shared brain stays the cluster's,
        // the local network steps.
        let root = temp_root("restart-window");
        let files = workspaces_on_disk(&root, &["shared-brain", "local"]).await;
        remember_cluster_networks(
            &root,
            r#"{"format":2,"ids":["shared-brain"],"refreshed_at_ms":1}"#,
        );
        let runtime = runtime_reaching(&root, orchestrator, 0).await;
        let shared = runtime
            .workspace_handle("alice", "shared-brain")
            .await
            .unwrap();
        let local = runtime.workspace_handle("alice", "local").await.unwrap();
        assert!(shared.runs_in_cluster() && !local.runs_in_cluster());
        let shared_step = engine_step(&shared);
        let local_step = engine_step(&local);
        for id in ["shared-brain", "local"] {
            runtime
                .control_workspace("alice", id, WorkspaceControlAction::Start)
                .await
                .unwrap();
        }
        wait_for("the local network to step", || {
            engine_step(&local) >= local_step + 20
        })
        .await;
        wait_for("a refresh to fail", || {
            lock_ignoring_poison(&runtime.cluster_networks).failed_once
        })
        .await;
        assert_eq!(
            engine_step(&shared),
            shared_step,
            "the shared brain stepped"
        );
        runtime.shutdown().await;
        assert_eq!(engine_step(&shared), shared_step);
        assert_eq!(
            snapshot_files(&shared),
            files["shared-brain"],
            "the shared brain's files written from the local copy"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    /// A request that loads a cluster network's workspace right after a
    /// restart, before any scheduler tick, finds it the cluster's at once:
    /// no control or import writes its `latest.snapshot.json` or baseline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_request_right_after_a_restart_never_writes_a_cluster_network() {
        let root = temp_root("first-request");
        let files = workspaces_on_disk(&root, &["shared-brain", "local"]).await;
        remember_cluster_networks(
            &root,
            r#"{"format":2,"ids":["shared-brain"],"refreshed_at_ms":1}"#,
        );
        // No scheduler tick (nor maintenance pass) runs during the test.
        let runtime = runtime_reaching(&root, unreachable_orchestrator(), 3_600_000).await;
        let shared = runtime
            .workspace_handle("alice", "shared-brain")
            .await
            .unwrap();
        assert!(shared.runs_in_cluster(), "known when the handle is built");
        let step = engine_step(&shared);
        let manifest = std::fs::read(shared.manifest_path()).unwrap();
        every_write_is_refused(&runtime, &shared).await;
        assert!(
            runtime.save_workspace_handle(shared.clone()).await.is_ok(),
            "a flush of a cluster network saves nothing, without an error"
        );
        // The local network is written as before.
        let local = runtime.workspace_handle("alice", "local").await.unwrap();
        assert!(!local.runs_in_cluster());
        runtime
            .control_workspace("alice", "local", WorkspaceControlAction::Save)
            .await
            .unwrap();
        runtime.delete_workspace("alice", "local").await.unwrap();
        assert!(!local.dir.exists(), "a local network is deleted as before");
        runtime.shutdown().await;
        assert_eq!(snapshot_files(&shared), files["shared-brain"]);
        assert_eq!(std::fs::read(shared.manifest_path()).unwrap(), manifest);
        assert_eq!(engine_step(&shared), step);
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_older_state_never_overwrites_a_newer_one() {
        let root = temp_root("order");
        let runtime = runtime(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "order").await;
        let old = handle.persist.next_generation();
        runtime.save_workspace_handle(handle.clone()).await.unwrap();
        let on_disk = std::fs::read(handle.latest_snapshot_path()).unwrap();
        let _writer = lock_ignoring_poison(&handle.persist.writer);
        assert!(!write_snapshot_locked(&handle, old, "{}", false, false).unwrap());
        assert_eq!(
            std::fs::read(handle.latest_snapshot_path()).unwrap(),
            on_disk
        );
        drop(_writer);
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A runtime whose scheduler the test drives by hand
    /// (`scheduler_tick`), with `permits` concurrent steps.
    async fn hand_driven_runtime(root: &Path, permits: usize) -> Arc<RuntimeManager> {
        RuntimeManager::new(RuntimeConfig {
            root_dir: root.to_path_buf(),
            tick_interval_ms: 5,
            reconcile_interval_ms: 3_600_000,
            initial_reconcile_delay_ms: 3_600_000,
            local_worker_limit: permits,
            autosave_steps: u64::MAX,
            autosave_min_interval_ms: 0,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap()
    }

    async fn running_workspaces(
        runtime: &RuntimeManager,
        ids: &[&str],
    ) -> Vec<Arc<WorkspaceHandle>> {
        let mut handles = Vec::new();
        for id in ids {
            handles.push(workspace(runtime, id).await);
            runtime
                .control_workspace("alice", id, WorkspaceControlAction::Start)
                .await
                .unwrap();
        }
        handles
    }

    /// Wait for every dispatched step task to end (each holds its claim).
    async fn wait_idle(handles: &[Arc<WorkspaceHandle>]) {
        wait_for("step tasks to end", || {
            handles
                .iter()
                .all(|handle| !handle.stepping.load(Ordering::SeqCst))
        })
        .await;
    }

    /// F05: an I/O error taking one workspace's lease skips only that
    /// workspace. Its `stepping` flag resets, the other workspaces in the
    /// same tick still step, the error is counted and shown, and the
    /// workspace steps again once the lease file answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_lease_skips_only_that_workspace_and_recovers() {
        let root = temp_root("lease-fault");
        let runtime = hand_driven_runtime(&root, 4).await;
        let handles = running_workspaces(&runtime, &["first", "broken", "last"]).await;
        let broken = handles[1].clone();
        // A directory where the lease file belongs: opening it fails
        // (EISDIR), as NFS EIO or ENOLCK would.
        let _ = std::fs::remove_file(broken.lease_path());
        std::fs::create_dir(broken.lease_path()).unwrap();

        // One tick dispatches all three; only the broken one fails.
        runtime.scheduler_tick().await.unwrap();
        wait_idle(&handles).await;
        assert_eq!(engine_step(&handles[0]), 1);
        assert_eq!(engine_step(&handles[2]), 1);
        assert_eq!(engine_step(&broken), 0);
        assert_eq!(broken.lease_fault.total.load(Ordering::SeqCst), 1);
        let detail = runtime.workspace_detail("alice", "broken").await.unwrap();
        assert_eq!(detail.summary.lease_errors_total, 1);
        assert!(
            detail
                .summary
                .lease_error
                .as_deref()
                .is_some_and(|error| error.contains("lease")),
            "lease error not shown: {:?}",
            detail.summary.lease_error
        );

        // The fault persists over several ticks: the healthy workspaces keep
        // stepping and the broken one is retried after its backoff.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while broken.lease_fault.total.load(Ordering::SeqCst) < 3 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the failed workspace was not retried"
            );
            runtime.scheduler_tick().await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        wait_idle(&handles).await;
        assert!(engine_step(&handles[0]) > 1);
        assert!(engine_step(&handles[2]) > 1);
        assert_eq!(engine_step(&broken), 0);

        // The lease file answers again: the workspace steps and the fault
        // clears (the total stays).
        std::fs::remove_dir(broken.lease_path()).unwrap();
        while engine_step(&broken) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the workspace did not recover after its lease came back"
            );
            runtime.scheduler_tick().await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        wait_idle(&handles).await;
        assert_eq!(broken.lease_fault.consecutive.load(Ordering::SeqCst), 0);
        let detail = runtime.workspace_detail("alice", "broken").await.unwrap();
        assert!(detail.summary.lease_error.is_none());
        assert!(detail.summary.lease_errors_total >= 3);

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// F05: with every permit in use, the tick returns at once instead of
    /// waiting for a permit while it holds a workspace's lease and step
    /// claim, so a save or control action is never locked out by it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_tick_never_waits_for_a_permit() {
        let root = temp_root("permit-wait");
        let runtime = hand_driven_runtime(&root, 1).await;
        let handles = running_workspaces(&runtime, &["ready"]).await;
        let ready = handles[0].clone();

        // A long step elsewhere holds the only permit.
        let held = runtime.semaphore.clone().acquire_owned().await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), runtime.scheduler_tick())
            .await
            .expect("the tick waited for a permit")
            .unwrap();
        assert!(!ready.stepping.load(Ordering::SeqCst));
        assert!(
            try_acquire_lease(&ready.lease_path()).unwrap().is_some(),
            "the tick kept the workspace lease while it had no permit"
        );
        assert_eq!(engine_step(&ready), 0);

        drop(held);
        runtime.scheduler_tick().await.unwrap();
        wait_idle(&handles).await;
        assert_eq!(engine_step(&ready), 1);

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// With fewer permits than ready workspaces, the permits rotate: the
    /// least recently dispatched workspace goes first, so none starves.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_permit_is_shared_by_every_ready_workspace() {
        let root = temp_root("permit-share");
        let runtime = hand_driven_runtime(&root, 1).await;
        let handles = running_workspaces(&runtime, &["a", "b", "c"]).await;
        for _ in 0..6 {
            runtime.scheduler_tick().await.unwrap();
            wait_idle(&handles).await;
        }
        let steps = handles.iter().map(|h| engine_step(h)).collect::<Vec<_>>();
        assert_eq!(steps, vec![2, 2, 2], "permits did not rotate: {steps:?}");

        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod persistence_race_tests {
    use super::*;

    async fn runtime(root: &Path, tick_ms: u64, autosave_steps: u64) -> Arc<RuntimeManager> {
        runtime_with_background(root, tick_ms, autosave_steps, 0, 100).await
    }

    /// For tests that call `refresh_from_disk_blocking` themselves and
    /// assert on one particular pass: the runtime's own maintenance pass
    /// makes the same call every reconcile interval and could apply (or
    /// collide with) that pass. Its first scheduler tick and maintenance
    /// pass are an hour away here.
    async fn runtime_without_background(
        root: &Path,
        tick_ms: u64,
        autosave_steps: u64,
    ) -> Arc<RuntimeManager> {
        runtime_with_background(root, tick_ms, autosave_steps, 3_600_000, 3_600_000).await
    }

    async fn runtime_with_background(
        root: &Path,
        tick_ms: u64,
        autosave_steps: u64,
        initial_reconcile_delay_ms: u64,
        reconcile_interval_ms: u64,
    ) -> Arc<RuntimeManager> {
        RuntimeManager::new(RuntimeConfig {
            root_dir: root.to_path_buf(),
            tick_interval_ms: tick_ms,
            reconcile_interval_ms,
            initial_reconcile_delay_ms,
            autosave_steps,
            autosave_min_interval_ms: 0,
            continuum: None,
            ..RuntimeConfig::default()
        })
        .await
        .unwrap()
    }

    async fn workspace(runtime: &RuntimeManager, id: &str) -> Arc<WorkspaceHandle> {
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
                    workspace_id: Some(id.to_string()),
                    config_json: Some(serde_json::to_string(&config).unwrap()),
                    ..WorkspaceCreateRequest::default()
                },
            )
            .await
            .unwrap();
        runtime.workspace_handle("alice", id).await.unwrap()
    }

    fn temp_root(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!("aarnn-race-{tag}-{:08x}", fastrand::u32(..)))
    }

    /// Another writer replaces the snapshot with this state.
    fn foreign_replace(handle: &WorkspaceHandle, json: &str) {
        let path = handle.latest_snapshot_path();
        let tmp = path.with_extension("foreign");
        std::fs::write(&tmp, json).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
    }

    /// The maintenance refresh (writer, then engine) against a control save
    /// that holds the engine while persisting (engine, then writer): the
    /// refresh backs off instead of deadlocking.
    #[test]
    fn a_disk_refresh_never_deadlocks_with_a_control_save() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let root = temp_root("deadlock");
        let (runtime, handle) = rt.block_on(async {
            let runtime = runtime(&root, 1000, u64::MAX).await;
            let handle = workspace(&runtime, "dl").await;
            (runtime, handle)
        });
        let json = handle
            .engine
            .lock()
            .unwrap()
            .export_snapshot_json()
            .unwrap();
        foreign_replace(&handle, &json);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let saver = handle.clone();
        std::thread::spawn(move || {
            let engine = saver.engine.lock().unwrap();
            let json = engine.export_snapshot_json().unwrap();
            std::thread::sleep(Duration::from_millis(600));
            persist_handle_files(&saver, &json, false).unwrap();
            drop(engine);
            tx.send(()).unwrap();
        });
        let finished = rx.recv_timeout(Duration::from_secs(10)).is_ok();
        if !finished {
            std::mem::forget(rt);
            std::mem::forget(runtime);
            panic!("deadlock: the control save never finished");
        }
        rt.block_on(runtime.shutdown());
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_deleted_workspace_stays_deleted_after_a_late_autosave() {
        let root = temp_root("delete");
        let runtime = runtime(&root, 2, 5).await;
        let handle = workspace(&runtime, "gone").await;
        handle
            .persist
            .autosave_delay_ms
            .store(1500, Ordering::SeqCst);
        let dir = handle.dir.clone();
        runtime
            .control_workspace("alice", "gone", WorkspaceControlAction::Start)
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !handle.persist.in_flight.load(Ordering::SeqCst) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        runtime.delete_workspace("alice", "gone").await.unwrap();
        while handle.persist.in_flight.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!dir.exists(), "directory recreated");
        assert!(runtime.workspace_handle("alice", "gone").await.is_err());
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A snapshot of a network unlike the test workspace's (`hidden` cells).
    fn other_network_snapshot(hidden: usize) -> (String, usize) {
        let spec = EngineSpec {
            net: crate::config::NetworkConfig {
                num_sensory_neurons: 3,
                num_hidden_layers: 1,
                num_hidden_per_layer_initial: hidden,
                num_output_neurons: 2,
                growth_enabled: false,
                use_morphology: false,
                ..crate::config::NetworkConfig::default()
            },
            ..EngineSpec::default()
        };
        let engine = RunnerEngine::new(spec).unwrap();
        (
            engine.export_snapshot_json().unwrap(),
            engine.status().total_neurons,
        )
    }

    fn snapshot_request(payload_json: String) -> WorkspaceImportRequest {
        WorkspaceImportRequest {
            payload_json,
            kind: Some(EnginePayloadKind::Snapshot),
            replace_baseline: None,
            auto_start: None,
            neuron_model: None,
            learning_rule: None,
        }
    }

    fn total_neurons(handle: &WorkspaceHandle) -> usize {
        handle.engine.lock().unwrap().status().total_neurons
    }

    fn live_export(handle: &WorkspaceHandle) -> String {
        handle
            .engine
            .lock()
            .unwrap()
            .export_snapshot_json()
            .unwrap()
    }

    fn last_import_result(handle: &WorkspaceHandle) -> Option<String> {
        lock_ignoring_poison(&handle.last_import)
            .as_ref()
            .map(|outcome| outcome.result.clone())
    }

    /// Hold the next import of `handle` between its build and its install.
    fn gate_imports(handle: &WorkspaceHandle) -> Arc<ImportGate> {
        let gate = Arc::new(ImportGate::default());
        *lock_ignoring_poison(&handle.import_gate) = Some(gate.clone());
        gate
    }

    /// The charges and refunds import jobs made; `fail` refuses charges.
    #[derive(Default)]
    struct ChargeLog {
        debits: Mutex<Vec<String>>,
        refunds: Mutex<Vec<String>>,
        fail: AtomicBool,
    }

    impl ImportCharge for ChargeLog {
        fn charge(
            &self,
            job_id: &str,
        ) -> futures_util::future::BoxFuture<'static, anyhow::Result<()>> {
            let fail = self.fail.load(Ordering::SeqCst);
            if !fail {
                lock_ignoring_poison(&self.debits).push(job_id.to_string());
            }
            Box::pin(async move {
                if fail {
                    Err(anyhow!("insufficient tokens"))
                } else {
                    Ok(())
                }
            })
        }

        fn refund(&self, job_id: &str) -> futures_util::future::BoxFuture<'static, ()> {
            lock_ignoring_poison(&self.refunds).push(job_id.to_string());
            Box::pin(async {})
        }
    }

    impl ChargeLog {
        fn debits(&self) -> Vec<String> {
            lock_ignoring_poison(&self.debits).clone()
        }

        fn refunds(&self) -> Vec<String> {
            lock_ignoring_poison(&self.refunds).clone()
        }
    }

    /// Import `json` into alice's workspace `workspace`, charged to `log`.
    async fn import_charged(
        runtime: &RuntimeManager,
        workspace: &str,
        json: String,
        log: &Arc<ChargeLog>,
    ) -> anyhow::Result<WorkspaceDetailResponse> {
        runtime
            .import_workspace_json_charged(
                "alice",
                workspace,
                snapshot_request(json),
                WorkspaceLimits::default(),
                Some(log.clone() as Arc<dyn ImportCharge>),
            )
            .await
    }

    fn last_import(handle: &WorkspaceHandle) -> Option<WorkspaceImportOutcome> {
        lock_ignoring_poison(&handle.last_import).clone()
    }

    /// The request is dropped before the import commits (a client giving up
    /// on purpose, say): the import still installs and is charged exactly
    /// once, by the job, under its job id.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_dropped_request_is_still_charged_exactly_once() {
        let root = temp_root("import-charge-drop");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "pay").await;
        let (json, imported_neurons) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        let gate = gate_imports(&handle);
        let request = {
            let runtime = runtime.clone();
            let log = log.clone();
            tokio::spawn(async move { import_charged(&runtime, "pay", json, &log).await })
        };
        gate.prepared.notified().await;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        assert!(log.debits().is_empty(), "charged before the commit");
        gate.release.notify_one();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while last_import_result(&handle).as_deref() != Some("installed") {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the detached import did not install"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(total_neurons(&handle), imported_neurons);
        let outcome = last_import(&handle).unwrap();
        assert!(outcome.charged);
        assert_eq!(log.debits(), [outcome.job_id]);
        assert!(log.refunds().is_empty());
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A charge that fails installs nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_import_that_cannot_be_charged_installs_nothing() {
        let root = temp_root("import-charge-fail");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "broke").await;
        let before = live_export(&handle);
        let (json, _) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        log.fail.store(true, Ordering::SeqCst);
        let err = import_charged(&runtime, "broke", json, &log)
            .await
            .unwrap_err();
        assert!(err.is::<ImportChargeFailed>(), "{err:#}");
        assert_eq!(live_export(&handle), before);
        let outcome = last_import(&handle).unwrap();
        assert_eq!(outcome.result, "failed");
        assert!(!outcome.charged);
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A job's charge is made once and refunded once, whoever asks again.
    #[tokio::test]
    async fn a_job_is_charged_once_and_refunded_once() {
        let log = Arc::new(ChargeLog::default());
        let charge = JobCharge::new(log.clone(), "job-1".to_string());
        charge.charge().await.unwrap();
        charge.charge().await.unwrap();
        assert_eq!(log.debits(), ["job-1"]);
        assert!(charge.charged().await);
        charge.refund().await;
        charge.refund().await;
        assert_eq!(log.refunds(), ["job-1"]);
        assert!(
            charge.charge().await.is_err(),
            "charged again after a refund"
        );
        assert_eq!(log.debits(), ["job-1"]);
        assert_ne!(new_import_job_id(), new_import_job_id());
    }

    /// The request is dropped once the build is done (a client or proxy
    /// timeout) and the workspace stays busy for longer than the old 2 s
    /// lease wait: the import still installs and persists.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_import_outlives_its_dropped_request_and_a_busy_workspace() {
        let root = temp_root("import-detached");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "det").await;
        let (json, imported_neurons) = other_network_snapshot(23);
        let before = total_neurons(&handle);
        assert_ne!(before, imported_neurons);
        let gate = gate_imports(&handle);
        let request = {
            let runtime = runtime.clone();
            let json = json.clone();
            tokio::spawn(async move {
                runtime
                    .import_workspace_json("alice", "det", snapshot_request(json))
                    .await
            })
        };
        gate.prepared.notified().await;
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
        let lease = runtime
            .acquire_workspace_lease(&handle, Duration::from_secs(5))
            .await
            .unwrap();
        gate.release.notify_one();
        tokio::time::sleep(Duration::from_millis(2_500)).await;
        assert_eq!(
            total_neurons(&handle),
            before,
            "installed under a held lease"
        );
        drop(lease);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while last_import_result(&handle).as_deref() != Some("installed") {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the detached import did not install"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(total_neurons(&handle), imported_neurons);
        let on_disk = std::fs::read_to_string(handle.latest_snapshot_path()).unwrap();
        assert_eq!(
            on_disk,
            live_export(&handle),
            "the import was not persisted"
        );
        assert!(handle.import_statuses().is_empty());
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Once the cancel route answers `cancelled: true`, the import never
    /// replaces the running network, even when its build had finished.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_acknowledged_cancel_leaves_the_running_network() {
        let root = temp_root("import-cancel");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "can").await;
        let before = live_export(&handle);
        let (json, _) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        let gate = gate_imports(&handle);
        let request = {
            let runtime = runtime.clone();
            let log = log.clone();
            tokio::spawn(async move { import_charged(&runtime, "can", json, &log).await })
        };
        gate.prepared.notified().await;
        assert!(
            runtime
                .cancel_workspace_import("alice", "can")
                .await
                .unwrap()
        );
        gate.release.notify_one();
        let err = request.await.unwrap().unwrap_err();
        assert!(err.is::<crate::runner::ImportCancelled>(), "{err:#}");
        assert_eq!(live_export(&handle), before);
        assert_eq!(last_import_result(&handle).as_deref(), Some("cancelled"));
        assert!(log.debits().is_empty(), "a cancelled import was charged");
        // Nothing left to cancel.
        assert!(
            !runtime
                .cancel_workspace_import("alice", "can")
                .await
                .unwrap()
        );
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A workspace deleted while an import builds stays deleted: the import
    /// fails, recreates no directory and installs nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_workspace_deleted_during_an_import_stays_deleted() {
        let root = temp_root("import-delete");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "del").await;
        let (json, _) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        let gate = gate_imports(&handle);
        let request = {
            let runtime = runtime.clone();
            let log = log.clone();
            tokio::spawn(async move { import_charged(&runtime, "del", json, &log).await })
        };
        gate.prepared.notified().await;
        runtime.delete_workspace("alice", "del").await.unwrap();
        assert!(!handle.dir.exists());
        gate.release.notify_one();
        let err = request.await.unwrap().unwrap_err();
        assert!(err.is::<WorkspaceDeleted>(), "{err:#}");
        assert!(!handle.dir.exists(), "the import recreated the workspace");
        assert!(
            log.debits().is_empty(),
            "an import into a deleted workspace was charged"
        );
        assert!(runtime.workspace_handle("alice", "del").await.is_err());
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// Reset lands while an import builds: the import refuses to install
    /// over the newer engine instead of silently replacing it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_import_refuses_to_install_over_a_newer_engine() {
        let root = temp_root("import-conflict");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "cfl").await;
        let (json, _) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        let gate = gate_imports(&handle);
        let request = {
            let runtime = runtime.clone();
            let log = log.clone();
            tokio::spawn(async move { import_charged(&runtime, "cfl", json, &log).await })
        };
        gate.prepared.notified().await;
        *lock_ignoring_poison(&handle.import_gate) = None;
        runtime
            .control_workspace("alice", "cfl", WorkspaceControlAction::Reset)
            .await
            .unwrap();
        let after_reset = live_export(&handle);
        gate.release.notify_one();
        let err = request.await.unwrap().unwrap_err();
        assert!(err.is::<WorkspaceImportConflict>(), "{err:#}");
        assert_eq!(live_export(&handle), after_reset);
        assert!(log.debits().is_empty(), "a conflicting import was charged");
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// The cancel route cancels user imports only; a disk refresh or a
    /// Repeat/Reset never cancels a user import; a newer user import
    /// supersedes an older one; a registration ends even when its import
    /// unwinds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn import_registrations_are_kept_apart_by_kind() {
        let root = temp_root("import-kinds");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "kind").await;
        let user = ImportRegistration::begin(&handle, WorkspaceImportKind::User);
        let baseline = ImportRegistration::begin(&handle, WorkspaceImportKind::Baseline);
        let refresh = ImportRegistration::begin(&handle, WorkspaceImportKind::DiskRefresh);
        assert!(
            !user.control().is_cancelled(),
            "a refresh or Reset cancelled a user import"
        );
        let kinds: Vec<_> = handle.import_statuses().iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            [
                WorkspaceImportKind::DiskRefresh,
                WorkspaceImportKind::Baseline,
                WorkspaceImportKind::User
            ]
        );
        assert!(
            runtime
                .cancel_workspace_import("alice", "kind")
                .await
                .unwrap()
        );
        assert!(user.control().is_cancelled());
        assert!(!baseline.control().is_cancelled() && !refresh.control().is_cancelled());

        let older = ImportRegistration::begin(&handle, WorkspaceImportKind::User);
        let newer = ImportRegistration::begin(&handle, WorkspaceImportKind::User);
        assert!(older.control().is_cancelled() && !newer.control().is_cancelled());

        let unwound = {
            let handle = handle.clone();
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let _registration = ImportRegistration::begin(&handle, WorkspaceImportKind::User);
                panic!("the import failed");
            }))
        };
        assert!(unwound.is_err());
        drop((user, baseline, refresh, older, newer));
        assert!(
            handle.import_statuses().is_empty(),
            "a registration was left behind"
        );
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// An import with no memory headroom for the new engine is refused and
    /// leaves the running network.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_import_without_memory_headroom_is_refused() {
        let root = temp_root("import-memory");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "mem").await;
        let before = live_export(&handle);
        let (json, _) = other_network_snapshot(23);
        let log = Arc::new(ChargeLog::default());
        *lock_ignoring_poison(&runtime.import_admission.headroom_override) = Some(1 << 10);
        let err = import_charged(&runtime, "mem", json.clone(), &log)
            .await
            .unwrap_err();
        assert!(err.is::<ImportMemoryRefused>(), "{err:#}");
        assert_eq!(live_export(&handle), before);
        assert_eq!(last_import_result(&handle).as_deref(), Some("failed"));
        assert!(log.debits().is_empty(), "a refused import was charged");
        *lock_ignoring_poison(&runtime.import_admission.headroom_override) = Some(u64::MAX);
        import_charged(&runtime, "mem", json, &log).await.unwrap();
        assert_ne!(live_export(&handle), before);
        assert_eq!(log.debits().len(), 1);
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    /// A step captured state S; another writer's snapshot is imported before
    /// S is written: S must not overwrite the import.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_autosave_captured_before_an_import_does_not_overwrite_it() {
        let root = temp_root("import");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "imp").await;
        let (snapshot, generation) = {
            let mut engine = handle.engine.lock().unwrap();
            engine.step(None);
            let snapshot = engine.capture_snapshot();
            (snapshot, handle.persist.next_generation())
        };
        let foreign_json = {
            let mut engine = handle.engine.lock().unwrap();
            for _ in 0..4 {
                engine.step(None);
            }
            engine.export_snapshot_json().unwrap()
        };
        foreign_replace(&handle, &foreign_json);
        let memory = handle.manifest.read().await.updated_at_ms;
        let h = handle.clone();
        tokio::task::spawn_blocking(move || refresh_from_disk_blocking(&h, memory))
            .await
            .unwrap()
            .unwrap();
        queue_autosave(&handle, generation, now_ms(), snapshot);
        while handle.persist.in_flight.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            std::fs::read_to_string(handle.latest_snapshot_path()).unwrap(),
            foreign_json,
            "the older autosave overwrote the import"
        );
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_save_time_moves_only_when_the_snapshot_is_on_disk() {
        let root = temp_root("savetime");
        let runtime = runtime(&root, 2, 5).await;
        let handle = workspace(&runtime, "st").await;
        let saved_before = handle.manifest.read().await.last_saved_at_ms;
        handle
            .persist
            .autosave_delay_ms
            .store(800, Ordering::SeqCst);
        runtime
            .control_workspace("alice", "st", WorkspaceControlAction::Start)
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        while !handle.persist.in_flight.load(Ordering::SeqCst) {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(
            handle.manifest.read().await.last_saved_at_ms,
            saved_before,
            "save time advanced before the write"
        );
        let writes = handle.persist.snapshot_writes.load(Ordering::SeqCst);
        while handle.persist.snapshot_writes.load(Ordering::SeqCst) == writes {
            assert!(tokio::time::Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let after = handle.manifest.read().await.last_saved_at_ms;
        assert!(after > saved_before, "{after:?} vs {saved_before:?}");
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_foreign_manifest_skipped_for_a_newer_memory_one_is_retried() {
        let root = temp_root("manifest");
        let runtime = runtime_without_background(&root, 1000, u64::MAX).await;
        let handle = workspace(&runtime, "mf").await;
        handle.running.store(true, Ordering::SeqCst);
        let mut manifest = handle.manifest.read().await.clone();
        manifest.desired_running = false;
        let path = handle.manifest_path();
        let tmp = path.with_extension("foreign");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        let memory = handle.manifest.read().await.updated_at_ms;
        // The in-memory manifest changed after the caller read it: skipped.
        let h = handle.clone();
        tokio::task::spawn_blocking(move || refresh_from_disk_blocking(&h, memory.wrapping_sub(1)))
            .await
            .unwrap()
            .unwrap();
        assert!(
            handle.running.load(Ordering::SeqCst),
            "applied over a newer manifest"
        );
        // A later pass applies it. Like the production refresh loop, read the
        // in-memory timestamp on each pass: a pass is skipped while
        // background persistence holds the writer, which a loaded machine
        // can hit, so one pass alone is not guaranteed to apply it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while handle.running.load(Ordering::SeqCst) {
            assert!(tokio::time::Instant::now() < deadline, "never retried");
            let memory = handle.manifest.read().await.updated_at_ms;
            let h = handle.clone();
            tokio::task::spawn_blocking(move || refresh_from_disk_blocking(&h, memory))
                .await
                .unwrap()
                .unwrap();
            if handle.running.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
        runtime.shutdown().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
