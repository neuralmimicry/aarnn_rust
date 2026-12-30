// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Orchestrator capacity policy: add compute before lowering biology.
//!
//! A network whose step computation stays above its target is short of
//! compute. Before this module, the only response was each worker's AARNN
//! depth controller (`NM_AUTO_AARNN_DEPTH`), which strips biological detail.
//! The policy here answers in a fixed order and logs why it took each step:
//!
//! 1. **Use another node** that has headroom: migrate a network off the
//!    contended node (exact stop-copy-start handoff, see `distributed.rs`).
//! 2. **Add a node** through a [`CapacityProvider`] (Slurm `sbatch` in the
//!    test cluster, NMC in production) and migrate onto it once it joins.
//! 3. **Offload to the FPAA pool** through an [`OffloadSource`].
//! 4. Only then **permit a depth reduction** for that network.
//!
//! While steps 1-3 are possible or in progress, the orchestrator tells the
//! network's workers to hold their depth (`aarnn_depth_hold_networks` in the
//! heartbeat response). Under-used nodes the policy provisioned are drained
//! and released again (scale-in).
//!
//! Everything is off unless `NM_AUTOSCALE=1`. The decision function
//! [`CapacityPolicy::evaluate`] is pure (no I/O, no clocks of its own) so the
//! order above is unit-tested; the orchestrator glue lives in
//! `distributed.rs`.
//!
//! Environment:
//! - `NM_AUTOSCALE` (`0`): enable the policy.
//! - `NM_AUTOSCALE_TARGET_STEP_MS` (else `NM_AARNN_DEPTH_TARGET_STEP_MS`,
//!   else 10): a network is overloaded above this step computation.
//! - `NM_AUTOSCALE_SUSTAIN_S` (20): how long the overload must last.
//! - `NM_AUTOSCALE_HEADROOM` (0.6): a node has headroom when every network on
//!   it computes below this fraction of the target and its host CPU is below
//!   `NM_AUTOSCALE_HOST_CPU_PCT` (90).
//! - `NM_AUTOSCALE_MIN_NODES` (1), `NM_AUTOSCALE_MAX_NODES` (8).
//! - `NM_AUTOSCALE_COOLDOWN_S` (60): between two scale-out requests.
//! - `NM_AUTOSCALE_PENDING_TIMEOUT_S` (300): a requested node must join by then.
//! - `NM_AUTOSCALE_SCALE_IN_AFTER_S` (300): idle time before a provisioned
//!   node is drained and released.
//! - `NM_AUTOSCALE_MIN_RESIDENCE_S` (60): a network stays at least this long
//!   on a node before it is moved again.
//! - `NM_AUTOSCALE_PINNED_NETWORKS`: comma list never moved (others make room).
//! - `NM_AUTOSCALE_PROVIDER`: `command` or `http` (none by default).
//! - `NM_AUTOSCALE_SCALE_OUT_CMD` / `NM_AUTOSCALE_SCALE_IN_CMD`: shell
//!   commands for the `command` provider (see [`CommandProvider`]).
//! - `NM_AUTOSCALE_HTTP_URL`, `NM_AUTOSCALE_HTTP_TOKEN_FILE`: the `http`
//!   provider (see [`HttpProvider`]; NMC serves it in production).
//! - `NM_AUTOSCALE_FPAA_UNITS` (0): free FPAA offload units the pool offers
//!   when no live pool query is configured (a modelled capacity source).
//! - `NM_AUTOSCALE_METRICS_ADDR`: serve Prometheus text at `/metrics`, on an
//!   orchestrator, whether or not the policy is on.
//! - `NM_AUTOSCALE_METRICS_TOKEN_FILE`: file with the bearer token a scraper
//!   must send. Required unless the address is loopback: without it the
//!   endpoint does not start (see [`crate::metrics_access`]).
//! - `NM_AUTOSCALE_DRY_RUN` (`0`): decide and log `proposed_<action>` events,
//!   but move nothing, request nothing and hold no depth (for a first look
//!   at a production cluster).
//! - `NM_AUTOSCALE_MIN_FREE_MEMORY_MB` (1024): a node takes a network only if
//!   its memory headroom (under its cgroup budget, e.g. the per-host
//!   `aarnn-node` caps) covers the network's share of its current node's
//!   resident memory plus this much. A new node is requested with that size.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

/// Most recent decisions kept for status and metrics.
pub const EVENT_HISTORY: usize = 64;

fn env_f32(name: &str) -> Option<f32> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn env_on(name: &str) -> bool {
    matches!(
        std::env::var(name)
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Policy thresholds (see the module documentation for the variables).
#[derive(Clone, Debug)]
pub struct AutoscaleConfig {
    pub enabled: bool,
    pub target_step_ms: f32,
    pub sustain: Duration,
    pub headroom: f32,
    pub host_cpu_pct: f32,
    pub min_nodes: usize,
    pub max_nodes: usize,
    pub cooldown: Duration,
    pub pending_timeout: Duration,
    pub scale_in_after: Duration,
    pub min_residence: Duration,
    pub pinned_networks: BTreeSet<String>,
    pub fpaa_units: u32,
    pub metrics_addr: Option<String>,
    pub metrics_token_file: Option<std::path::PathBuf>,
    /// Memory a node must keep free beyond the moved network's share.
    pub min_free_memory_bytes: u64,
    /// Decide and log, but act on nothing and hold no depth.
    pub dry_run: bool,
}

impl Default for AutoscaleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            target_step_ms: 10.0,
            sustain: Duration::from_secs(20),
            headroom: 0.6,
            host_cpu_pct: 90.0,
            min_nodes: 1,
            max_nodes: 8,
            cooldown: Duration::from_secs(60),
            pending_timeout: Duration::from_secs(300),
            scale_in_after: Duration::from_secs(300),
            min_residence: Duration::from_secs(60),
            pinned_networks: BTreeSet::new(),
            fpaa_units: 0,
            metrics_addr: None,
            metrics_token_file: None,
            min_free_memory_bytes: 1 << 30,
            dry_run: false,
        }
    }
}

impl AutoscaleConfig {
    pub fn from_env() -> Self {
        let defaults = Self::default();
        let secs = |name: &str, default: Duration| {
            env_u64(name).map(Duration::from_secs).unwrap_or(default)
        };
        Self {
            enabled: env_on("NM_AUTOSCALE"),
            target_step_ms: env_f32("NM_AUTOSCALE_TARGET_STEP_MS")
                .or_else(|| env_f32("NM_AARNN_DEPTH_TARGET_STEP_MS"))
                .filter(|value| *value >= 0.5)
                .unwrap_or(defaults.target_step_ms),
            sustain: secs("NM_AUTOSCALE_SUSTAIN_S", defaults.sustain),
            headroom: env_f32("NM_AUTOSCALE_HEADROOM")
                .filter(|value| *value > 0.0 && *value <= 1.0)
                .unwrap_or(defaults.headroom),
            host_cpu_pct: env_f32("NM_AUTOSCALE_HOST_CPU_PCT")
                .filter(|value| *value > 0.0)
                .unwrap_or(defaults.host_cpu_pct),
            min_nodes: env_u64("NM_AUTOSCALE_MIN_NODES")
                .map(|value| value as usize)
                .unwrap_or(defaults.min_nodes),
            max_nodes: env_u64("NM_AUTOSCALE_MAX_NODES")
                .map(|value| value as usize)
                .unwrap_or(defaults.max_nodes),
            cooldown: secs("NM_AUTOSCALE_COOLDOWN_S", defaults.cooldown),
            pending_timeout: secs("NM_AUTOSCALE_PENDING_TIMEOUT_S", defaults.pending_timeout),
            scale_in_after: secs("NM_AUTOSCALE_SCALE_IN_AFTER_S", defaults.scale_in_after),
            min_residence: secs("NM_AUTOSCALE_MIN_RESIDENCE_S", defaults.min_residence),
            pinned_networks: std::env::var("NM_AUTOSCALE_PINNED_NETWORKS")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .collect(),
            fpaa_units: env_u64("NM_AUTOSCALE_FPAA_UNITS").unwrap_or(0) as u32,
            metrics_addr: std::env::var("NM_AUTOSCALE_METRICS_ADDR")
                .ok()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            metrics_token_file: std::env::var_os(crate::metrics_access::TOKEN_FILE_ENV)
                .filter(|path| !path.is_empty())
                .map(std::path::PathBuf::from),
            min_free_memory_bytes: env_u64("NM_AUTOSCALE_MIN_FREE_MEMORY_MB")
                .map(|mb| mb << 20)
                .unwrap_or(defaults.min_free_memory_bytes),
            dry_run: env_on("NM_AUTOSCALE_DRY_RUN"),
        }
    }
}

// ---------------------------------------------------------------------------
// Capacity providers
// ---------------------------------------------------------------------------

/// One request for another worker node.
#[derive(Clone, Debug, serde::Serialize)]
pub struct CapacityRequest {
    pub request_id: String,
    /// Node id the new worker should join with (`--node-id`).
    pub node_id: String,
    pub brain_id: String,
    /// Address the new worker joins (`--orchestrator-addr`).
    pub orchestrator: String,
    /// Network whose overload caused the request.
    pub network_id: String,
    pub reason: String,
    /// Memory the new node should be able to give the network.
    pub min_memory_bytes: u64,
}

/// A provider's handle on a node it started.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CapacityTicket {
    pub ticket: String,
    pub node_id: String,
    pub provider: String,
}

/// Where extra worker nodes come from. Implementations block (a command or
/// an HTTP call); the orchestrator calls them off its async workers.
pub trait CapacityProvider: Send + Sync {
    fn name(&self) -> &str;
    /// Start one more worker that joins as `request.node_id`.
    fn request(&self, request: &CapacityRequest) -> Result<CapacityTicket, String>;
    /// Stop a worker the policy started and has drained.
    fn release(&self, ticket: &CapacityTicket) -> Result<(), String>;
}

/// Runs operator-supplied shell commands (`sh -c`).
///
/// Scale-out runs `NM_AUTOSCALE_SCALE_OUT_CMD` with `AARNN_CAPACITY_NODE_ID`,
/// `AARNN_CAPACITY_REQUEST_ID`, `AARNN_CAPACITY_NETWORK`,
/// `AARNN_CAPACITY_REASON`, `AARNN_CAPACITY_BRAIN_ID`,
/// `AARNN_CAPACITY_ORCHESTRATOR` and `AARNN_CAPACITY_MIN_MEMORY_BYTES` in its
/// environment; the last non-empty line of its standard output is the ticket
/// (a Slurm job id from `sbatch --parsable`, for example). Scale-in runs
/// `NM_AUTOSCALE_SCALE_IN_CMD` with `AARNN_CAPACITY_TICKET` and
/// `AARNN_CAPACITY_NODE_ID` (`scancel "$AARNN_CAPACITY_TICKET"`).
pub struct CommandProvider {
    pub scale_out: String,
    pub scale_in: Option<String>,
    pub timeout: Duration,
}

fn run_shell(command: &str, env: &[(&str, String)], timeout: Duration) -> Result<String, String> {
    use std::io::Read;
    let mut child = std::process::Command::new("sh")
        .arg("-c")
        .arg(command)
        .envs(env.iter().map(|(key, value)| (*key, value.as_str())))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start capacity command: {error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                if status.success() {
                    return Ok(stdout);
                }
                return Err(format!(
                    "capacity command exited with {status}: {}",
                    stderr.trim().chars().take(400).collect::<String>()
                ));
            }
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("capacity command timed out after {timeout:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => return Err(format!("capacity command wait failed: {error}")),
        }
    }
}

impl CapacityProvider for CommandProvider {
    fn name(&self) -> &str {
        "command"
    }

    fn request(&self, request: &CapacityRequest) -> Result<CapacityTicket, String> {
        let stdout = run_shell(
            &self.scale_out,
            &[
                ("AARNN_CAPACITY_NODE_ID", request.node_id.clone()),
                ("AARNN_CAPACITY_REQUEST_ID", request.request_id.clone()),
                ("AARNN_CAPACITY_NETWORK", request.network_id.clone()),
                ("AARNN_CAPACITY_REASON", request.reason.clone()),
                ("AARNN_CAPACITY_BRAIN_ID", request.brain_id.clone()),
                ("AARNN_CAPACITY_ORCHESTRATOR", request.orchestrator.clone()),
                (
                    "AARNN_CAPACITY_MIN_MEMORY_BYTES",
                    request.min_memory_bytes.to_string(),
                ),
            ],
            self.timeout,
        )?;
        let ticket = stdout
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or(request.request_id.as_str())
            .to_owned();
        Ok(CapacityTicket {
            ticket,
            node_id: request.node_id.clone(),
            provider: self.name().to_owned(),
        })
    }

    fn release(&self, ticket: &CapacityTicket) -> Result<(), String> {
        let Some(command) = self.scale_in.as_deref() else {
            return Err("no NM_AUTOSCALE_SCALE_IN_CMD configured".to_owned());
        };
        run_shell(
            command,
            &[
                ("AARNN_CAPACITY_TICKET", ticket.ticket.clone()),
                ("AARNN_CAPACITY_NODE_ID", ticket.node_id.clone()),
            ],
            self.timeout,
        )
        .map(|_| ())
    }
}

/// HTTP capacity service (NMC in production).
///
/// `POST {base}/aarnn/capacity/requests` with the [`CapacityRequest`] as JSON;
/// a 2xx answer carries `{"ticket": "...", "node_id": "..."}` (`node_id`
/// optional: the requested id is assumed). Release is
/// `DELETE {base}/aarnn/capacity/requests/{ticket}`. A bearer token is read
/// from `NM_AUTOSCALE_HTTP_TOKEN_FILE` when set.
pub struct HttpProvider {
    pub base_url: String,
    pub token: Option<String>,
    pub timeout: Duration,
}

impl HttpProvider {
    fn client(&self) -> Result<reqwest::blocking::Client, String> {
        reqwest::blocking::Client::builder()
            .timeout(self.timeout)
            .build()
            .map_err(|error| format!("capacity HTTP client: {error}"))
    }

    fn authorised(
        &self,
        builder: reqwest::blocking::RequestBuilder,
    ) -> reqwest::blocking::RequestBuilder {
        match self.token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }
}

impl CapacityProvider for HttpProvider {
    fn name(&self) -> &str {
        "http"
    }

    fn request(&self, request: &CapacityRequest) -> Result<CapacityTicket, String> {
        #[derive(serde::Deserialize)]
        struct Answer {
            ticket: String,
            #[serde(default)]
            node_id: Option<String>,
        }
        let url = format!(
            "{}/aarnn/capacity/requests",
            self.base_url.trim_end_matches('/')
        );
        let client = self.client()?;
        let response = self
            .authorised(client.post(&url).json(request))
            .send()
            .map_err(|error| format!("capacity request to {url} failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("capacity service answered {status}"));
        }
        let answer: Answer = response
            .json()
            .map_err(|error| format!("capacity service answer unreadable: {error}"))?;
        Ok(CapacityTicket {
            ticket: answer.ticket,
            node_id: answer.node_id.unwrap_or_else(|| request.node_id.clone()),
            provider: self.name().to_owned(),
        })
    }

    fn release(&self, ticket: &CapacityTicket) -> Result<(), String> {
        let url = format!(
            "{}/aarnn/capacity/requests/{}",
            self.base_url.trim_end_matches('/'),
            ticket.ticket
        );
        let client = self.client()?;
        let response = self
            .authorised(client.delete(&url))
            .send()
            .map_err(|error| format!("capacity release to {url} failed: {error}"))?;
        if response.status().is_success() || response.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(format!("capacity service answered {}", response.status()))
        }
    }
}

/// The configured provider, if any (`NM_AUTOSCALE_PROVIDER`).
pub fn provider_from_env() -> Result<Option<Box<dyn CapacityProvider>>, String> {
    let kind = std::env::var("NM_AUTOSCALE_PROVIDER")
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let timeout = Duration::from_secs(env_u64("NM_AUTOSCALE_PROVIDER_TIMEOUT_S").unwrap_or(60));
    match kind.as_str() {
        "" | "none" | "off" => Ok(None),
        "command" => {
            let scale_out = std::env::var("NM_AUTOSCALE_SCALE_OUT_CMD")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or("NM_AUTOSCALE_PROVIDER=command needs NM_AUTOSCALE_SCALE_OUT_CMD")?;
            let scale_in = std::env::var("NM_AUTOSCALE_SCALE_IN_CMD")
                .ok()
                .filter(|value| !value.trim().is_empty());
            Ok(Some(Box::new(CommandProvider {
                scale_out,
                scale_in,
                timeout,
            })))
        }
        "http" => {
            let base_url = std::env::var("NM_AUTOSCALE_HTTP_URL")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .ok_or("NM_AUTOSCALE_PROVIDER=http needs NM_AUTOSCALE_HTTP_URL")?;
            let token = match std::env::var("NM_AUTOSCALE_HTTP_TOKEN_FILE") {
                Ok(path) if !path.trim().is_empty() => Some(
                    std::fs::read_to_string(path.trim())
                        .map_err(|error| format!("capacity token file: {error}"))?
                        .trim()
                        .to_owned(),
                ),
                _ => None,
            };
            Ok(Some(Box::new(HttpProvider {
                base_url,
                token,
                timeout,
            })))
        }
        other => Err(format!(
            "unknown NM_AUTOSCALE_PROVIDER '{other}' (command | http | none)"
        )),
    }
}

/// FPAA offload capacity (step 3 of the order).
pub trait OffloadSource: Send + Sync {
    fn name(&self) -> &str;
    /// Units free for another network's analogue kernels, given how many
    /// networks this policy has already offloaded to the source.
    fn free_units(&self, already_offloaded: usize) -> u32;
}

/// Fixed number of free units (`NM_AUTOSCALE_FPAA_UNITS`). It models the
/// distributed FPAA pool behind the same interface until the AMES hub's
/// free-chip query is wired in; zero means the pool offers nothing.
pub struct ModelledFpaaPool {
    pub units: u32,
}

impl OffloadSource for ModelledFpaaPool {
    fn name(&self) -> &str {
        "fpaa-pool (modelled)"
    }

    fn free_units(&self, already_offloaded: usize) -> u32 {
        // A fixed pool: every network offloaded takes one unit.
        self.units.saturating_sub(already_offloaded as u32)
    }
}

// ---------------------------------------------------------------------------
// Pure policy
// ---------------------------------------------------------------------------

/// What the policy needs to know about one worker.
#[derive(Clone, Debug, Default)]
pub struct NodeView {
    pub id: String,
    /// Host CPU in use, percent (whole host, including other services).
    pub host_cpu_pct: f32,
    /// Allocatable memory left under the node's cgroup budget or host RAM.
    pub memory_headroom_bytes: u64,
    /// The worker process's resident memory.
    pub rss_bytes: u64,
    /// Networks with an active layer here.
    pub networks: Vec<String>,
}

/// What the policy needs to know about one network.
#[derive(Clone, Debug, Default)]
pub struct NetworkView {
    pub id: String,
    /// Nodes with an active layer of it.
    pub owners: Vec<String>,
    /// Step computation (ms, worst owner).
    pub compute_ms: f32,
    pub current_depth: u32,
    pub desired_depth: u32,
    pub playing: bool,
    /// Whether one more node can take part of it (layer sharding allowed
    /// and not yet at its shard limit).
    pub can_shard_further: bool,
    /// Seconds since it last moved; `None` when unknown (treated as long).
    pub resident_for: Option<Duration>,
}

/// One decision, with the reason that is logged and exported.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Migrate {
        network: String,
        from: String,
        to: String,
        reason: String,
    },
    ScaleOut {
        network: String,
        /// Memory the new node needs for the network (its share of its
        /// current node's resident memory plus the free margin).
        min_memory_bytes: u64,
        reason: String,
    },
    FpaaOffload {
        network: String,
        reason: String,
    },
    PermitDepth {
        network: String,
        reason: String,
    },
    Drain {
        node: String,
        reason: String,
    },
    Release {
        node: String,
        reason: String,
    },
}

impl Action {
    /// `(network, node, reason)` for logging.
    pub fn describe(&self) -> (&str, &str, &str) {
        match self {
            Action::Migrate {
                network,
                to,
                reason,
                ..
            } => (network, to, reason),
            Action::ScaleOut {
                network, reason, ..
            }
            | Action::FpaaOffload { network, reason }
            | Action::PermitDepth { network, reason } => (network, "", reason),
            Action::Drain { node, reason } | Action::Release { node, reason } => ("", node, reason),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Action::Migrate { .. } => "migrate",
            Action::ScaleOut { .. } => "scale_out",
            Action::FpaaOffload { .. } => "fpaa",
            Action::PermitDepth { .. } => "depth_permit",
            Action::Drain { .. } => "drain",
            Action::Release { .. } => "scale_in",
        }
    }
}

/// A recorded decision.
#[derive(Clone, Debug)]
pub struct Event {
    pub ts_ms: u64,
    pub action: String,
    pub network_id: String,
    pub node_id: String,
    pub reason: String,
}

/// Outstanding scale-out request.
#[derive(Clone, Debug)]
pub struct Pending {
    pub node_id: String,
    pub network_id: String,
    pub requested_at: Instant,
    pub ticket: Option<CapacityTicket>,
}

/// Policy state carried between evaluations.
#[derive(Debug, Default)]
pub struct CapacityPolicy {
    /// When each network was first seen over target (continuously).
    over_since: HashMap<String, Instant>,
    /// Networks whose depth reduction workers must hold.
    pub hold: BTreeSet<String>,
    /// Networks for which a depth reduction has been permitted.
    pub permitted: BTreeSet<String>,
    /// Networks with an FPAA offload outstanding.
    pub offloaded: BTreeSet<String>,
    /// Requested nodes not yet joined.
    pub pending: Vec<Pending>,
    /// Nodes this policy started (node id -> ticket).
    pub provisioned: BTreeMap<String, CapacityTicket>,
    /// Provisioned nodes being emptied before release.
    pub draining: BTreeSet<String>,
    /// Provisioned nodes already released; they take no work while they
    /// still appear in the views (until their heartbeat lapses).
    pub released: BTreeSet<String>,
    /// Network migrations in progress (network -> target node).
    pub migrating: BTreeMap<String, String>,
    last_scale_out: Option<Instant>,
    idle_since: Option<Instant>,
    pub events: VecDeque<Event>,
    pub scale_out_requests: u64,
    pub scale_in_releases: u64,
    pub migrations: u64,
    pub depth_permits: u64,
    pub fpaa_offloads: u64,
    pub drains: u64,
    pub errors: u64,
    pub overloaded: BTreeSet<String>,
    pub utilisation: f64,
    next_request: u64,
}

impl CapacityPolicy {
    /// Forget a retired network's policy state (its decisions stay in the
    /// event history).
    pub fn forget_network(&mut self, network: &str) {
        self.over_since.remove(network);
        self.hold.remove(network);
        self.permitted.remove(network);
        self.offloaded.remove(network);
        self.migrating.remove(network);
        self.overloaded.remove(network);
    }

    pub fn record(&mut self, action: &str, network: &str, node: &str, reason: &str) {
        let ts_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        match action {
            "error" => self.errors += 1,
            "drain" => self.drains += 1,
            _ => {}
        }
        crate::nm_log!(
            "[autoscale] action={} network={} node={} reason={}",
            action,
            if network.is_empty() { "-" } else { network },
            if node.is_empty() { "-" } else { node },
            reason
        );
        if self.events.len() >= EVENT_HISTORY {
            self.events.pop_front();
        }
        self.events.push_back(Event {
            ts_ms,
            action: action.to_owned(),
            network_id: network.to_owned(),
            node_id: node.to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// A fresh node id for a scale-out request.
    pub fn next_node_id(&mut self, prefix: &str) -> (String, String) {
        self.next_request += 1;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        (
            format!("{prefix}-{stamp}-{}", self.next_request),
            format!("cap-{stamp}-{}", self.next_request),
        )
    }

    fn node_has_headroom(
        &self,
        config: &AutoscaleConfig,
        node: &NodeView,
        networks: &HashMap<&str, &NetworkView>,
    ) -> bool {
        if self.draining.contains(&node.id)
            || self.released.contains(&node.id)
            || node.host_cpu_pct >= config.host_cpu_pct
        {
            return false;
        }
        // A node that is already the target of a migration is spoken for.
        if self.migrating.values().any(|target| target == &node.id) {
            return false;
        }
        node.networks.iter().all(|id| {
            networks
                .get(id.as_str())
                .is_none_or(|net| net.compute_ms < config.headroom * config.target_step_ms)
        })
    }

    /// Decide this round's actions. `provider_available` says whether a
    /// capacity provider is configured; `now` is the caller's clock.
    pub fn evaluate(
        &mut self,
        config: &AutoscaleConfig,
        now: Instant,
        nodes: &[NodeView],
        networks: &[NetworkView],
        provider_available: bool,
        offload: &dyn OffloadSource,
    ) -> Vec<Action> {
        let mut actions = Vec::new();
        let by_id: HashMap<&str, &NetworkView> =
            networks.iter().map(|net| (net.id.as_str(), net)).collect();
        let node_ids: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();

        // Requests whose node joined are fulfilled; stale ones expire.
        let pending_timeout = config.pending_timeout;
        let mut expired = Vec::new();
        self.pending.retain(|pending| {
            if node_ids.contains(pending.node_id.as_str()) {
                return false;
            }
            if now.duration_since(pending.requested_at) > pending_timeout {
                expired.push(pending.clone());
                return false;
            }
            true
        });
        for pending in expired {
            self.record(
                "error",
                &pending.network_id,
                &pending.node_id,
                "requested node did not join before NM_AUTOSCALE_PENDING_TIMEOUT_S",
            );
        }
        self.released
            .retain(|id| nodes.iter().any(|node| &node.id == id));
        // Migrations finish when the target owns the network alone.
        self.migrating.retain(|network, target| {
            by_id
                .get(network.as_str())
                .is_some_and(|net| !(net.owners.len() == 1 && &net.owners[0] == target))
        });

        // Overload bookkeeping.
        let mut overloaded = Vec::new();
        for net in networks {
            let over = net.playing
                && !net.owners.is_empty()
                && (net.compute_ms > config.target_step_ms
                    || net.current_depth < net.desired_depth);
            if over {
                // Hold at once: the worker's own depth controller reacts in
                // seconds, before the sustain window has passed here.
                if !self.permitted.contains(&net.id) {
                    self.hold.insert(net.id.clone());
                }
                let since = *self.over_since.entry(net.id.clone()).or_insert(now);
                if now.duration_since(since) >= config.sustain {
                    overloaded.push(net);
                }
            } else {
                self.over_since.remove(&net.id);
                // Comfortable again: forget any permit and hold.
                if net.compute_ms < config.headroom * config.target_step_ms {
                    self.permitted.remove(&net.id);
                    self.offloaded.remove(&net.id);
                }
            }
        }
        overloaded.sort_by(|lhs, rhs| rhs.compute_ms.total_cmp(&lhs.compute_ms));
        self.overloaded = overloaded.iter().map(|net| net.id.clone()).collect();
        self.hold.retain(|id| by_id.contains_key(id.as_str()));
        self.permitted.retain(|id| by_id.contains_key(id.as_str()));

        let total_nodes = nodes.len() + self.pending.len();
        let mut planned_targets: BTreeSet<String> = BTreeSet::new();
        let mut scale_out_planned = false;

        for net in overloaded {
            if self.migrating.contains_key(&net.id) {
                self.hold.insert(net.id.clone());
                continue;
            }
            let over_by = if net.compute_ms > config.target_step_ms {
                format!(
                    "step compute {:.1} ms > target {:.1} ms (depth {}/{})",
                    net.compute_ms, config.target_step_ms, net.current_depth, net.desired_depth
                )
            } else {
                format!(
                    "depth {}/{} lowered by its worker (step compute {:.1} ms, target {:.1} ms)",
                    net.current_depth, net.desired_depth, net.compute_ms, config.target_step_ms
                )
            };
            let owner = net.owners.first().cloned().unwrap_or_default();
            let owner_view = nodes.iter().find(|node| node.id == owner);
            let co_resident: Vec<&NetworkView> = owner_view
                .map(|node| {
                    node.networks
                        .iter()
                        .filter(|id| **id != net.id)
                        .filter_map(|id| by_id.get(id.as_str()).copied())
                        .collect()
                })
                .unwrap_or_default();
            let contended = !co_resident.is_empty();
            let more_nodes_help = contended || net.can_shard_further;
            // Memory a target needs: the network's share of its node's
            // resident memory plus the free margin.
            let memory_need = owner_view
                .map_or(0, |node| node.rss_bytes / node.networks.len().max(1) as u64)
                + config.min_free_memory_bytes;

            // (1) Another node with headroom.
            if more_nodes_help {
                let cool = nodes
                    .iter()
                    .filter(|node| !net.owners.contains(&node.id))
                    .filter(|node| !planned_targets.contains(&node.id))
                    .filter(|node| node.memory_headroom_bytes >= memory_need)
                    .filter(|node| self.node_has_headroom(config, node, &by_id))
                    .min_by(|lhs, rhs| {
                        lhs.networks
                            .len()
                            .cmp(&rhs.networks.len())
                            .then(lhs.host_cpu_pct.total_cmp(&rhs.host_cpu_pct))
                            .then(lhs.id.cmp(&rhs.id))
                    });
                if let Some(cool) = cool {
                    if contended {
                        // Move the overloaded network itself unless it is
                        // pinned or moved recently; then make room by moving
                        // the heaviest movable co-resident.
                        let movable = |candidate: &NetworkView| {
                            !config.pinned_networks.contains(&candidate.id)
                                && candidate.owners.len() == 1
                                && !self.migrating.contains_key(&candidate.id)
                                && candidate
                                    .resident_for
                                    .is_none_or(|resident| resident >= config.min_residence)
                        };
                        let mover = if movable(net) {
                            Some(net)
                        } else {
                            co_resident
                                .iter()
                                .copied()
                                .filter(|candidate| movable(candidate))
                                .max_by(|lhs, rhs| lhs.compute_ms.total_cmp(&rhs.compute_ms))
                        };
                        if let Some(mover) = mover {
                            planned_targets.insert(cool.id.clone());
                            // Compute is available again: restore the hold
                            // even if depth was already permitted to drop.
                            self.permitted.remove(&net.id);
                            self.hold.insert(net.id.clone());
                            actions.push(Action::Migrate {
                                network: mover.id.clone(),
                                from: owner.clone(),
                                to: cool.id.clone(),
                                reason: format!(
                                    "{} of {over_by} shares node {owner} with {} other network(s); node {} has headroom",
                                    net.id,
                                    co_resident.len(),
                                    cool.id
                                ),
                            });
                            continue;
                        }
                    } else {
                        // A sharded network expands onto the cool node at
                        // the next placement pass.
                        planned_targets.insert(cool.id.clone());
                        self.permitted.remove(&net.id);
                        self.hold.insert(net.id.clone());
                        continue;
                    }
                }
            }
            if self.permitted.contains(&net.id) {
                // Already at the last resort and still no free node.
                continue;
            }
            if more_nodes_help {
                // (2) Ask for another node.
                let waiting = self
                    .pending
                    .iter()
                    .any(|pending| pending.network_id == net.id)
                    || scale_out_planned;
                if waiting {
                    self.hold.insert(net.id.clone());
                    continue;
                }
                let cooled = self
                    .last_scale_out
                    .is_none_or(|last| now.duration_since(last) >= config.cooldown);
                if provider_available && total_nodes < config.max_nodes && cooled {
                    scale_out_planned = true;
                    self.hold.insert(net.id.clone());
                    actions.push(Action::ScaleOut {
                        network: net.id.clone(),
                        min_memory_bytes: memory_need,
                        reason: format!(
                            "{over_by}; no existing node has headroom ({} node(s), {} pending, max {})",
                            nodes.len(),
                            self.pending.len(),
                            config.max_nodes
                        ),
                    });
                    continue;
                }
                if provider_available && total_nodes < config.max_nodes && !cooled {
                    // Within the cool-down: keep holding, a request follows.
                    self.hold.insert(net.id.clone());
                    continue;
                }
            }

            // (3) FPAA pool.
            if self.offloaded.contains(&net.id) {
                self.hold.insert(net.id.clone());
                continue;
            }
            let units = offload.free_units(self.offloaded.len());
            if units > 0 {
                self.offloaded.insert(net.id.clone());
                self.hold.insert(net.id.clone());
                actions.push(Action::FpaaOffload {
                    network: net.id.clone(),
                    reason: format!("{over_by}; {} offers {units} free unit(s)", offload.name()),
                });
                continue;
            }

            // (4) Last resort: let the worker lower depth.
            let why_no_nodes = if !more_nodes_help {
                "it runs alone on its node and cannot be sharded further, so more nodes cannot shorten its step".to_owned()
            } else if !provider_available {
                "no node has headroom and no capacity provider is configured".to_owned()
            } else {
                format!(
                    "no node has headroom and the node limit ({}) is reached",
                    config.max_nodes
                )
            };
            self.hold.remove(&net.id);
            self.permitted.insert(net.id.clone());
            actions.push(Action::PermitDepth {
                network: net.id.clone(),
                reason: format!(
                    "{over_by}; {why_no_nodes}; {} offers no units",
                    offload.name()
                ),
            });
        }

        // Hold only networks still over target (or moving) and not permitted.
        let over_now: BTreeSet<String> = self.over_since.keys().cloned().collect();
        let permitted = self.permitted.clone();
        let migrating: BTreeSet<String> = self.migrating.keys().cloned().collect();
        self.hold.retain(|id| {
            !permitted.contains(id) && (over_now.contains(id) || migrating.contains(id))
        });

        // Scale-in: provisioned nodes that are idle or under-used.
        let all_cool =
            self.overloaded.is_empty() && self.pending.is_empty() && self.migrating.is_empty();
        if all_cool {
            let since = *self.idle_since.get_or_insert(now);
            if now.duration_since(since) >= config.scale_in_after {
                for node in nodes {
                    if !self.provisioned.contains_key(&node.id) {
                        continue;
                    }
                    if self.draining.contains(&node.id) {
                        if node.networks.is_empty() {
                            actions.push(Action::Release {
                                node: node.id.clone(),
                                reason: "drained provisioned node holds no network".to_owned(),
                            });
                        }
                        continue;
                    }
                    let remaining = nodes.len() - self.draining.len();
                    if remaining <= config.min_nodes {
                        break;
                    }
                    // Every network here must fit on another node with headroom.
                    let others_have_room = nodes
                        .iter()
                        .filter(|other| other.id != node.id && !self.draining.contains(&other.id))
                        .any(|other| self.node_has_headroom(config, other, &by_id));
                    if node.networks.is_empty() || others_have_room {
                        self.draining.insert(node.id.clone());
                        actions.push(Action::Drain {
                            node: node.id.clone(),
                            reason: format!(
                                "no overload for {} s; {} network(s) here fit elsewhere",
                                config.scale_in_after.as_secs(),
                                node.networks.len()
                            ),
                        });
                        break;
                    }
                }
            }
        } else {
            self.idle_since = None;
        }

        // Utilisation for metrics: mean over networks of compute / target.
        self.utilisation = if networks.is_empty() {
            0.0
        } else {
            networks
                .iter()
                .map(|net| (net.compute_ms / config.target_step_ms) as f64)
                .sum::<f64>()
                / networks.len() as f64
        };
        for action in &actions {
            match action {
                Action::ScaleOut { .. } => {
                    self.last_scale_out = Some(now);
                }
                Action::Migrate { network, to, .. } => {
                    self.migrating.insert(network.clone(), to.clone());
                }
                _ => {}
            }
        }
        actions
    }

    /// Prometheus text exposition of the policy and the networks it sees.
    pub fn prometheus(
        &self,
        config: &AutoscaleConfig,
        provider: &str,
        nodes: &[NodeView],
        networks: &[NetworkView],
    ) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        let mut gauge = |name: &str, help: &str, kind: &str, rows: Vec<(String, f64)>| {
            let _ = writeln!(out, "# HELP {name} {help}");
            let _ = writeln!(out, "# TYPE {name} {kind}");
            for (labels, value) in rows {
                if labels.is_empty() {
                    let _ = writeln!(out, "{name} {value}");
                } else {
                    let _ = writeln!(out, "{name}{{{labels}}} {value}");
                }
            }
        };
        let esc = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
        gauge(
            "aarnn_autoscale_enabled",
            "1 when the orchestrator capacity policy is on.",
            "gauge",
            vec![(
                format!("provider=\"{}\"", esc(provider)),
                f64::from(u8::from(config.enabled)),
            )],
        );
        gauge(
            "aarnn_autoscale_nodes",
            "Worker nodes by state.",
            "gauge",
            vec![
                ("state=\"joined\"".to_owned(), nodes.len() as f64),
                ("state=\"pending\"".to_owned(), self.pending.len() as f64),
                (
                    "state=\"provisioned\"".to_owned(),
                    self.provisioned.len() as f64,
                ),
                ("state=\"draining\"".to_owned(), self.draining.len() as f64),
            ],
        );
        gauge(
            "aarnn_autoscale_node_limits",
            "Configured node bounds.",
            "gauge",
            vec![
                ("bound=\"min\"".to_owned(), config.min_nodes as f64),
                ("bound=\"max\"".to_owned(), config.max_nodes as f64),
            ],
        );
        gauge(
            "aarnn_autoscale_utilisation_ratio",
            "Mean network step compute divided by its target (over 1: short of compute; well under the headroom fraction: over-provisioned).",
            "gauge",
            vec![(String::new(), self.utilisation)],
        );
        gauge(
            "aarnn_autoscale_target_step_ms",
            "Step compute target per network.",
            "gauge",
            vec![(String::new(), config.target_step_ms as f64)],
        );
        gauge(
            "aarnn_autoscale_overloaded_networks",
            "Networks over their step compute target for the sustain window.",
            "gauge",
            vec![(String::new(), self.overloaded.len() as f64)],
        );
        gauge(
            "aarnn_autoscale_depth_hold_networks",
            "Networks whose depth reduction is held while compute is added.",
            "gauge",
            vec![(String::new(), self.hold.len() as f64)],
        );
        gauge(
            "aarnn_autoscale_actions_total",
            "Capacity decisions taken.",
            "counter",
            vec![
                (
                    "action=\"scale_out\"".to_owned(),
                    self.scale_out_requests as f64,
                ),
                (
                    "action=\"scale_in\"".to_owned(),
                    self.scale_in_releases as f64,
                ),
                ("action=\"migrate\"".to_owned(), self.migrations as f64),
                ("action=\"fpaa\"".to_owned(), self.fpaa_offloads as f64),
                (
                    "action=\"depth_permit\"".to_owned(),
                    self.depth_permits as f64,
                ),
                ("action=\"drain\"".to_owned(), self.drains as f64),
                ("action=\"error\"".to_owned(), self.errors as f64),
            ],
        );
        gauge(
            "aarnn_network_step_compute_ms",
            "Step computation per network (worst owner).",
            "gauge",
            networks
                .iter()
                .map(|net| {
                    (
                        format!("network=\"{}\"", esc(&net.id)),
                        net.compute_ms as f64,
                    )
                })
                .collect(),
        );
        gauge(
            "aarnn_network_aarnn_depth",
            "AARNN depth per network, current and configured.",
            "gauge",
            networks
                .iter()
                .flat_map(|net| {
                    [
                        (
                            format!("network=\"{}\",kind=\"current\"", esc(&net.id)),
                            net.current_depth as f64,
                        ),
                        (
                            format!("network=\"{}\",kind=\"desired\"", esc(&net.id)),
                            net.desired_depth as f64,
                        ),
                    ]
                })
                .collect(),
        );
        gauge(
            "aarnn_node_networks",
            "Networks with an active layer on each node.",
            "gauge",
            nodes
                .iter()
                .map(|node| {
                    (
                        format!("node=\"{}\"", esc(&node.id)),
                        node.networks.len() as f64,
                    )
                })
                .collect(),
        );
        gauge(
            "aarnn_node_host_cpu_percent",
            "Host CPU in use as each node reports it.",
            "gauge",
            nodes
                .iter()
                .map(|node| {
                    (
                        format!("node=\"{}\"", esc(&node.id)),
                        node.host_cpu_pct as f64,
                    )
                })
                .collect(),
        );
        gauge(
            "aarnn_node_memory_headroom_bytes",
            "Allocatable memory left under each node's budget.",
            "gauge",
            nodes
                .iter()
                .map(|node| {
                    (
                        format!("node=\"{}\"", esc(&node.id)),
                        node.memory_headroom_bytes as f64,
                    )
                })
                .collect(),
        );
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AutoscaleConfig {
        AutoscaleConfig {
            enabled: true,
            target_step_ms: 10.0,
            sustain: Duration::from_secs(10),
            headroom: 0.6,
            host_cpu_pct: 90.0,
            min_nodes: 1,
            max_nodes: 3,
            cooldown: Duration::from_secs(60),
            pending_timeout: Duration::from_secs(300),
            scale_in_after: Duration::from_secs(30),
            min_residence: Duration::from_secs(0),
            ..AutoscaleConfig::default()
        }
    }

    fn node(id: &str, networks: &[&str]) -> NodeView {
        NodeView {
            id: id.to_owned(),
            host_cpu_pct: 20.0,
            memory_headroom_bytes: 8 << 30,
            rss_bytes: 1 << 30,
            networks: networks.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn net(id: &str, owner: &str, compute_ms: f32) -> NetworkView {
        NetworkView {
            id: id.to_owned(),
            owners: vec![owner.to_owned()],
            compute_ms,
            current_depth: 5,
            desired_depth: 5,
            playing: true,
            can_shard_further: false,
            resident_for: None,
        }
    }

    struct Pool(u32);
    impl OffloadSource for Pool {
        fn name(&self) -> &str {
            "pool"
        }
        fn free_units(&self, already_offloaded: usize) -> u32 {
            self.0.saturating_sub(already_offloaded as u32)
        }
    }

    #[test]
    fn a_modelled_pool_unit_serves_one_network() {
        let pool = ModelledFpaaPool { units: 1 };
        assert_eq!(pool.free_units(0), 1);
        assert_eq!(pool.free_units(1), 0);
        assert_eq!(pool.free_units(5), 0);
    }

    #[test]
    fn overload_waits_for_the_sustain_window() {
        let mut policy = CapacityPolicy::default();
        let t0 = Instant::now();
        let nodes = [node("a", &["n1", "n2"]), node("b", &[])];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 20.0)];
        assert!(
            policy
                .evaluate(&config(), t0, &nodes, &nets, true, &Pool(0))
                .is_empty()
        );
        let later = t0 + Duration::from_secs(11);
        assert!(
            !policy
                .evaluate(&config(), later, &nodes, &nets, true, &Pool(0))
                .is_empty()
        );
    }

    #[test]
    fn existing_node_with_headroom_comes_first() {
        let mut policy = CapacityPolicy::default();
        let t0 = Instant::now();
        let nodes = [node("a", &["n1", "n2"]), node("b", &[])];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 12.0)];
        policy.evaluate(&config(), t0, &nodes, &nets, true, &Pool(4));
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            true,
            &Pool(4),
        );
        assert!(
            matches!(&actions[0], Action::Migrate { network, from, to, .. } if network == "n1" && from == "a" && to == "b"),
            "{actions:?}"
        );
        // Only one network may target the same idle node in one round.
        assert_eq!(actions.iter().filter(|a| a.kind() == "migrate").count(), 1);
        assert!(policy.hold.contains("n1"));
        assert!(!actions.iter().any(|a| a.kind() == "depth_permit"));
    }

    /// A node with idle CPU but too little memory under its cap for the
    /// network's share is passed over; the new node is asked for that size.
    #[test]
    fn a_node_without_memory_room_is_not_a_target() {
        let mut policy = CapacityPolicy::default();
        let t0 = Instant::now();
        let mut busy = node("a", &["n1", "n2"]);
        busy.rss_bytes = 6 << 30;
        let mut small = node("b", &[]);
        small.memory_headroom_bytes = 2 << 30;
        let nodes = [busy, small];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 12.0)];
        policy.evaluate(&config(), t0, &nodes, &nets, true, &Pool(0));
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            !actions.iter().any(|a| a.kind() == "migrate"),
            "{actions:?}"
        );
        assert!(
            matches!(&actions[0], Action::ScaleOut { network, min_memory_bytes, .. }
                if network == "n1" && *min_memory_bytes == (3u64 << 30) + (1 << 30)),
            "{actions:?}"
        );
    }

    #[test]
    fn a_released_node_is_not_a_target() {
        let mut policy = CapacityPolicy::default();
        let t0 = Instant::now();
        let nodes = [node("a", &["n1", "n2"]), node("gone", &[])];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 12.0)];
        policy.released.insert("gone".to_owned());
        policy.evaluate(&config(), t0, &nodes, &nets, false, &Pool(0));
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            false,
            &Pool(0),
        );
        assert!(
            !actions
                .iter()
                .any(|a| matches!(a, Action::Migrate { to, .. } if to == "gone")),
            "{actions:?}"
        );
        // Once the node has left the views it is forgotten.
        policy.evaluate(&config(), t0, &nodes[..1], &nets, false, &Pool(0));
        assert!(policy.released.is_empty());
    }

    #[test]
    fn then_a_new_node_then_fpaa_then_depth() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(11);
        // Two busy networks share the only node: no headroom anywhere.
        let nodes = [node("a", &["n1", "n2"])];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 20.0)];

        let mut policy = CapacityPolicy::default();
        policy.evaluate(&config(), t0, &nodes, &nets, true, &Pool(4));
        let actions = policy.evaluate(&config(), later, &nodes, &nets, true, &Pool(4));
        assert_eq!(
            actions.iter().filter(|a| a.kind() == "scale_out").count(),
            1,
            "{actions:?}"
        );
        assert!(!actions.iter().any(|a| a.kind() == "depth_permit"));
        assert!(policy.hold.contains("n1") && policy.hold.contains("n2"));

        // No provider: the FPAA pool is next.
        let mut policy = CapacityPolicy::default();
        policy.evaluate(&config(), t0, &nodes, &nets, false, &Pool(4));
        let actions = policy.evaluate(&config(), later, &nodes, &nets, false, &Pool(4));
        assert!(actions.iter().all(|a| a.kind() == "fpaa"), "{actions:?}");

        // Nothing left: only now may depth go down.
        let mut policy = CapacityPolicy::default();
        policy.evaluate(&config(), t0, &nodes, &nets, false, &Pool(0));
        let actions = policy.evaluate(&config(), later, &nodes, &nets, false, &Pool(0));
        assert!(
            actions.iter().all(|a| a.kind() == "depth_permit"),
            "{actions:?}"
        );
        assert!(policy.hold.is_empty());
    }

    #[test]
    fn node_limit_reached_permits_depth() {
        let t0 = Instant::now();
        let mut cfg = config();
        cfg.max_nodes = 1;
        let nodes = [node("a", &["n1", "n2"])];
        let nets = [net("n1", "a", 20.0), net("n2", "a", 20.0)];
        let mut policy = CapacityPolicy::default();
        policy.evaluate(&cfg, t0, &nodes, &nets, true, &Pool(0));
        let actions = policy.evaluate(
            &cfg,
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            actions.iter().all(|a| a.kind() == "depth_permit"),
            "{actions:?}"
        );
    }

    #[test]
    fn a_lone_unshardable_network_is_not_helped_by_nodes() {
        let t0 = Instant::now();
        let nodes = [node("a", &["n1"]), node("b", &[])];
        let nets = [net("n1", "a", 30.0)];
        let mut policy = CapacityPolicy::default();
        policy.evaluate(&config(), t0, &nodes, &nets, true, &Pool(0));
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            matches!(&actions[..], [Action::PermitDepth { .. }]),
            "{actions:?}"
        );
    }

    #[test]
    fn pinned_network_stays_and_a_co_resident_moves() {
        let t0 = Instant::now();
        let mut cfg = config();
        cfg.pinned_networks.insert("brain".to_owned());
        let nodes = [node("a", &["brain", "fly"]), node("b", &[])];
        let nets = [net("brain", "a", 20.0), net("fly", "a", 5.0)];
        let mut policy = CapacityPolicy::default();
        policy.evaluate(&cfg, t0, &nodes, &nets, true, &Pool(0));
        let actions = policy.evaluate(
            &cfg,
            t0 + Duration::from_secs(11),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            matches!(&actions[0], Action::Migrate { network, to, .. } if network == "fly" && to == "b"),
            "{actions:?}"
        );
    }

    #[test]
    fn idle_provisioned_node_is_drained_then_released() {
        let t0 = Instant::now();
        let mut policy = CapacityPolicy::default();
        policy.provisioned.insert(
            "extra".to_owned(),
            CapacityTicket {
                ticket: "42".to_owned(),
                node_id: "extra".to_owned(),
                provider: "command".to_owned(),
            },
        );
        let nodes = [node("a", &["n1"]), node("extra", &["n2"])];
        let nets = [net("n1", "a", 2.0), net("n2", "extra", 2.0)];
        assert!(
            policy
                .evaluate(&config(), t0, &nodes, &nets, true, &Pool(0))
                .is_empty()
        );
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(31),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            matches!(&actions[..], [Action::Drain { node, .. }] if node == "extra"),
            "{actions:?}"
        );
        // Once its network has moved, the node is released.
        let nodes = [node("a", &["n1", "n2"]), node("extra", &[])];
        let nets = [net("n1", "a", 2.0), net("n2", "a", 2.0)];
        let actions = policy.evaluate(
            &config(),
            t0 + Duration::from_secs(32),
            &nodes,
            &nets,
            true,
            &Pool(0),
        );
        assert!(
            matches!(&actions[..], [Action::Release { node, .. }] if node == "extra"),
            "{actions:?}"
        );
    }

    #[test]
    fn prometheus_text_lists_utilisation_and_actions() {
        let policy = CapacityPolicy::default();
        let text = policy.prometheus(
            &config(),
            "command",
            &[node("a", &["n1"])],
            &[net("n1", "a", 5.0)],
        );
        assert!(text.contains("# TYPE aarnn_autoscale_utilisation_ratio gauge"));
        assert!(text.contains("aarnn_network_step_compute_ms{network=\"n1\"} 5"));
        assert!(text.contains("aarnn_autoscale_actions_total{action=\"scale_out\"} 0"));
    }

    /// Errors and drains are counted for the alerts; every action names its
    /// target for the dry-run log.
    #[test]
    fn errors_and_drains_are_counted_and_actions_describe_their_target() {
        let mut policy = CapacityPolicy::default();
        policy.record("error", "n1", "auto-1", "provider failed");
        policy.record("drain", "", "auto-1", "idle");
        assert_eq!((policy.errors, policy.drains), (1, 1));
        let text = policy.prometheus(&config(), "none", &[], &[]);
        assert!(
            text.contains("aarnn_autoscale_actions_total{action=\"error\"} 1"),
            "{text}"
        );
        let migrate = Action::Migrate {
            network: "n1".into(),
            from: "a".into(),
            to: "b".into(),
            reason: "r".into(),
        };
        assert_eq!(migrate.describe(), ("n1", "b", "r"));
        let release = Action::Release {
            node: "auto-1".into(),
            reason: "idle".into(),
        };
        assert_eq!(release.describe(), ("", "auto-1", "idle"));
    }

    #[test]
    fn command_provider_returns_the_last_stdout_line_as_ticket() {
        let provider = CommandProvider {
            scale_out: "echo submitting; echo \"$AARNN_CAPACITY_NODE_ID-4711\"".to_owned(),
            scale_in: Some("test \"$AARNN_CAPACITY_TICKET\" = n9-4711".to_owned()),
            timeout: Duration::from_secs(10),
        };
        let ticket = provider
            .request(&CapacityRequest {
                request_id: "r1".to_owned(),
                node_id: "n9".to_owned(),
                brain_id: "b".to_owned(),
                orchestrator: "http://o:1".to_owned(),
                network_id: "x".to_owned(),
                reason: "test".to_owned(),
                min_memory_bytes: 0,
            })
            .unwrap();
        assert_eq!(ticket.ticket, "n9-4711");
        provider.release(&ticket).unwrap();
    }
}
