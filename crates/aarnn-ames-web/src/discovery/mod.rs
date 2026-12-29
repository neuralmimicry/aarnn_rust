// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Autonomous circuit discovery: AMES decides what to search next, runs the
//! kernel harnesses as low-priority cluster jobs, ranks what comes back,
//! keeps the best-known circuit per kernel and context, asks for hardware
//! windows a person must approve, and learns the device model's error from
//! hardware measurements. The design is `docs/ames/autonomous-discovery.md`.
//!
//! The loop runs as one background task beside the hub. Every external call
//! (Slurm commands, Gail, Conductor, Prometheus) is bounded and made off the
//! request path; handlers read snapshots and never wait for the loop.
//! `AMES_DISCOVERY` is `off` (default), `plan` (prioritise, queue, rank and
//! publish, but submit nothing) or `run`.

pub mod calibration;
pub mod intel;
pub mod interweave;
pub mod provider;
pub mod registry;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use aarnn_fpaa_orchestrator::working::{self, Use};

use crate::App;
use crate::events::Event;
use crate::store::now_unix;
use intel::{ConductorConfig, GailConfig, GailOutcome, PrometheusConfig, Proposal};
use provider::{JobSpec, JobState, LocalProvider, Provider, Room, SlurmConfig, SlurmProvider};
use registry::{Digest, Params, Ranked, Registry, Verdict, context_key};

const MAX_TASKS: usize = 500;
const MAX_RESULTS: usize = 2000;
const MAX_DECISIONS: usize = 1000;
const MAX_PROMOTIONS: usize = 500;
const MAX_APPROVALS: usize = 200;
const MAX_NOTES: usize = 50;
const MAX_PROPOSALS: usize = 200;
/// A HIL window is never longer.
pub const HIL_WINDOW_MAX_MIN: u32 = 45;

/// The Pi.Ka safety rules every hardware window carries.
pub const PIKA_SAFETY: &[&str] = &[
    "at most one decoded byte off design at a time",
    "never drive IO5",
    "no guessed frame headers or ids",
    "no probing of undecoded bank 01/02 bytes",
    "one-byte pokes on prescaled clocks only",
    "heal the board after each window",
    "temperature guard: stop if the board runs hot",
    "windows of 45 minutes at most",
    "back up board.json and caps.json before anything changes",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Off,
    Plan,
    Run,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    None,
    Local,
    Slurm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryConfig {
    pub mode: Mode,
    pub tick: Duration,
    pub registry_file: Option<PathBuf>,
    /// Where jobs write (`<work_dir>/<task>/out/digest.json`); for Slurm it
    /// must be shared storage the hub can read.
    pub work_dir: Option<PathBuf>,
    /// Directories scanned for `digest.json` from runs made by hand.
    pub import_dirs: Vec<PathBuf>,
    pub provider: ProviderKind,
    pub ames_bin: String,
    pub cpus: u32,
    pub mem_mb: u64,
    pub time_limit_s: u64,
    pub device_seeds: u32,
    pub max_concurrent: usize,
    pub max_jobs_per_day: u32,
    pub max_attempts: u32,
    pub queue_max: usize,
    /// Seeds run for one context and device when the verdict is borderline.
    pub max_seeds: u64,
    /// Cancel our running jobs when another user's job has waited this long.
    pub yield_after_s: f64,
    pub slurm: SlurmConfig,
    /// Refuse to submit without a working capacity signal.
    pub require_signals: bool,
    pub prometheus: Option<PrometheusConfig>,
    pub gail: Option<GailConfig>,
    pub conductor: Option<ConductorConfig>,
    pub hil_max_open: usize,
    /// Usefulness weights (PROPOSED): which results the bounded state keeps
    /// when it is full (set from `AMES_USEFULNESS_WEIGHTS`).
    #[serde(default)]
    pub weights: crate::usefulness::Weights,
    /// Results kept in the state at most (`AMES_DISCOVERY_MAX_RESULTS`).
    #[serde(default = "default_max_results")]
    pub max_results: usize,
    /// Interwoven merging of compatible circuits (`AMES_INTERWEAVE*`).
    pub interweave: interweave::InterweaveConfig,
}

fn default_max_results() -> usize {
    MAX_RESULTS
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            mode: Mode::Off,
            tick: Duration::from_secs(30),
            registry_file: None,
            work_dir: None,
            import_dirs: Vec::new(),
            provider: ProviderKind::None,
            ames_bin: "ames".into(),
            cpus: 4,
            mem_mb: 4096,
            time_limit_s: 1800,
            device_seeds: 8,
            max_concurrent: 1,
            max_jobs_per_day: 24,
            max_attempts: 2,
            queue_max: 12,
            max_seeds: 3,
            yield_after_s: 60.0,
            slurm: SlurmConfig::default(),
            require_signals: true,
            prometheus: None,
            gail: None,
            conductor: None,
            hil_max_open: 3,
            weights: crate::usefulness::Weights::default(),
            max_results: MAX_RESULTS,
            interweave: interweave::InterweaveConfig::default(),
        }
    }
}

fn var(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn pos(k: &str, default: f64) -> Result<f64, String> {
    match var(k) {
        None => Ok(default),
        Some(v) => v
            .parse::<f64>()
            .ok()
            .filter(|x| x.is_finite() && *x > 0.0)
            .ok_or_else(|| format!("{k}={v} is not a positive number")),
    }
}

fn list(k: &str) -> Vec<String> {
    var(k)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

impl DiscoveryConfig {
    pub fn from_env(state_dir: Option<&Path>) -> Result<Self, String> {
        let mut c = Self {
            mode: match var("AMES_DISCOVERY")
                .as_deref()
                .map(str::to_ascii_lowercase)
            {
                None => Mode::Off,
                Some(m) if m == "off" || m == "0" => Mode::Off,
                Some(m) if m == "plan" => Mode::Plan,
                Some(m) if m == "run" => Mode::Run,
                Some(m) => return Err(format!("AMES_DISCOVERY={m}: use off, plan or run")),
            },
            ..Self::default()
        };
        c.tick = Duration::from_secs_f64(pos("AMES_DISCOVERY_TICK_S", 30.0)?.max(1.0));
        c.registry_file = var("AMES_DISCOVERY_REGISTRY").map(PathBuf::from);
        c.work_dir = var("AMES_DISCOVERY_WORK_DIR")
            .map(PathBuf::from)
            .or_else(|| state_dir.map(|d| d.join("discovery-jobs")));
        c.import_dirs = list("AMES_DISCOVERY_IMPORT_DIRS")
            .into_iter()
            .map(PathBuf::from)
            .collect();
        c.provider = match var("AMES_DISCOVERY_PROVIDER").as_deref() {
            None | Some("none") => ProviderKind::None,
            Some("local") => ProviderKind::Local,
            Some("slurm") => ProviderKind::Slurm,
            Some(p) => {
                return Err(format!(
                    "AMES_DISCOVERY_PROVIDER={p}: use none, local or slurm"
                ));
            }
        };
        if let Some(b) = var("AMES_DISCOVERY_AMES_BIN") {
            c.ames_bin = b;
        }
        c.cpus = pos("AMES_DISCOVERY_CPUS", 4.0)?.min(32.0) as u32;
        c.mem_mb = pos("AMES_DISCOVERY_MEM_MB", 4096.0)?.min(32_768.0) as u64;
        c.time_limit_s = pos("AMES_DISCOVERY_TIME_LIMIT_S", 1800.0)?.min(86_400.0) as u64;
        c.device_seeds = pos("AMES_DISCOVERY_DEVICE_SEEDS", 8.0)?.min(64.0) as u32;
        c.max_concurrent = pos("AMES_DISCOVERY_MAX_CONCURRENT", 1.0)?.min(8.0) as usize;
        c.max_jobs_per_day = pos("AMES_DISCOVERY_MAX_JOBS_PER_DAY", 24.0)? as u32;
        c.yield_after_s = pos("AMES_DISCOVERY_SLURM_YIELD_S", 60.0)?;
        c.slurm.partition = var("AMES_DISCOVERY_SLURM_PARTITION").unwrap_or(c.slurm.partition);
        c.slurm.nodes = list("AMES_DISCOVERY_SLURM_NODES");
        c.slurm.nice = pos("AMES_DISCOVERY_SLURM_NICE", 5000.0)? as u32;
        c.slurm.min_idle = pos("AMES_DISCOVERY_SLURM_MIN_IDLE", 1.0)? as u32;
        c.slurm.bin_dir = var("AMES_DISCOVERY_SLURM_BIN_DIR").map(PathBuf::from);
        c.slurm.ames_bin = c.ames_bin.clone();
        c.max_results =
            pos("AMES_DISCOVERY_MAX_RESULTS", MAX_RESULTS as f64)?.clamp(1.0, 1e6) as usize;
        c.require_signals = !matches!(
            var("AMES_DISCOVERY_REQUIRE_SIGNALS").as_deref(),
            Some("0" | "off" | "false")
        );
        c.prometheus = var("AMES_DISCOVERY_PROMETHEUS_URL").map(|url| PrometheusConfig {
            url,
            token_file: var("AMES_DISCOVERY_PROMETHEUS_TOKEN_FILE").map(PathBuf::from),
        });
        // The adviser is off without a token: no credential, no calls.
        if let (Some(url), Some(tok)) = (var("AMES_GAIL_URL"), var("AMES_GAIL_TOKEN_FILE")) {
            let mut g = GailConfig::new(url, PathBuf::from(tok));
            if let Some(m) = var("AMES_GAIL_MODEL") {
                g.model = m;
            }
            g.min_interval_s = pos("AMES_GAIL_MIN_INTERVAL_S", 3600.0)?.max(300.0);
            g.max_per_day = pos("AMES_GAIL_MAX_PER_DAY", 12.0)?.min(48.0) as u32;
            g.max_load = var("AMES_GAIL_MAX_LOAD")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            c.gail = Some(g);
        }
        if let (Some(url), Some(tok)) =
            (var("AMES_CONDUCTOR_URL"), var("AMES_CONDUCTOR_TOKEN_FILE"))
        {
            c.conductor = Some(ConductorConfig {
                url,
                token_file: PathBuf::from(tok),
                human_tag: var("AMES_CONDUCTOR_HUMAN_TAG").unwrap_or_else(|| "human-only".into()),
            });
        }
        c.interweave = interweave::InterweaveConfig::from_env()?;
        Ok(c)
    }
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    Queued,
    Submitted,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl TaskState {
    fn active(self) -> bool {
        matches!(self, TaskState::Submitted | TaskState::Running)
    }
    fn open(self) -> bool {
        matches!(
            self,
            TaskState::Queued | TaskState::Submitted | TaskState::Running
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub kernel: String,
    pub harness: String,
    pub device: String,
    pub params: Params,
    pub context: String,
    pub seed: u64,
    /// `registry`, `gail` or `operator`.
    pub source: String,
    pub reason: String,
    pub tier: u8,
    pub state: TaskState,
    pub provider: Option<String>,
    pub handle: Option<String>,
    pub dir: Option<PathBuf>,
    pub created_unix_s: f64,
    pub submitted_unix_s: Option<f64>,
    pub finished_unix_s: Option<f64>,
    pub attempts: u32,
    pub error: Option<String>,
    pub result_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultEntry {
    pub id: String,
    pub task_id: Option<String>,
    pub kernel: String,
    pub context: String,
    pub device_profile: String,
    pub seed: u64,
    pub ingested_unix_s: f64,
    /// `job` or `import`.
    pub source: String,
    pub path: Option<String>,
    pub digest: Digest,
    /// The run's files were deleted under storage pressure; the digest here
    /// stays, so the result still ranks and is never run again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned: Option<Pruned>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pruned {
    pub unix_s: f64,
    pub bytes: u64,
    pub files: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Decision {
    pub unix_s: f64,
    pub kind: String,
    pub kernel: Option<String>,
    pub task: Option<String>,
    pub summary: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Promotion {
    pub id: String,
    pub unix_s: f64,
    pub kernel: String,
    pub context: String,
    pub device: String,
    pub candidate: String,
    pub verdict: Verdict,
    pub verdict_label: String,
    pub worst_ratio: f64,
    pub per_chip: u32,
    pub previous: Option<String>,
    pub result_id: String,
    /// `recorded`, `hil_requested`, `hil_blocked` or `hil_deferred`.
    pub state: String,
    pub detail: String,
    pub approval: Option<String>,
    /// The uses the promoted design is working for (`functional`,
    /// `biological`): the gate it passed.
    #[serde(default)]
    pub working_for: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConductorLink {
    /// `off`, `pending`, `filed` or `failed`.
    pub state: String,
    pub work_item: Option<String>,
    pub attempts: u32,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Approval {
    pub id: String,
    pub unix_s: f64,
    pub kind: String,
    pub kernel: String,
    pub context: String,
    pub device: String,
    pub candidate: String,
    pub result_id: String,
    /// `awaiting_approval`, `approved` or `rejected`.
    pub state: String,
    pub decided_by: Option<String>,
    pub decided_unix_s: Option<f64>,
    pub note: Option<String>,
    pub board: Option<String>,
    pub board_consumers: u64,
    pub window_max_min: u32,
    pub plan: Vec<String>,
    pub safety: Vec<String>,
    pub conductor: ConductorLink,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProposedContext {
    pub kernel: String,
    pub params: Params,
    pub context: String,
    pub source: String,
    pub hypothesis: String,
    pub unix_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdviserNote {
    pub unix_s: f64,
    pub kernel: String,
    /// `reply`, `skipped` or `failed`.
    pub outcome: String,
    pub detail: String,
    pub critique: String,
    pub explanation: String,
    pub proposals: Vec<Proposal>,
    pub refused: Vec<String>,
    pub model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AdviserState {
    pub last_call_unix_s: f64,
    pub day: u64,
    pub calls_today: u32,
    pub backoff_until_unix_s: f64,
    #[serde(skip)]
    pub in_flight: bool,
    pub notes: VecDeque<AdviserNote>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct State {
    pub schema: u32,
    pub seq: u64,
    pub tasks: Vec<Task>,
    pub results: Vec<ResultEntry>,
    pub decisions: VecDeque<Decision>,
    pub promotions: Vec<Promotion>,
    pub approvals: Vec<Approval>,
    pub proposals: Vec<ProposedContext>,
    pub adviser: AdviserState,
    /// `path|size|mtime` of imported digests.
    pub imported: BTreeSet<String>,
    pub jobs_day: u64,
    pub jobs_today: u32,
    /// Interwoven merging: passes, decisions per membership, evaluations.
    #[serde(default, deserialize_with = "interweave::lenient")]
    pub interweave: interweave::InterweaveState,
}

impl State {
    fn next_id(&mut self, prefix: &str) -> String {
        self.seq += 1;
        format!("{prefix}-{}", self.seq)
    }

    fn decide(
        &mut self,
        kind: &str,
        kernel: Option<&str>,
        task: Option<&str>,
        summary: String,
        reasons: Vec<String>,
    ) {
        if self.decisions.len() >= MAX_DECISIONS {
            self.decisions.pop_front();
        }
        self.decisions.push_back(Decision {
            unix_s: now_unix(),
            kind: kind.into(),
            kernel: kernel.map(str::to_string),
            task: task.map(str::to_string),
            summary,
            reasons,
        });
    }

    /// Bounds the state. Results beyond `max_results` go least useful
    /// first; a result with a working design, or a promoted one, is kept
    /// (its run files are left on disk: only storage pressure deletes them).
    fn trim(&mut self, max_results: usize, w: &crate::usefulness::Weights) {
        if self.results.len() > max_results {
            let promoted: BTreeSet<String> = self
                .promotions
                .iter()
                .map(|p| p.result_id.clone())
                .collect();
            let mut scored: Vec<(bool, f64, f64, String)> = self
                .results
                .iter()
                .map(|r| {
                    let rows: Vec<crate::usefulness::Row> = r
                        .digest
                        .candidates
                        .iter()
                        .map(|c| crate::usefulness::design_row(r, c, false, w))
                        .collect();
                    let keep = promoted.contains(&r.id) || rows.iter().any(|x| x.working());
                    let best = rows.iter().map(|x| x.usefulness.score).fold(0.0, f64::max);
                    (keep, best, r.ingested_unix_s, r.id.clone())
                })
                .filter(|x| !x.0)
                .collect();
            scored.sort_by(|a, b| {
                a.1.total_cmp(&b.1)
                    .then(a.2.total_cmp(&b.2))
                    .then(a.3.cmp(&b.3))
            });
            let excess = self.results.len() - max_results;
            let drop: BTreeSet<String> = scored.into_iter().take(excess).map(|x| x.3).collect();
            if !drop.is_empty() {
                self.results.retain(|r| !drop.contains(&r.id));
                let n = drop.len();
                self.decide(
                    "trim",
                    None,
                    None,
                    format!("dropped the {n} least useful non-working result(s) from the state (cap {max_results})"),
                    vec!["their run files stay on disk until storage pressure; working and promoted results are always kept".into()],
                );
            }
        }
        if self.tasks.len() > MAX_TASKS {
            let excess = self.tasks.len() - MAX_TASKS;
            let mut dropped = 0;
            self.tasks.retain(|t| {
                if dropped < excess && !t.state.open() {
                    dropped += 1;
                    false
                } else {
                    true
                }
            });
        }
        if self.promotions.len() > MAX_PROMOTIONS {
            self.promotions
                .drain(..self.promotions.len() - MAX_PROMOTIONS);
        }
        if self.approvals.len() > MAX_APPROVALS {
            let excess = self.approvals.len() - MAX_APPROVALS;
            let mut dropped = 0;
            self.approvals.retain(|a| {
                if dropped < excess && a.state != "awaiting_approval" {
                    dropped += 1;
                    false
                } else {
                    true
                }
            });
        }
        while self.adviser.notes.len() > MAX_NOTES {
            self.adviser.notes.pop_front();
        }
        if self.proposals.len() > MAX_PROPOSALS {
            self.proposals.drain(..self.proposals.len() - MAX_PROPOSALS);
        }
    }

    /// Ranked candidates of one kernel, context and device.
    pub fn ranked(&self, kernel: &str, context: &str, device: &str) -> Vec<Ranked> {
        registry::rank(
            self.results
                .iter()
                .filter(|r| {
                    r.kernel == kernel && r.context == context && r.device_profile == device
                })
                .flat_map(|r| {
                    r.digest
                        .candidates
                        .iter()
                        .map(|c| (r.id.clone(), r.seed, r.device_profile.clone(), c.clone()))
                })
                .collect(),
        )
    }

    fn seeds_done(&self, kernel: &str, context: &str, device: &str) -> BTreeSet<u64> {
        self.results
            .iter()
            .filter(|r| r.kernel == kernel && r.context == context && r.device_profile == device)
            .map(|r| r.seed)
            .collect()
    }
}

// ---------------------------------------------------------------- priorities

/// What one kernel should get next, and why. Tiers are lexicographic (no
/// weighted score): 0 = demanded and no functional design yet; 1 =
/// demanded and no biological design yet; 2 = demanded, contexts untested;
/// 3 = not demanded, contexts untested; 4 = nothing left to run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KernelPriority {
    pub kernel: String,
    pub catalogue: Vec<String>,
    pub tier: u8,
    pub tier_label: &'static str,
    pub wanted: u64,
    pub decode_or_build: bool,
    pub best_verdict: Option<Verdict>,
    pub best_per_chip: Option<u32>,
    pub work_total: usize,
    pub work_left: usize,
    pub next: Option<WorkItem>,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WorkItem {
    pub params: Params,
    pub context: String,
    pub device: String,
    pub seed: u64,
    pub source: String,
    pub hypothesis: Option<String>,
}

fn tier_label(t: u8) -> &'static str {
    match t {
        0 => "wanted, no functional design yet",
        1 => "wanted, no biological design yet",
        2 => "wanted, contexts untested",
        3 => "not wanted now, contexts untested",
        _ => "nothing left to run (needs new hypotheses)",
    }
}

/// The (context, device, seed) runs a kernel still needs, in order:
/// registry contexts, then adviser proposals; measured device first; a new
/// seed only where the best candidate's verdict is borderline.
pub fn work_for(
    reg: &Registry,
    state: &State,
    kernel: &str,
    max_seeds: u64,
) -> (usize, Vec<WorkItem>) {
    let Some(k) = reg.kernel(kernel) else {
        return (0, Vec::new());
    };
    let mut contexts: Vec<(Params, String, Option<String>)> = k
        .contexts
        .iter()
        .filter_map(|c| k.complete(c).ok())
        .map(|p| (p, "registry".to_string(), None))
        .collect();
    for p in state.proposals.iter().filter(|p| p.kernel == kernel) {
        if let Ok(full) = k.complete(&p.params) {
            contexts.push((full, p.source.clone(), Some(p.hypothesis.clone())));
        }
    }
    let mut seen = BTreeSet::new();
    let mut total = 0;
    let mut left = Vec::new();
    for (params, source, hypothesis) in contexts {
        let ctx = context_key(&params);
        if !seen.insert(ctx.clone()) {
            continue;
        }
        for d in reg.devices_ordered() {
            total += 1;
            let seeds = state.seeds_done(kernel, &ctx, &d.id);
            let next_seed = if seeds.is_empty() {
                Some(1)
            } else {
                let ranked = state.ranked(kernel, &ctx, &d.id);
                let unsure = ranked
                    .first()
                    .is_some_and(|b| registry::borderline(&b.candidate));
                let n = seeds.iter().max().copied().unwrap_or(0);
                (unsure && (seeds.len() as u64) < max_seeds).then_some(n + 1)
            };
            if let Some(seed) = next_seed {
                left.push(WorkItem {
                    params: params.clone(),
                    context: ctx.clone(),
                    device: d.id.clone(),
                    seed,
                    source: source.clone(),
                    hypothesis: hypothesis.clone(),
                });
            }
        }
    }
    (total, left)
}

/// Demand per catalogue kernel (instances wanted by live nodes) and the
/// catalogue kernels the hub says to decode or build.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DemandView {
    pub wanted: BTreeMap<String, u64>,
    pub decode_or_build: BTreeSet<String>,
}

impl DemandView {
    pub fn from_capacity(cap: &crate::capacity::Capacity) -> Self {
        let mut d = Self::default();
        for (k, _host, n) in &cap.kernel_demand {
            *d.wanted.entry(k.clone()).or_default() += n;
        }
        for r in &cap.recommendations {
            if r.kind == "decode_or_build_kernel" {
                d.decode_or_build.insert(r.where_.clone());
            }
        }
        d
    }
}

pub fn prioritise(
    reg: &Registry,
    state: &State,
    demand: &DemandView,
    max_seeds: u64,
) -> Vec<KernelPriority> {
    let mut out: Vec<KernelPriority> = reg
        .kernels
        .iter()
        .map(|k| {
            let wanted: u64 = k.catalogue.iter().map(|c| demand.wanted.get(c).copied().unwrap_or(0)).sum();
            let dob = k.catalogue.iter().any(|c| demand.decode_or_build.contains(c));
            let all = registry::rank(
                state
                    .results
                    .iter()
                    .filter(|r| r.kernel == k.id)
                    .flat_map(|r| {
                        r.digest
                            .candidates
                            .iter()
                            .map(|c| (r.id.clone(), r.seed, r.device_profile.clone(), c.clone()))
                    })
                    .collect(),
            );
            let best = all.first();
            let best_verdict = best.map(|b| b.verdict);
            let best_per_chip = all
                .iter()
                .filter(|r| r.verdict.passes_functional())
                .map(|r| r.candidate.per_chip)
                .max();
            let (total, left) = work_for(reg, state, &k.id, max_seeds);
            let has_func = best_verdict.is_some_and(Verdict::passes_functional);
            let has_bio = best_verdict == Some(Verdict::Biological);
            let tier = if left.is_empty() {
                4
            } else if wanted > 0 && !has_func {
                0
            } else if wanted > 0 && !has_bio {
                1
            } else if wanted > 0 {
                2
            } else {
                3
            };
            let mut reasons = Vec::new();
            if wanted > 0 {
                reasons.push(format!("nodes want {wanted} instance(s) of {}", k.catalogue.join(", ")));
            } else {
                reasons.push("no live demand reported".into());
            }
            if dob {
                reasons.push("the hub recommends decoding or building it (no hardware implementation)".into());
            }
            match best {
                None => reasons.push("no result yet".into()),
                Some(b) => reasons.push(format!(
                    "best so far: {} ({}, worst ratio {:.3}, {} per chip)",
                    b.candidate.name, b.verdict_label, b.candidate.worst_ratio_max, b.candidate.per_chip
                )),
            }
            if let Some(pc) = best_per_chip.filter(|_| wanted > 0) {
                let chips = wanted.div_ceil(u64::from(pc.max(1)));
                reasons.push(format!(
                    "packing: the best functional design fits {pc} per chip, so the demand needs {chips} chip(s)"
                ));
            }
            reasons.push(format!("{} of {total} context/device runs still to do", left.len()));
            if left.is_empty() && tier == 4 && wanted > 0 && !has_bio {
                reasons.push("every registered context is tested: new hypotheses needed (adviser or operator)".into());
            }
            KernelPriority {
                kernel: k.id.clone(),
                catalogue: k.catalogue.clone(),
                tier,
                tier_label: tier_label(tier),
                wanted,
                decode_or_build: dob,
                best_verdict,
                best_per_chip,
                work_total: total,
                work_left: left.len(),
                next: left.into_iter().next(),
                reasons,
            }
        })
        .collect();
    out.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then(b.decode_or_build.cmp(&a.decode_or_build))
            .then(b.wanted.cmp(&a.wanted))
            .then(b.work_left.cmp(&a.work_left))
            .then(a.kernel.cmp(&b.kernel))
    });
    out
}

/// Adds queued tasks from the priorities, one per kernel per pass, up to
/// `queue_max` open tasks. Returns the ids queued.
pub fn refill(
    reg: &Registry,
    state: &mut State,
    pri: &[KernelPriority],
    cfg: &DiscoveryConfig,
) -> Vec<String> {
    let mut queued = Vec::new();
    loop {
        let mut added = false;
        for p in pri.iter().filter(|p| p.tier < 4) {
            if state.tasks.iter().filter(|t| t.state.open()).count() >= cfg.queue_max {
                return queued;
            }
            let (_, left) = work_for(reg, state, &p.kernel, cfg.max_seeds);
            let item = left.into_iter().find(|w| {
                !state.tasks.iter().any(|t| {
                    t.kernel == p.kernel
                        && t.context == w.context
                        && t.device == w.device
                        && t.seed == w.seed
                        && (t.state.open()
                            || t.attempts >= cfg.max_attempts
                            || t.state == TaskState::Succeeded)
                })
            });
            let Some(w) = item else {
                continue;
            };
            let Some(k) = reg.kernel(&p.kernel) else {
                continue;
            };
            let id = state.next_id("t");
            let mut reasons = p.reasons.clone();
            if let Some(h) = &w.hypothesis {
                reasons.push(format!("hypothesis ({}): {h}", w.source));
            }
            let reason = format!("tier {} ({})", p.tier, p.tier_label);
            state.decide(
                "queued",
                Some(&p.kernel),
                Some(&id),
                format!(
                    "queued {} {} on {} seed {}",
                    p.kernel, w.context, w.device, w.seed
                ),
                reasons,
            );
            state.tasks.push(Task {
                id: id.clone(),
                kernel: p.kernel.clone(),
                harness: k.harness.clone(),
                device: w.device,
                params: w.params,
                context: w.context,
                seed: w.seed,
                source: w.source,
                reason,
                tier: p.tier,
                state: TaskState::Queued,
                provider: None,
                handle: None,
                dir: None,
                created_unix_s: now_unix(),
                submitted_unix_s: None,
                finished_unix_s: None,
                attempts: 0,
                error: None,
                result_id: None,
            });
            queued.push(id);
            added = true;
        }
        if !added {
            return queued;
        }
    }
}

// ---------------------------------------------------------------- service

/// Why the loop may or may not submit now.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Gates {
    pub checked_unix_s: f64,
    pub ok: bool,
    pub reason: String,
    pub running: usize,
    pub max_concurrent: usize,
    pub jobs_today: u32,
    pub max_jobs_per_day: u32,
    pub pressure_hosts: Vec<String>,
    pub signal: String,
    pub room: Option<Room>,
}

pub struct Discovery {
    pub cfg: DiscoveryConfig,
    pub registry: Registry,
    pub registry_error: Option<String>,
    pub state: Mutex<State>,
    provider: Option<Arc<dyn Provider>>,
    path: Option<PathBuf>,
    dirty: AtomicBool,
    pub gates: Mutex<Gates>,
    pub priorities: Mutex<Vec<KernelPriority>>,
    pub demand: Mutex<DemandView>,
    foreign_since: Mutex<Option<Instant>>,
    conductor_in_flight: AtomicBool,
    /// An interweave pass is running (never two at once).
    pub interweave_in_flight: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Discovery {
    pub fn new(cfg: DiscoveryConfig, state_dir: Option<&Path>) -> Self {
        let (registry, registry_error) = match Registry::load(cfg.registry_file.as_deref()) {
            Ok(r) => (r, None),
            Err(e) => (
                Registry::builtin(),
                Some(format!("{e}; using the built-in registry")),
            ),
        };
        let provider: Option<Arc<dyn Provider>> = match cfg.provider {
            ProviderKind::None => None,
            ProviderKind::Local => Some(Arc::new(LocalProvider::new(
                cfg.ames_bin.clone(),
                cfg.mem_mb,
            ))),
            ProviderKind::Slurm => Some(Arc::new(SlurmProvider {
                cfg: cfg.slurm.clone(),
            })),
        };
        let path = state_dir.map(|d| d.join("discovery.json"));
        let mut state = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<State>(&b).ok())
            .unwrap_or_default();
        state.schema = 1;
        Self {
            cfg,
            registry,
            registry_error,
            state: Mutex::new(state),
            provider,
            path,
            dirty: AtomicBool::new(false),
            gates: Mutex::new(Gates::default()),
            priorities: Mutex::new(Vec::new()),
            demand: Mutex::new(DemandView::default()),
            foreign_since: Mutex::new(None),
            conductor_in_flight: AtomicBool::new(false),
            interweave_in_flight: AtomicBool::new(false),
        }
    }

    /// For tests: a provider other than the configured one.
    pub fn with_provider(mut self, p: Arc<dyn Provider>) -> Self {
        self.provider = Some(p);
        self
    }

    fn touch(&self) {
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// Writes the state file when it changed (blocking).
    pub fn save_if_dirty(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return Ok(());
        }
        let bytes = {
            let mut s = lock(&self.state);
            s.trim(self.cfg.max_results, &self.cfg.weights);
            serde_json::to_vec(&*s).map_err(std::io::Error::other)?
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, path)
    }
}

fn emit(app: &App, kind: &str, data: Value) {
    let _ = app.events.send(Event::discovery(kind, data));
}

/// The loop: one tick every `tick` until shutdown.
pub async fn run(app: Arc<App>) {
    let mut shutdown = app.shutdown.clone();
    let mut every = tokio::time::interval(app.discovery.cfg.tick);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() { break; }
            }
            _ = every.tick() => {
                tick(&app).await;
            }
        }
    }
    let a = app.clone();
    let _ = tokio::task::spawn_blocking(move || a.discovery.save_if_dirty()).await;
}

/// One pass: read demand, take finished jobs in, rank, queue, maybe submit,
/// maybe consult, persist.
pub async fn tick(app: &Arc<App>) {
    let d = &app.discovery;
    if d.cfg.mode == Mode::Off {
        return;
    }
    let a = app.clone();
    if let Ok(cap) = tokio::task::spawn_blocking(move || crate::api::capacity_now(&a)).await {
        *lock(&d.demand) = DemandView::from_capacity(&cap);
    }
    import(app).await;
    poll(app).await;
    let demand = lock(&d.demand).clone();
    let (pri, queued) = {
        let mut s = lock(&d.state);
        let pri = prioritise(&d.registry, &s, &demand, d.cfg.max_seeds);
        let queued = refill(&d.registry, &mut s, &pri, &d.cfg);
        (pri, queued)
    };
    if !queued.is_empty() {
        d.touch();
        emit(app, "queue", json!({"queued": queued}));
    }
    *lock(&d.priorities) = pri;
    if d.cfg.mode == Mode::Run {
        submit(app).await;
    } else {
        let mut g = lock(&d.gates);
        g.checked_unix_s = now_unix();
        g.ok = false;
        g.reason = "plan mode: nothing is submitted".into();
    }
    adviser(app);
    conductor(app);
    interweave::maybe_start(app);
    let a = app.clone();
    if let Ok(Err(e)) = tokio::task::spawn_blocking(move || a.discovery.save_if_dirty()).await {
        eprintln!("ames-web: discovery state: {e}");
    }
}

/// Digests from runs made by hand.
async fn import(app: &Arc<App>) {
    let d = &app.discovery;
    if d.cfg.import_dirs.is_empty() {
        return;
    }
    let dirs = d.cfg.import_dirs.clone();
    let seen = lock(&d.state).imported.clone();
    let found = tokio::task::spawn_blocking(move || {
        let mut out = Vec::new();
        for dir in dirs {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            for e in rd.filter_map(Result::ok).take(4096) {
                let p = e.path().join("digest.json");
                let Ok(meta) = std::fs::metadata(&p) else {
                    continue;
                };
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                let key = format!("{}|{}|{mtime}", p.display(), meta.len());
                if seen.contains(&key) {
                    continue;
                }
                let parsed = std::fs::read(&p)
                    .map_err(|e| e.to_string())
                    .and_then(|b| registry::parse_digest(&b));
                out.push((key, p, parsed));
            }
        }
        out
    })
    .await
    .unwrap_or_default();
    for (key, path, parsed) in found {
        let mut s = lock(&d.state);
        s.imported.insert(key);
        match parsed {
            Ok(dg) => {
                drop(s);
                if let Err(e) = ingest(app, None, dg, "import", Some(path.display().to_string())) {
                    lock(&d.state).decide(
                        "import_refused",
                        None,
                        None,
                        format!("{}: {e}", path.display()),
                        vec![],
                    );
                }
            }
            Err(e) => s.decide(
                "import_refused",
                None,
                None,
                format!("{}: {e}", path.display()),
                vec![],
            ),
        }
        d.touch();
    }
}

/// Stores a digest as a result, then checks for a new best.
fn ingest(
    app: &Arc<App>,
    task: Option<&str>,
    dg: Digest,
    source: &str,
    path: Option<String>,
) -> Result<String, String> {
    let d = &app.discovery;
    let k = d
        .registry
        .kernel(&dg.kernel)
        .ok_or_else(|| format!("kernel {} is not in the registry", dg.kernel))?;
    let params = k.complete(&dg.params)?;
    let ctx = context_key(&params);
    if d.registry.device(&dg.device_profile).is_none() {
        return Err(format!(
            "device {} is not in the registry",
            dg.device_profile
        ));
    }
    let mut s = lock(&d.state);
    let before = s
        .ranked(&dg.kernel, &ctx, &dg.device_profile)
        .into_iter()
        .next();
    let id = s.next_id("r");
    let (kernel, device, seed) = (dg.kernel.clone(), dg.device_profile.clone(), dg.seed);
    let n = dg.candidates.len();
    s.results.push(ResultEntry {
        id: id.clone(),
        task_id: task.map(str::to_string),
        kernel: kernel.clone(),
        context: ctx.clone(),
        device_profile: device.clone(),
        seed,
        ingested_unix_s: now_unix(),
        source: source.into(),
        path,
        digest: dg,
        pruned: None,
    });
    s.decide(
        "result",
        Some(&kernel),
        task,
        format!(
            "result {id}: {kernel} {ctx} on {device} seed {seed}, {n} candidate(s) (SIMULATED)"
        ),
        vec![],
    );
    let after = s.ranked(&kernel, &ctx, &device).into_iter().next();
    if let Some(best) = after {
        // A new best design, not a new seed of the same one.
        let improved = before
            .as_ref()
            .is_none_or(|b| b.candidate.name != best.candidate.name);
        // Only a working design is promoted: the functional verdict on every
        // held-out instance and no design-rule violation.
        let ev = crate::usefulness::design_evidence(&best.candidate);
        if improved && working::design_working(&ev, Use::Functional) {
            promote(
                app,
                &mut s,
                &kernel,
                &ctx,
                &device,
                &best,
                before.as_ref().map(|b| b.candidate.name.clone()),
            );
        }
    }
    drop(s);
    d.touch();
    emit(app, "result", json!({"id": id, "kernel": kernel}));
    Ok(id)
}

/// A new best-known design: recorded, and offered for a hardware window
/// when the kernel has a hardware path, the device model is the measured
/// one and nodes want it. Never run on hardware by AMES itself.
fn promote(
    app: &App,
    s: &mut State,
    kernel: &str,
    ctx: &str,
    device: &str,
    best: &Ranked,
    previous: Option<String>,
) {
    let d = &app.discovery;
    let Some(k) = d.registry.kernel(kernel) else {
        return;
    };
    let pid = s.next_id("p");
    let demand = lock(&d.demand).clone();
    let wanted: u64 = k
        .catalogue
        .iter()
        .map(|c| demand.wanted.get(c).copied().unwrap_or(0))
        .sum();
    let open = s
        .approvals
        .iter()
        .filter(|a| a.state == "awaiting_approval")
        .count();
    let open_for_kernel = s
        .approvals
        .iter()
        .any(|a| a.state == "awaiting_approval" && a.kernel == kernel);
    let measured = d
        .registry
        .device(device)
        .is_some_and(|x| x.status == "measured");
    let (state, detail) = if !k.hil.possible {
        (
            "hil_blocked",
            k.hil
                .blocker
                .clone()
                .unwrap_or_else(|| "no hardware path".into()),
        )
    } else if !measured {
        (
            "recorded",
            "datasheet device model: a hardware window waits for a result on the measured model"
                .to_string(),
        )
    } else if wanted == 0 {
        (
            "recorded",
            "no node wants this kernel now: no hardware window asked".to_string(),
        )
    } else if open_for_kernel || open >= d.cfg.hil_max_open {
        (
            "hil_deferred",
            "a hardware window is already waiting for approval".to_string(),
        )
    } else {
        (
            "hil_requested",
            "a hardware window was asked; a person must approve it".to_string(),
        )
    };
    let mut approval = None;
    if state == "hil_requested" {
        let aid = s.next_id("hil");
        let (board, consumers) = quiet_board(app);
        let board_note = match &board {
            Some(b) => format!("board {b} (consumers now: {consumers})"),
            None => "no live, healthy board now".to_string(),
        };
        let plan = vec![
            format!(
                "Agree a window of at most {HIL_WINDOW_MAX_MIN} minutes on {board_note}, when it carries no live consumer (layers fall back to software on their own if a board stops being usable)."
            ),
            "Back up board.json and caps.json on the board host.".into(),
            format!(
                "Path: {}. Requires: {}.",
                k.hil.path.clone().unwrap_or_default(),
                k.hil.requires.clone().unwrap_or_default()
            ),
            format!(
                "Write candidate '{}' section codes one decoded bank-A byte at a time on prescaled clocks; measure each section's time constant and leak against the simulated design (result {}).",
                best.candidate.name, best.result_id
            ),
            "Heal the board, restore the backed-up design and check the gateway heartbeat is healthy again.".into(),
            "Record the measurements as a hardware provenance record (SPICE netlist, connections, description, kernel portion) only if the measured section matches.".into(),
        ];
        let conductor = ConductorLink {
            state: if d.cfg.conductor.is_some() {
                "pending"
            } else {
                "off"
            }
            .into(),
            work_item: None,
            attempts: 0,
            error: None,
        };
        s.approvals.push(Approval {
            id: aid.clone(),
            unix_s: now_unix(),
            kind: "hil_window".into(),
            kernel: kernel.into(),
            context: ctx.into(),
            device: device.into(),
            candidate: best.candidate.name.clone(),
            result_id: best.result_id.clone(),
            state: "awaiting_approval".into(),
            decided_by: None,
            decided_unix_s: None,
            note: None,
            board,
            board_consumers: consumers,
            window_max_min: HIL_WINDOW_MAX_MIN,
            plan,
            safety: PIKA_SAFETY.iter().map(|x| x.to_string()).collect(),
            conductor,
        });
        approval = Some(aid);
    }
    s.decide(
        "promotion",
        Some(kernel),
        None,
        format!(
            "new best for {kernel} {ctx} on {device}: {} ({})",
            best.candidate.name, best.verdict_label
        ),
        vec![detail.clone()],
    );
    s.promotions.push(Promotion {
        id: pid,
        unix_s: now_unix(),
        kernel: kernel.into(),
        context: ctx.into(),
        device: device.into(),
        candidate: best.candidate.name.clone(),
        verdict: best.verdict,
        verdict_label: best.verdict_label.into(),
        worst_ratio: best.candidate.worst_ratio_max,
        per_chip: best.candidate.per_chip,
        previous,
        result_id: best.result_id.clone(),
        state: state.into(),
        detail,
        approval,
        working_for: working::design_uses(&crate::usefulness::design_evidence(&best.candidate))
            .into_iter()
            .map(|u| u.name().to_string())
            .collect(),
    });
}

/// The live, healthy board with the fewest consumers.
fn quiet_board(app: &App) -> (Option<String>, u64) {
    let now = now_unix();
    app.fleet
        .boards()
        .into_iter()
        .filter(|b| {
            crate::fleet::live(b.received_unix_s, b.heartbeat.interval_s, now)
                && b.heartbeat.healthy
                && !b.heartbeat.needs_heal
        })
        .map(|b| {
            let consumers: u64 = b
                .heartbeat
                .circuits
                .iter()
                .map(|c| c.consumer_count())
                .sum();
            (b.heartbeat.board_id.clone(), consumers)
        })
        .min_by_key(|(id, c)| (*c, id.clone()))
        .map_or((None, 0), |(id, c)| (Some(id), c))
}

async fn poll(app: &Arc<App>) {
    let d = &app.discovery;
    let Some(provider) = d.provider.clone() else {
        return;
    };
    let active: Vec<Task> = lock(&d.state)
        .tasks
        .iter()
        .filter(|t| t.state.active())
        .cloned()
        .collect();
    for t in active {
        let Some(handle) = t.handle.clone() else {
            continue;
        };
        let p = provider.clone();
        let h = handle.clone();
        let st = tokio::task::spawn_blocking(move || p.poll(&h))
            .await
            .unwrap_or(JobState::Gone);
        let overdue = t
            .submitted_unix_s
            .is_some_and(|s| now_unix() - s > (d.cfg.time_limit_s + 600) as f64);
        let digest_path = t
            .dir
            .as_ref()
            .map(|dir| dir.join("out").join("digest.json"));
        let outcome = match st {
            JobState::Pending | JobState::Running if overdue => {
                let p = provider.clone();
                let h = handle.clone();
                let _ = tokio::task::spawn_blocking(move || p.cancel(&h)).await;
                Some(Err("over its time limit: cancelled".to_string()))
            }
            JobState::Pending => {
                set_state(d, &t.id, TaskState::Submitted);
                None
            }
            JobState::Running => {
                if t.state != TaskState::Running {
                    set_state(d, &t.id, TaskState::Running);
                    emit(app, "task", json!({"id": t.id, "state": "running"}));
                }
                None
            }
            JobState::Done | JobState::Gone => {
                let read = match &digest_path {
                    Some(p) => {
                        let p = p.clone();
                        tokio::task::spawn_blocking(move || std::fs::read(&p))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r.map_err(|e| e.to_string()))
                    }
                    None => Err("no job directory".into()),
                };
                let reg = &d.registry;
                Some(
                    read.and_then(|b| registry::parse_digest(&b))
                        .and_then(|dg| {
                            let ctx = reg
                                .kernel(&dg.kernel)
                                .and_then(|k| k.complete(&dg.params).ok())
                                .map(|p| context_key(&p));
                            if dg.kernel != t.kernel
                                || dg.device_profile != t.device
                                || dg.seed != t.seed
                                || ctx.as_deref() != Some(t.context.as_str())
                            {
                                Err("the digest does not match the task".into())
                            } else {
                                Ok(dg)
                            }
                        }),
                )
                .map(|r| {
                    r.map_err(|e| {
                        if st == JobState::Gone {
                            format!("job lost: {e}")
                        } else {
                            format!("no usable digest: {e}")
                        }
                    })
                })
            }
            JobState::Failed(why) => Some(Err(format!("job failed: {why}"))),
        };
        match outcome {
            None => {}
            Some(Ok(dg)) => {
                let path = digest_path.map(|p| p.display().to_string());
                match ingest(app, Some(&t.id), dg, "job", path) {
                    Ok(rid) => finish(app, &t.id, TaskState::Succeeded, None, Some(rid)),
                    Err(e) => finish(app, &t.id, TaskState::Failed, Some(e), None),
                }
            }
            Some(Err(e)) => {
                let retry = t.attempts + 1 < d.cfg.max_attempts;
                {
                    let mut s = lock(&d.state);
                    if let Some(x) = s.tasks.iter_mut().find(|x| x.id == t.id) {
                        x.attempts += 1;
                    }
                }
                if retry {
                    finish(app, &t.id, TaskState::Queued, Some(e), None);
                } else {
                    finish(app, &t.id, TaskState::Failed, Some(e), None);
                }
            }
        }
    }
}

fn set_state(d: &Discovery, id: &str, st: TaskState) {
    let mut s = lock(&d.state);
    if let Some(t) = s.tasks.iter_mut().find(|t| t.id == id && t.state != st) {
        t.state = st;
        d.touch();
    }
}

fn finish(app: &App, id: &str, st: TaskState, error: Option<String>, result: Option<String>) {
    let d = &app.discovery;
    let mut s = lock(&d.state);
    let Some(t) = s.tasks.iter_mut().find(|t| t.id == id) else {
        return;
    };
    t.state = st;
    t.error = error.clone();
    t.result_id = result.clone();
    if st == TaskState::Queued {
        t.handle = None;
        t.submitted_unix_s = None;
    } else {
        t.finished_unix_s = Some(now_unix());
    }
    let kernel = t.kernel.clone();
    let summary = match (st, &error) {
        (TaskState::Succeeded, _) => format!(
            "task {id} finished: result {}",
            result.clone().unwrap_or_default()
        ),
        (TaskState::Queued, Some(e)) => format!("task {id} will be retried: {e}"),
        (_, Some(e)) => format!("task {id} {:?}: {e}", st).to_lowercase(),
        _ => format!("task {id} {st:?}").to_lowercase(),
    };
    s.decide("task", Some(&kernel), Some(id), summary, vec![]);
    drop(s);
    d.touch();
    emit(app, "task", json!({"id": id, "state": st}));
}

fn day(unix: f64) -> u64 {
    (unix / 86_400.0) as u64
}

async fn submit(app: &Arc<App>) {
    let d = &app.discovery;
    let now = now_unix();
    let mut g = Gates {
        checked_unix_s: now,
        max_concurrent: d.cfg.max_concurrent,
        max_jobs_per_day: d.cfg.max_jobs_per_day,
        ..Gates::default()
    };
    {
        let mut s = lock(&d.state);
        if s.jobs_day != day(now) {
            s.jobs_day = day(now);
            s.jobs_today = 0;
        }
        g.jobs_today = s.jobs_today;
        g.running = s.tasks.iter().filter(|t| t.state.active()).count();
    }
    // Capacity signals first: hosts under memory pressure get nothing.
    let mut pressure = BTreeSet::new();
    let signal_ok = match &d.cfg.prometheus {
        Some(p) => match intel::memory_pressure(&app.http, p).await {
            Ok(h) => {
                g.signal = if h.is_empty() {
                    "Prometheus: no memory alert firing".into()
                } else {
                    format!(
                        "Prometheus: memory alerts on {}",
                        h.iter().cloned().collect::<Vec<_>>().join(", ")
                    )
                };
                pressure = h;
                true
            }
            Err(e) => {
                g.signal = format!("Prometheus unreachable: {e}");
                false
            }
        },
        None => {
            g.signal = "no capacity signal configured (AMES_DISCOVERY_PROMETHEUS_URL)".into();
            false
        }
    };
    g.pressure_hosts = pressure.iter().cloned().collect();
    let room = match d.provider.clone() {
        Some(p) => {
            let mem = d.cfg.mem_mb;
            let ex = pressure.clone();
            tokio::task::spawn_blocking(move || p.room(mem, &ex))
                .await
                .ok()
        }
        None => None,
    };
    // Yield: another user's job has waited too long behind ours.
    if let Some(r) = &room {
        let waited = {
            let mut since = lock(&d.foreign_since);
            if r.foreign_pending > 0 {
                Some(since.get_or_insert_with(Instant::now).elapsed())
            } else {
                *since = None;
                None
            }
        };
        if waited.is_some_and(|w| w >= Duration::from_secs_f64(d.cfg.yield_after_s))
            && g.running > 0
        {
            yield_jobs(app).await;
            *lock(&d.foreign_since) = None;
            g.running = 0;
        }
    }
    g.room = room.clone();
    let queued = lock(&d.state)
        .tasks
        .iter()
        .any(|t| t.state == TaskState::Queued);
    let reason = if d.provider.is_none() {
        Some("no job provider configured (AMES_DISCOVERY_PROVIDER)".to_string())
    } else if d.cfg.work_dir.is_none() {
        Some("no work directory (AMES_DISCOVERY_WORK_DIR)".into())
    } else if g.running >= d.cfg.max_concurrent {
        Some(format!(
            "{} job(s) running, the cap is {}",
            g.running, d.cfg.max_concurrent
        ))
    } else if g.jobs_today >= d.cfg.max_jobs_per_day {
        Some(format!(
            "{} job(s) today, the cap is {}",
            g.jobs_today, d.cfg.max_jobs_per_day
        ))
    } else if !signal_ok && d.cfg.require_signals {
        Some(format!(
            "{} (required: AMES_DISCOVERY_REQUIRE_SIGNALS)",
            g.signal
        ))
    } else if !queued {
        Some("nothing queued".into())
    } else {
        room.as_ref().filter(|r| !r.ok).map(|r| r.reason.clone())
    };
    g.ok = reason.is_none();
    g.reason = reason.clone().unwrap_or_else(|| "submitting".into());
    let changed = {
        let mut old = lock(&d.gates);
        let changed = old.reason != g.reason;
        *old = g.clone();
        changed
    };
    if let Some(r) = reason {
        if changed {
            lock(&d.state).decide(
                "deferred",
                None,
                None,
                format!("not submitting: {r}"),
                vec![],
            );
            d.touch();
            emit(app, "gates", json!({"reason": r}));
        }
        return;
    }
    let (Some(provider), Some(work)) = (d.provider.clone(), d.cfg.work_dir.clone()) else {
        return;
    };
    let task = {
        let s = lock(&d.state);
        s.tasks
            .iter()
            .filter(|t| t.state == TaskState::Queued)
            .min_by(|a, b| {
                a.tier
                    .cmp(&b.tier)
                    .then(a.created_unix_s.total_cmp(&b.created_unix_s))
            })
            .cloned()
    };
    let Some(task) = task else { return };
    let Some(k) = d.registry.kernel(&task.kernel) else {
        return;
    };
    let dir = work.join(&task.id);
    let mut args = vec![
        "--device".to_string(),
        task.device.clone(),
        "kernel".into(),
        task.harness.clone(),
        "--out".into(),
        dir.join("out").display().to_string(),
        "--seed".into(),
        task.seed.to_string(),
        "--threads".into(),
        d.cfg.cpus.to_string(),
        "--device-seeds".into(),
        d.cfg.device_seeds.to_string(),
    ];
    args.extend(k.args(&task.params));
    let spec = JobSpec {
        task_id: task.id.clone(),
        args,
        dir: dir.clone(),
        cpus: d.cfg.cpus,
        mem_mb: d.cfg.mem_mb,
        time_limit_s: d.cfg.time_limit_s,
    };
    let nodes = room.map(|r| r.nodes).unwrap_or_default();
    let p = provider.clone();
    let res = tokio::task::spawn_blocking(move || p.submit(&spec, &nodes))
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    let mut s = lock(&d.state);
    match res {
        Ok(handle) => {
            s.jobs_today += 1;
            let name = provider.name();
            if let Some(t) = s.tasks.iter_mut().find(|t| t.id == task.id) {
                t.state = TaskState::Submitted;
                t.handle = Some(handle.clone());
                t.provider = Some(name.into());
                t.dir = Some(dir);
                t.submitted_unix_s = Some(now_unix());
            }
            s.decide(
                "submitted",
                Some(&task.kernel),
                Some(&task.id),
                format!("submitted {} to {name} as {handle}", task.id),
                vec![
                    task.reason.clone(),
                    g.room.map(|r| r.reason).unwrap_or_default(),
                    g.signal.clone(),
                ],
            );
        }
        Err(e) => {
            if let Some(t) = s.tasks.iter_mut().find(|t| t.id == task.id) {
                t.attempts += 1;
                t.error = Some(e.clone());
                if t.attempts >= d.cfg.max_attempts {
                    t.state = TaskState::Failed;
                    t.finished_unix_s = Some(now_unix());
                }
            }
            s.decide(
                "submit_failed",
                Some(&task.kernel),
                Some(&task.id),
                format!("submit failed: {e}"),
                vec![],
            );
        }
    }
    drop(s);
    d.touch();
    emit(app, "task", json!({"id": task.id}));
}

/// Cancels our running jobs so other users' work can start; they are
/// queued again without counting an attempt.
async fn yield_jobs(app: &Arc<App>) {
    let d = &app.discovery;
    let Some(provider) = d.provider.clone() else {
        return;
    };
    let active: Vec<Task> = lock(&d.state)
        .tasks
        .iter()
        .filter(|t| t.state.active())
        .cloned()
        .collect();
    for t in active {
        if let Some(h) = t.handle.clone() {
            let p = provider.clone();
            let _ = tokio::task::spawn_blocking(move || p.cancel(&h)).await;
        }
        finish(
            app,
            &t.id,
            TaskState::Queued,
            Some("yielded to another user's pending job".into()),
            None,
        );
    }
}

/// Starts one adviser consultation when due (never waits for it).
fn adviser(app: &Arc<App>) {
    let d = &app.discovery;
    let Some(cfg) = d.cfg.gail.clone() else {
        return;
    };
    let now = now_unix();
    let pri = lock(&d.priorities).clone();
    let pick = {
        let mut s = lock(&d.state);
        let a = &mut s.adviser;
        if a.day != day(now) {
            a.day = day(now);
            a.calls_today = 0;
        }
        if a.in_flight
            || a.calls_today >= cfg.max_per_day
            || now - a.last_call_unix_s < cfg.min_interval_s
            || now < a.backoff_until_unix_s
        {
            return;
        }
        // The kernel most in need of new hypotheses: wanted, short of a
        // biological design, and not consulted in the last day.
        let recent = |k: &str| {
            a.notes
                .iter()
                .any(|n| n.kernel == k && now - n.unix_s < 86_400.0)
        };
        let pick = pri
            .iter()
            .filter(|p| {
                p.wanted > 0 && p.best_verdict != Some(Verdict::Biological) && !recent(&p.kernel)
            })
            .min_by_key(|p| (p.work_left > 0, p.tier))
            .map(|p| p.kernel.clone());
        if pick.is_some() {
            a.in_flight = true;
            a.last_call_unix_s = now;
        }
        pick
    };
    let Some(kernel) = pick else { return };
    let (tested, front) = {
        let s = lock(&d.state);
        let mut tested: Vec<String> = s
            .results
            .iter()
            .filter(|r| r.kernel == kernel)
            .map(|r| format!("{} on {}", r.context, r.device_profile))
            .collect();
        tested.sort();
        tested.dedup();
        let front: Vec<Value> = registry::rank(
            s.results
                .iter()
                .filter(|r| r.kernel == kernel)
                .flat_map(|r| r.digest.candidates.iter().map(|c| (r.id.clone(), r.seed, r.device_profile.clone(), c.clone())))
                .collect(),
        )
        .into_iter()
        .take(6)
        .map(|r| json!({"name": r.candidate.name, "context": s.results.iter().find(|x| x.id == r.result_id).map(|x| x.context.clone()), "verdict": r.verdict, "worst_ratio": r.candidate.worst_ratio_max, "per_chip": r.candidate.per_chip, "host_budget": r.host_budget, "functional": format!("{}/{}", r.candidate.functional_pass, r.candidate.devices), "biological": format!("{}/{}", r.candidate.biological_pass, r.candidate.devices)}))
        .collect();
        (tested, front)
    };
    let app = app.clone();
    tokio::spawn(async move {
        let d = &app.discovery;
        let out = intel::consult(&app.http, &cfg, &d.registry, &kernel, &tested, &front).await;
        let now = now_unix();
        let mut s = lock(&d.state);
        s.adviser.in_flight = false;
        let note = match out {
            GailOutcome::Reply(r) => {
                s.adviser.calls_today += 1;
                for p in &r.proposals {
                    let ctx = context_key(&p.params);
                    if !s
                        .proposals
                        .iter()
                        .any(|x| x.kernel == kernel && x.context == ctx)
                    {
                        s.proposals.push(ProposedContext {
                            kernel: kernel.clone(),
                            params: p.params.clone(),
                            context: ctx,
                            source: "gail".into(),
                            hypothesis: p.hypothesis.clone(),
                            unix_s: now,
                        });
                    }
                }
                AdviserNote {
                    unix_s: now,
                    kernel: kernel.clone(),
                    outcome: "reply".into(),
                    detail: format!(
                        "{} proposal(s) accepted for simulation, {} refused",
                        r.proposals.len(),
                        r.refused.len()
                    ),
                    critique: r.critique,
                    explanation: r.explanation,
                    proposals: r.proposals,
                    refused: r.refused,
                    model: r.model,
                }
            }
            GailOutcome::Skipped(why) => AdviserNote {
                unix_s: now,
                kernel: kernel.clone(),
                outcome: "skipped".into(),
                detail: why,
                critique: String::new(),
                explanation: String::new(),
                proposals: vec![],
                refused: vec![],
                model: String::new(),
            },
            GailOutcome::Failed(why) => {
                s.adviser.calls_today += 1;
                s.adviser.backoff_until_unix_s = now + 6.0 * 3600.0;
                AdviserNote {
                    unix_s: now,
                    kernel: kernel.clone(),
                    outcome: "failed".into(),
                    detail: why,
                    critique: String::new(),
                    explanation: String::new(),
                    proposals: vec![],
                    refused: vec![],
                    model: String::new(),
                }
            }
        };
        let summary = format!(
            "adviser (Gail) on {kernel}: {} ({})",
            note.outcome, note.detail
        );
        s.decide("adviser", Some(&kernel), None, summary, vec!["LLM commentary is a hypothesis, never evidence: proposals are simulated before anything else".into()]);
        s.adviser.notes.push_back(note);
        drop(s);
        d.touch();
        emit(&app, "adviser", json!({"kernel": kernel}));
    });
}

/// Files waiting hardware windows in Conductor as human-only work items.
fn conductor(app: &Arc<App>) {
    let d = &app.discovery;
    let Some(cfg) = d.cfg.conductor.clone() else {
        return;
    };
    if d.conductor_in_flight.swap(true, Ordering::AcqRel) {
        return;
    }
    let pending: Vec<Approval> = lock(&d.state)
        .approvals
        .iter()
        .filter(|a| {
            a.state == "awaiting_approval"
                && a.conductor.state == "pending"
                && a.conductor.attempts < 3
        })
        .cloned()
        .collect();
    let app = app.clone();
    tokio::spawn(async move {
        let d = &app.discovery;
        for a in pending {
            let item = intel::work_item(
                &format!(
                    "AMES: hardware window for {} candidate {}",
                    a.kernel, a.candidate
                ),
                &format!(
                    "AMES discovery found a new best-known {} design ({}, context {}, SIMULATED on {}). It asks for a Pi.Ka window of at most {} minutes to measure it. Approve or reject it in AMES ({}); AMES never runs hardware itself.\n\nPlan:\n- {}\n\nSafety:\n- {}",
                    a.kernel,
                    a.candidate,
                    a.context,
                    a.device,
                    a.window_max_min,
                    a.id,
                    a.plan.join("\n- "),
                    a.safety.join("\n- ")
                ),
                &["ames", "hil-window", cfg.human_tag.as_str()],
                json!({"kind": "ames_hil_window", "approval": a.id, "kernel": a.kernel, "context": a.context, "candidate": a.candidate, "board": a.board, "steps": a.plan, "safety": a.safety}),
                &format!("ames-hil:{}", a.id),
            );
            let res = intel::file_work_item(&app.http, &cfg, &item).await;
            let mut s = lock(&d.state);
            if let Some(x) = s.approvals.iter_mut().find(|x| x.id == a.id) {
                x.conductor.attempts += 1;
                match res {
                    Ok(id) => {
                        x.conductor.state = "filed".into();
                        x.conductor.work_item = Some(id);
                        x.conductor.error = None;
                    }
                    Err(e) => {
                        x.conductor.error = Some(e);
                        if x.conductor.attempts >= 3 {
                            x.conductor.state = "failed".into();
                        }
                    }
                }
            }
            drop(s);
            d.touch();
        }
        d.conductor_in_flight.store(false, Ordering::Release);
    });
}

/// A person approves or rejects a waiting hardware window.
pub fn decide_approval(
    d: &Discovery,
    id: &str,
    approve: bool,
    who: &str,
    note: Option<String>,
) -> Result<Approval, String> {
    let mut s = lock(&d.state);
    let a = s
        .approvals
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or("no such approval")?;
    if a.state != "awaiting_approval" {
        return Err(format!("already {}", a.state));
    }
    a.state = if approve { "approved" } else { "rejected" }.into();
    a.decided_by = Some(who.chars().take(128).collect());
    a.decided_unix_s = Some(now_unix());
    a.note = note.map(|n| n.chars().filter(|c| !c.is_control()).take(1000).collect());
    let out = a.clone();
    s.decide(
        "approval",
        Some(&out.kernel),
        None,
        format!("{} {} by {who}", out.id, out.state),
        vec![if approve {
            "an operator runs the window with the Pi.Ka tooling under the safety rules; AMES does not run hardware".into()
        } else {
            "no hardware window".into()
        }],
    );
    drop(s);
    d.touch();
    Ok(out)
}

// ---------------------------------------------------------------- views

/// The gate `/discovery/best` applies, in words.
pub const BEST_GATE: &str = "Only working circuits: a kernel design needs the verdict its use needs (functional, or biological for a biomimetic use) on every held-out instance and no design-rule violation; a hardware entry needs the provenance-log acceptance (healthy, within tolerance, reward beating the bar plus margin) on a physical FPAA. Nodes recheck every entry from the counts and evidence given here.";

/// The fields a node needs to recheck a design itself.
fn design_entry(
    k: &str,
    catalogue: Option<Vec<String>>,
    c: &str,
    dev: &str,
    best: &Ranked,
    w: &crate::usefulness::Weights,
) -> Value {
    let ev = crate::usefulness::design_evidence(&best.candidate);
    let axes = crate::usefulness::design_axes(&best.candidate, ev.hardware_validated);
    json!({
        "kernel": k,
        "catalogue": catalogue,
        "context": c,
        "device": dev,
        "substrate": "simulated",
        "status": "SIMULATED",
        "hardware_validated": ev.hardware_validated,
        "candidate": best.candidate.name,
        "description": best.candidate.description,
        "verdict": best.verdict,
        "verdict_label": best.verdict_label,
        "devices": best.candidate.devices,
        "functional_pass": best.candidate.functional_pass,
        "biological_pass": best.candidate.biological_pass,
        "violations": best.candidate.violations,
        "functional": format!("{}/{}", best.candidate.functional_pass, best.candidate.devices),
        "biological": format!("{}/{}", best.candidate.biological_pass, best.candidate.devices),
        "worst_ratio": best.candidate.worst_ratio_max,
        "per_chip": best.candidate.per_chip,
        "host_budget": best.host_budget,
        "result_id": best.result_id,
        "working_for": working::design_uses(&ev).into_iter().map(Use::name).collect::<Vec<_>>(),
        "usefulness": crate::usefulness::score(&axes, w),
    })
}

/// The best-known design per kernel, context and device (simulated), and
/// the best hardware rhythm circuit per orchestrator context (measured):
/// what node orchestrators pull. By default only circuits working for `u`
/// are returned (the best-ranked working candidate of each group; a group
/// with none is withheld); `include_all` returns the best-ranked candidate
/// whatever its verdict, for AMES-internal views.
pub fn best_known(app: &App, u: Use, include_all: bool) -> Value {
    let d = &app.discovery;
    let w = &d.cfg.weights;
    let s = lock(&d.state);
    let mut keys: BTreeSet<(String, String, String)> = BTreeSet::new();
    for r in &s.results {
        keys.insert((
            r.kernel.clone(),
            r.context.clone(),
            r.device_profile.clone(),
        ));
    }
    let mut withheld: Vec<Value> = Vec::new();
    let mut kernels: Vec<Value> = Vec::new();
    for (k, c, dev) in keys {
        let ranked = s.ranked(&k, &c, &dev);
        let catalogue = d.registry.kernel(&k).map(|x| x.catalogue.clone());
        let pick = if include_all {
            ranked.first()
        } else {
            ranked.iter().find(|r| {
                working::design_working(&crate::usefulness::design_evidence(&r.candidate), u)
            })
        };
        match pick {
            Some(best) => kernels.push(design_entry(&k, catalogue, &c, &dev, best, w)),
            None => {
                if let Some(top) = ranked.first() {
                    withheld.push(json!({
                        "kernel": k, "context": c, "device": dev,
                        "candidates": ranked.len(),
                        "best_ranked": top.candidate.name,
                        "why": working::design_refusals(&crate::usefulness::design_evidence(&top.candidate), u),
                    }));
                }
            }
        }
    }
    drop(s);
    // Hardware entries are for physical FPAAs: the hardware form of the use.
    let hw_use = if u.biological() {
        Use::HardwareBiological
    } else {
        Use::Hardware
    };
    let mut rhythm: BTreeMap<String, (f64, Value)> = BTreeMap::new();
    let mut hw_withheld = 0usize;
    for e in app.store.all() {
        let r = &e.record;
        if r.substrate != aarnn_fpaa_orchestrator::circuit::Substrate::FpaaHardware {
            continue;
        }
        let ok = working::record_working(r, hw_use);
        if !ok && !include_all {
            hw_withheld += 1;
            continue;
        }
        let key = r.aarnn.context.clone();
        if rhythm
            .get(&key)
            .is_none_or(|(best, _)| r.evidence.reward > *best)
        {
            rhythm.insert(
                key.clone(),
                (
                    r.evidence.reward,
                    json!({
                        "kernel": r.aarnn.kernel, "context": key, "substrate": "fpaa_hardware",
                        "circuit": e.id, "reward": r.evidence.reward, "measured_hz": r.behaviour.measured_hz,
                        "board": r.fpaa.board_id, "node_id": r.origin.as_ref().and_then(|o| o.node_id.clone()),
                        "hardware_validated": ok,
                        "working_for": working::record_uses(r).into_iter().map(Use::name).collect::<Vec<_>>(),
                        "evidence": working::RecordEvidence::to_json(r),
                    }),
                ),
            );
        }
    }
    json!({
        "generated_unix_s": now_unix(),
        "use": u.name(),
        "include": if include_all { "all" } else { "working" },
        "gate": if include_all { "none: AMES-internal view, NOT for deployment (include=all)" } else { BEST_GATE },
        "kernels": kernels,
        "hardware": rhythm.into_values().map(|(_, v)| v).collect::<Vec<_>>(),
        "withheld": withheld,
        "hardware_withheld": hw_withheld,
        "note": "Kernel designs are SIMULATED results of the AMES harnesses; only `hardware` entries were measured on a chip. A functional-only design is never biological mimicry.",
    })
}

/// Fronts per kernel, context and device. By default only candidates
/// working for some use are listed (`include_all` lists every candidate
/// for the AMES research views); counts always cover everything.
pub fn fronts(app: &App, include_all: bool) -> Value {
    let d = &app.discovery;
    let s = lock(&d.state);
    let mut groups: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    for r in &s.results {
        *groups
            .entry((
                r.kernel.clone(),
                r.context.clone(),
                r.device_profile.clone(),
            ))
            .or_default() += 1;
    }
    let list: Vec<Value> = groups
        .into_iter()
        .map(|((k, c, dev), n)| {
            let ranked = s.ranked(&k, &c, &dev);
            let total = ranked.len();
            let biological = ranked
                .iter()
                .filter(|r| r.verdict == Verdict::Biological)
                .count();
            let functional_only = ranked
                .iter()
                .filter(|r| r.verdict == Verdict::FunctionalOnly)
                .count();
            let shown: Vec<Value> = ranked
                .into_iter()
                .filter_map(|r| {
                    let uses =
                        working::design_uses(&crate::usefulness::design_evidence(&r.candidate));
                    if uses.is_empty() && !include_all {
                        return None;
                    }
                    let mut v = json!(r);
                    v["working_for"] = json!(uses.into_iter().map(Use::name).collect::<Vec<_>>());
                    Some(v)
                })
                .take(24)
                .collect();
            json!({
                "kernel": k, "context": c, "device": dev, "results": n,
                "candidates": total,
                "biological": biological,
                "functional_only": functional_only,
                "ranked": shown,
            })
        })
        .collect();
    json!({"groups": list, "include": if include_all { "all" } else { "working" }, "objectives": ["worst metric-to-threshold ratio (lower)", "instances per chip (higher)", "host reads and writes per step (lower)", "instances in real time on the measured Pi.Ka host path (higher)"], "rule": "functional-first, then biological: a candidate failing the functional verdict ranks after every one that passes, a functional-only one after every biological one; within a verdict a design the board's measured host path can feed in real time ranks first; biological and functional fronts are kept apart"})
}

/// What a storage pass needs from the discovery state (cloned under the
/// lock, so the pass itself never holds it).
pub fn storage_view(
    app: &App,
) -> (
    Vec<ResultEntry>,
    BTreeSet<String>,
    BTreeMap<String, String>,
    Vec<Promotion>,
) {
    let s = lock(&app.discovery.state);
    let open = s
        .tasks
        .iter()
        .filter(|t| t.state.open())
        .map(|t| t.id.clone())
        .collect();
    let kernels = s
        .tasks
        .iter()
        .map(|t| (t.id.clone(), t.kernel.clone()))
        .collect();
    (s.results.clone(), open, kernels, s.promotions.clone())
}

/// Marks results whose run files a storage pass deleted. Their digests
/// stay, so they still rank and are never run again.
pub fn mark_pruned(app: &App, pruned: &[(String, u64, u64)]) {
    if pruned.is_empty() {
        return;
    }
    let now = now_unix();
    {
        let mut s = lock(&app.discovery.state);
        for (id, bytes, files) in pruned {
            if let Some(r) = s.results.iter_mut().find(|r| &r.id == id) {
                let prev = r.pruned.take();
                r.pruned = Some(Pruned {
                    unix_s: now,
                    bytes: prev.as_ref().map_or(0, |p| p.bytes) + bytes,
                    files: prev.as_ref().map_or(0, |p| p.files) + files,
                });
            }
        }
        let n = pruned.len();
        s.decide(
            "storage_prune",
            None,
            None,
            format!("storage pressure: run files of {n} result(s) deleted, least useful first"),
            vec!["digests kept: the results still rank and are not run again".into()],
        );
    }
    app.discovery.touch();
}

pub fn overview(app: &App) -> Value {
    let d = &app.discovery;
    let s = lock(&d.state);
    let tasks_by = |pred: &dyn Fn(&Task) -> bool| -> Vec<Value> {
        s.tasks
            .iter()
            .filter(|t| pred(t))
            .map(|t| json!(t))
            .collect()
    };
    let mut finished: Vec<&Task> = s.tasks.iter().filter(|t| !t.state.open()).collect();
    finished.sort_by(|a, b| {
        b.finished_unix_s
            .unwrap_or(0.0)
            .total_cmp(&a.finished_unix_s.unwrap_or(0.0))
    });
    let demand = lock(&d.demand).clone();
    let without: Vec<Value> = d
        .registry
        .without_harness
        .iter()
        .map(|(k, why)| json!({"kernel": k, "wanted": demand.wanted.get(k).copied().unwrap_or(0), "why": why}))
        .collect();
    let a = &s.adviser;
    json!({
        "mode": d.cfg.mode,
        "registry_error": d.registry_error,
        "config": {
            "provider": d.cfg.provider,
            "tick_s": d.cfg.tick.as_secs_f64(),
            "partition": d.cfg.slurm.partition,
            "allowed_nodes": d.cfg.slurm.nodes,
            "nice": d.cfg.slurm.nice,
            "cpus": d.cfg.cpus, "mem_mb": d.cfg.mem_mb, "time_limit_s": d.cfg.time_limit_s,
            "max_concurrent": d.cfg.max_concurrent, "max_jobs_per_day": d.cfg.max_jobs_per_day,
            "require_signals": d.cfg.require_signals,
            "prometheus": d.cfg.prometheus.is_some(),
            "gail": d.cfg.gail.as_ref().map(|g| json!({"model": g.model, "min_interval_s": g.min_interval_s, "max_per_day": g.max_per_day, "max_load": g.max_load})),
            "conductor": d.cfg.conductor.is_some(),
            "work_dir_set": d.cfg.work_dir.is_some(),
        },
        "gates": *lock(&d.gates),
        "priorities": *lock(&d.priorities),
        "without_harness": without,
        "queue": tasks_by(&|t| t.state == TaskState::Queued),
        "running": tasks_by(&|t| t.state.active()),
        "finished": finished.into_iter().take(50).collect::<Vec<_>>(),
        "decisions": s.decisions.iter().rev().take(200).collect::<Vec<_>>(),
        "promotions": s.promotions.iter().rev().take(100).collect::<Vec<_>>(),
        "approvals": s.approvals.iter().rev().take(100).collect::<Vec<_>>(),
        "proposals": s.proposals.iter().rev().take(50).collect::<Vec<_>>(),
        "adviser": {
            "configured": d.cfg.gail.is_some(),
            "calls_today": a.calls_today,
            "last_call_unix_s": a.last_call_unix_s,
            "backoff_until_unix_s": a.backoff_until_unix_s,
            "notes": a.notes.iter().rev().take(20).collect::<Vec<_>>(),
        },
        "interweave": interweave::overview_section(app, &s),
        "counts": {
            "results": s.results.len(),
            "tasks": s.tasks.len(),
            "approvals_waiting": s.approvals.iter().filter(|a| a.state == "awaiting_approval").count(),
        },
    })
}

/// Prometheus lines for the discovery loop.
pub fn metrics(app: &App) -> String {
    let d = &app.discovery;
    let s = lock(&d.state);
    let mut out = String::new();
    out.push_str("# HELP ames_discovery_mode Discovery mode (1 for the active one).\n# TYPE ames_discovery_mode gauge\n");
    for (m, name) in [(Mode::Off, "off"), (Mode::Plan, "plan"), (Mode::Run, "run")] {
        out.push_str(&format!(
            "ames_discovery_mode{{mode=\"{name}\"}} {}\n",
            u8::from(d.cfg.mode == m)
        ));
    }
    out.push_str("# HELP ames_discovery_tasks Discovery tasks by state.\n# TYPE ames_discovery_tasks gauge\n");
    for (st, name) in [
        (TaskState::Queued, "queued"),
        (TaskState::Submitted, "submitted"),
        (TaskState::Running, "running"),
        (TaskState::Succeeded, "succeeded"),
        (TaskState::Failed, "failed"),
        (TaskState::Cancelled, "cancelled"),
    ] {
        out.push_str(&format!(
            "ames_discovery_tasks{{state=\"{name}\"}} {}\n",
            s.tasks.iter().filter(|t| t.state == st).count()
        ));
    }
    out.push_str("# HELP ames_discovery_results_total Harness results ingested.\n# TYPE ames_discovery_results_total gauge\n");
    out.push_str(&format!(
        "ames_discovery_results_total {}\n",
        s.results.len()
    ));
    out.push_str("# HELP ames_discovery_approvals_waiting Hardware windows waiting for a person.\n# TYPE ames_discovery_approvals_waiting gauge\n");
    out.push_str(&format!(
        "ames_discovery_approvals_waiting {}\n",
        s.approvals
            .iter()
            .filter(|a| a.state == "awaiting_approval")
            .count()
    ));
    out.push_str("# HELP ames_discovery_adviser_calls_today Gail consultations today.\n# TYPE ames_discovery_adviser_calls_today gauge\n");
    out.push_str(&format!(
        "ames_discovery_adviser_calls_today {}\n",
        s.adviser.calls_today
    ));
    interweave::metrics(app, &s, &mut out);
    drop(s);
    out.push_str("# HELP ames_discovery_kernel_tier Priority tier per kernel (0 most urgent, 4 nothing to run).\n# TYPE ames_discovery_kernel_tier gauge\n");
    for p in lock(&d.priorities).iter() {
        out.push_str(&format!(
            "ames_discovery_kernel_tier{{kernel=\"{}\"}} {}\n",
            p.kernel, p.tier
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use registry::{CandidateDigest, DIGEST_SCHEMA};

    pub(crate) fn digest(
        kernel: &str,
        params: Params,
        device: &str,
        seed: u64,
        cands: Vec<CandidateDigest>,
    ) -> Digest {
        Digest {
            schema: DIGEST_SCHEMA.into(),
            kernel: kernel.into(),
            harness: kernel.replace('_', "-"),
            status: "SIMULATED".into(),
            device: "AN231E04".into(),
            device_profile: device.into(),
            seed,
            params,
            train_suite_hash: "t".into(),
            heldout_suite_hash: "h".into(),
            verdict_reference: "engine".into(),
            candidates: cands,
        }
    }

    fn cand(name: &str, f: usize, b: usize, ratio: f64) -> CandidateDigest {
        CandidateDigest {
            name: name.into(),
            description: "d".into(),
            devices: 8,
            functional_pass: f,
            biological_pass: b,
            worst_ratio_max: ratio,
            worst_ratio_median: ratio,
            violations: 0,
            opamps: 2,
            per_chip: 2,
            limited_by: "opamps".into(),
            host_writes_per_step: 1,
            host_reads_per_step: 1,
            notes: vec![],
        }
    }

    fn push(s: &mut State, reg: &Registry, dg: Digest) {
        let k = reg.kernel(&dg.kernel).unwrap();
        let ctx = context_key(&k.complete(&dg.params).unwrap());
        let id = s.next_id("r");
        s.results.push(ResultEntry {
            id,
            task_id: None,
            kernel: dg.kernel.clone(),
            context: ctx,
            device_profile: dg.device_profile.clone(),
            seed: dg.seed,
            ingested_unix_s: 0.0,
            source: "test".into(),
            path: None,
            digest: dg,
            pruned: None,
        });
    }

    #[test]
    fn wanted_kernels_without_a_functional_design_come_first() {
        let reg = Registry::builtin();
        let mut s = State::default();
        let mut demand = DemandView::default();
        demand.wanted.insert("short_term_plasticity".into(), 20);
        demand
            .wanted
            .insert("adaptive_threshold_homeostasis".into(), 20);
        demand
            .decode_or_build
            .insert("short_term_plasticity".into());
        // adaptive threshold already has a biological design by default.
        let at = reg.kernel("adaptive_threshold").unwrap();
        push(
            &mut s,
            &reg,
            digest(
                "adaptive_threshold",
                at.contexts[0].clone(),
                "pika-measured",
                1,
                vec![cand("good", 8, 8, 0.5)],
            ),
        );
        let p = prioritise(&reg, &s, &demand, 3);
        assert_eq!(p[0].kernel, "stp", "{p:#?}");
        assert_eq!(p[0].tier, 0);
        let atp = p.iter().find(|x| x.kernel == "adaptive_threshold").unwrap();
        assert_eq!(atp.tier, 2, "wanted, biological found, contexts left");
        let nd = p.iter().find(|x| x.kernel == "nmda_gate").unwrap();
        assert_eq!(nd.tier, 3, "not wanted");
        assert!(atp.reasons.iter().any(|r| r.contains("packing")));
    }

    #[test]
    fn borderline_results_ask_for_another_seed_then_stop() {
        let reg = Registry::builtin();
        let mut s = State::default();
        let k = reg.kernel("stp").unwrap();
        let ctx0 = k.contexts[0].clone();
        let (total, left) = work_for(&reg, &s, "stp", 3);
        assert_eq!(total, k.contexts.len() * reg.devices.len());
        assert_eq!(left.len(), total);
        assert_eq!(left[0].device, "pika-measured", "measured device first");
        push(
            &mut s,
            &reg,
            digest(
                "stp",
                ctx0.clone(),
                "pika-measured",
                1,
                vec![cand("c", 5, 0, 2.0)],
            ),
        );
        let (_, left) = work_for(&reg, &s, "stp", 3);
        let again = left
            .iter()
            .find(|w| {
                w.context == context_key(&k.complete(&ctx0).unwrap()) && w.device == "pika-measured"
            })
            .unwrap();
        assert_eq!(again.seed, 2, "borderline: one more seed");
        push(
            &mut s,
            &reg,
            digest(
                "stp",
                ctx0.clone(),
                "pika-measured",
                2,
                vec![cand("c", 5, 0, 2.0)],
            ),
        );
        push(
            &mut s,
            &reg,
            digest(
                "stp",
                ctx0.clone(),
                "pika-measured",
                3,
                vec![cand("c", 5, 0, 2.0)],
            ),
        );
        let (_, left) = work_for(&reg, &s, "stp", 3);
        assert!(
            !left
                .iter()
                .any(|w| w.context == context_key(&k.complete(&ctx0).unwrap())
                    && w.device == "pika-measured"),
            "max seeds reached"
        );
    }

    #[test]
    fn refill_queues_round_robin_without_duplicates() {
        let reg = Registry::builtin();
        let mut s = State::default();
        let cfg = DiscoveryConfig {
            queue_max: 4,
            ..DiscoveryConfig::default()
        };
        let p = prioritise(&reg, &s, &DemandView::default(), 3);
        let q = refill(&reg, &mut s, &p, &cfg);
        assert_eq!(q.len(), 4);
        let kernels: BTreeSet<&str> = s.tasks.iter().map(|t| t.kernel.as_str()).collect();
        assert_eq!(kernels.len(), 4, "one per kernel per pass");
        assert!(refill(&reg, &mut s, &p, &cfg).is_empty(), "full");
        assert_eq!(s.decisions.len(), 4);
        assert!(s.decisions.iter().all(|d| !d.reasons.is_empty()));
    }
}
