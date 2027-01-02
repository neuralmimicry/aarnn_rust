// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Entry point and CLI for the AARNN.
//!
//! Modes
//! - Batch/CLI (this file): runs a fixed‑shape, matrix‑based simulation and
//!   writes several PNG visualizations to disk.
//! - UI Runner (feature `ui`): launches an interactive application with optional
//!   `growth3d` and `morpho` features. In that mode, detailed AARNN per‑segment
//!   conduction runs inside `runner.rs` and is not exercised here.
//!
//! Notes
//! - Selecting the AARNN neuron model in the CLI forces the AARNN learning rule
//!   and enables growth by default, but still uses the LIF dynamics for batch.
//! - The Python scripts in the repository generate similarly named images; the
//!   Rust batch path mirrors those outputs for convenience.
#[macro_use]
mod obs;
mod aarnn;
mod aer;
mod aer_transport;
mod affinity;
mod authoritative_shard;
mod autoscale;
mod backup_delta;
mod brain_migration_session;
#[cfg(feature = "robot_io")]
mod bridge;
mod causal;
mod causal_transport;
mod central_backup;
mod checkpoint_transfer;
#[cfg(feature = "opencl")]
mod cl_compute;
mod cluster_auth;
mod cluster_lock;
mod cluster_snapshot;
mod config;
mod consistent_cut;
mod control_auth;
mod data_plane;
mod deployment;
mod deterministic;
mod distributed;
mod durability;
mod engine;
mod federation;
mod field_events;
mod fpaa;
mod fpaa_link;
#[cfg(feature = "opencl")]
mod gpu_lease;
// The executable and library both compile the shared UI source under their own
// crate roots. Keep its presentation and FPV modules available here as well as
// in `lib.rs` so desktop UI types resolve in the example launcher build.
#[cfg(feature = "ui")]
mod fpv_render_jobs;
mod ga;
mod generated_management;
#[cfg(feature = "opencl")]
mod gpu_api;
mod hierarchical_sharding;
// The shared morphology module's test fixtures exercise these canonical
// source modules under the executable crate root as well as the library.
#[cfg(test)]
mod knowledge;
#[cfg(test)]
mod knowledge_region;
mod layer_shard;
mod load_payload;
mod managed_durability;
mod managed_partial_shard_runtime;
mod managed_shard_runtime;
#[cfg(feature = "stable_executor_live")]
mod managed_stable_executor;
mod management;
mod metrics_access;
mod migration;
mod migration_coordinator;
mod migration_executor;
mod migration_group;
mod migration_operation;
mod migration_transfer;
mod monitor;
#[cfg(feature = "morpho")]
mod morphology;
mod morphology_contract;
mod network;
// Shared with the library crate; the desktop UI uses it directly.
#[cfg(feature = "ui")]
#[allow(dead_code)]
mod neuro_explorer;
mod neuron_kernels;
mod neuron_shard;
mod node_auth;
mod node_liveness;
mod node_loads;
mod node_preload;
mod node_sharing;
#[cfg(feature = "openmpi")]
mod openmpi_runtime;
mod partial_shard_executor;
mod peripheral;
mod placement;
#[cfg(feature = "stable_executor_live")]
mod placement_automation;
mod placement_controller;
mod placement_registry;
#[cfg(feature = "ui")]
mod providers;
mod rdma;
mod recovery;
mod runner;
mod runtime;
mod runtime_api;
mod scientific_validation;
mod shadow_feed;
mod shard_executor;
mod shared_fs;
mod sim;
mod sim_executor;
mod snapshot_transfer;
// The library API (re-exports, runner entry point) is wider than the
// binary uses.
#[allow(dead_code, unused_imports)]
mod sonata;
#[allow(dead_code)]
mod spike_io;
mod stable_executor_authority;
mod stable_executor_durable;
mod stable_executor_store;
mod stable_outbound;
#[cfg(feature = "stable_executor_live")]
mod stable_runtime_bootstrap;
mod stable_shard_dispatch;
mod stable_shard_transport;
mod stable_worker;
mod step_watch;
mod stimuli;
#[cfg(feature = "superdense_executor")]
mod superdense;
#[cfg(test)]
mod test_tokens;
mod tokio_watch;
#[cfg(feature = "growth3d")]
mod topology;
mod topology_model;
#[cfg(feature = "ui")]
mod ui;
// The UI draws with it; engine's tests check display stages against it in
// every build.
#[cfg(any(feature = "ui", test))]
#[cfg_attr(not(feature = "ui"), allow(dead_code))]
mod visualization;
#[cfg(feature = "viz")]
mod viz;

use anyhow::Context;
use clap::{Args, Parser, Subcommand, ValueEnum};
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use serde::Deserialize;

use crate::config::{
    FpaaKernelRoute, FpaaStartupMode, FpaaTransportPreference, IzhikevichParams, LIFParams,
    NetworkConfig, STDPParams, apply_clumping_layer_defaults,
};
use crate::deployment::{
    DeploymentConfig, ExecutionMode, ExecutionScope, default_infrastructure_roots,
    detect_infrastructure,
};
use crate::distributed::distributed_autostart_enabled;
use crate::monitor::MonitorHeuristics;
use crate::runner::Runner;
use crate::runtime_api::{
    BlockingRuntimeClient, WorkspaceControlAction, WorkspaceCreateRequest, WorkspaceImportRequest,
};
use crate::stimuli::{AerIoConfig, AerLink};
use std::sync::atomic::AtomicBool;

fn grpc_max_message_bytes() -> usize {
    const DEFAULT: usize = 512 * 1024 * 1024;
    const MIN: usize = 4 * 1024 * 1024;
    std::env::var("NM_GRPC_MAX_MESSAGE_BYTES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|v| *v >= MIN)
        .unwrap_or(DEFAULT)
}

/// Supported neuron models for simulation.
#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum NeuronModel {
    /// Leaky Integrate-and-Fire model. Simple and fast.
    Lif,
    /// Izhikevich model. Biologically plausible and computationally efficient.
    Izh,
    /// Adaptive Axonal-Relay Neural Network model. Supports detailed morphology and delays.
    Aarnn,
}

impl NeuronModel {
    pub fn to_str(&self) -> &'static str {
        match self {
            Self::Lif => "lif",
            Self::Izh => "izh",
            Self::Aarnn => "aarnn",
        }
    }
}

/// Supported synaptic learning rules for weight adaptation.
#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum LearningRule {
    /// Spike-Timing-Dependent Plasticity. Weights change based on relative timing of pre/post spikes.
    Stdp,
    /// Hebbian learning. "Neurons that fire together, wire together."
    Hebb,
    /// Oja's rule. A normalized version of Hebbian learning to prevent weight explosion.
    Oja,
    /// AARNN-specific learning rule, often coupled with morphological growth.
    Aarnn,
}

impl LearningRule {
    pub fn to_str(&self) -> &'static str {
        match self {
            Self::Stdp => "stdp",
            Self::Hebb => "hebb",
            Self::Oja => "oja",
            Self::Aarnn => "aarnn",
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum RuntimeAction {
    Status,
    Create,
    Delete,
    Load,
    Save,
    Export,
    Snapshot,
    Start,
    Stop,
    Reset,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum RuntimePayloadKindArg {
    Auto,
    Config,
    Snapshot,
    /// A SONATA import request (`{"config_path": ...}`, a circuit under the
    /// server's AARNN_SONATA_ROOT).
    Sonata,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum RuntimeExportFormatArg {
    Biox6,
}

impl RuntimePayloadKindArg {
    fn to_payload_kind(self) -> crate::engine::EnginePayloadKind {
        match self {
            Self::Auto => crate::engine::EnginePayloadKind::Auto,
            Self::Config => crate::engine::EnginePayloadKind::Config,
            Self::Snapshot => crate::engine::EnginePayloadKind::Snapshot,
            Self::Sonata => crate::engine::EnginePayloadKind::Sonata,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum DeploymentModeArg {
    Individual,
    Distributed,
    Sharded,
    Grouped,
    Combined,
    Federated,
}

impl From<DeploymentModeArg> for ExecutionMode {
    fn from(value: DeploymentModeArg) -> Self {
        match value {
            DeploymentModeArg::Individual => ExecutionMode::Individual,
            DeploymentModeArg::Distributed => ExecutionMode::Distributed,
            DeploymentModeArg::Sharded => ExecutionMode::Sharded,
            DeploymentModeArg::Grouped => ExecutionMode::Grouped,
            DeploymentModeArg::Combined => ExecutionMode::Combined,
            DeploymentModeArg::Federated => ExecutionMode::Federated,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum DeploymentScopeArg {
    Auto,
    Node,
    Container,
    System,
    Cluster,
    FederatedCluster,
}

impl From<DeploymentScopeArg> for ExecutionScope {
    fn from(value: DeploymentScopeArg) -> Self {
        match value {
            DeploymentScopeArg::Auto => ExecutionScope::Auto,
            DeploymentScopeArg::Node => ExecutionScope::Node,
            DeploymentScopeArg::Container => ExecutionScope::Container,
            DeploymentScopeArg::System => ExecutionScope::System,
            DeploymentScopeArg::Cluster => ExecutionScope::Cluster,
            DeploymentScopeArg::FederatedCluster => ExecutionScope::FederatedCluster,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum FpaaModeArg {
    Auto,
    Disabled,
    Required,
}

impl From<FpaaModeArg> for FpaaStartupMode {
    fn from(value: FpaaModeArg) -> Self {
        match value {
            FpaaModeArg::Auto => FpaaStartupMode::Auto,
            FpaaModeArg::Disabled => FpaaStartupMode::Disabled,
            FpaaModeArg::Required => FpaaStartupMode::Required,
        }
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug, ValueEnum)]
enum FpaaTransportArg {
    Auto,
    Pihat,
    Usb,
}

impl From<FpaaTransportArg> for FpaaTransportPreference {
    fn from(value: FpaaTransportArg) -> Self {
        match value {
            FpaaTransportArg::Auto => FpaaTransportPreference::Auto,
            FpaaTransportArg::Pihat => FpaaTransportPreference::PiHat,
            FpaaTransportArg::Usb => FpaaTransportPreference::Usb,
        }
    }
}

/// Command-Line Interface (CLI) arguments for the AARNN.
#[derive(Debug, Clone, Subcommand)]
enum CliCommand {
    /// Brain lifecycle and placement operations.
    Brain {
        #[command(subcommand)]
        command: BrainCommand,
    },
    /// Node-level placement operations.
    Node {
        #[command(subcommand)]
        command: NodeCommand,
    },
    /// Read-only operation inspection.
    Operation {
        #[command(subcommand)]
        command: OperationCommand,
    },
    /// Inspect and manage asynchronous FPV renders through the authenticated web API.
    Fpv {
        #[command(subcommand)]
        command: FpvCommand,
    },
    /// Offline maintenance of a saved network snapshot.
    Network {
        #[command(subcommand)]
        command: NetworkCommand,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum NetworkCommand {
    /// Switch a saved network's axonal delay model and recompute its
    /// morphological delays: `path` measures soma to bouton along the axon
    /// tree, `straight` is the model before 17 Dec 2026 (soma->hillock plus a
    /// straight hillock->bouton line). Prints what changed as JSON.
    AxonDelayModel(AxonDelayModelCommand),
}

#[derive(Debug, Clone, Args)]
struct AxonDelayModelCommand {
    /// Network snapshot JSON to read.
    input: String,
    /// Where to write the switched snapshot (written atomically; may be the input).
    #[arg(long)]
    output: String,
    /// Model to switch to: `path` or `straight`.
    #[arg(long, default_value = "path")]
    model: String,
}

#[derive(Debug, Clone, Subcommand)]
enum BrainCommand {
    /// Evaluate a local placement request without applying it.
    Placement {
        #[command(subcommand)]
        command: BrainPlacementCommand,
    },
    /// Submit a whole-brain migration to the local durable journal.
    Migrate(LocalMigrationCommand),
    /// Submit a consolidation migration to the local durable journal.
    Consolidate(LocalMigrationCommand),
    /// Submit a reclaim migration to the local durable journal.
    Reclaim(LocalMigrationCommand),
}

#[derive(Debug, Clone, Subcommand)]
enum BrainPlacementCommand {
    /// Produce a deterministic placement plan from a request JSON file.
    Plan {
        /// PlacementRequest JSON input.
        request: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum NodeCommand {
    /// Submit an evacuation migration to the local durable journal.
    Evacuate(LocalMigrationCommand),
}

#[derive(Debug, Clone, Subcommand)]
enum OperationCommand {
    /// Inspect a persisted migration journal without mutating it.
    Watch(OperationWatchCommand),
}

#[derive(Debug, Clone, Subcommand)]
enum FpvCommand {
    /// List the authenticated user's recent render jobs.
    Jobs(FpvApiCommand),
    /// Show progress and artifact availability for one render job.
    Status(FpvJobCommand),
    /// Cancel a queued or running render job.
    Cancel(FpvJobCommand),
    /// Retry a failed render job.
    Retry(FpvJobCommand),
}

#[derive(Debug, Clone, Args)]
struct FpvApiCommand {
    /// AARNN web API base URL (or set NM_AARNN_API_URL).
    #[arg(long)]
    api_url: Option<String>,
    /// Access token (or set NM_AARNN_ACCESS_TOKEN / NM_RUNTIME_ACCESS_TOKEN).
    #[arg(long)]
    token: Option<String>,
}

#[derive(Debug, Clone, Args)]
struct FpvJobCommand {
    /// Durable FPV job identifier.
    job_id: String,
    /// AARNN web API base URL (or set NM_AARNN_API_URL).
    #[arg(long)]
    api_url: Option<String>,
    /// Access token (or set NM_AARNN_ACCESS_TOKEN / NM_RUNTIME_ACCESS_TOKEN).
    #[arg(long)]
    token: Option<String>,
}

#[derive(Debug, Clone, Args)]
struct LocalMigrationCommand {
    /// MigrationRequest JSON input.
    request: String,
    /// Persisted migration journal path.
    #[arg(long)]
    journal: String,
    /// Optional MigrationGroupSpec JSON input.
    #[arg(long)]
    group: Option<String>,
}

#[derive(Debug, Clone, Args)]
struct OperationWatchCommand {
    /// Persisted migration journal path.
    journal: String,
    /// Optional operation ID to select.
    #[arg(long)]
    id: Option<u64>,
}

#[derive(Parser, Debug, Clone)]
#[command(author, version, about = "Neuromorphic simulation and visualization engine", long_about = None)]
struct Cli {
    /// Structured management commands. Flat flags below remain supported for
    /// compatibility with existing automation.
    #[command(subcommand)]
    command: Option<CliCommand>,
    /// Total duration of the simulation in milliseconds.
    #[arg(long, default_value_t = 10000.0)]
    simulation_time_ms: f64,

    /// Time step size (Δt) for the simulation in milliseconds.
    /// Smaller values increase accuracy but require more computation.
    #[arg(long, default_value_t = 1.0)]
    dt_ms: f64,

    /// Enable verbose trace output to the console for debugging purposes.
    #[arg(long, default_value_t = false)]
    trace: bool,

    /// Run the simulation in a continuous loop, dynamically adjusting the time step
    /// based on available system resources (real-time mode).
    #[arg(long, default_value_t = false)]
    continuous: bool,

    /// Seed for the random number generator to ensure simulation reproducibility.
    #[arg(long, default_value_t = 42u64)]
    seed: u64,

    /// Select the mathematical model for individual neurons.
    #[arg(long, value_enum, default_value_t = NeuronModel::Aarnn)]
    neuron_model: NeuronModel,

    /// Specify a preset for the Izhikevich model (e.g., "RS", "FS", "IB").
    /// Only applicable if `--neuron-model izh` is used.
    #[arg(long, default_value = "RS")]
    izh_type: String,

    /// Select the learning rule to apply to synaptic weights.
    #[arg(long, value_enum, default_value_t = LearningRule::Aarnn)]
    learning: LearningRule,

    /// Force-enable sleep/dream cycle (overrides config).
    #[arg(long, default_value_t = false)]
    sleep: bool,

    /// Use theta rhythm input patterns instead of Poisson in batch mode.
    #[arg(long, default_value_t = false)]
    theta_input: bool,

    /// Number of sensory neurons (input layer).
    #[arg(long, default_value_t = 50)]
    num_sensory_neurons: usize,

    /// Number of hidden layers in the network.
    #[arg(long, default_value_t = 1)]
    num_hidden_layers: usize,

    /// Initial number of neurons in each hidden layer.
    #[arg(long, default_value_t = 1)]
    num_hidden_per_layer: usize,

    /// Number of output neurons (output layer).
    #[arg(long, default_value_t = 10)]
    num_output_neurons: usize,

    /// Launch the interactive graphical user interface.
    /// Requires the project to be built with the `ui` feature enabled.
    #[arg(long, default_value_t = false)]
    ui: bool,

    /// Launch UI in remote-only mode (no local simulation compute).
    #[arg(long, default_value_t = false)]
    ui_remote_only: bool,

    /// Select a video file as the visual input source for the UI.
    /// The same source name is exposed by the web and mobile clients.
    #[arg(long, conflicts_with = "camera")]
    video_file: Option<String>,

    /// Select the first available camera as the visual input source for the UI.
    /// Camera permission and the webcam feature remain explicit prerequisites.
    #[arg(long, default_value_t = false, conflicts_with = "video_file")]
    camera: bool,

    /// Run as a distributed orchestrator
    #[arg(long, default_value_t = false)]
    orchestrator: bool,

    /// Run as a distributed node
    #[arg(long, default_value_t = false)]
    node: bool,

    /// Reopen a verified stable-ID durable runtime from a versioned manifest.
    ///
    /// A node opens this as a local stable worker runtime. An orchestrator may
    /// also open it when paired with `--stable-migration-spec`; that explicit
    /// deployment manifest registers the source migration executor after the
    /// runtime and its authority have been verified.
    #[arg(long)]
    stable_runtime_manifest: Option<String>,

    /// Bootstrap a partial stable-shard worker from a verified checkpoint
    /// subset, explicit placement plan and authenticated source allow-list.
    /// The node remains inert unless this manifest validates completely.
    #[arg(long, conflicts_with = "stable_runtime_manifest")]
    stable_worker_manifest: Option<String>,

    /// Deployment-controlled migration registration manifest.  When supplied
    /// on an orchestrator that also opens `--stable-runtime-manifest`, the
    /// validated source runtime is registered with the authenticated
    /// management migration dispatcher during startup.
    #[arg(long)]
    stable_migration_spec: Option<String>,

    /// Stable distributed node identifier. Defaults to a generated identifier.
    #[arg(long)]
    node_id: Option<String>,

    /// Address of the orchestrator (if running as a node or sending cluster control).
    /// For cluster control this is auto-detected from infrastructure metadata when available.
    #[arg(long)]
    orchestrator_addr: Option<String>,

    /// Bearer token for authenticated remote orchestrator gRPC control/status calls.
    /// Falls back to NM_ORCHESTRATOR_BEARER_TOKEN (else NM_MANAGEMENT_BEARER_TOKEN) when omitted.
    #[arg(long)]
    orchestrator_bearer_token: Option<String>,

    /// Network ID to send a control command to via the orchestrator.
    /// Optional only when the orchestrator currently exposes exactly one network.
    /// Example: --orchestrator-addr http://localhost:50051 \
    ///          --cluster-control-network celegans_01 \
    ///          --cluster-control-action stop
    #[arg(long)]
    cluster_control_network: Option<String>,

    /// Control action to send to the network specified by --cluster-control-network.
    /// Accepted values: start, stop, reset, repeat, new, retire.
    /// `retire` retires the network for good: the orchestrator refuses it
    /// unless the network has a confirmed central owner backup (it takes a
    /// final one first), unloads it from every node and writes the tombstone
    /// owner-backups/<network>/retired.json, so neither a restart nor a
    /// worker's report brings it back. It needs an explicit
    /// --cluster-control-network; nothing is deleted.
    #[arg(long, value_parser = ["start", "stop", "reset", "repeat", "new", "retire"])]
    cluster_control_action: Option<String>,

    /// Why the network is retired (`--cluster-control-action retire` only),
    /// recorded in its tombstone.
    #[arg(long)]
    cluster_control_reason: Option<String>,

    /// Stream one node's live snapshot of a network into a NEW file, then
    /// exit: `--fetch-network-snapshot <ADDR> <NETWORK> <OUT>`. ADDR is the
    /// node's gRPC address (`host:port` or a URL). The file holds that node's
    /// runner: its active layers are live, other layers are its replicas.
    /// Frames go straight to disk (client memory stays at one 1 MiB frame),
    /// the size and SHA-256 are checked against the transfer metadata, and
    /// the file is renamed into place only when complete. OUT must not exist.
    /// `<OUT>.meta.json` records the source, step and digest. The node copies
    /// its runner under the read lock (stepping waits for the copy only) and
    /// serialises it after releasing the lock; consistent-cut evidence is not
    /// requested (`cut_epoch` 0). Uses --orchestrator-bearer-token or
    /// NM_ORCHESTRATOR_BEARER_TOKEN when the node requires a token.
    #[arg(long, num_args = 3, value_names = ["ADDR", "NETWORK", "OUT"])]
    fetch_network_snapshot: Option<Vec<String>>,

    /// Register a snapshot file as a central owner backup (D7), then exit:
    /// `--register-owner-backup <DIR> <NETWORK> <FILE> <LAYERS> <NODE>`. DIR
    /// is the store (`NM_OWNER_BACKUP_DIR`), FILE a snapshot of NODE's runner
    /// (for example from --fetch-network-snapshot), LAYERS the comma-separated
    /// execution layers NODE actively owned when it was taken: the backup is
    /// authoritative for those only. The file is copied into the store and
    /// recorded in the network's catalog; the next orchestrator start
    /// restores each layer from its newest authoritative backup. Seeds the
    /// store before the first orchestrator start with backups enabled.
    #[arg(
        long,
        num_args = 5,
        value_names = ["DIR", "NETWORK", "FILE", "LAYERS", "NODE"]
    )]
    register_owner_backup: Option<Vec<String>>,

    /// Submit a versioned, proposal-only placement command JSON file to the
    /// orchestrator and print the verified placement plan. Applying a plan
    /// remains an authorised management operation behind the phase gates.
    #[arg(long)]
    placement_command_json: Option<String>,

    /// Submit an ApplyPlacement command through the orchestrator registry.
    /// Optional evidence files are sent as bounded versioned JSON DTOs.
    #[arg(long)]
    placement_apply_command_json: Option<String>,

    /// Cutover evidence JSON paired with --placement-apply-command-json.
    #[arg(long)]
    placement_cutover_json: Option<String>,

    /// Repartition lineage JSON paired with --placement-apply-command-json.
    #[arg(long)]
    placement_repartition_json: Option<String>,

    /// StableWorkerActivationCommand JSON paired with
    /// --placement-apply-command-json. The orchestrator validates and queues
    /// it only for an enrolled target node after publishing the placement.
    #[arg(long)]
    placement_stable_worker_activation_json: Option<String>,

    /// Evaluate a placement request locally and print the same immutable,
    /// proposal-only result used by the orchestrator. This is intentionally
    /// separate from `--placement-command-json`: the local path constructs
    /// the authenticated command envelope itself and never contacts a worker.
    /// It is useful for offline QA and resource-inventory adapters.
    #[arg(long, visible_alias = "brain-placement-plan")]
    placement_request_local_json: Option<String>,

    /// Apply a previously verified placement cutover request to the durable
    /// local reference registry. This is a CLI rehearsal/control path: it
    /// requires checkpoint/cutover evidence and never contacts workers.
    #[arg(long)]
    placement_apply_local_json: Option<String>,

    /// JSON registry path used by --placement-apply-local-json.
    #[arg(long)]
    placement_registry_json: Option<String>,

    /// Kind selected by a structured migration subcommand.
    #[arg(skip)]
    migration_kind_override: Option<crate::migration_operation::MigrationKind>,

    /// Submit a durable migration operation to the local reference journal.
    /// This is an offline orchestrator rehearsal and never contacts a worker.
    #[arg(
        long,
        visible_alias = "brain-migrate",
        visible_alias = "brain-consolidate",
        visible_alias = "brain-reclaim",
        visible_alias = "node-evacuate"
    )]
    migration_submit_local_json: Option<String>,

    /// Advance a durable migration operation using an evidence-bearing
    /// transition JSON document.
    #[arg(long)]
    migration_transition_local_json: Option<String>,

    /// Cancel a durable migration operation using a bounded, fenced JSON
    /// cancellation document.
    #[arg(long)]
    migration_cancel_local_json: Option<String>,

    /// Journal path used by the local migration submit/transition commands.
    #[arg(long)]
    migration_journal_json: Option<String>,

    /// Submit a migration DTO through the authenticated orchestrator.
    #[arg(long)]
    migration_command_json: Option<String>,

    /// Optional MigrationGroupSpec JSON file for brain-wide barrier control.
    #[arg(long)]
    migration_group_json: Option<String>,

    /// Advance a migration DTO through the authenticated orchestrator.
    #[arg(long)]
    migration_advance_command_json: Option<String>,

    /// Optional MigrationGroupUpdate JSON file for shard cutover evidence.
    #[arg(long)]
    migration_group_update_json: Option<String>,

    /// Cancel a migration through the authenticated orchestrator. The JSON
    /// file contains MigrationCancellation fields; --migration-brain-id names
    /// the brain whose operation is being cancelled.
    #[arg(long)]
    migration_cancel_command_json: Option<String>,

    /// Principal carried in the versioned migration management request.
    #[arg(long)]
    migration_principal_id: Option<String>,

    /// Brain ID for a remote migration transition.
    #[arg(long)]
    migration_brain_id: Option<u64>,

    /// Read a bounded local migration journal and print the current operation
    /// state. This is observational and never advances or mutates an operation.
    #[arg(long = "operation-watch", visible_alias = "operation-watch-journal")]
    operation_watch_journal: Option<String>,

    /// Optional operation ID to select from --operation-watch; otherwise all
    /// journal operations are returned in their stable serialized order.
    #[arg(long)]
    operation_watch_id: Option<u64>,

    /// Execution modes for this network or network set.
    #[arg(long = "execution-mode", value_enum, value_delimiter = ',', num_args = 1..)]
    execution_modes: Vec<DeploymentModeArg>,

    /// Placement scope for execution planning.
    #[arg(long = "execution-scope", value_enum, default_value_t = DeploymentScopeArg::Auto)]
    execution_scope: DeploymentScopeArg,

    /// Related network id for grouped, combined, or federated placement.
    #[arg(long = "execution-related-network")]
    execution_related_networks: Vec<String>,

    /// Combined placement group identifier.
    #[arg(long = "execution-combined-group")]
    execution_combined_group: Option<String>,

    /// Federated placement group identifier.
    #[arg(long = "execution-federation-group")]
    execution_federation_group: Option<String>,

    /// Enable infrastructure autodetection when resolving execution modes.
    #[arg(long = "execution-autodetect", default_value_t = true)]
    execution_autodetect: bool,

    /// Allow live deployment transitions without stopping or restarting the network.
    #[arg(
        long = "execution-live-transition",
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    execution_live_transition: Option<bool>,

    /// Allow the orchestrator to transition deployment modes autonomously.
    #[arg(
        long = "execution-autonomous-transition",
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    execution_autonomous_transition: Option<bool>,

    /// Modes the live transition controller may enter autonomously.
    #[arg(
        long = "execution-transition-mode",
        value_enum,
        value_delimiter = ',',
        num_args = 1..
    )]
    execution_transition_modes: Vec<DeploymentModeArg>,

    /// Preferred per-network target step time in milliseconds for autonomous transitions.
    #[arg(long = "execution-target-step-ms")]
    execution_target_step_ms: Option<f32>,

    /// Minimum cooldown in milliseconds between autonomous deployment transitions.
    #[arg(long = "execution-transition-cooldown-ms")]
    execution_transition_cooldown_ms: Option<u64>,

    /// Allow this network to share execution infrastructure with multiple users.
    #[arg(
        long = "execution-allow-multi-user",
        num_args = 0..=1,
        default_missing_value = "true"
    )]
    execution_allow_multi_user: Option<bool>,

    /// Maximum concurrent networks an engine target should host for this deployment.
    #[arg(long = "execution-max-concurrent-networks")]
    execution_max_concurrent_networks: Option<usize>,

    /// Preferred shard fan-out when cross-node sharding is enabled.
    #[arg(long = "execution-desired-shards")]
    execution_desired_shards: Option<usize>,

    /// Optional infrastructure root to scan for deployment hints.
    #[arg(long)]
    infrastructure_root: Option<String>,

    /// Listen address for gRPC
    #[arg(long, default_value = "0.0.0.0:50051")]
    grpc_addr: String,

    /// Reachable gRPC address advertised to orchestrators and discovery clients.
    /// Use this when --grpc-addr binds a wildcard or traffic crosses NAT/k3s.
    #[arg(long)]
    advertise_addr: Option<String>,

    /// Unique brain identifier for IPC and UI tagging
    #[arg(long, default_value = "default")]
    brain_id: String,

    /// Automatically start in IPC mode and bind the socket (requires --ui or
    /// --headless-ipc)
    #[arg(long, default_value_t = false)]
    ipc: bool,

    /// Run the IPC-backed simulation without creating a native Rust UI window.
    /// This is used by simulator launchers that keep the simulator renderer
    /// visible while the AARNN runtime remains headless.
    #[arg(long, default_value_t = false, conflicts_with = "ui")]
    headless_ipc: bool,

    /// Enable 3D growth of hidden topology (requires --features growth3d)
    #[arg(long, default_value_t = true)]
    growth: bool,

    /// Path to config JSON file (default: config.json)
    #[arg(long, default_value = "config.json")]
    config: String,

    /// Path to network snapshot JSON file (weights + config)
    #[arg(long)]
    network: Option<String>,

    /// FPAA startup policy: auto-detect, disable, or require hardware readiness.
    #[arg(long, value_enum)]
    fpaa_mode: Option<FpaaModeArg>,

    /// Preferred FPAA host transport to probe first.
    #[arg(long, value_enum)]
    fpaa_transport: Option<FpaaTransportArg>,

    /// Override one kernel route, e.g. --fpaa-route synaptic_filter=fpaa
    #[arg(long = "fpaa-route")]
    fpaa_routes: Vec<String>,

    /// Force startup FPAA sample tests on when probing hardware.
    #[arg(long, default_value_t = false)]
    fpaa_self_test: bool,

    /// Override the SPI device used for Pi.HAT probing.
    #[arg(long)]
    fpaa_spi_device: Option<String>,

    /// Optional USB device path or product-name hint for USB probing.
    #[arg(long)]
    fpaa_usb_hint: Option<String>,

    /// Print full FPAA status JSON at startup and continue.
    #[arg(long, default_value_t = false)]
    fpaa_print_status: bool,

    /// Print full FPAA status JSON at startup and exit.
    #[arg(long, default_value_t = false)]
    fpaa_status_only: bool,

    /// Runtime middleware URL (for workspace-backed UI/CLI flows).
    #[arg(long)]
    runtime_url: Option<String>,

    /// Runtime user identity used for workspace isolation.
    #[arg(long)]
    runtime_user: Option<String>,

    /// Runtime password used when the runtime API is in local-auth mode.
    #[arg(long)]
    runtime_password: Option<String>,

    /// Shared commercial access token used to exchange a runtime session cookie.
    #[arg(long)]
    runtime_access_token: Option<String>,

    /// Runtime workspace identifier.
    #[arg(long)]
    runtime_workspace: Option<String>,

    /// Human-friendly runtime workspace name used during create.
    #[arg(long)]
    runtime_workspace_name: Option<String>,

    /// Runtime management action to execute against the middleware API.
    #[arg(long, value_enum)]
    runtime_action: Option<RuntimeAction>,

    /// Payload interpretation for runtime load operations.
    #[arg(long, value_enum, default_value_t = RuntimePayloadKindArg::Auto)]
    runtime_payload_kind: RuntimePayloadKindArg,

    /// Export format for runtime export actions.
    #[arg(long, value_enum, default_value_t = RuntimeExportFormatArg::Biox6)]
    runtime_export_format: RuntimeExportFormatArg,

    /// Output directory for runtime export actions.
    #[arg(long)]
    runtime_export_output: Option<String>,

    /// Create the runtime workspace on demand if it does not already exist.
    #[arg(long, default_value_t = false)]
    runtime_create_if_missing: bool,

    /// Push the current UI snapshot back to the runtime workspace when the UI exits.
    #[arg(long, default_value_t = false)]
    runtime_save_on_exit: bool,

    /// Disable AARNN logging and metric collection for maximum performance.
    #[arg(
        long = "no-log",
        short = 'q',
        visible_alias = "quiet",
        global = true,
        default_value_t = false
    )]
    no_log: bool,

    /// Enable Genetic Algorithm parameter search
    #[arg(long, default_value_t = false)]
    ga_search: bool,

    /// Automatically start GA search in both standalone and cluster modes
    #[arg(long, default_value_t = false)]
    auto_ga: bool,

    /// Listen address for AER stimuli (UDP)
    #[arg(long)]
    aer_listen: Option<String>,

    /// Peer address for AER stimuli (UDP)
    #[arg(long)]
    aer_peer: Option<String>,

    /// Base address for sensory mapping (decimal, default 4096)
    #[arg(long, default_value_t = 4096)]
    aer_sensory_base: u32,

    /// Base address for output spikes (decimal, default 16384)
    #[arg(long, default_value_t = 16384)]
    aer_output_base: u32,

    /// Max buffered AER events
    #[arg(long, default_value_t = 4096)]
    aer_max_events: usize,

    /// Max AER packet size
    #[arg(long, default_value_t = 8192)]
    aer_max_packet_bytes: usize,
}

unsafe fn configure_openmp_runtime_env() {
    let auto_enabled = std::env::var("NM_OPENMP_AUTO")
        .ok()
        .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
        .unwrap_or(true);
    if !auto_enabled {
        return;
    }

    let threads = crate::affinity::process_parallelism().max(1);

    if std::env::var_os("OMP_NUM_THREADS").is_none() {
        unsafe { std::env::set_var("OMP_NUM_THREADS", threads.to_string()) };
    }
    if std::env::var_os("OMP_PROC_BIND").is_none() {
        unsafe { std::env::set_var("OMP_PROC_BIND", "close") };
    }
    if std::env::var_os("OMP_PLACES").is_none() {
        unsafe { std::env::set_var("OMP_PLACES", "cores") };
    }
}

fn configured_tokio_worker_threads() -> Option<usize> {
    std::env::var("TOKIO_WORKER_THREADS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|threads| *threads > 0)
}

/// Queue a command from a heartbeat response. A load of a network whose
/// load is in flight is dropped (the orchestrator sends a pending load again
/// until it is applied), but first `supersede` is asked to stop a warm-copy
/// load of it that still waits for the load budget when this one is an
/// owner load ([`crate::distributed::DistributedNode::supersede_waiting_warm_load`]):
/// the lane is then free for the owner load when it is sent again, rather
/// than after the owner loads ahead of the warm copy (M0d).
fn queue_received_worker_command(
    pending: &mut std::collections::VecDeque<crate::distributed::proto::NetworkCommand>,
    in_flight_loads: &std::collections::HashSet<String>,
    command: crate::distributed::proto::NetworkCommand,
    supersede: impl FnOnce(&crate::distributed::proto::NetworkCommand) -> bool,
) -> bool {
    let is_load = command.r#type
        == crate::distributed::proto::network_command::CommandType::LoadNetwork as i32;
    if is_load {
        if in_flight_loads.contains(&command.network_id) {
            if supersede(&command) {
                nm_log!(
                    "[info] Network {}: an owner load arrived while its warm-copy load waits for the load budget; the warm load stops, and the owner load is applied when the orchestrator sends it again",
                    command.network_id
                );
            }
            return false;
        }
        if let Some(existing) = pending.iter_mut().find(|existing| {
            existing.r#type
                == crate::distributed::proto::network_command::CommandType::LoadNetwork as i32
                && existing.network_id == command.network_id
        }) {
            // The scheduler may revise an assignment while an older load is
            // still waiting in the local command queue. Keep only its newest
            // idempotent replacement rather than consuming queue capacity.
            *existing = command;
            return true;
        }
    }
    pending.push_back(command);
    true
}

#[derive(Clone, Debug, Deserialize)]
struct OrchestratorNetworkSpec {
    network_id: String,
    #[serde(default)]
    config_path: Option<String>,
    #[serde(default)]
    network_path: Option<String>,
    #[serde(default)]
    neuron_model: Option<String>,
    #[serde(default)]
    learning_rule: Option<String>,
    #[serde(default)]
    execution_modes: Vec<ExecutionMode>,
    #[serde(default)]
    execution_scope: Option<ExecutionScope>,
    #[serde(default)]
    related_network_ids: Vec<String>,
    #[serde(default)]
    combined_group: Option<String>,
    #[serde(default)]
    federation_group: Option<String>,
    #[serde(default)]
    autodetect_infrastructure: Option<bool>,
    #[serde(default)]
    allow_live_transition: Option<bool>,
    #[serde(default)]
    autonomous_transition: Option<bool>,
    #[serde(default)]
    permitted_transition_modes: Vec<ExecutionMode>,
    #[serde(default)]
    target_step_time_ms: Option<f32>,
    #[serde(default)]
    transition_cooldown_ms: Option<u64>,
    #[serde(default)]
    allow_multi_user: Option<bool>,
    #[serde(default)]
    max_concurrent_networks: Option<usize>,
    #[serde(default)]
    desired_shards: Option<usize>,
    #[serde(default)]
    infrastructure_roots: Vec<String>,
    /// Operator pin of this network's desired AARNN depth (highest
    /// precedence, see `central_backup::resolve_desired_aarnn_depth`).
    #[serde(default)]
    desired_aarnn_depth: Option<u32>,
    /// The pinned SHA-256 of the release's source snapshot (the fleet
    /// entry's `source_sha256`). For a retired network id, a spec whose
    /// declared source differs from the retired generation's is a new
    /// release (see `central_backup::RetiredNetwork::release_decision`).
    #[serde(default)]
    source_sha256: Option<String>,
    /// The pinned SHA-256 of the prepared (staged) copy (`prepared_sha256`).
    #[serde(default)]
    prepared_sha256: Option<String>,
}

impl OrchestratorNetworkSpec {
    /// The source this spec declares (checked by
    /// `check_startup_spec_settings`; a malformed digest is left out).
    fn release_identity(&self) -> crate::central_backup::ReleaseIdentity {
        let digest = |value: &Option<String>| {
            value
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .and_then(|value| crate::central_backup::normalize_sha256(value).ok())
        };
        crate::central_backup::ReleaseIdentity {
            source_sha256: digest(&self.source_sha256),
            prepared_sha256: digest(&self.prepared_sha256),
        }
    }
}

fn selected_infrastructure_roots(
    args: &Cli,
    deployment: &DeploymentConfig,
) -> Vec<std::path::PathBuf> {
    let mut roots: Vec<std::path::PathBuf> = deployment
        .infrastructure_roots
        .iter()
        .filter_map(|root| {
            let trimmed = root.trim();
            (!trimmed.is_empty()).then(|| std::path::PathBuf::from(trimmed))
        })
        .collect();
    if roots.is_empty() {
        if let Some(root) = args.infrastructure_root.as_deref() {
            let trimmed = root.trim();
            if !trimmed.is_empty() {
                roots.push(std::path::PathBuf::from(trimmed));
            }
        }
    }
    if roots.is_empty() {
        roots = default_infrastructure_roots();
    }
    roots
}

fn apply_cli_deployment_overrides(net_cfg: &mut NetworkConfig, args: &Cli) {
    let deployment = &mut net_cfg.deployment;
    if !args.execution_modes.is_empty() {
        deployment.modes = args
            .execution_modes
            .iter()
            .copied()
            .map(ExecutionMode::from)
            .collect();
    }
    if args.execution_scope != DeploymentScopeArg::Auto {
        deployment.scope = args.execution_scope.into();
    }
    if !args.execution_related_networks.is_empty() {
        deployment.related_network_ids = args.execution_related_networks.clone();
    }
    if let Some(group) = args.execution_combined_group.as_deref() {
        deployment.combined_group = Some(group.to_string());
    }
    if let Some(group) = args.execution_federation_group.as_deref() {
        deployment.federation_group = Some(group.to_string());
    }
    deployment.autodetect_infrastructure = args.execution_autodetect;
    if let Some(allow_live_transition) = args.execution_live_transition {
        deployment.transition_policy.allow_live_transition = allow_live_transition;
    }
    if let Some(autonomous_transition) = args.execution_autonomous_transition {
        deployment.transition_policy.autonomous = autonomous_transition;
    }
    if !args.execution_transition_modes.is_empty() {
        deployment.transition_policy.permitted_modes = args
            .execution_transition_modes
            .iter()
            .copied()
            .map(ExecutionMode::from)
            .collect();
    }
    if let Some(target_step_time_ms) = args.execution_target_step_ms {
        deployment.transition_policy.target_step_time_ms = Some(target_step_time_ms);
    }
    if let Some(transition_cooldown_ms) = args.execution_transition_cooldown_ms {
        deployment.transition_policy.cooldown_ms = transition_cooldown_ms;
    }
    if let Some(allow_multi_user) = args.execution_allow_multi_user {
        deployment.allow_multi_user = allow_multi_user;
    }
    if let Some(max_concurrent_networks) = args.execution_max_concurrent_networks {
        deployment.max_concurrent_networks = max_concurrent_networks;
    }
    if let Some(desired_shards) = args.execution_desired_shards {
        deployment.desired_shards = desired_shards;
    }
    if let Some(root) = args.infrastructure_root.as_deref() {
        let trimmed = root.trim();
        if !trimmed.is_empty() {
            deployment.infrastructure_roots = vec![trimmed.to_string()];
        }
    }
    if args.orchestrator || args.node {
        deployment.add_mode(ExecutionMode::Distributed);
    }
    if args.orchestrator {
        deployment.add_mode(ExecutionMode::Sharded);
    }
    deployment.normalize();
}

fn apply_spec_deployment_overrides(net_cfg: &mut NetworkConfig, spec: &OrchestratorNetworkSpec) {
    let deployment = &mut net_cfg.deployment;
    if !spec.execution_modes.is_empty() {
        deployment.modes = spec.execution_modes.clone();
    }
    if let Some(scope) = spec.execution_scope {
        deployment.scope = scope;
    }
    if !spec.related_network_ids.is_empty() {
        deployment.related_network_ids = spec.related_network_ids.clone();
    }
    if let Some(group) = spec.combined_group.as_deref() {
        deployment.combined_group = Some(group.to_string());
    }
    if let Some(group) = spec.federation_group.as_deref() {
        deployment.federation_group = Some(group.to_string());
    }
    if let Some(autodetect) = spec.autodetect_infrastructure {
        deployment.autodetect_infrastructure = autodetect;
    }
    if let Some(allow_live_transition) = spec.allow_live_transition {
        deployment.transition_policy.allow_live_transition = allow_live_transition;
    }
    if let Some(autonomous_transition) = spec.autonomous_transition {
        deployment.transition_policy.autonomous = autonomous_transition;
    }
    if !spec.permitted_transition_modes.is_empty() {
        deployment.transition_policy.permitted_modes = spec.permitted_transition_modes.clone();
    }
    if let Some(target_step_time_ms) = spec.target_step_time_ms {
        deployment.transition_policy.target_step_time_ms = Some(target_step_time_ms);
    }
    if let Some(transition_cooldown_ms) = spec.transition_cooldown_ms {
        deployment.transition_policy.cooldown_ms = transition_cooldown_ms;
    }
    if let Some(allow_multi_user) = spec.allow_multi_user {
        deployment.allow_multi_user = allow_multi_user;
    }
    if let Some(max_concurrent_networks) = spec.max_concurrent_networks {
        deployment.max_concurrent_networks = max_concurrent_networks;
    }
    if let Some(desired_shards) = spec.desired_shards {
        deployment.desired_shards = desired_shards;
    }
    if !spec.infrastructure_roots.is_empty() {
        deployment.infrastructure_roots = spec.infrastructure_roots.clone();
    }
    deployment.normalize();
}

fn apply_deployment_autodetect(net_cfg: &mut NetworkConfig, args: &Cli) {
    let roots = selected_infrastructure_roots(args, &net_cfg.deployment);
    if !net_cfg.deployment.autodetect_infrastructure || roots.is_empty() {
        net_cfg.deployment.normalize();
        return;
    }

    match detect_infrastructure(&roots) {
        Ok(infra) => {
            net_cfg.deployment.apply_infrastructure_hint(&infra);
            if args.trace {
                nm_log!("[trace] Infrastructure fingerprint: {:?}", infra);
            }
        }
        Err(err) => {
            nm_err!(
                "[warn] failed to autodetect infrastructure from {:?}: {}",
                roots,
                err
            );
            net_cfg.deployment.normalize();
        }
    }
}

fn resolve_deployment(net_cfg: &mut NetworkConfig, args: &Cli) {
    apply_cli_deployment_overrides(net_cfg, args);
    apply_deployment_autodetect(net_cfg, args);
}

/// Replaces `path` with `payload` atomically: written to a temporary file
/// of its own beside it (unique per process and call: startup networks are
/// built in parallel), flushed, renamed over it, and the directory synced.
/// A failed write leaves the file as it was and removes the temporary one.
fn persist_imported_network_payload(path: &str, payload: &str) -> anyhow::Result<()> {
    use std::io::Write;
    use std::path::Path;
    static NEXT_TEMPORARY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let target = Path::new(path);
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let temporary = target.with_extension(format!(
        "aarnn-import-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMPORARY.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let written = (|| {
        let mut file = std::fs::File::create(&temporary).with_context(|| {
            format!(
                "failed to create converted import '{}'",
                temporary.display()
            )
        })?;
        file.write_all(payload.as_bytes()).with_context(|| {
            format!("failed to write converted import '{}'", temporary.display())
        })?;
        file.sync_all().with_context(|| {
            format!("failed to flush converted import '{}'", temporary.display())
        })?;
        drop(file);
        std::fs::rename(&temporary, target)
            .with_context(|| format!("failed to publish converted import '{}'", target.display()))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .with_context(|| {
            format!(
                "failed to sync converted import directory '{}'",
                parent.display()
            )
        })?;
    Ok(())
}

/// The lock a legacy migration of `path` holds (one per canonical path, for
/// the whole process): two startup specs naming one file (two networks
/// restored from one checkpoint, a shared configuration) never migrate it
/// at once.
fn legacy_migration_lock(path: &str) -> std::sync::Arc<std::sync::Mutex<()>> {
    static LOCKS: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<std::path::PathBuf, std::sync::Arc<std::sync::Mutex<()>>>,
        >,
    > = std::sync::OnceLock::new();
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
    let mut locks = LOCKS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    std::sync::Arc::clone(locks.entry(key).or_default())
}

/// Configuration of a startup network whose snapshot file is too large for
/// the orchestrator to hold (above `LARGE_STARTUP_SNAPSHOT_BYTES`), when nodes
/// preload snapshots from the local file (`NM_PRELOAD_NODE_NETWORK`, default
/// on) and `NM_DISTRIBUTE_STARTUP_SNAPSHOT` does not ask for distribution.
/// Only the configuration metadata is decoded: fully decoding and re-aligning
/// the 2.7 GB FAFB snapshot took the orchestrator ~30 GB and many minutes,
/// during which nodes could not register and placement timed out. Nodes keep
/// their preloaded weights when given the configuration (`apply_config`).
/// `NM_DISTRIBUTE_STARTUP_SNAPSHOT`: `Some(true|false)` when set to a
/// boolean, `None` when unset or `auto` (decide by snapshot size).
fn distribute_startup_snapshot_setting() -> Option<bool> {
    let value = std::env::var("NM_DISTRIBUTE_STARTUP_SNAPSHOT").ok()?;
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// Whether the orchestrator holds (and sends to workers) a startup snapshot
/// of `bytes`, given that nodes preload it. Mirrors the `hold` decision in
/// the orchestrator startup and `startup_config_only_for_large_snapshot`.
fn orchestrator_holds_startup_snapshot(bytes: usize) -> bool {
    distribute_startup_snapshot_setting().unwrap_or(bytes <= LARGE_STARTUP_SNAPSHOT_BYTES)
}

/// `size`: the file's, from the handle the build opened.
fn startup_config_only_for_large_snapshot(path: &str, size: u64) -> Option<NetworkConfig> {
    let explicit = distribute_startup_snapshot_setting();
    let nodes_preload = std::env::var("NM_PRELOAD_NODE_NETWORK")
        .ok()
        .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
        .unwrap_or(true);
    let size = usize::try_from(size).unwrap_or(usize::MAX);
    if explicit == Some(true) || !nodes_preload || size <= LARGE_STARTUP_SNAPSHOT_BYTES {
        return None;
    }
    // Stream the metadata: reading a multi-GB snapshot into a String here
    // is what grew the orchestrator past the host's memory.
    let metadata =
        crate::runner::decode_snapshot_metadata_from_path(std::path::Path::new(path)).ok()?;
    let mut cfg = metadata.net;
    cfg.deployment.migrate_legacy_import();
    nm_err!(
        "[startup] {}: {} MB snapshot; the orchestrator reads its configuration only and nodes \
         preload the snapshot from the file (set NM_DISTRIBUTE_STARTUP_SNAPSHOT=1 to load it)",
        path,
        size / (1024 * 1024)
    );
    Some(cfg)
}

/// A failed step of a startup network's build, and its kind: whether a
/// file could not be read at all, or written (built again with backoff),
/// or what was read does not build (built again once the file changes).
#[derive(Debug)]
struct StartupStepFailure {
    kind: crate::distributed::StartupFailureKind,
    error: anyhow::Error,
    /// Built again with backoff, not once its files change: a file is
    /// missing or could not be read, or a write failed.
    backoff: bool,
}

impl StartupStepFailure {
    fn new(kind: crate::distributed::StartupFailureKind, error: impl Into<anyhow::Error>) -> Self {
        use crate::distributed::StartupFailureKind;
        Self {
            kind,
            error: error.into(),
            backoff: matches!(
                kind,
                StartupFailureKind::FilesMissing | StartupFailureKind::Io
            ),
        }
    }

    /// A write failed (a read-only, full or forbidden filesystem: EROFS,
    /// ENOSPC, EACCES): no change to the files fixes that, so it is built
    /// again with backoff.
    fn write(
        kind: crate::distributed::StartupFailureKind,
        error: impl Into<anyhow::Error>,
    ) -> Self {
        Self {
            kind,
            error: error.into(),
            backoff: true,
        }
    }

    /// Opening or reading `path` failed: it is not there (yet), or it could
    /// not be read. A file that is not UTF-8 was read, and does not decode.
    fn read(path: &str, error: std::io::Error) -> Self {
        use crate::distributed::StartupFailureKind;
        let kind = match error.kind() {
            std::io::ErrorKind::NotFound => StartupFailureKind::FilesMissing,
            std::io::ErrorKind::InvalidData => StartupFailureKind::Decode,
            _ => StartupFailureKind::Io,
        };
        Self::new(
            kind,
            anyhow::Error::new(error)
                .context(format!("Failed to read startup network payload: {}", path)),
        )
    }

    fn context(self, context: String) -> Self {
        Self {
            error: self.error.context(context),
            ..self
        }
    }
}

/// A startup file opened for its build. Its size is the open handle's
/// (fstat), so the share of the startup memory budget taken before it is
/// read covers what is read: a stat by path before an NFS export was
/// mounted gave 0, and the multi-GB file was then read with no share.
struct OpenedStartupFile {
    path: String,
    file: std::fs::File,
    bytes: u64,
}

fn open_startup_file(path: &str) -> Result<OpenedStartupFile, StartupStepFailure> {
    let file = std::fs::File::open(path).map_err(|error| StartupStepFailure::read(path, error))?;
    let bytes = file
        .metadata()
        .map_err(|error| StartupStepFailure::read(path, error))?
        .len();
    Ok(OpenedStartupFile {
        path: path.to_owned(),
        file,
        bytes,
    })
}

impl OpenedStartupFile {
    fn read_text(mut self) -> Result<String, StartupStepFailure> {
        use std::io::Read;
        let mut text = String::with_capacity(usize::try_from(self.bytes).unwrap_or(0));
        self.file
            .read_to_string(&mut text)
            .map_err(|error| StartupStepFailure::read(&self.path, error))?;
        Ok(text)
    }
}

/// A startup network file: a checkpoint (its configuration and dimensions
/// from one metadata pass; its weights are never decoded here, the worker
/// that loads it does that once) or a bare configuration. A checkpoint
/// whose metadata does not decode is an error, never read as a
/// configuration: `NetworkConfig`'s defaults would register a fresh network
/// in place of the learned one. A legacy import is migrated and written
/// back ([`migrate_startup_network_file`]).
#[cfg(test)]
fn load_network_config_or_snapshot(
    path: &str,
) -> anyhow::Result<(NetworkConfig, Option<crate::distributed::StartupSnapshot>)> {
    open_startup_file(path)
        .and_then(load_startup_network_file)
        .map_err(|failure| failure.error)
}

/// A startup network file the build opened, read as
/// `load_network_config_or_snapshot` reads one.
fn load_startup_network_file(
    opened: OpenedStartupFile,
) -> Result<(NetworkConfig, Option<crate::distributed::StartupSnapshot>), StartupStepFailure> {
    let path = opened.path.clone();
    let payload = opened.read_text()?;
    match read_startup_network_payload(&path, payload).map_err(|error| {
        StartupStepFailure::new(crate::distributed::StartupFailureKind::Decode, error)
    })? {
        Some(read) => Ok(read),
        None => migrate_startup_network_file(&path),
    }
}

/// A startup network file's configuration, and the checkpoint when it is
/// one; `None` for a legacy import whose deployment must be migrated first.
fn read_startup_network_payload(
    path: &str,
    payload: String,
) -> anyhow::Result<Option<(NetworkConfig, Option<crate::distributed::StartupSnapshot>)>> {
    match crate::runner::decode_snapshot_metadata_with_profile_backfill(&payload) {
        Ok(metadata) => {
            let mut net = metadata.net.clone();
            if net.deployment.migrate_legacy_import() {
                return Ok(None);
            }
            Ok(Some((
                net,
                Some(crate::distributed::StartupSnapshot {
                    json: payload,
                    metadata: Some(std::sync::Arc::new(metadata)),
                }),
            )))
        }
        Err(error) if crate::distributed::json_slice_names_member(payload.as_bytes(), "net") => {
            Err(anyhow::anyhow!(
                "{} is a checkpoint whose configuration does not decode ({}); it is never read as a fresh network configuration",
                path,
                error
            ))
        }
        Err(_) => {
            let mut cfg: NetworkConfig =
                crate::aarnn::nmda_retune::network_config_from_json_str(&payload)
                    .with_context(|| format!("Failed to parse network config JSON: {}", path))?;
            if cfg.clumping_design != crate::config::ClumpingDesign::None
                && cfg.num_hidden_layers <= 1
            {
                apply_clumping_layer_defaults(&mut cfg);
            }
            if cfg.deployment.migrate_legacy_import() {
                return Ok(None);
            }
            Ok(Some((cfg, None)))
        }
    }
}

/// Files whose legacy migration was written, by canonical path: a test
/// counts them (two specs sharing a file migrate it once).
#[cfg(test)]
static LEGACY_MIGRATIONS_WRITTEN: std::sync::Mutex<Vec<std::path::PathBuf>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn legacy_migrations_written(path: &str) -> usize {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path));
    LEGACY_MIGRATIONS_WRITTEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|written| **written == key)
        .count()
}

/// Writes a migrated startup network file over `path` (a migration failure
/// if it cannot be written: the file was read and is left as it was, and
/// it is built again with backoff, since no change to it fixes a read-only,
/// full or forbidden filesystem).
fn persist_migrated_startup_file(path: &str, payload: &str) -> Result<(), StartupStepFailure> {
    persist_imported_network_payload(path, payload).map_err(|error| {
        StartupStepFailure::write(crate::distributed::StartupFailureKind::Migration, error)
    })?;
    #[cfg(test)]
    LEGACY_MIGRATIONS_WRITTEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(std::fs::canonicalize(path).unwrap_or_else(|_| std::path::PathBuf::from(path)));
    Ok(())
}

/// Migrates a legacy startup network file's deployment and writes it back,
/// once: under the file's migration lock ([`legacy_migration_lock`]) it is
/// read again (another spec naming the same file may have migrated it
/// meanwhile, and is then not migrated twice), migrated, checked to decode,
/// and only then written over the file. A checkpoint keeps every byte but
/// its top-level `net` member (main re-encoded the whole checkpoint); a
/// bare configuration is re-encoded.
fn migrate_startup_network_file(
    path: &str,
) -> Result<(NetworkConfig, Option<crate::distributed::StartupSnapshot>), StartupStepFailure> {
    use crate::distributed::StartupFailureKind;
    let lock = legacy_migration_lock(path);
    let _migrating = lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let payload = open_startup_file(path)?.read_text()?;
    match crate::runner::decode_snapshot_metadata_with_profile_backfill(&payload) {
        Ok(metadata) => {
            let mut net = metadata.net.clone();
            if !net.deployment.migrate_legacy_import() {
                return Ok((
                    net,
                    Some(crate::distributed::StartupSnapshot {
                        json: payload,
                        metadata: Some(std::sync::Arc::new(metadata)),
                    }),
                ));
            }
            drop(metadata);
            let canonical =
                crate::distributed::splice_snapshot_net(&payload, &net).ok_or_else(|| {
                    StartupStepFailure::new(
                        StartupFailureKind::Migration,
                        anyhow::anyhow!("{}: no configuration member to migrate", path),
                    )
                })?;
            drop(payload);
            // Checked before it replaces the file: a learned checkpoint is
            // never replaced by one that does not decode.
            let metadata = crate::runner::decode_snapshot_metadata_with_profile_backfill(
                &canonical,
            )
            .with_context(|| {
                format!(
                    "{}: the migrated checkpoint does not decode; the file is left as it was",
                    path
                )
            })
            .map_err(|error| StartupStepFailure::new(StartupFailureKind::Migration, error))?;
            persist_migrated_startup_file(path, &canonical)?;
            Ok((
                net,
                Some(crate::distributed::StartupSnapshot {
                    json: canonical,
                    metadata: Some(std::sync::Arc::new(metadata)),
                }),
            ))
        }
        Err(error) if crate::distributed::json_slice_names_member(payload.as_bytes(), "net") => {
            Err(StartupStepFailure::new(
                StartupFailureKind::Decode,
                anyhow::anyhow!(
                    "{} is a checkpoint whose configuration does not decode ({}); it is never read as a fresh network configuration",
                    path,
                    error
                ),
            ))
        }
        Err(_) => {
            let mut cfg: NetworkConfig =
                crate::aarnn::nmda_retune::network_config_from_json_str(&payload)
                    .with_context(|| format!("Failed to parse network config JSON: {}", path))
                    .map_err(|error| StartupStepFailure::new(StartupFailureKind::Decode, error))?;
            if cfg.clumping_design != crate::config::ClumpingDesign::None
                && cfg.num_hidden_layers <= 1
            {
                apply_clumping_layer_defaults(&mut cfg);
            }
            if !cfg.deployment.migrate_legacy_import() {
                return Ok((cfg, None));
            }
            let migrated = serde_json::to_string_pretty(&cfg)
                .map_err(anyhow::Error::from)
                .and_then(|canonical| {
                    let cfg = serde_json::from_str::<NetworkConfig>(&canonical).with_context(|| {
                        format!(
                            "{}: the migrated configuration does not decode; the file is left as it was",
                            path
                        )
                    })?;
                    Ok((canonical, cfg))
                })
                .map_err(|error| StartupStepFailure::new(StartupFailureKind::Migration, error))?;
            let (canonical, cfg) = migrated;
            persist_migrated_startup_file(path, &canonical)?;
            Ok((cfg, None))
        }
    }
}

fn load_io_contract_from_path(path: &str) -> Option<NetworkConfig> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let payload = std::fs::read_to_string(trimmed).ok()?;
    io_contract_from_payload(&payload)
}

/// An I/O contract's configuration: a checkpoint's `net` or a bare
/// configuration.
fn io_contract_from_payload(payload: &str) -> Option<NetworkConfig> {
    // Only the configuration is needed. The full decoder takes `net` from
    // this same metadata pass, so the contract is identical - without
    // materialising every weight array (a 2.7 GB FAFB snapshot used as the
    // config path drove the orchestrator to ~40 GB and out of memory).
    if let Ok(metadata) = crate::runner::decode_snapshot_metadata_with_profile_backfill(payload) {
        return Some(metadata.net);
    }
    crate::aarnn::nmda_retune::network_config_from_json_str(payload).ok()
}

fn load_required_io_contract_from_path(path: &str) -> anyhow::Result<NetworkConfig> {
    load_io_contract_from_path(path).ok_or_else(|| {
        anyhow::anyhow!("failed to load orchestrator startup I/O contract from '{}': expected a readable network config or snapshot", path)
    })
}

fn apply_io_contract(target: &mut NetworkConfig, contract: &NetworkConfig) -> bool {
    let mut changed = false;
    // A config file is also used as the optional I/O contract when an
    // explicit network snapshot is supplied. Zero means "unspecified" in
    // that role; clamping it to one silently changed snapshot dimensions
    // (for example, a 96-neuron output became one neuron during rebalance).
    // Only positive contract dimensions may override the authoritative
    // snapshot shape.
    if contract.num_sensory_neurons > 0
        && target.num_sensory_neurons != contract.num_sensory_neurons
    {
        target.num_sensory_neurons = contract.num_sensory_neurons;
        changed = true;
    }
    if contract.num_output_neurons > 0 && target.num_output_neurons != contract.num_output_neurons {
        target.num_output_neurons = contract.num_output_neurons;
        changed = true;
    }
    if target.sensory_target_layer != contract.sensory_target_layer {
        target.sensory_target_layer = contract.sensory_target_layer;
        changed = true;
    }
    if target.output_source_layer != contract.output_source_layer {
        target.output_source_layer = contract.output_source_layer;
        changed = true;
    }
    if target.spike_io != contract.spike_io {
        target.spike_io = contract.spike_io.clone();
        changed = true;
    }
    changed
}

/// Resize an imported startup snapshot so its matrices and runtime state match
/// the already-validated I/O contract before the orchestrator distributes it.
/// The returned payload is byte-for-byte unchanged when no I/O alignment is
/// needed, which avoids needless snapshot churn on ordinary launches.
fn align_startup_snapshot_io(
    snapshot_json: &str,
    target_config: &NetworkConfig,
    neuron_model: sim::NeuronModel,
    learning: sim::Learning,
) -> anyhow::Result<String> {
    align_startup_snapshot(
        crate::distributed::StartupSnapshot {
            json: snapshot_json.to_owned(),
            metadata: None,
        },
        target_config,
        neuron_model,
        learning,
        &mut |_, _| true,
    )
    .map(|aligned| aligned.json)
}

/// [`align_startup_snapshot_io`] on a startup checkpoint as the builder
/// read it: its metadata pass is reused, and an aligned checkpoint is the
/// very text it was given (not a copy). Only a resize decodes the weights.
/// `before_full_decode`: called with the checkpoint's metadata and size
/// before a resize decodes it in full and builds a runner from it (the
/// caller grows its share of the startup memory budget); `false` stops
/// the resize with an error, and the text is dropped.
fn align_startup_snapshot(
    snapshot: crate::distributed::StartupSnapshot,
    target_config: &NetworkConfig,
    neuron_model: sim::NeuronModel,
    learning: sim::Learning,
    before_full_decode: &mut dyn FnMut(&crate::runner::SnapshotMetadata, usize) -> bool,
) -> anyhow::Result<crate::distributed::StartupSnapshot> {
    let crate::distributed::StartupSnapshot {
        json: snapshot_json,
        metadata,
    } = snapshot;
    let metadata = match metadata {
        Some(metadata) => metadata,
        None => std::sync::Arc::new(
            crate::runner::decode_snapshot_metadata_with_profile_backfill(&snapshot_json)?,
        ),
    };
    let rewritten = |json: String| crate::distributed::StartupSnapshot {
        json,
        metadata: None,
    };
    let original_sensory = metadata.net.num_sensory_neurons;
    let original_output = metadata.net.num_output_neurons;
    let requested_sensory = target_config.num_sensory_neurons;
    let requested_output = target_config.num_output_neurons;
    let io_metadata_matches = metadata.net.sensory_target_layer
        == target_config.sensory_target_layer
        && metadata.net.output_source_layer == target_config.output_source_layer
        && metadata.net.spike_io == target_config.spike_io;
    // Runner::get_io_layers resolves both None and Some(0) to H0 for
    // every one-layer profile/model. This is an encoding difference, not
    // a routing migration. Keep the shortcut narrow: multilayer/default
    // routing and any explicit nonzero layer retain the full migration.
    let single_layer_encoding_only = metadata.net.num_hidden_layers == 1
        && target_config.num_hidden_layers == 1
        && [
            metadata.net.sensory_target_layer,
            metadata.net.output_source_layer,
            target_config.sensory_target_layer,
            target_config.output_source_layer,
        ]
        .into_iter()
        .all(|layer| layer.is_none_or(|index| index == 0));
    if original_sensory == requested_sensory
        && original_output == requested_output
        && (single_layer_encoding_only
            || (metadata.net.sensory_target_layer == target_config.sensory_target_layer
                && metadata.net.output_source_layer == target_config.output_source_layer))
    {
        if io_metadata_matches {
            return Ok(crate::distributed::StartupSnapshot {
                json: snapshot_json,
                metadata: Some(metadata),
            });
        }
        // A metadata-only startup correction must not initialise/import a
        // growing Runner or regenerate biological state. Raw schema values
        // retain every weight/runtime/topology number's exact source bytes,
        // including unknown future fields. Routing semantics/dimensions stay
        // identical; only encoding metadata changes in this transient distribution
        // payload. Structural routing changes retain the full migration path.
        type Fields = std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>;
        let mut fields: Fields = serde_json::from_str(&snapshot_json)?;
        let mut net: Fields = serde_json::from_str(
            fields
                .get("net")
                .ok_or_else(|| anyhow::anyhow!("snapshot net missing"))?
                .get(),
        )?;
        if metadata.net.spike_io != target_config.spike_io {
            net.insert(
                "spike_io".into(),
                serde_json::value::to_raw_value(&target_config.spike_io)?,
            );
        }
        for (name, layer) in [
            ("sensory_target_layer", target_config.sensory_target_layer),
            ("output_source_layer", target_config.output_source_layer),
        ] {
            if single_layer_encoding_only {
                net.insert(name.into(), serde_json::value::to_raw_value(&layer)?);
            }
        }
        fields.insert("net".into(), serde_json::value::to_raw_value(&net)?);
        if fields
            .get("rng_seed")
            .is_none_or(|v| v.get().trim() == "null")
        {
            // Retain the existing legacy-alignment seed contract. No present
            // seed or runtime RNG state is changed; absent seeds become stable
            // before the same payload is distributed to independent workers.
            fields.insert(
                "rng_seed".into(),
                serde_json::value::to_raw_value(&stable_snapshot_seed(&snapshot_json))?,
            );
        }
        return Ok(rewritten(serde_json::to_string(&fields)?));
    }
    if !before_full_decode(&metadata, snapshot_json.len()) {
        anyhow::bail!("the resize was not given its share of the startup memory budget");
    }
    drop(metadata);
    let decoded = crate::runner::decode_snapshot_with_profile_backfill(&snapshot_json)?;

    // Snapshot seeds are stable across workers. Older snapshots may not carry
    // one, so derive a deterministic fallback from their bytes rather than
    // consuming or reseeding the process-wide random stream.
    let snapshot_seed = decoded.rng_seed;
    let seed = snapshot_seed.unwrap_or_else(|| stable_snapshot_seed(&snapshot_json));
    let loads_sparse = decoded.loads_sparse();
    let mut runner = crate::runner::Runner::try_for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        decoded.net,
        neuron_model,
        learning,
        loads_sparse,
    )?;
    if snapshot_seed.is_none() {
        // Import may reset runtime arrays before restoring the optional seed.
        // Seed first so even a legacy snapshot without `rng_seed` stays stable.
        runner.rng.seed(seed);
    }
    runner.import_network_json(&snapshot_json)?;
    drop(snapshot_json);

    // Apply the routing metadata first. The resize methods then use the
    // selected biological I/O layers while retaining the snapshot's topology.
    let mut aligned_config = runner.net.clone();
    aligned_config.sensory_target_layer = target_config.sensory_target_layer;
    aligned_config.output_source_layer = target_config.output_source_layer;
    aligned_config.spike_io = target_config.spike_io.clone();
    anyhow::ensure!(
        runner.apply_config(aligned_config),
        "startup snapshot I/O routing refused (see the log)"
    );

    if runner.net.num_sensory_neurons != requested_sensory {
        runner.resize_sensory_seeded(requested_sensory, seed ^ 0x5345_4E53_4F52_5901);
    }
    if runner.net.num_output_neurons != requested_output {
        runner.resize_output_seeded(requested_output, seed ^ 0x4F55_5450_5554_0001);
    }

    anyhow::ensure!(
        runner.net.num_sensory_neurons == requested_sensory
            && runner.net.num_output_neurons == requested_output,
        "startup snapshot I/O resize did not reach configured dimensions (sensory {}->{}, output {}->{})",
        original_sensory,
        requested_sensory,
        original_output,
        requested_output
    );
    runner.export_network_json().map(rewritten)
}

fn sim_neuron_model_for_startup_spec(
    name: &str,
    izh_type: &str,
) -> anyhow::Result<sim::NeuronModel> {
    match name.trim().to_ascii_lowercase().as_str() {
        "lif" => Ok(sim::NeuronModel::Lif),
        "izh" => Ok(sim::NeuronModel::Izh(IzhikevichParams::from_preset(
            izh_type, 1.0,
        ))),
        "aarnn" => Ok(sim::NeuronModel::Aarnn),
        other => Err(anyhow::anyhow!(
            "unsupported neuron model '{}' for startup I/O alignment",
            other
        )),
    }
}

fn sim_learning_for_startup_spec(name: &str) -> anyhow::Result<sim::Learning> {
    match name.trim().to_ascii_lowercase().as_str() {
        "stdp" => Ok(sim::Learning::Stdp),
        "hebb" => Ok(sim::Learning::Hebb),
        "oja" => Ok(sim::Learning::Oja),
        "aarnn" => Ok(sim::Learning::Aarnn),
        other => Err(anyhow::anyhow!(
            "unsupported learning rule '{}' for startup I/O alignment",
            other
        )),
    }
}

fn apply_startup_io_contract(
    cfg: &mut NetworkConfig,
    snapshot: Option<crate::distributed::StartupSnapshot>,
    io_contract: Option<&NetworkConfig>,
    neuron_model: &str,
    learning_rule: &str,
    izh_type: &str,
    before_full_decode: &mut dyn FnMut(&crate::runner::SnapshotMetadata, usize) -> bool,
) -> anyhow::Result<Option<crate::distributed::StartupSnapshot>> {
    if let Some(contract) = io_contract {
        apply_io_contract(cfg, contract);
    }

    let Some(snapshot) = snapshot else {
        return Ok(None);
    };
    let neuron_model = sim_neuron_model_for_startup_spec(neuron_model, izh_type)?;
    let learning = sim_learning_for_startup_spec(learning_rule)?;
    let aligned =
        align_startup_snapshot(snapshot, cfg, neuron_model, learning, before_full_decode)?;
    Ok(Some(aligned))
}

fn startup_environment_contract_applies_to_network(
    network_id: &str,
    allowed_network_ids: Option<&std::collections::HashSet<String>>,
) -> bool {
    allowed_network_ids.is_none_or(|ids| ids.contains(network_id))
}

/// Stable non-cryptographic fallback for legacy snapshots without `rng_seed`.
fn stable_snapshot_seed(snapshot_json: &str) -> u64 {
    snapshot_json
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

/// D7: the owner backup a restarted orchestrator holds for `network_id`
/// (`Ok(None)`: keep the configured file, the pre-D7 path: no owner
/// backups configured, no catalog yet, or no valid backup in it). A
/// catalog that exists but cannot be read (built again with backoff) or
/// decoded (built again once it changes) is a failure: the configured file,
/// an older checkpoint, is never registered in place of the latest backup.
fn owner_backup_restore_path(
    config: Option<&crate::central_backup::OwnerBackupConfig>,
    network_id: &str,
) -> Result<Option<String>, StartupStepFailure> {
    use crate::central_backup::CatalogUnavailable;
    use crate::distributed::StartupFailureKind;
    let Some(config) = config else {
        return Ok(None);
    };
    match crate::central_backup::startup_restore_path(config, network_id) {
        Ok(path) => Ok(path.map(|path| path.to_string_lossy().into_owned())),
        Err(CatalogUnavailable::Unreadable(reason)) => Err(StartupStepFailure::new(
            StartupFailureKind::Io,
            anyhow::anyhow!(
                "its owner backup catalog cannot be read ({reason}); it is not restored from the configured file in its place"
            ),
        )),
        Err(CatalogUnavailable::Undecodable(reason)) => Err(StartupStepFailure::new(
            StartupFailureKind::Decode,
            anyhow::anyhow!(
                "its owner backup catalog does not decode ({reason}); it is not restored from the configured file in its place"
            ),
        )),
    }
}

/// The depth a startup network file names: a bare configuration's
/// `aarnn_layer_depth` (the operator's), or a snapshot's (runtime state: the
/// depth its depth controller ran at), streamed without loading weights.
/// `None` when the file is gone or unreadable.
fn configured_file_aarnn_depth(path: &str) -> Option<crate::central_backup::ConfiguredDepth> {
    use crate::central_backup::ConfiguredDepth;
    let path = std::path::Path::new(path);
    // A snapshot's leading `net` object is enough (its weights are not
    // read); one that does not start with it is decoded as before.
    if let Some(depth) = crate::central_backup::snapshot_aarnn_depth(path) {
        return Some(ConfiguredDepth::RuntimeState(depth));
    }
    if let Ok(metadata) = crate::runner::decode_snapshot_metadata_from_path(path) {
        return Some(ConfiguredDepth::RuntimeState(
            metadata.net.aarnn_layer_depth as u32,
        ));
    }
    let small = std::fs::metadata(path).is_ok_and(|meta| meta.len() <= 64 * 1024 * 1024);
    small
        .then(|| std::fs::read(path).ok())
        .flatten()
        .and_then(|bytes| serde_json::from_slice::<NetworkConfig>(&bytes).ok())
        .map(|cfg| ConfiguredDepth::Config(cfg.aarnn_layer_depth as u32))
}

/// Desired AARNN depth of a startup network (precedence in
/// `central_backup::resolve_desired_aarnn_depth`), logged with its source
/// and recorded beside the owner backups so the next start keeps it.
#[allow(clippy::too_many_arguments)]
fn startup_desired_aarnn_depth(
    network_id: &str,
    spec_pin: Option<u32>,
    env_pin: Option<u32>,
    restored_from_backup: bool,
    configured_paths: &[String],
    fallback_cfg: &NetworkConfig,
    fallback_from_snapshot: bool,
    loaded_depth: u32,
    neuron_model: &str,
    learning_rule: &str,
) -> u32 {
    let backups = crate::central_backup::OwnerBackupConfig::from_env();
    let recorded = backups
        .as_ref()
        .and_then(|config| crate::central_backup::load_desired(&config.root, network_id));
    let resolved = crate::central_backup::resolve_desired_aarnn_depth(
        spec_pin,
        env_pin,
        || {
            // The orchestrator's own configuration came from a snapshot
            // (`--network`, or `--config` naming one): its depth is a
            // runtime depth, never recorded.
            let fallback_depth = fallback_cfg.aarnn_layer_depth as u32;
            crate::central_backup::configured_startup_depth(
                configured_paths,
                configured_file_aarnn_depth,
                if fallback_from_snapshot {
                    crate::central_backup::ConfiguredDepth::RuntimeState(fallback_depth)
                } else {
                    crate::central_backup::ConfiguredDepth::Config(fallback_depth)
                },
            )
        },
        recorded
            .as_ref()
            .map(|recorded| recorded.desired_aarnn_depth),
        loaded_depth,
    );
    let (depth, source) = (resolved.depth, resolved.source);
    if restored_from_backup && depth != loaded_depth {
        nm_err!(
            "[startup] network {}: desired AARNN depth {} from the {} (the held owner backup ran at depth {})",
            network_id,
            depth,
            source,
            loaded_depth
        );
    } else {
        nm_err!(
            "[startup] network {}: desired AARNN depth {} from the {}",
            network_id,
            depth,
            source
        );
    }
    if resolved.alert {
        nm_err!(
            "[alert] network {}: the configured AARNN depth is unknown; using the {} {} (pin it with the spec's desired_aarnn_depth or {})",
            network_id,
            source,
            depth,
            crate::central_backup::DESIRED_DEPTH_ENV
        );
    }
    // Only an operator's depth is recorded: the spec's or a configuration's
    // (never the environment pin's, nor a runtime depth).
    if !resolved.record {
        return depth;
    }
    if let Some(config) = backups {
        let desired = crate::central_backup::NetworkDesired {
            desired_aarnn_depth: depth,
            neuron_model: neuron_model.to_owned(),
            learning_rule: learning_rule.to_owned(),
            source: source.to_owned(),
            recorded_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_millis() as u64),
        };
        let unchanged = recorded.as_ref().is_some_and(|recorded| {
            recorded.desired_aarnn_depth == desired.desired_aarnn_depth
                && recorded.neuron_model == desired.neuron_model
                && recorded.learning_rule == desired.learning_rule
        });
        if !unchanged
            && let Err(error) =
                crate::central_backup::save_desired(&config.root, network_id, &desired)
        {
            nm_err!("[warn] network {}: {}", network_id, error);
        }
    }
    depth
}

/// What every startup network's build reads, resolved once before any
/// network is built: a bad setting here stops the start, as before.
struct StartupBuildContext {
    args: Cli,
    fallback_cfg: NetworkConfig,
    fallback_config_json: Option<String>,
    fallback_snapshot_json: Option<String>,
    default_model: String,
    default_learning: String,
    environment_io_contract: Option<NetworkConfig>,
    environment_io_contract_network_ids: Option<std::collections::HashSet<String>>,
    depth_env_pin: Option<u32>,
    hold_policy: crate::distributed::StartupHoldPolicy,
}

/// One startup network to build: an entry of `NM_ORCHESTRATOR_NETWORK_SPECS`,
/// or the orchestrator's own network when no entry names one.
#[derive(Clone)]
enum StartupNetworkJob {
    Spec {
        network_id: String,
        spec: Box<OrchestratorNetworkSpec>,
        /// Its I/O contract when the plan read it (a small file of its
        /// own): not read again when the network is built, while the file
        /// is unchanged.
        contract: Option<PlannedContract>,
    },
    Default {
        network_id: String,
    },
}

/// A spec's I/O contract the plan read, and its file as it was before that
/// read: a build uses it only while the file is unchanged (one built again
/// after the file changed reads it again).
#[derive(Clone, Debug)]
struct PlannedContract {
    config: Box<NetworkConfig>,
    seen: crate::distributed::StartupInputFingerprint,
}

impl PlannedContract {
    /// Blocking (a stat): the contract, while its file is as it was read.
    fn unchanged(self, network_id: &str) -> Option<Box<NetworkConfig>> {
        if self.seen.current() == self.seen {
            return Some(self.config);
        }
        nm_log!(
            "[startup] Network {}: its I/O contract file changed since the start was planned; it is read again",
            network_id
        );
        None
    }
}

impl StartupNetworkJob {
    fn network_id(&self) -> &str {
        match self {
            Self::Spec { network_id, .. } | Self::Default { network_id } => network_id,
        }
    }

    /// The source its spec declares (none for the default network).
    fn release_identity(&self) -> crate::central_backup::ReleaseIdentity {
        match self {
            Self::Spec { spec, .. } => spec.release_identity(),
            Self::Default { .. } => crate::central_backup::ReleaseIdentity::default(),
        }
    }
}

/// The startup networks by name, and what their builds share. Parses the
/// specs and every shared setting, and checks each spec's settings and its
/// own I/O contract file (each failure stops the start, as before). The
/// contracts are read off the main thread, all at once, waiting at most
/// [`PLANNED_IO_CONTRACT_WAIT`] ([`planned_startup_io_contracts`]); no
/// network file is read. Each network is then built on its own
/// ([`build_orchestrator_startup_network`]).
fn plan_orchestrator_startup_networks(
    args: &Cli,
    fallback_cfg: &NetworkConfig,
    fallback_config_json: Option<&str>,
    fallback_snapshot_json: Option<&str>,
    hold_policy: crate::distributed::StartupHoldPolicy,
) -> anyhow::Result<(std::sync::Arc<StartupBuildContext>, Vec<StartupNetworkJob>)> {
    let environment_io_contract = std::env::var("NM_ORCHESTRATOR_STARTUP_IO_CONTRACT")
        .ok()
        .map(|path| path.trim().to_string())
        .filter(|path| !path.is_empty())
        .map(|path| {
            load_required_io_contract_from_path(&path)
                .with_context(|| format!("invalid NM_ORCHESTRATOR_STARTUP_IO_CONTRACT '{}':", path))
        })
        .transpose()?;
    let environment_io_contract_network_ids = std::env::var(
        "NM_ORCHESTRATOR_STARTUP_IO_CONTRACT_NETWORK_IDS",
    )
    .ok()
    .map(|raw| {
        let ids = raw
            .split(',')
            .map(str::trim)
            .filter(|network_id| !network_id.is_empty())
            .map(str::to_owned)
            .collect::<std::collections::HashSet<_>>();
        anyhow::ensure!(
            !ids.is_empty(),
            "NM_ORCHESTRATOR_STARTUP_IO_CONTRACT_NETWORK_IDS must list at least one network ID"
        );
        Ok::<_, anyhow::Error>(ids)
    })
    .transpose()?;
    let depth_env_pin =
        crate::central_backup::desired_depth_env_pin().map_err(|error| anyhow::anyhow!(error))?;

    let mut jobs = Vec::new();
    if let Ok(raw_specs) = std::env::var("NM_ORCHESTRATOR_NETWORK_SPECS") {
        let trimmed = raw_specs.trim();
        if !trimmed.is_empty() {
            let specs: Vec<OrchestratorNetworkSpec> = serde_json::from_str(trimmed)
                .context("Failed to parse NM_ORCHESTRATOR_NETWORK_SPECS JSON payload")?;
            let mut seen = std::collections::HashSet::new();
            let mut checked = Vec::new();
            for spec in specs {
                let network_id = spec.network_id.trim().to_string();
                if network_id.is_empty() {
                    continue;
                }
                if !seen.insert(network_id.clone()) {
                    return Err(anyhow::anyhow!(
                        "Duplicate network_id '{}' in NM_ORCHESTRATOR_NETWORK_SPECS",
                        network_id
                    ));
                }
                check_startup_spec_settings(args, &network_id, &spec)?;
                checked.push((network_id, spec));
            }
            let mut contracts = planned_startup_io_contracts(
                &checked,
                PLANNED_IO_CONTRACT_WAIT,
                planned_startup_io_contract,
            )?;
            for (network_id, spec) in checked {
                let contract = contracts.remove(&network_id).flatten();
                jobs.push(StartupNetworkJob::Spec {
                    network_id,
                    spec: Box::new(spec),
                    contract,
                });
            }
        }
    }
    if jobs.is_empty() {
        jobs.push(StartupNetworkJob::Default {
            network_id: args.brain_id.clone(),
        });
    }
    let context = StartupBuildContext {
        args: args.clone(),
        fallback_cfg: fallback_cfg.clone(),
        fallback_config_json: fallback_config_json.map(ToOwned::to_owned),
        fallback_snapshot_json: fallback_snapshot_json.map(ToOwned::to_owned),
        default_model: args.neuron_model.to_str().to_string(),
        default_learning: args.learning.to_str().to_string(),
        environment_io_contract,
        environment_io_contract_network_ids,
        depth_env_pin,
        hold_policy,
    };
    Ok((std::sync::Arc::new(context), jobs))
}

/// Errors of a startup spec alone stop the start when it is planned,
/// before any network is registered, as they always did: an unknown neuron
/// model or learning rule (here, without I/O), an I/O contract file of its
/// own that does not parse ([`planned_startup_io_contracts`]). Only what
/// depends on a network's files is tried again later.
fn check_startup_spec_settings(
    args: &Cli,
    network_id: &str,
    spec: &OrchestratorNetworkSpec,
) -> anyhow::Result<()> {
    let neuron_model = spec
        .neuron_model
        .clone()
        .unwrap_or_else(|| args.neuron_model.to_str().to_string());
    sim_neuron_model_for_startup_spec(&neuron_model, &args.izh_type)
        .with_context(|| format!("startup network '{}'", network_id))?;
    let learning_rule = spec
        .learning_rule
        .clone()
        .unwrap_or_else(|| args.learning.to_str().to_string());
    sim_learning_for_startup_spec(&learning_rule)
        .with_context(|| format!("startup network '{}'", network_id))?;
    for (field, value) in [
        ("source_sha256", spec.source_sha256.as_deref()),
        ("prepared_sha256", spec.prepared_sha256.as_deref()),
    ] {
        if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
            crate::central_backup::normalize_sha256(value)
                .map_err(|error| anyhow::anyhow!(error))
                .with_context(|| format!("startup network '{}': {}", network_id, field))?;
        }
    }
    Ok(())
}

/// Largest I/O contract file the plan reads (and checks) itself.
const PLANNED_IO_CONTRACT_MAX_BYTES: u64 = 64 * 1024 * 1024;

/// How long the plan waits for the specs' I/O contracts: one on a hung
/// hard NFS mount never answers.
const PLANNED_IO_CONTRACT_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Each spec's I/O contract ([`planned_startup_io_contract`], `read` in
/// tests), read on a thread of its own, all at once, within `wait`: the
/// main thread does no file I/O for them. A contract that does not parse
/// stops the start. One that has not answered in time (a hung mount: its
/// thread is left behind, as a read stuck in the kernel cannot be killed)
/// is read when its network is built, where the network stays pending and
/// is tried again; the start goes on.
fn planned_startup_io_contracts<F>(
    specs: &[(String, OrchestratorNetworkSpec)],
    wait: std::time::Duration,
    read: F,
) -> anyhow::Result<std::collections::HashMap<String, Option<PlannedContract>>>
where
    F: Fn(&str, &OrchestratorNetworkSpec) -> anyhow::Result<Option<Box<NetworkConfig>>>
        + Send
        + Sync
        + 'static,
{
    let read = std::sync::Arc::new(read);
    let (answers, answered) = std::sync::mpsc::channel();
    let mut asked = 0;
    for (network_id, spec) in specs {
        let answers = answers.clone();
        let read = std::sync::Arc::clone(&read);
        let (asked_id, asked_spec) = (network_id.clone(), spec.clone());
        // Linux keeps 15 bytes of a thread name.
        let name: String = format!("nm-plan-{network_id}")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(15)
            .collect();
        let spawned = std::thread::Builder::new().name(name).spawn(move || {
            // The contract file as it is before it is read: what was read
            // is used only while it is unchanged.
            let seen = crate::distributed::StartupInputFingerprint::of(
                asked_spec
                    .config_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|path| !path.is_empty()),
            );
            let contract = read(&asked_id, &asked_spec)
                .map(|contract| contract.map(|config| PlannedContract { config, seen }));
            let _ = answers.send((asked_id, contract));
        });
        match spawned {
            Ok(_) => asked += 1,
            Err(error) => nm_err!(
                "[warn] startup network {}: its I/O contract is read when it is built (no planning thread: {})",
                network_id,
                error
            ),
        }
    }
    drop(answers);
    let deadline = std::time::Instant::now() + wait;
    let mut contracts = std::collections::HashMap::new();
    while contracts.len() < asked {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok((network_id, contract)) = answered.recv_timeout(left) else {
            break;
        };
        contracts.insert(network_id, contract?);
    }
    for (network_id, _) in specs {
        if !contracts.contains_key(network_id) {
            nm_err!(
                "[alert] startup network {}: its I/O contract was not read within {} s (a hung mount?); the start goes on, and it is read when the network is built",
                network_id,
                wait.as_secs()
            );
            contracts.insert(network_id.clone(), None);
        }
    }
    Ok(contracts)
}

/// Whether two startup file paths name the same file.
fn same_startup_file(a: &str, b: &str) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(a), Ok(b)) if a == b
        )
}

/// A spec's I/O contract (`config_path`), read and checked when the start
/// is planned if it is a small file of its own: one that does not parse
/// stops the start, as it always did. One that is missing or unreadable
/// now (NFS not mounted yet), large, or the network file itself is read
/// when the network is built, where a failure is tried again.
fn planned_startup_io_contract(
    network_id: &str,
    spec: &OrchestratorNetworkSpec,
) -> anyhow::Result<Option<Box<NetworkConfig>>> {
    let Some(path) = spec
        .config_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        return Ok(None);
    };
    let Some(network_path) = spec
        .network_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    else {
        // The configuration file is the network file.
        return Ok(None);
    };
    if same_startup_file(network_path, path) {
        return Ok(None);
    }
    let small_file = std::fs::metadata(path).is_ok_and(|metadata| {
        metadata.is_file() && metadata.len() <= PLANNED_IO_CONTRACT_MAX_BYTES
    });
    if !small_file {
        return Ok(None);
    }
    let Ok(payload) = std::fs::read_to_string(path) else {
        return Ok(None);
    };
    io_contract_from_payload(&payload)
        .map(|contract| Some(Box::new(contract)))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "invalid startup I/O contract for network '{}': '{}' is not a readable network config or snapshot",
                network_id,
                path
            )
        })
}

/// Builds one startup network (blocking: on its own startup thread, never
/// under the cluster lock, and never waiting for another network). A spec
/// network's failure depends on its files (the spec itself was checked by
/// the plan): one that could not be read is built again with backoff, one
/// whose files were read but do not build is built again once they change
/// ([`crate::distributed::StartupRetry`]). The orchestrator's own network
/// is built from what it already holds, so its failure is final.
///
/// When another network's resize holds the startup budget's grow token,
/// or this one waited too long for its share to grow, this one's resize is
/// not given memory: its text and share are dropped, and it is read again
/// with the larger share taken before the read
/// ([`crate::distributed::StartupGrowth::Yielded`]).
fn build_orchestrator_startup_network(
    context: &StartupBuildContext,
    job: &StartupNetworkJob,
    budget: &std::sync::Arc<crate::distributed::StartupPrepareBudget>,
) -> Result<
    (
        crate::distributed::StartupNetwork,
        Option<crate::distributed::StartupPreparePermit>,
    ),
    crate::distributed::StartupBuildFailure,
> {
    let mut at_least = 0;
    loop {
        match build_startup_network_once(context, job.clone(), budget, at_least) {
            Ok(built) => return Ok(built),
            Err(StartupBuildStop::Yield(share)) => {
                nm_log!(
                    "[startup] Network {}: its resize was not given memory now (another network's resize is, or it waited too long); its text is dropped and read again with a {} MB share",
                    job.network_id(),
                    share.div_ceil(1 << 20)
                );
                at_least = share;
            }
            Err(StartupBuildStop::Failed(step, inputs)) => {
                let reason = format!("{:#}", step.error);
                return Err(match inputs {
                    Some(_) if step.backoff => {
                        crate::distributed::StartupBuildFailure::backoff(step.kind, reason)
                    }
                    Some(inputs) => crate::distributed::StartupBuildFailure::on_change(
                        step.kind, reason, inputs,
                    ),
                    None => crate::distributed::StartupBuildFailure::fatal(step.kind, reason),
                });
            }
        }
    }
}

/// Why one build of a startup network stopped.
enum StartupBuildStop {
    /// Another share is growing: built again with a share of at least
    /// this many bytes, taken before anything is read.
    Yield(u64),
    /// A step failed; a spec network's input files as they were before
    /// they were read (`None`: the orchestrator's own network).
    Failed(
        StartupStepFailure,
        Option<crate::distributed::StartupInputFingerprint>,
    ),
}

/// One build of a startup network: its files are read once, a checkpoint
/// only by its metadata pass (the worker that loads it decodes it in full,
/// once), the CLI and spec overrides are applied, and the I/O contract is
/// checked (only a resize decodes the weights). The permit is the network's
/// share of the startup memory budget, taken once before anything is read
/// (at least `at_least` bytes): the network file (twice when it is held,
/// for the splice copy) and a configuration file of its own, sized by the
/// handles that are read; a resize grows it first. It is held until the
/// payload is prepared.
fn build_startup_network_once(
    context: &StartupBuildContext,
    job: StartupNetworkJob,
    budget: &std::sync::Arc<crate::distributed::StartupPrepareBudget>,
    at_least: u64,
) -> Result<
    (
        crate::distributed::StartupNetwork,
        Option<crate::distributed::StartupPreparePermit>,
    ),
    StartupBuildStop,
> {
    use crate::distributed::StartupFailureKind;
    let args = &context.args;
    let fallback_cfg = &context.fallback_cfg;
    let small_bytes = context.hold_policy.large_bytes as u64;
    match job {
        StartupNetworkJob::Spec {
            network_id,
            mut spec,
            contract,
        } => {
            // The operator's configured files, before an owner backup takes
            // the network file's place below: a configuration's depth is
            // the desired depth.
            let configured_paths = [spec.network_path.as_deref(), spec.config_path.as_deref()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>();
            // Its input files as they are before they are read, the owner
            // backup catalog before a restore point is chosen from it: a
            // failure on what was read is tried again once one of them
            // changes.
            let owner_backups = crate::central_backup::OwnerBackupConfig::from_env();
            let catalog = owner_backups
                .as_ref()
                .filter(|config| config.restore)
                .map(|config| crate::central_backup::catalog_path(&config.root, &network_id));
            let inputs = crate::distributed::StartupInputFingerprint::of(
                catalog
                    .into_iter()
                    .chain(configured_paths.iter().map(std::path::PathBuf::from)),
            );
            // A plan-time I/O contract is used only while its file is as it
            // was read; one that changed since is read again below.
            let contract = contract.and_then(|planned| planned.unchanged(&network_id));
            // D7: a restarted orchestrator restores the network from the
            // central owner backups. The held payload is the backup that is
            // the restore point of most layers; each node then loads the
            // restore point of its own layers (plan_load).
            let restored_from_backup =
                match owner_backup_restore_path(owner_backups.as_ref(), &network_id) {
                    Ok(Some(path)) => {
                        spec.network_path = Some(path);
                        true
                    }
                    Ok(None) => false,
                    Err(step) => return Err(StartupBuildStop::Failed(step, Some(inputs))),
                };
            let config_path = spec
                .config_path
                .as_deref()
                .map(str::trim)
                .filter(|path| !path.is_empty())
                .map(str::to_owned);
            // The network file: the first of its files that is named.
            let network_file = [spec.network_path.as_deref(), config_path.as_deref()]
                .into_iter()
                .flatten()
                .map(str::trim)
                .find(|path| !path.is_empty())
                .map(str::to_owned);
            // The owner backup it restores from, as it is before it is read.
            let inputs = inputs.extended(network_file.iter().map(std::path::PathBuf::from));
            let failed =
                |step: StartupStepFailure| StartupBuildStop::Failed(step, Some(inputs.clone()));
            // A configuration file of its own, read below for the I/O
            // contract while the network file's text is alive.
            let separate_config = contract.is_none()
                && config_path.as_deref().is_some_and(|path| {
                    network_file
                        .as_deref()
                        .is_none_or(|file| !same_startup_file(file, path))
                });
            let role = if spec
                .network_path
                .as_deref()
                .map(str::trim)
                .zip(network_file.as_deref())
                .is_some_and(|(network_path, file)| network_path == file)
            {
                "network_path"
            } else {
                "config_path"
            };
            let loading_context = |path: &str| {
                format!(
                    "Failed loading {} for startup network '{}': {}",
                    role, network_id, path
                )
            };
            let contract_context =
                || format!("invalid startup I/O contract for network '{}':", network_id);
            // Opened first: whether nodes preload it and the share are
            // decided by the size of the handle that is read (a stat by
            // path before an NFS export was mounted gave 0).
            let network_opened = match network_file.as_deref() {
                Some(path) => Some(
                    open_startup_file(path)
                        .map_err(|step| failed(step.context(loading_context(path))))?,
                ),
                None => None,
            };
            // A large snapshot nodes preload: only its configuration is
            // read here (streamed, no share needed).
            let preload_config = match (network_file.as_deref(), network_opened.as_ref()) {
                (Some(path), Some(opened)) => {
                    startup_config_only_for_large_snapshot(path, opened.bytes)
                }
                _ => None,
            };
            let network_opened = network_opened.filter(|_| preload_config.is_none());
            let mut config_opened = match config_path.as_deref().filter(|_| separate_config) {
                Some(path) => Some(
                    open_startup_file(path)
                        .map_err(|step| failed(step.context(contract_context())))?,
                ),
                None => None,
            };
            let network_bytes = network_opened.as_ref().map_or(0, |opened| opened.bytes);
            let config_bytes = config_opened.as_ref().map_or(0, |opened| opened.bytes);
            let copies = if context.hold_policy.holds(network_bytes as usize) {
                2
            } else {
                1
            };
            let share = (network_bytes * copies + config_bytes).max(at_least);
            let small = at_least == 0 && network_bytes + config_bytes <= small_bytes;
            let mut permit = (share > 0).then(|| budget.acquire_share(share, small));

            let mut loaded: Option<(NetworkConfig, Option<crate::distributed::StartupSnapshot>)> =
                None;
            // The file the network was read from, and the configuration its
            // metadata pass gave: an I/O contract naming the same file is
            // not read again.
            let mut read_from: Option<(String, NetworkConfig)> = None;
            let mut preload_only = false;
            if let Some(path) = network_file.as_deref() {
                if let Some(cfg) = preload_config {
                    read_from = Some((path.to_owned(), cfg.clone()));
                    loaded = Some((cfg, None));
                    preload_only = true;
                } else if let Some(opened) = network_opened {
                    let (cfg, snapshot) = load_startup_network_file(opened)
                        .map_err(|step| failed(step.context(loading_context(path))))?;
                    if let Some(metadata) = snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.metadata.as_deref())
                    {
                        read_from = Some((path.to_owned(), metadata.net.clone()));
                    }
                    loaded = Some((cfg, snapshot));
                }
            }

            let (mut cfg, snapshot) = match loaded {
                Some(loaded) => loaded,
                None => {
                    let fallback = context.fallback_snapshot_json.clone();
                    if let Some(fallback) = fallback.as_ref() {
                        // Given back before the new share is waited for:
                        // nobody holding a share waits for another.
                        drop(permit.take());
                        let copies = if context.hold_policy.holds(fallback.len()) {
                            2
                        } else {
                            1
                        };
                        permit = Some(budget.acquire_share(
                            (fallback.len() as u64 * copies).max(at_least),
                            at_least == 0 && fallback.len() as u64 <= small_bytes,
                        ));
                    }
                    (
                        fallback_cfg.clone(),
                        fallback.map(|json| crate::distributed::StartupSnapshot {
                            json,
                            metadata: None,
                        }),
                    )
                }
            };
            apply_cli_deployment_overrides(&mut cfg, args);
            apply_spec_deployment_overrides(&mut cfg, &spec);
            apply_deployment_autodetect(&mut cfg, args);

            let config_io_contract = match (contract, config_path.as_deref()) {
                (Some(contract), _) => Some(*contract),
                (None, Some(path)) => Some(
                    match read_from
                        .as_ref()
                        .filter(|(read, _)| same_startup_file(read, path))
                    {
                        Some((_, net)) => net.clone(),
                        None => match config_opened.take() {
                            Some(opened) => read_startup_io_contract(opened),
                            None => open_startup_file(path).and_then(read_startup_io_contract),
                        }
                        .map_err(|step| failed(step.context(contract_context())))?,
                    },
                ),
                (None, None) => None,
            };
            let environment_contract = startup_environment_contract_applies_to_network(
                &network_id,
                context.environment_io_contract_network_ids.as_ref(),
            )
            .then_some(context.environment_io_contract.as_ref())
            .flatten();
            let io_contract = config_io_contract.as_ref().or(environment_contract);
            let neuron_model = spec
                .neuron_model
                .clone()
                .unwrap_or_else(|| context.default_model.clone());
            let learning_rule = spec
                .learning_rule
                .clone()
                .unwrap_or_else(|| context.default_learning.clone());
            let mut yielded = None;
            let aligned = apply_startup_io_contract(
                &mut cfg,
                snapshot,
                io_contract,
                &neuron_model,
                &learning_rule,
                &args.izh_type,
                &mut |metadata, bytes| {
                    grow_for_full_decode(
                        budget,
                        &mut permit,
                        metadata,
                        bytes,
                        small_bytes,
                        &mut yielded,
                    )
                },
            );
            let snapshot = match (aligned, yielded) {
                (_, Some(share)) => return Err(StartupBuildStop::Yield(share)),
                (Ok(snapshot), None) => snapshot,
                (Err(error), None) => {
                    return Err(failed(StartupStepFailure::new(
                        StartupFailureKind::Contract,
                        error.context(format!(
                            "failed to align startup I/O for network '{}'",
                            network_id
                        )),
                    )));
                }
            };
            // The registered configuration (`cfg`, with the CLI and spec
            // overrides) reaches the held snapshot when it is prepared
            // (`crate::distributed::prepare_startup_source`), off the
            // cluster lock.

            let desired_aarnn_depth = startup_desired_aarnn_depth(
                &network_id,
                spec.desired_aarnn_depth,
                context.depth_env_pin,
                restored_from_backup,
                &configured_paths,
                fallback_cfg,
                context.fallback_snapshot_json.is_some(),
                cfg.aarnn_layer_depth as u32,
                &neuron_model,
                &learning_rule,
            );
            let cfg_json = serde_json::to_string(&cfg).unwrap_or_default();
            Ok((
                crate::distributed::StartupNetwork {
                    network_id,
                    num_layers: (cfg.num_hidden_layers + 1) as u32,
                    desired_aarnn_depth,
                    config_json: cfg_json,
                    snapshot,
                    neuron_model,
                    learning_rule,
                    preload_only,
                },
                permit,
            ))
        }
        StartupNetworkJob::Default { network_id } => {
            let mut cfg = fallback_cfg.clone();
            apply_cli_deployment_overrides(&mut cfg, args);
            apply_deployment_autodetect(&mut cfg, args);
            let environment_contract = startup_environment_contract_applies_to_network(
                &network_id,
                context.environment_io_contract_network_ids.as_ref(),
            )
            .then_some(context.environment_io_contract.as_ref())
            .flatten();
            let fallback = context.fallback_snapshot_json.clone();
            let mut permit = fallback.as_ref().map(|fallback| {
                let copies = if context.hold_policy.holds(fallback.len()) {
                    2
                } else {
                    1
                };
                budget.acquire_share(
                    (fallback.len() as u64 * copies).max(at_least),
                    at_least == 0 && fallback.len() as u64 <= small_bytes,
                )
            });
            let mut yielded = None;
            let aligned = apply_startup_io_contract(
                &mut cfg,
                fallback.map(|json| crate::distributed::StartupSnapshot {
                    json,
                    metadata: None,
                }),
                environment_contract,
                &context.default_model,
                &context.default_learning,
                &args.izh_type,
                &mut |metadata, bytes| {
                    grow_for_full_decode(
                        budget,
                        &mut permit,
                        metadata,
                        bytes,
                        small_bytes,
                        &mut yielded,
                    )
                },
            );
            let snapshot = match (aligned, yielded) {
                (_, Some(share)) => return Err(StartupBuildStop::Yield(share)),
                (Ok(snapshot), None) => snapshot,
                (Err(error), None) => {
                    return Err(StartupBuildStop::Failed(
                        StartupStepFailure::new(
                            StartupFailureKind::Contract,
                            error.context("failed to align default orchestrator startup I/O"),
                        ),
                        None,
                    ));
                }
            };
            Ok((
                crate::distributed::StartupNetwork {
                    network_id,
                    num_layers: (cfg.num_hidden_layers + 1) as u32,
                    desired_aarnn_depth: context
                        .depth_env_pin
                        .unwrap_or(cfg.aarnn_layer_depth as u32),
                    config_json: context
                        .fallback_config_json
                        .as_deref()
                        .filter(|_| cfg == *fallback_cfg)
                        .map(ToOwned::to_owned)
                        .or_else(|| serde_json::to_string(&cfg).ok())
                        .unwrap_or_default(),
                    snapshot,
                    neuron_model: context.default_model.clone(),
                    learning_rule: context.default_learning.clone(),
                    preload_only: false,
                },
                permit,
            ))
        }
    }
}

/// A spec's I/O contract file, opened by its build (a contract failure
/// when it does not parse).
fn read_startup_io_contract(
    opened: OpenedStartupFile,
) -> Result<NetworkConfig, StartupStepFailure> {
    let path = opened.path.clone();
    let payload = opened.read_text()?;
    io_contract_from_payload(&payload).ok_or_else(|| {
        StartupStepFailure::new(
            crate::distributed::StartupFailureKind::Contract,
            anyhow::anyhow!(
                "failed to load orchestrator startup I/O contract from '{}': expected a readable network config or snapshot",
                path
            ),
        )
    })
}

/// A resize decodes the whole checkpoint and builds a runner from it: the
/// network's share grows to what a worker's import of it is estimated to
/// need, before that is allocated. A small checkpoint's resize is counted
/// but never waits. `false` (and the share wanted in `yielded`): another
/// share is growing, and this resize must not run; the build drops its
/// text and share and reads the file again with that share.
fn grow_for_full_decode(
    budget: &std::sync::Arc<crate::distributed::StartupPrepareBudget>,
    permit: &mut Option<crate::distributed::StartupPreparePermit>,
    metadata: &crate::runner::SnapshotMetadata,
    bytes: usize,
    small_bytes: u64,
    yielded: &mut Option<u64>,
) -> bool {
    let bytes = bytes as u64;
    let peak = crate::runner::estimate_runner_memory(metadata, bytes).load_peak_with_text(bytes);
    let small = bytes <= small_bytes;
    let permit = permit.get_or_insert_with(|| budget.acquire_share(0, small));
    match budget.grow(permit, peak, small) {
        crate::distributed::StartupGrowth::Grown => true,
        crate::distributed::StartupGrowth::Yielded => {
            *yielded = Some(peak);
            false
        }
    }
}

/// Send a single control command to a cluster network via the orchestrator gRPC
/// and exit. Used by `--cluster-control-action` and, when needed,
/// `--cluster-control-network`.
fn handle_cluster_control(args: &Cli) -> anyhow::Result<()> {
    use crate::distributed::proto::{
        ControlUpdate, NetworkUpdateRequest, StatusRequest, control_update,
        distributed_neuromorphic_client::DistributedNeuromorphicClient, network_update_request,
    };
    use tonic::Request;

    let explicit_network_id = args
        .cluster_control_network
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let action_str = args
        .cluster_control_action
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("--cluster-control-action is required"))?;

    let action = match action_str {
        "start" => control_update::Action::Start,
        "stop" => control_update::Action::Stop,
        "reset" => control_update::Action::Reset,
        "repeat" => control_update::Action::Repeat,
        "new" => control_update::Action::New,
        "retire" => control_update::Action::Retire,
        other => anyhow::bail!(
            "Unknown control action '{}'; accepted: start stop reset repeat new retire",
            other
        ),
    };
    let reason = args
        .cluster_control_reason
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if action == control_update::Action::Retire && explicit_network_id.is_none() {
        // Never retire a network picked for the operator.
        anyhow::bail!("--cluster-control-action retire needs --cluster-control-network");
    }
    if action != control_update::Action::Retire && !reason.is_empty() {
        anyhow::bail!("--cluster-control-reason applies to --cluster-control-action retire only");
    }
    let node_id = args
        .node_id
        .clone()
        .or_else(|| std::env::var("NM_NODE_ID").ok())
        .or_else(|| std::env::var("AARNN_NODE_ID").ok())
        .map(|value| value.trim().to_owned())
        .unwrap_or_default();

    let detected_addr = autodetected_orchestrator_addr(args);
    let addr = args
        .orchestrator_addr
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_runtime_url)
        .or_else(|| detected_addr.as_deref().map(normalize_runtime_url))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "--orchestrator-addr is required for cluster control unless infrastructure detection can resolve it"
            )
        })?;

    let rt = tokio::runtime::Runtime::new()?;
    // The same cluster bearer the distributed listener checks
    // (NM_ORCHESTRATOR_BEARER_TOKEN, else NM_MANAGEMENT_BEARER_TOKEN).
    let bearer_token = args
        .orchestrator_bearer_token
        .clone()
        .or_else(crate::cluster_auth::cluster_bearer_token)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .unwrap_or(&value)
                .to_owned()
        });
    if action == control_update::Action::Retire && bearer_token.is_none() {
        // The orchestrator refuses a retire without one: say so here.
        anyhow::bail!(
            "--cluster-control-action retire needs the control bearer in NM_ORCHESTRATOR_BEARER_TOKEN"
        );
    }
    rt.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = DistributedNeuromorphicClient::connect(endpoint)
            .await
            .with_context(|| format!("Failed to connect to orchestrator at {}", addr))?;
        let network_id = match explicit_network_id {
            Some(id) => id,
            None => {
                let mut request = Request::new(StatusRequest {});
                if let Some(token) = bearer_token.as_deref() {
                    request.metadata_mut().insert(
                        "authorization",
                        format!("Bearer {token}")
                            .parse()
                            .map_err(|error| anyhow::anyhow!("invalid orchestrator bearer token: {error}"))?,
                    );
                }
                let status = client
                    .get_system_status(request)
                    .await
                    .map_err(|s| anyhow::anyhow!("gRPC status error: {}", s))?
                    .into_inner();
                let mut network_ids = status
                    .networks
                    .into_iter()
                    .map(|network| network.network_id.trim().to_string())
                    .filter(|id| !id.is_empty())
                    .collect::<Vec<_>>();
                network_ids.sort();
                network_ids.dedup();
                match network_ids.len() {
                    0 => anyhow::bail!(
                        "No cluster networks are currently registered on orchestrator {}",
                        addr
                    ),
                    1 => {
                        let only = network_ids.pop().unwrap_or_default();
                        println!(
                            "Auto-selected network '{}' from orchestrator {}",
                            only, addr
                        );
                        only
                    }
                    _ => anyhow::bail!(
                        "--cluster-control-network is required when orchestrator {} exposes multiple networks: {}",
                        addr,
                        network_ids.join(", ")
                    ),
                }
            }
        };
        let req = NetworkUpdateRequest {
            network_id: network_id.clone(),
            update: Some(network_update_request::Update::Control(ControlUpdate {
                action: action as i32,
                reason,
            })),
        };
        let mut request = Request::new(req);
        if let Some(token) = bearer_token.as_deref() {
            request.metadata_mut().insert(
                "authorization",
                format!("Bearer {token}")
                    .parse()
                    .map_err(|error| anyhow::anyhow!("invalid orchestrator bearer token: {error}"))?,
            );
        }
        if action == control_update::Action::Retire
            && crate::node_auth::live_causal_transport_enabled()
        {
            // With live mTLS the orchestrator also requires this node's
            // session identity for a retire.
            crate::node_auth::attach_node_metadata(&mut request, &node_id)
                .map_err(|error| anyhow::anyhow!("live node transport: {error}"))?;
        }
        let response = client
            .update_network(request)
            .await
            .map_err(|s| anyhow::anyhow!("gRPC error: {}", s))?
            .into_inner();
        println!(
            "Sent {} to network '{}' via {}",
            action_str, network_id, addr
        );
        if !response.detail.is_empty() {
            println!("{}", response.detail);
        }
        if action == control_update::Action::Retire {
            // An orchestrator that predates RETIRE refuses it above; one that
            // answers without a retirement did not retire anything.
            let Some(retirement) = response.retirement else {
                anyhow::bail!(
                    "orchestrator {} answered without a retirement: network '{}' was not retired",
                    addr,
                    network_id
                );
            };
            println!(
                "backup_used={} last_backup_seq={} last_backup_sha256={} unloaded_nodes={} tombstone={} already_retired={}",
                retirement.backup_used,
                retirement.last_backup_seq,
                retirement.last_backup_sha256,
                retirement.unloaded_nodes.join(","),
                retirement.tombstone_path,
                retirement.already_retired
            );
        }
        anyhow::Ok(())
    })
}

fn normalize_runtime_url(raw: &str) -> String {
    if raw.starts_with("http://") || raw.starts_with("https://") {
        raw.to_string()
    } else {
        format!("http://{}", raw)
    }
}

fn resolved_advertise_addr(args: &Cli) -> Option<String> {
    args.advertise_addr
        .clone()
        .or_else(|| std::env::var("NM_ADVERTISE_ADDR").ok())
        .or_else(|| std::env::var("AARNN_ADVERTISE_ADDR").ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

fn configured_orchestrator_endpoints(args: &Cli) -> Vec<String> {
    let mut explicit = Vec::new();
    if let Some(value) = args.orchestrator_addr.as_deref() {
        explicit.push(value.to_string());
    }
    for key in [
        "NM_ORCHESTRATOR_ADDRS",
        "AARNN_ORCHESTRATOR_ADDRS",
        "NM_ORCHESTRATOR_ADDR",
        "AARNN_ORCHESTRATOR_ADDR",
    ] {
        if let Ok(value) = std::env::var(key) {
            explicit.push(value);
        }
    }
    explicit_or_autodetected_endpoints(explicit, || autodetected_orchestrator_addr(args))
}

/// The orchestrators a node may join. An explicit address (flag or
/// environment) is the whole list: the orchestrator recommended by the
/// infrastructure tree on this host is only a default for a node given none.
/// Merging it in as well made a node pointed at a private or test
/// orchestrator also accept the estate's orchestrator, both as a heartbeat
/// fail-over target and as an admissible discovery beacon.
fn explicit_or_autodetected_endpoints(
    explicit: Vec<String>,
    autodetected: impl FnOnce() -> Option<String>,
) -> Vec<String> {
    let explicit = crate::distributed::merge_orchestrator_endpoints(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    crate::distributed::merge_orchestrator_endpoints(autodetected())
}

fn autodetected_orchestrator_addr(args: &Cli) -> Option<String> {
    let roots = if let Some(root) = args.infrastructure_root.as_deref() {
        let trimmed = root.trim();
        if trimmed.is_empty() {
            default_infrastructure_roots()
        } else {
            vec![std::path::PathBuf::from(trimmed)]
        }
    } else {
        default_infrastructure_roots()
    };
    detect_infrastructure(&roots)
        .ok()
        .and_then(|infra| infra.recommended_orchestrator_addr())
}

/// Submit a placement proposal through the orchestrator management contract.
/// The CLI only transports a versioned DTO and displays the returned plan; it
/// never opens a worker connection or applies placement locally.
fn handle_placement_plan(args: &Cli) -> anyhow::Result<()> {
    use crate::generated_management::proto::PlacementCommandRequest;
    use crate::generated_management::proto::management_client::ManagementClient;

    let command_path = args
        .placement_command_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--placement-command-json is required"))?;
    let command_json = std::fs::read_to_string(command_path)
        .with_context(|| format!("failed to read placement command JSON: {command_path}"))?;
    let addr = args
        .orchestrator_addr
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_runtime_url)
        .or_else(|| autodetected_orchestrator_addr(args).map(|value| normalize_runtime_url(&value)))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "--orchestrator-addr is required for placement planning unless infrastructure detection can resolve it"
            )
        })?;

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = ManagementClient::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect to orchestrator at {addr}"))?;
        let response = client
            .plan_placement(PlacementCommandRequest {
                command_json,
                cutover_json: String::new(),
                repartition_json: String::new(),
                stable_worker_activation_json: String::new(),
            })
            .await
            .map_err(|status| anyhow::anyhow!("placement planning failed: {status}"))?
            .into_inner();
        if !response.error_code.is_empty() {
            anyhow::bail!("placement planning failed: {}", response.error_code);
        }
        let plan: serde_json::Value = serde_json::from_str(&response.plan_json)
            .context("orchestrator returned invalid placement plan JSON")?;
        print_json_pretty(&serde_json::json!({
            "command_digest": response.command_digest,
            "plan": plan,
            "applied": false
        }))?;
        Ok(())
    })
}

fn handle_remote_placement_apply(args: &Cli) -> anyhow::Result<()> {
    use crate::generated_management::proto::PlacementCommandRequest;
    use crate::generated_management::proto::management_client::ManagementClient;

    const MAX_JSON_BYTES: usize = 2 * 1024 * 1024;
    let command_path = args
        .placement_apply_command_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--placement-apply-command-json is required"))?;
    let command_json = std::fs::read_to_string(command_path)
        .with_context(|| format!("failed to read placement command JSON: {command_path}"))?;
    if command_json.len() > MAX_JSON_BYTES {
        anyhow::bail!("placement command exceeds the bounded request size");
    }
    let read_optional = |path: Option<&String>| -> anyhow::Result<String> {
        let Some(path) = path.filter(|path| !path.trim().is_empty()) else {
            return Ok(String::new());
        };
        let value = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read placement evidence JSON: {path}"))?;
        if value.len() > MAX_JSON_BYTES {
            anyhow::bail!("placement evidence exceeds the bounded request size");
        }
        Ok(value)
    };
    let cutover_json = read_optional(args.placement_cutover_json.as_ref())?;
    let repartition_json = read_optional(args.placement_repartition_json.as_ref())?;
    let stable_worker_activation_json =
        read_optional(args.placement_stable_worker_activation_json.as_ref())?;
    let addr = args
        .orchestrator_addr
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_runtime_url)
        .or_else(|| autodetected_orchestrator_addr(args).map(|value| normalize_runtime_url(&value)))
        .ok_or_else(|| anyhow::anyhow!("--orchestrator-addr is required for placement apply"))?;

    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = ManagementClient::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect to orchestrator at {addr}"))?;
        let response = client
            .apply_placement(PlacementCommandRequest {
                command_json,
                cutover_json,
                repartition_json,
                stable_worker_activation_json,
            })
            .await
            .map_err(|status| anyhow::anyhow!("placement apply failed: {status}"))?
            .into_inner();
        if !response.error_code.is_empty() {
            anyhow::bail!("placement apply failed: {}", response.error_code);
        }
        print_json_pretty(&serde_json::json!({
            "receipt": serde_json::from_str::<serde_json::Value>(&response.receipt_json)?,
            "registry": serde_json::from_str::<serde_json::Value>(&response.registry_json)?,
            "applied": true,
            "transport": "management-grpc"
        }))
    })
}

/// Evaluate a placement request without a network dependency.
///
/// Resource inventory adapters such as the Ansible QA harness provide a
/// `PlacementRequest`, not a forged command digest. Constructing the command
/// here keeps canonical serialisation and digest rules in Rust and makes the
/// local result equivalent to the orchestrator's proposal path. The function
/// is deliberately bounded and proposal-only: it does not persist state,
/// grant a lease or contact a worker.
fn handle_local_placement_request(args: &Cli) -> anyhow::Result<()> {
    use crate::placement::{
        PlacementCommand, PlacementCommandKind, PlacementPlanner, PlacementRequest,
    };

    const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
    let request_path = args
        .placement_request_local_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--placement-request-local-json is required"))?;
    let request_json = std::fs::read_to_string(request_path)
        .with_context(|| format!("failed to read placement request JSON: {request_path}"))?;
    if request_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!(
            "placement request exceeds the bounded {} byte limit",
            MAX_REQUEST_BYTES
        );
    }
    let request: PlacementRequest =
        serde_json::from_str(&request_json).context("invalid placement request JSON")?;
    let brain_id = request.brain_id;
    let command = PlacementCommand::new(
        "local-placement-proposal",
        "local-placement-proposal",
        "local-qa",
        brain_id,
        1,
        request.lease_term,
        PlacementCommandKind::PlanPlacement(request),
    )
    .map_err(|error| anyhow::anyhow!("placement request rejected: {error}"))?;
    let PlacementCommandKind::PlanPlacement(request) = &command.kind else {
        unreachable!("local placement handler constructs only PlanPlacement commands");
    };
    let plan = PlacementPlanner
        .plan(request.clone())
        .map_err(|error| anyhow::anyhow!("placement planning failed: {error}"))?;
    plan.verify()
        .map_err(|error| anyhow::anyhow!("planner emitted an invalid plan: {error}"))?;
    print_json_pretty(&serde_json::json!({
        "command_digest": command.digest(),
        "plan": plan,
        "applied": false,
        "transport": "local-reference"
    }))
}

/// Apply one authenticated-orchestrator-produced cutover request to the
/// crash-safe reference registry. The request contains its optimistic version,
/// leader term, immutable plan and per-shard cutover evidence. Keeping this
/// path local makes it useful for offline migration rehearsal and avoids
/// accidentally treating a proposal as a worker command.
fn handle_local_placement_apply(args: &Cli) -> anyhow::Result<()> {
    use crate::placement_registry::{PersistedPlacementRegistry, PlacementApplyRequest};

    const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
    let request_path = args
        .placement_apply_local_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--placement-apply-local-json is required"))?;
    let registry_path = args
        .placement_registry_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--placement-registry-json is required"))?;
    let request_json = std::fs::read_to_string(request_path)
        .with_context(|| format!("failed to read placement apply JSON: {request_path}"))?;
    if request_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("placement apply request exceeds the bounded request size");
    }
    let request: PlacementApplyRequest =
        serde_json::from_str(&request_json).context("invalid placement apply request JSON")?;
    let brain_id = request.plan.brain_id;
    let leader_term = request.observed_leader_term;
    let mut registry = PersistedPlacementRegistry::open(registry_path, brain_id, leader_term)
        .map_err(|error| anyhow::anyhow!("failed to open placement registry: {error}"))?;
    let receipt = registry
        .apply(request)
        .map_err(|error| anyhow::anyhow!("placement apply rejected: {error}"))?;
    print_json_pretty(&serde_json::json!({
        "receipt": receipt,
        "resource_version": registry.state().resource_version,
        "authorities": registry.state().authorities,
        "applied": true,
        "transport": "local-reference"
    }))
}

/// Submit one migration request to the crash-safe local reference journal.
/// Checkpoint transfer and authority cutover are deliberately separate: a
/// successful submission only reserves an operation identity and its fenced
/// plan digests.
fn handle_local_migration_submit(args: &Cli) -> anyhow::Result<()> {
    use crate::migration_group::MigrationGroupSpec;
    use crate::migration_operation::{MigrationRequest, PersistedMigrationJournal};

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let request_path = args
        .migration_submit_local_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-submit-local-json is required"))?;
    let journal_path = args
        .migration_journal_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-journal-json is required"))?;
    let raw = std::fs::read_to_string(request_path)
        .with_context(|| format!("failed to read migration request JSON: {request_path}"))?;
    if raw.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration request exceeds the bounded request size");
    }
    let mut request: MigrationRequest =
        serde_json::from_str(&raw).context("invalid migration request JSON")?;
    if let Some(kind) = args.migration_kind_override {
        request.kind = kind;
    }
    let group_spec = args
        .migration_group_json
        .as_ref()
        .map(std::fs::read_to_string)
        .transpose()?
        .map(|raw| serde_json::from_str::<MigrationGroupSpec>(&raw))
        .transpose()
        .context("invalid migration group JSON")?;
    let mut journal = PersistedMigrationJournal::open(
        journal_path,
        request.brain_id,
        request.observed_leader_term,
    )
    .map_err(|error| anyhow::anyhow!("failed to open migration journal: {error}"))?;
    let operation = journal
        .submit_with_group(request, group_spec)
        .map_err(|error| anyhow::anyhow!("migration submission rejected: {error}"))?;
    print_json_pretty(&serde_json::json!({
        "operation": operation,
        "resource_version": journal.journal().resource_version,
        "transport": "local-reference"
    }))
}

/// Advance one operation after a shard/checkpoint adapter has produced the
/// evidence for that phase.  The journal itself validates ordering, fencing,
/// optimistic concurrency and monotonic transfer progress.
fn handle_local_migration_transition(args: &Cli) -> anyhow::Result<()> {
    use crate::migration_group::MigrationGroupUpdate;
    use crate::migration_operation::{MigrationTransition, PersistedMigrationJournal};

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let transition_path = args
        .migration_transition_local_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-transition-local-json is required"))?;
    let journal_path = args
        .migration_journal_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-journal-json is required"))?;
    let raw = std::fs::read_to_string(transition_path)
        .with_context(|| format!("failed to read migration transition JSON: {transition_path}"))?;
    if raw.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration transition exceeds the bounded request size");
    }
    let transition: MigrationTransition =
        serde_json::from_str(&raw).context("invalid migration transition JSON")?;
    let group_update = args
        .migration_group_update_json
        .as_ref()
        .map(std::fs::read_to_string)
        .transpose()?
        .map(|raw| serde_json::from_str::<MigrationGroupUpdate>(&raw))
        .transpose()
        .context("invalid migration group update JSON")?;
    let brain_id = read_migration_brain_id(journal_path)?;
    let mut journal =
        PersistedMigrationJournal::open(journal_path, brain_id, transition.observed_leader_term)
            .map_err(|error| anyhow::anyhow!("failed to open migration journal: {error}"))?;
    let mut transition = transition;
    if let Some(mut group_update) = group_update {
        if group_update.operation_id != transition.operation_id {
            anyhow::bail!("migration group update operation does not match transition");
        }
        group_update.expected_resource_version = transition.expected_resource_version;
        journal
            .apply_group_update(group_update)
            .map_err(|error| anyhow::anyhow!("migration group update rejected: {error}"))?;
        transition.expected_resource_version = journal.journal().resource_version;
    }
    let operation = journal
        .transition(transition)
        .map_err(|error| anyhow::anyhow!("migration transition rejected: {error}"))?;
    print_json_pretty(&serde_json::json!({
        "operation": operation,
        "resource_version": journal.journal().resource_version,
        "transport": "local-reference"
    }))
}

/// Cancel one operation through the crash-safe local reference journal. The
/// journal records `Aborting` and `Aborted` separately, so a crash between the
/// two writes remains recoverable and cannot be mistaken for a successful
/// migration cancellation.
fn handle_local_migration_cancel(args: &Cli) -> anyhow::Result<()> {
    use crate::migration_operation::{MigrationCancellation, PersistedMigrationJournal};

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let request_path = args
        .migration_cancel_local_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-cancel-local-json is required"))?;
    let journal_path = args
        .migration_journal_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-journal-json is required"))?;
    let raw = std::fs::read_to_string(request_path)
        .with_context(|| format!("failed to read migration cancellation JSON: {request_path}"))?;
    if raw.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration cancellation exceeds the bounded request size");
    }
    let cancellation: MigrationCancellation =
        serde_json::from_str(&raw).context("invalid migration cancellation JSON")?;
    let mut journal = PersistedMigrationJournal::open(
        journal_path,
        read_migration_brain_id(journal_path)?,
        cancellation.observed_leader_term,
    )
    .map_err(|error| anyhow::anyhow!("failed to open migration journal: {error}"))?;
    let operation = journal
        .cancel(
            cancellation.operation_id,
            cancellation.observed_leader_term,
            cancellation.expected_resource_version,
            cancellation.reason,
        )
        .map_err(|error| anyhow::anyhow!("migration cancellation rejected: {error}"))?;
    print_json_pretty(&serde_json::json!({
        "operation": operation,
        "resource_version": journal.journal().resource_version,
        "transport": "local-reference"
    }))
}

/// Print a bounded migration journal view without acquiring a writer lock or
/// changing operation state. The persisted journal remains the authoritative
/// source; this command is intentionally a read-only CLI convenience.
fn handle_operation_watch(args: &Cli) -> anyhow::Result<()> {
    const MAX_JOURNAL_BYTES: usize = 4 * 1024 * 1024;
    let path = args
        .operation_watch_journal
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--operation-watch is required"))?;
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read migration journal: {path}"))?;
    if raw.len() > MAX_JOURNAL_BYTES {
        anyhow::bail!("migration journal exceeds the bounded read size");
    }
    let document: serde_json::Value =
        serde_json::from_str(&raw).context("invalid migration journal JSON")?;
    let journal = document
        .get("journal")
        .ok_or_else(|| anyhow::anyhow!("migration journal document is missing journal state"))?;
    let operations = journal
        .get("operations")
        .ok_or_else(|| anyhow::anyhow!("migration journal is missing operations"))?;
    let selected = if let Some(operation_id) = args.operation_watch_id {
        operations
            .get(operation_id.to_string())
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("migration operation {operation_id} was not found"))?
    } else {
        operations.clone()
    };
    print_json_pretty(&serde_json::json!({
        "brain_id": journal.get("brain_id"),
        "leader_term": journal.get("leader_term"),
        "resource_version": journal.get("resource_version"),
        "operations": selected,
        "transport": "local-reference-read-only"
    }))
}

/// Translate structured subcommands into the established bounded handlers.
/// Keeping one implementation for each operation prevents the nested CLI and
/// compatibility flags from drifting in validation, serialization or error
/// behaviour.
fn apply_nested_command(args: &mut Cli, command: CliCommand) -> anyhow::Result<()> {
    match command {
        CliCommand::Brain { command } => match command {
            BrainCommand::Placement { command } => match command {
                BrainPlacementCommand::Plan { request } => {
                    args.placement_request_local_json = Some(request);
                    handle_local_placement_request(args)
                }
            },
            BrainCommand::Migrate(command) => {
                args.migration_submit_local_json = Some(command.request);
                args.migration_journal_json = Some(command.journal);
                args.migration_group_json = command.group;
                args.migration_kind_override =
                    Some(crate::migration_operation::MigrationKind::MigrateBrain);
                handle_local_migration_submit(args)
            }
            BrainCommand::Consolidate(command) => {
                args.migration_submit_local_json = Some(command.request);
                args.migration_journal_json = Some(command.journal);
                args.migration_group_json = command.group;
                args.migration_kind_override =
                    Some(crate::migration_operation::MigrationKind::Consolidate);
                handle_local_migration_submit(args)
            }
            BrainCommand::Reclaim(command) => {
                args.migration_submit_local_json = Some(command.request);
                args.migration_journal_json = Some(command.journal);
                args.migration_group_json = command.group;
                args.migration_kind_override =
                    Some(crate::migration_operation::MigrationKind::Reclaim);
                handle_local_migration_submit(args)
            }
        },
        CliCommand::Node { command } => match command {
            NodeCommand::Evacuate(command) => {
                args.migration_submit_local_json = Some(command.request);
                args.migration_journal_json = Some(command.journal);
                args.migration_group_json = command.group;
                args.migration_kind_override =
                    Some(crate::migration_operation::MigrationKind::Evacuate);
                handle_local_migration_submit(args)
            }
        },
        CliCommand::Operation { command } => match command {
            OperationCommand::Watch(command) => {
                args.operation_watch_journal = Some(command.journal);
                args.operation_watch_id = command.id;
                handle_operation_watch(args)
            }
        },
        CliCommand::Fpv { command } => handle_fpv_command(args, command),
        CliCommand::Network { command } => match command {
            NetworkCommand::AxonDelayModel(command) => {
                handle_axon_delay_model_command(args, command)
            }
        },
    }
}

/// `network axon-delay-model`: load a snapshot, switch its axonal delay
/// model (recomputing every morphological delay), and write it back.
fn handle_axon_delay_model_command(
    args: &Cli,
    command: AxonDelayModelCommand,
) -> anyhow::Result<()> {
    let model = crate::config::AxonDelayModel::parse(&command.model).ok_or_else(|| {
        anyhow::anyhow!(
            "--model must be `path` or `straight`, not {:?}",
            command.model
        )
    })?;
    let file =
        std::fs::File::open(&command.input).with_context(|| format!("open {}", command.input))?;
    let mut reader = std::io::BufReader::with_capacity(1 << 20, file);
    let snapshot = crate::runner::decode_snapshot_from_reader_with_profile_backfill(&mut reader)
        .with_context(|| format!("decode {}", command.input))?;
    drop(reader);
    let neuron_model = match args.neuron_model {
        NeuronModel::Lif => sim::NeuronModel::Lif,
        NeuronModel::Izh => {
            sim::NeuronModel::Izh(IzhikevichParams::from_preset(&args.izh_type, 1.0))
        }
        NeuronModel::Aarnn => sim::NeuronModel::Aarnn,
    };
    let learning = match args.learning {
        LearningRule::Stdp => sim::Learning::Stdp,
        LearningRule::Hebb => sim::Learning::Hebb,
        LearningRule::Oja => sim::Learning::Oja,
        LearningRule::Aarnn => sim::Learning::Aarnn,
    };
    let loads_sparse = snapshot.loads_sparse();
    let mut runner = Runner::try_for_snapshot_import(
        LIFParams::default(),
        STDPParams::default(),
        snapshot.net.clone(),
        neuron_model,
        learning,
        loads_sparse,
    )?;
    runner.import_snapshot(snapshot)?;
    let change = runner.set_axon_delay_model(model);
    // Serialised straight into the file (temporary file, fsync, rename).
    let output = std::path::Path::new(&command.output);
    runner
        .export_network_to_path(output, crate::runner::SnapshotJsonStyle::Pretty)
        .with_context(|| format!("write {}", output.display()))?;
    drop(runner);
    print_json_pretty(&serde_json::json!({
        "input": command.input,
        "output": command.output,
        "change": change,
    }))
}

fn handle_fpv_command(args: &Cli, command: FpvCommand) -> anyhow::Result<()> {
    let (api_url, token, method, path) = match command {
        FpvCommand::Jobs(options) => (
            options.api_url,
            options.token,
            reqwest::Method::GET,
            "/api/fpv/jobs".to_owned(),
        ),
        FpvCommand::Status(options) => (
            options.api_url,
            options.token,
            reqwest::Method::GET,
            format!("/api/fpv/jobs/{}", fpv_job_id_segment(&options.job_id)?),
        ),
        FpvCommand::Cancel(options) => (
            options.api_url,
            options.token,
            reqwest::Method::POST,
            format!(
                "/api/fpv/jobs/{}/cancel",
                fpv_job_id_segment(&options.job_id)?
            ),
        ),
        FpvCommand::Retry(options) => (
            options.api_url,
            options.token,
            reqwest::Method::POST,
            format!(
                "/api/fpv/jobs/{}/retry",
                fpv_job_id_segment(&options.job_id)?
            ),
        ),
    };
    let api_url = api_url
        .or_else(|| std::env::var("NM_AARNN_API_URL").ok())
        .or_else(|| args.runtime_url.clone())
        .map(|value| value.trim().trim_end_matches('/').to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow::anyhow!("set --api-url or NM_AARNN_API_URL to the AARNN web API"))?;
    let token = token
        .or_else(|| std::env::var("NM_AARNN_ACCESS_TOKEN").ok())
        .or_else(|| std::env::var("NM_RUNTIME_ACCESS_TOKEN").ok())
        .or_else(|| args.runtime_access_token.clone())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("set --token or NM_AARNN_ACCESS_TOKEN for FPV job access")
        })?;
    let endpoint = format!(
        "{}{}",
        normalize_runtime_url(&api_url).trim_end_matches('/'),
        path
    );
    let response = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?
        .request(method, endpoint)
        .bearer_auth(token.strip_prefix("Bearer ").unwrap_or(&token))
        .send()
        .context("FPV API request failed")?;
    let status = response.status();
    let body = response.text().context("failed to read FPV API response")?;
    if !status.is_success() {
        anyhow::bail!("FPV API returned HTTP {status}: {}", body.trim());
    }
    let value: serde_json::Value =
        serde_json::from_str(&body).context("FPV API returned invalid JSON")?;
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}

fn fpv_job_id_segment(job_id: &str) -> anyhow::Result<&str> {
    if job_id.is_empty()
        || job_id.len() > 64
        || !job_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    {
        anyhow::bail!("invalid FPV job ID")
    }
    Ok(job_id)
}

fn read_migration_brain_id(path: &str) -> anyhow::Result<crate::deterministic::BrainId> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read migration journal: {path}"))?;
    let value: serde_json::Value =
        serde_json::from_str(&raw).context("invalid migration journal JSON")?;
    let raw_id = value
        .get("journal")
        .and_then(|journal| journal.get("brain_id"))
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("migration journal does not contain a numeric brain_id"))?;
    crate::deterministic::BrainId::new(raw_id)
        .map_err(|error| anyhow::anyhow!("invalid migration brain_id: {error}"))
}

fn migration_orchestrator_addr(args: &Cli) -> anyhow::Result<String> {
    args.orchestrator_addr
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(normalize_runtime_url)
        .or_else(|| autodetected_orchestrator_addr(args).map(|value| normalize_runtime_url(&value)))
        .ok_or_else(|| anyhow::anyhow!("--orchestrator-addr is required for migration control"))
}

fn migration_principal(args: &Cli) -> anyhow::Result<String> {
    args.migration_principal_id
        .clone()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!("--migration-principal-id is required for migration control")
        })
}

fn handle_remote_migration_submit(args: &Cli) -> anyhow::Result<()> {
    use crate::generated_management::proto::MigrationCommandRequest;
    use crate::generated_management::proto::management_client::ManagementClient;

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let command_path = args
        .migration_command_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-command-json is required"))?;
    let command_json = std::fs::read_to_string(command_path)
        .with_context(|| format!("failed to read migration command JSON: {command_path}"))?;
    if command_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration command exceeds the bounded request size");
    }
    let group_json = args
        .migration_group_json
        .as_ref()
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    if group_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration group exceeds the bounded request size");
    }
    let principal_id = migration_principal(args)?;
    let addr = migration_orchestrator_addr(args)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = ManagementClient::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect to orchestrator at {addr}"))?;
        let response = client
            .submit_migration(MigrationCommandRequest {
                principal_id,
                command_json,
                group_json,
            })
            .await
            .map_err(|status| anyhow::anyhow!("migration submission failed: {status}"))?
            .into_inner();
        if !response.error_code.is_empty() {
            anyhow::bail!("migration submission failed: {}", response.error_code);
        }
        print_json_pretty(&serde_json::json!({
            "operation": serde_json::from_str::<serde_json::Value>(&response.operation_json)?,
            "journal": serde_json::from_str::<serde_json::Value>(&response.journal_json)?,
            "transport": "management-grpc"
        }))
    })
}

fn handle_remote_migration_advance(args: &Cli) -> anyhow::Result<()> {
    use crate::generated_management::proto::MigrationAdvanceRequest;
    use crate::generated_management::proto::management_client::ManagementClient;

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let transition_path = args
        .migration_advance_command_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-advance-command-json is required"))?;
    let transition_json = std::fs::read_to_string(transition_path)
        .with_context(|| format!("failed to read migration transition JSON: {transition_path}"))?;
    if transition_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration transition exceeds the bounded request size");
    }
    let group_update_json = args
        .migration_group_update_json
        .as_ref()
        .map(std::fs::read_to_string)
        .transpose()?
        .unwrap_or_default();
    if group_update_json.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration group update exceeds the bounded request size");
    }
    let brain_id = args
        .migration_brain_id
        .ok_or_else(|| anyhow::anyhow!("--migration-brain-id is required for migration advance"))?;
    let principal_id = migration_principal(args)?;
    let addr = migration_orchestrator_addr(args)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = ManagementClient::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect to orchestrator at {addr}"))?;
        let response = client
            .advance_migration(MigrationAdvanceRequest {
                principal_id,
                transition_json,
                brain_id,
                group_update_json,
            })
            .await
            .map_err(|status| anyhow::anyhow!("migration transition failed: {status}"))?
            .into_inner();
        if !response.error_code.is_empty() {
            anyhow::bail!("migration transition failed: {}", response.error_code);
        }
        print_json_pretty(&serde_json::json!({
            "operation": serde_json::from_str::<serde_json::Value>(&response.operation_json)?,
            "journal": serde_json::from_str::<serde_json::Value>(&response.journal_json)?,
            "transport": "management-grpc"
        }))
    })
}

fn handle_remote_migration_cancel(args: &Cli) -> anyhow::Result<()> {
    use crate::generated_management::proto::MigrationCancelRequest;
    use crate::generated_management::proto::management_client::ManagementClient;
    use crate::migration_operation::MigrationCancellation;

    const MAX_REQUEST_BYTES: usize = 1024 * 1024;
    let command_path = args
        .migration_cancel_command_json
        .as_deref()
        .filter(|path| !path.trim().is_empty())
        .ok_or_else(|| anyhow::anyhow!("--migration-cancel-command-json is required"))?;
    let raw = std::fs::read_to_string(command_path)
        .with_context(|| format!("failed to read migration cancellation JSON: {command_path}"))?;
    if raw.len() > MAX_REQUEST_BYTES {
        anyhow::bail!("migration cancellation exceeds the bounded request size");
    }
    let cancellation: MigrationCancellation =
        serde_json::from_str(&raw).context("invalid migration cancellation JSON")?;
    let brain_id = args
        .migration_brain_id
        .ok_or_else(|| anyhow::anyhow!("--migration-brain-id is required for migration cancel"))?;
    let principal_id = migration_principal(args)?;
    let addr = migration_orchestrator_addr(args)?;
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?;
        let mut client = ManagementClient::connect(endpoint)
            .await
            .with_context(|| format!("failed to connect to orchestrator at {addr}"))?;
        let response = client
            .cancel_migration(MigrationCancelRequest {
                principal_id,
                brain_id,
                operation_id: cancellation.operation_id,
                observed_leader_term: cancellation.observed_leader_term.raw(),
                expected_resource_version: cancellation.expected_resource_version,
                reason: cancellation.reason,
            })
            .await
            .map_err(|status| anyhow::anyhow!("migration cancellation failed: {status}"))?
            .into_inner();
        if !response.error_code.is_empty() {
            anyhow::bail!("migration cancellation failed: {}", response.error_code);
        }
        print_json_pretty(&serde_json::json!({
            "operation": serde_json::from_str::<serde_json::Value>(&response.operation_json)?,
            "journal": serde_json::from_str::<serde_json::Value>(&response.journal_json)?,
            "transport": "management-grpc"
        }))
    })
}

fn build_runtime_client(args: &Cli) -> anyhow::Result<BlockingRuntimeClient> {
    let url = args
        .runtime_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--runtime-url is required for runtime actions"))?;
    BlockingRuntimeClient::new(
        normalize_runtime_url(url),
        args.runtime_user.clone(),
        args.runtime_password.clone(),
        runtime_access_token(args),
    )
}

fn runtime_access_token(args: &Cli) -> Option<String> {
    args.runtime_access_token.clone().or_else(|| {
        std::env::var("NM_RUNTIME_ACCESS_TOKEN")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    })
}

fn read_runtime_seed_file(path: &str) -> anyhow::Result<(Option<String>, Option<String>)> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read runtime payload file: {}", path))?;
    if crate::runner::decode_snapshot_with_profile_backfill(&raw).is_ok() {
        Ok((None, Some(raw)))
    } else {
        Ok((Some(raw), None))
    }
}

fn runtime_workspace_required(args: &Cli) -> anyhow::Result<String> {
    args.runtime_workspace
        .clone()
        .ok_or_else(|| anyhow::anyhow!("--runtime-workspace is required for this action"))
}

/// `--register-owner-backup <DIR> <NETWORK> <FILE> <LAYERS> <NODE>` (see the
/// flag's documentation).
fn handle_register_owner_backup(values: &[String]) -> anyhow::Result<()> {
    let [dir, network_id, file, layers, node] = <&[String; 5]>::try_from(values).map_err(|_| {
        anyhow::anyhow!("--register-owner-backup takes DIR NETWORK FILE LAYERS NODE")
    })?;
    let layers = layers
        .split(',')
        .map(str::trim)
        .filter(|layer| !layer.is_empty())
        .map(|layer| {
            layer
                .parse::<u32>()
                .with_context(|| format!("layer '{layer}' is not a number"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64);
    let entry = crate::central_backup::register_file(
        std::path::Path::new(dir.trim()),
        network_id.trim(),
        std::path::Path::new(file.trim()),
        &layers,
        node.trim(),
        now,
    )
    .map_err(|error| anyhow::anyhow!(error))?;
    print_json_pretty(&entry)
}

/// `--fetch-network-snapshot <ADDR> <NETWORK> <OUT>`: stream one node's live
/// snapshot of a network to a new file (see the flag's documentation).
fn handle_fetch_network_snapshot(args: &Cli) -> anyhow::Result<()> {
    use crate::distributed::proto::{
        NetworkSnapshotRequest, distributed_neuromorphic_client::DistributedNeuromorphicClient,
    };

    let [addr, network_id, out] = args
        .fetch_network_snapshot
        .as_deref()
        .and_then(|values| <&[String; 3]>::try_from(values).ok())
        .ok_or_else(|| anyhow::anyhow!("--fetch-network-snapshot takes ADDR NETWORK OUT"))?;
    let addr = normalize_runtime_url(addr.trim());
    let network_id = network_id.trim().to_owned();
    anyhow::ensure!(!network_id.is_empty(), "the network id is empty");
    let out = std::path::PathBuf::from(out);
    // Never replace an existing file, a restore file included: a fetched
    // snapshot is a separate copy for the owner to decide about.
    anyhow::ensure!(
        !out.exists(),
        "{} already exists; choose a new file name",
        out.display()
    );
    let meta_path = {
        let mut name = out.as_os_str().to_owned();
        name.push(".meta.json");
        std::path::PathBuf::from(name)
    };
    anyhow::ensure!(
        !meta_path.exists(),
        "{} already exists; choose a new file name",
        meta_path.display()
    );
    let bearer_token = args
        .orchestrator_bearer_token
        .clone()
        .or_else(|| std::env::var("NM_ORCHESTRATOR_BEARER_TOKEN").ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .map(|value| {
            value
                .strip_prefix("Bearer ")
                .or_else(|| value.strip_prefix("bearer "))
                .unwrap_or(&value)
                .to_owned()
        });

    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let endpoint = crate::management::grpc_client_endpoint(&addr)
            .map_err(|error| anyhow::anyhow!(error))?
            .connect_timeout(std::time::Duration::from_secs(10));
        // The URL actually used (https:// when gRPC TLS is configured).
        let addr = endpoint.uri().to_string();
        let mut client = crate::distributed::with_grpc_compression(
            DistributedNeuromorphicClient::connect(endpoint)
                .await
                .with_context(|| format!("failed to connect to {addr}"))?
                // Frames are at most 1 MiB; leave room for the metadata frame.
                .max_decoding_message_size(64 * 1024 * 1024),
            crate::distributed::grpc_client_compression(),
        );
        let mut request = tonic::Request::new(NetworkSnapshotRequest {
            network_id: network_id.clone(),
            cut_epoch: 0,
            // Several times smaller than the pretty form; older nodes send that form.
            compact_json: true,
            // A backup export must never stop the network.
            pause_for_handoff: false,
        });
        // A multi-GB network takes minutes to serialise and send.
        request.set_timeout(std::time::Duration::from_secs(6 * 60 * 60));
        if let Some(token) = bearer_token.as_deref() {
            request.metadata_mut().insert(
                "authorization",
                format!("Bearer {token}")
                    .parse()
                    .map_err(|error| anyhow::anyhow!("invalid bearer token: {error}"))?,
            );
        }
        let started = std::time::Instant::now();
        let stream = client
            .stream_network_snapshot(request)
            .await
            .with_context(|| format!("{addr} refused the snapshot of {network_id}"))?
            .into_inner();
        let metadata =
            crate::snapshot_transfer::write_snapshot_stream_to_file(stream, &out, |_| false)
                .await
                .map_err(|error| anyhow::anyhow!(error))?
                .ok_or_else(|| anyhow::anyhow!("the snapshot stream was skipped"))?;
        let summary = serde_json::json!({
            "network_id": metadata.network_id,
            "source": addr,
            "path": out.display().to_string(),
            "bytes": metadata.snapshot_bytes,
            "sha256": crate::snapshot_transfer::hex_digest(&metadata.snapshot_sha256),
            "step": metadata.step,
            "sim_time_ms": f64::from_bits(metadata.sim_time_ms_bits),
            "fetched_at_unix_ms": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_millis() as u64)
                .unwrap_or(0),
            "elapsed_s": started.elapsed().as_secs_f64(),
            "note": "One node's runner: its active layers are live, other layers are its \
                     replicas. The file keeps the node's layer_range; set it to null before \
                     using the file as a single-runner restore source.",
        });
        let meta_temp = {
            let mut name = meta_path.as_os_str().to_owned();
            name.push(format!(".partial-{}", std::process::id()));
            std::path::PathBuf::from(name)
        };
        std::fs::write(&meta_temp, serde_json::to_vec_pretty(&summary)?)
            .with_context(|| format!("cannot write {}", meta_temp.display()))?;
        std::fs::rename(&meta_temp, &meta_path)
            .with_context(|| format!("cannot rename to {}", meta_path.display()))?;
        print_json_pretty(&summary)
    })
}

fn print_json_pretty<T: serde::Serialize>(value: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn handle_runtime_action(args: &Cli) -> anyhow::Result<()> {
    let action = match args.runtime_action {
        Some(action) => action,
        None => return Ok(()),
    };
    let mut client = build_runtime_client(args)?;

    match action {
        RuntimeAction::Status => {
            if let Some(workspace_id) = args.runtime_workspace.as_deref() {
                let detail = client.workspace_detail(workspace_id)?;
                print_json_pretty(&detail)?;
            } else {
                let status = client.runtime_status()?;
                print_json_pretty(&status)?;
            }
        }
        RuntimeAction::Create => {
            let mut req = WorkspaceCreateRequest {
                workspace_id: args.runtime_workspace.clone(),
                name: args.runtime_workspace_name.clone(),
                config_json: None,
                snapshot_json: None,
                neuron_model: Some(args.neuron_model.to_str().to_string()),
                learning_rule: Some(args.learning.to_str().to_string()),
                auto_start: Some(false),
            };
            if let Some(network_path) = args.network.as_deref() {
                req.snapshot_json =
                    Some(std::fs::read_to_string(network_path).with_context(|| {
                        format!("Failed to read runtime network payload: {}", network_path)
                    })?);
            } else if std::path::Path::new(&args.config).exists() {
                let (config_json, snapshot_json) = read_runtime_seed_file(&args.config)?;
                req.config_json = config_json;
                req.snapshot_json = snapshot_json;
            }
            let detail = client.create_workspace(&req)?;
            print_json_pretty(&detail)?;
        }
        RuntimeAction::Delete => {
            let workspace_id = runtime_workspace_required(args)?;
            let resp = client.delete_workspace(&workspace_id)?;
            print_json_pretty(&resp)?;
        }
        RuntimeAction::Load => {
            let workspace_id = runtime_workspace_required(args)?;
            let (payload_json, kind) = if let Some(network_path) = args.network.as_deref() {
                (
                    std::fs::read_to_string(network_path).with_context(|| {
                        format!("Failed to read runtime network payload: {}", network_path)
                    })?,
                    crate::engine::EnginePayloadKind::Snapshot,
                )
            } else {
                let path = args.config.as_str();
                let raw = std::fs::read_to_string(path)
                    .with_context(|| format!("Failed to read runtime config payload: {}", path))?;
                let kind = if args.runtime_payload_kind == RuntimePayloadKindArg::Auto {
                    if crate::runner::decode_snapshot_with_profile_backfill(&raw).is_ok() {
                        crate::engine::EnginePayloadKind::Snapshot
                    } else {
                        crate::engine::EnginePayloadKind::Config
                    }
                } else {
                    args.runtime_payload_kind.to_payload_kind()
                };
                (raw, kind)
            };
            let detail = client.import_workspace(
                &workspace_id,
                &WorkspaceImportRequest {
                    payload_json,
                    kind: Some(kind),
                    replace_baseline: Some(true),
                    auto_start: Some(false),
                    neuron_model: Some(args.neuron_model.to_str().to_string()),
                    learning_rule: Some(args.learning.to_str().to_string()),
                },
            )?;
            print_json_pretty(&detail)?;
        }
        RuntimeAction::Save => {
            let workspace_id = runtime_workspace_required(args)?;
            let detail = client.control_workspace(&workspace_id, WorkspaceControlAction::Save)?;
            print_json_pretty(&detail)?;
        }
        RuntimeAction::Export => {
            let workspace_id = runtime_workspace_required(args)?;
            let snapshot = client.workspace_snapshot(&workspace_id)?;
            match args.runtime_export_format {
                RuntimeExportFormatArg::Biox6 => {
                    let output_dir = args
                        .runtime_export_output
                        .clone()
                        .unwrap_or_else(|| format!("build/{}", workspace_id));
                    let bundle = aarnn_biox6_exporter::write_export_directory_with_defaults(
                        &snapshot.snapshot_json,
                        Some(&workspace_id),
                        std::path::Path::new(&output_dir),
                    )
                    .with_context(|| {
                        format!(
                            "failed to export runtime workspace '{}' to BIO X6 bundle",
                            workspace_id
                        )
                    })?;
                    print_json_pretty(&serde_json::json!({
                        "format": "biox6",
                        "workspace_id": workspace_id,
                        "output_dir": output_dir,
                        "nodes": bundle.plan.nodes.len(),
                        "connections": bundle.plan.connections.len(),
                        "warnings": bundle.plan.warnings.len(),
                        "printer_ready": false
                    }))?;
                }
            }
        }
        RuntimeAction::Snapshot => {
            let workspace_id = runtime_workspace_required(args)?;
            let snapshot = client.workspace_snapshot(&workspace_id)?;
            if let Some(path) = args.network.as_deref() {
                crate::monitor::check_disk_for_write(
                    std::path::Path::new(path),
                    snapshot.snapshot_json.len() as u64,
                )
                .map_err(|e| anyhow::anyhow!(e))?;
                std::fs::write(path, snapshot.snapshot_json.as_bytes())
                    .with_context(|| format!("Failed to write runtime snapshot to {}", path))?;
                println!("wrote {}", path);
            } else {
                println!("{}", snapshot.snapshot_json);
            }
        }
        RuntimeAction::Start => {
            let workspace_id = runtime_workspace_required(args)?;
            let detail = client.control_workspace(&workspace_id, WorkspaceControlAction::Start)?;
            print_json_pretty(&detail)?;
        }
        RuntimeAction::Stop => {
            let workspace_id = runtime_workspace_required(args)?;
            let detail = client.control_workspace(&workspace_id, WorkspaceControlAction::Stop)?;
            print_json_pretty(&detail)?;
        }
        RuntimeAction::Reset => {
            let workspace_id = runtime_workspace_required(args)?;
            let detail = client.control_workspace(&workspace_id, WorkspaceControlAction::Reset)?;
            print_json_pretty(&detail)?;
        }
    }
    Ok(())
}

fn parse_fpaa_route_assignment(
    raw: &str,
) -> anyhow::Result<(crate::fpaa::FpaaKernel, FpaaKernelRoute)> {
    let (kernel_raw, route_raw) = raw.split_once('=').ok_or_else(|| {
        anyhow::anyhow!(
            "invalid --fpaa-route '{}', expected kernel=software|fpaa",
            raw
        )
    })?;
    let kernel = crate::fpaa::FpaaKernel::parse_id(kernel_raw)
        .ok_or_else(|| anyhow::anyhow!("unknown FPAA kernel '{}'", kernel_raw))?;
    let route = match route_raw.trim().to_ascii_lowercase().as_str() {
        "software" | "sw" => FpaaKernelRoute::Software,
        "fpaa" => FpaaKernelRoute::Fpaa,
        other => {
            return Err(anyhow::anyhow!(
                "unknown FPAA route '{}', expected software or fpaa",
                other
            ));
        }
    };
    Ok((kernel, route))
}

fn apply_fpaa_cli_overrides(net_cfg: &mut NetworkConfig, args: &Cli) -> anyhow::Result<()> {
    if let Some(mode) = args.fpaa_mode {
        net_cfg.fpaa.startup_mode = mode.into();
    }
    if let Some(transport) = args.fpaa_transport {
        net_cfg.fpaa.transport_preference = transport.into();
    }
    if args.fpaa_self_test {
        net_cfg.fpaa.run_self_test_on_startup = true;
    }
    if let Some(spi_device) = args.fpaa_spi_device.as_deref() {
        net_cfg.fpaa.spi_device = spi_device.to_string();
    }
    if let Some(usb_hint) = args.fpaa_usb_hint.as_deref() {
        net_cfg.fpaa.usb_device_hint = usb_hint.to_string();
    }
    for assignment in &args.fpaa_routes {
        let (kernel, route) = parse_fpaa_route_assignment(assignment)?;
        *kernel.route_mut(&mut net_cfg.fpaa.routing) = route;
    }
    Ok(())
}

fn log_fpaa_status(status: &crate::fpaa::FpaaRuntimeStatus) {
    nm_log!("[info] {}", status.summary);
    if let Some(err) = status.startup_error.as_deref() {
        nm_log!("[warn] FPAA startup: {}", err);
    }
    for kernel in &status.kernels {
        if kernel.requested_route == FpaaKernelRoute::Fpaa
            || kernel.effective_route == FpaaKernelRoute::Fpaa
        {
            nm_log!(
                "[info] FPAA kernel {} requested={:?} effective={:?} verification={} self_test={} note={}",
                kernel.kernel.id(),
                kernel.requested_route,
                kernel.effective_route,
                kernel.verification.label(),
                kernel.sample_test.label(),
                kernel.note
            );
        }
    }
}

#[cfg(feature = "openmpi")]
fn maybe_apply_openmpi_bootstrap(args: &mut Cli) -> anyhow::Result<()> {
    let force_bootstrap = std::env::var("NM_MPI_FORCE_BOOTSTRAP")
        .ok()
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let mpi_env_present = [
        "OMPI_COMM_WORLD_SIZE",
        "OMPI_COMM_WORLD_RANK",
        "MPI_LOCALRANKID",
        "PMI_SIZE",
        "PMIX_RANK",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some());
    if !force_bootstrap && !mpi_env_present {
        return Ok(());
    }

    let bootstrap =
        crate::openmpi_runtime::bootstrap(&args.grpc_addr, args.orchestrator_addr.as_deref())?;

    let Some(bootstrap) = bootstrap else {
        return Ok(());
    };

    let explicit_role = args.orchestrator || args.node;
    if !explicit_role {
        if bootstrap.rank == 0 {
            args.orchestrator = true;
        } else {
            args.node = true;
        }
    }

    if args.node && args.orchestrator_addr.is_none() {
        args.orchestrator_addr = Some(bootstrap.orchestrator_addr.clone());
    }

    nm_log!(
        "[info] OpenMPI bootstrap: rank={}/{}, local_rank={:?}, orchestrator={}",
        bootstrap.rank,
        bootstrap.size,
        bootstrap.local_rank,
        bootstrap.orchestrator_addr
    );
    if !explicit_role {
        nm_log!(
            "[info] OpenMPI auto-role selected: {}",
            if args.orchestrator {
                "orchestrator"
            } else if args.node {
                "node"
            } else {
                "standalone"
            }
        );
    }
    nm_log!(
        "[info] OpenMPI spike transport: {}",
        if crate::openmpi_runtime::spike_transport_available() {
            "enabled"
        } else {
            "disabled"
        }
    );

    Ok(())
}

#[cfg(not(feature = "openmpi"))]
fn maybe_apply_openmpi_bootstrap(_args: &mut Cli) -> anyhow::Result<()> {
    Ok(())
}

fn normalize_ui_mode(args: &mut Cli) -> anyhow::Result<()> {
    if !args.ui_remote_only {
        return Ok(());
    }

    if args.orchestrator || args.node {
        return Err(anyhow::anyhow!(
            "--ui-remote-only is a remote client mode and cannot be combined with --orchestrator or --node; remove the local role flag"
        ));
    }

    // The flag's documented meaning is to launch the UI without local
    // simulation stepping. Treat it as the UI selector as well so callers do
    // not need the redundant --ui flag.
    args.ui = true;
    Ok(())
}

/// Main entry point for the AARNN.
///
/// This function coordinates configuration loading, network building, and simulation execution.
/// It supports several distinct execution paths:
/// 1. **Batch Mode**: Runs a fixed-duration simulation and generates visualizations.
/// 2. **UI Mode**: Launches an interactive GUI for real-time observation and manipulation.
/// 3. **Distributed Mode**: Participates in a multi-node simulation cluster (as orchestrator or node).
fn neuron_shard_bench(spec: &str) -> anyhow::Result<()> {
    let parts: Vec<&str> = spec.split(',').map(str::trim).collect();
    anyhow::ensure!(parts.len() >= 4, "cells,density,steps,shards[,shards...]");
    let cells: usize = parts[0].parse()?;
    let density: f64 = parts[1].parse()?;
    let steps: usize = parts[2].parse()?;
    let counts = parts[3..]
        .iter()
        .map(|p| p.parse::<usize>())
        .collect::<Result<Vec<_>, _>>()?;
    crate::obs::SILENT.store(true, std::sync::atomic::Ordering::SeqCst);
    let rows = neuron_shard::run_scaling_bench(cells, density, steps, &counts)?;
    println!(
        "cells={cells} density={density} steps={steps} spikes/run={}",
        rows.first().map_or(0, |r| r.spikes)
    );
    println!(
        "{:>6} {:>14} {:>14} {:>12} {:>10} {:>12} {:>10}  storage",
        "shards",
        "weights/shard",
        "state/shard",
        "INIT/follower",
        "ms/step",
        "bytes/step",
        "identical"
    );
    for r in rows {
        println!(
            "{:>6} {:>14} {:>14} {:>12} {:>10.3} {:>12.0} {:>10}  {}",
            r.shards,
            r.weight_bytes_per_shard,
            r.state_bytes_per_shard,
            r.init_bytes_per_follower,
            r.ms_per_step,
            r.bytes_per_step,
            r.bit_identical,
            r.storage
        );
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    // The complete feature graph also pulls reqwest's aws-lc-rs backend while
    // tonic uses ring. Rustls cannot choose a provider when both are linked;
    // install the tonic-compatible provider before any TLS listener/client is
    // constructed. The result is ignored when another caller installed one.
    let _ = rustls::crypto::ring::default_provider().install_default();
    // Rayon workers inherit the affinity of the thread that starts the pool.
    // Start it here, on the unpinned main thread and sized to the process
    // (RAYON_NUM_THREADS still wins): started lazily from a pinned runtime
    // thread it saw one CPU, and every parallel pass ran on one core.
    #[cfg(feature = "parallel")]
    {
        let threads = std::env::var("RAYON_NUM_THREADS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|threads| *threads > 0)
            .unwrap_or_else(crate::affinity::process_parallelism);
        let _ = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|index| format!("nm-rayon-{index}"))
            .build_global();
    }
    // Diagnostic: open-loop neuron-shard scaling benchmark
    // (`NM_NEURON_SHARD_BENCH=cells,density,steps,shards[,shards...]`).
    if let Ok(spec) = std::env::var("NM_NEURON_SHARD_BENCH") {
        return neuron_shard_bench(&spec);
    }
    let mut args = Cli::parse();
    if args.no_log {
        crate::obs::SILENT.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    crate::obs::install_panic_hook();
    let _log_flush = crate::obs::FinalLogFlush::new();

    normalize_ui_mode(&mut args)?;

    if args.video_file.is_some() || args.camera {
        if !args.ui {
            return Err(anyhow::anyhow!(
                "--video-file and --camera require --ui so the selected visual source has a governed preview and input lifecycle"
            ));
        }
        #[cfg(feature = "video_input")]
        if let Some(path) = args.video_file.as_deref() {
            unsafe { std::env::set_var("AARNN_VIDEO_FILE", path) };
        }
        #[cfg(not(feature = "video_input"))]
        if args.video_file.is_some() {
            return Err(anyhow::anyhow!(
                "--video-file requires a binary built with --features video_input"
            ));
        }
        #[cfg(feature = "webcam_input")]
        if args.camera {
            unsafe { std::env::set_var("AARNN_CAMERA_INPUT", "1") };
        }
        #[cfg(not(feature = "webcam_input"))]
        if args.camera {
            return Err(anyhow::anyhow!(
                "--camera requires a binary built with --features webcam_input"
            ));
        }
    }

    if args.stable_runtime_manifest.is_some() && (!args.node && !args.orchestrator) {
        return Err(anyhow::anyhow!(
            "--stable-runtime-manifest requires --node or --orchestrator"
        ));
    }
    if args.stable_worker_manifest.is_some() && (!args.node || args.orchestrator) {
        return Err(anyhow::anyhow!(
            "--stable-worker-manifest requires --node and cannot be used by an orchestrator"
        ));
    }
    #[cfg(not(feature = "stable_executor_live"))]
    if args.stable_runtime_manifest.is_some() {
        return Err(anyhow::anyhow!(
            "--stable-runtime-manifest requires a binary built with --features stable_executor_live"
        ));
    }
    if args.stable_worker_manifest.is_some() {
        if !args.node || args.orchestrator {
            return Err(anyhow::anyhow!(
                "--stable-worker-manifest requires --node and cannot be used by an orchestrator"
            ));
        }
        #[cfg(not(feature = "stable_executor_live"))]
        return Err(anyhow::anyhow!(
            "--stable-worker-manifest requires a binary built with --features stable_executor_live"
        ));
    }
    if args.stable_migration_spec.is_some() && !args.orchestrator {
        return Err(anyhow::anyhow!(
            "--stable-migration-spec requires --orchestrator"
        ));
    }
    if args.stable_migration_spec.is_some() && args.stable_runtime_manifest.is_none() {
        return Err(anyhow::anyhow!(
            "--stable-migration-spec requires --stable-runtime-manifest"
        ));
    }
    #[cfg(not(feature = "stable_executor_live"))]
    if args.stable_worker_manifest.is_some() {
        return Err(anyhow::anyhow!(
            "--stable-worker-manifest requires a binary built with --features stable_executor_live"
        ));
    }

    if let Some(command) = args.command.take() {
        return apply_nested_command(&mut args, command);
    }

    if args.runtime_action.is_some() {
        return handle_runtime_action(&args);
    }

    if args.cluster_control_network.is_some() || args.cluster_control_action.is_some() {
        return handle_cluster_control(&args);
    }

    if args.fetch_network_snapshot.is_some() {
        return handle_fetch_network_snapshot(&args);
    }
    if let Some(values) = args.register_owner_backup.as_deref() {
        return handle_register_owner_backup(values);
    }

    if args.placement_command_json.is_some() {
        return handle_placement_plan(&args);
    }
    if args.placement_apply_command_json.is_some() {
        return handle_remote_placement_apply(&args);
    }

    if args.placement_request_local_json.is_some() {
        return handle_local_placement_request(&args);
    }
    if args.placement_apply_local_json.is_some() {
        return handle_local_placement_apply(&args);
    }
    if args.migration_submit_local_json.is_some() {
        return handle_local_migration_submit(&args);
    }
    if args.migration_transition_local_json.is_some() {
        return handle_local_migration_transition(&args);
    }
    if args.migration_cancel_local_json.is_some() {
        return handle_local_migration_cancel(&args);
    }
    if args.operation_watch_journal.is_some() {
        return handle_operation_watch(&args);
    }
    if args.migration_command_json.is_some() {
        return handle_remote_migration_submit(&args);
    }
    if args.migration_advance_command_json.is_some() {
        return handle_remote_migration_advance(&args);
    }
    if args.migration_cancel_command_json.is_some() {
        return handle_remote_migration_cancel(&args);
    }

    maybe_apply_openmpi_bootstrap(&mut args)?;
    // OpenMPI may infer a local role after initial CLI normalization. Apply
    // the remote-only guard again so an inferred orchestrator/node cannot
    // accidentally start an authenticated local management service.
    normalize_ui_mode(&mut args)?;
    unsafe {
        configure_openmp_runtime_env();
    }
    if !crate::obs::is_silent() {
        let log_path = std::env::var("NM_LOG_PATH").ok();
        if let Some(path) = log_path.as_deref() {
            if !path.is_empty() && path != "off" && path != "none" {
                match crate::obs::init_log_file(std::path::Path::new(path)) {
                    Ok(()) => nm_log!("[logging] file_sink=enabled path={path}"),
                    Err(error) => {
                        nm_err!("[warn][logging] file_sink=disabled path={path} reason={error}")
                    }
                }
            }
        } else {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let path = format!("logs/nm-{}.log", ts);
            match crate::obs::init_session_log_file(std::path::Path::new(&path)) {
                Ok(()) => {
                    nm_log!(
                        "[logging] file_sink=enabled path={} pid={}",
                        path,
                        std::process::id()
                    );
                    nm_log!(
                        "[session] pid={} started_unix_seconds={}",
                        std::process::id(),
                        ts
                    );
                }
                Err(error) => {
                    nm_err!("[warn][logging] file_sink=disabled path={path} reason={error}")
                }
            }
        }
    }

    // Load network configuration. Priority: Config file > CLI arguments > Defaults.
    let mut startup_config_json: Option<String> = None;
    let mut startup_snapshot_json: Option<String> = None;
    let io_contract = load_io_contract_from_path(&args.config);
    let mut net_cfg: NetworkConfig = {
        use std::fs;
        use std::path::Path;
        if Path::new(&args.config).exists() {
            let s = fs::read_to_string(&args.config)?;
            if args.network.is_none() {
                if let Ok(mut snap) = crate::runner::decode_snapshot_with_profile_backfill(&s) {
                    if (args.orchestrator || args.node)
                        && snap.net.deployment.migrate_legacy_import()
                    {
                        let canonical = serde_json::to_string_pretty(&snap)?;
                        persist_imported_network_payload(&args.config, &canonical)?;
                        startup_snapshot_json = Some(canonical);
                    } else {
                        startup_snapshot_json = Some(s);
                    }
                    snap.net
                } else {
                    serde_json::from_str(&s)?
                }
            } else {
                serde_json::from_str(&s)?
            }
        } else {
            NetworkConfig {
                num_sensory_neurons: args.num_sensory_neurons,
                num_hidden_layers: args.num_hidden_layers,
                num_hidden_per_layer_initial: args.num_hidden_per_layer,
                num_output_neurons: args.num_output_neurons,
                growth_enabled: args.growth,
                use_morphology: true,
                aarnn_layer_depth: 5,
                ..NetworkConfig::default()
            }
        }
    };

    if let Some(network_path) = args.network.as_deref() {
        let s = std::fs::read_to_string(network_path)?;
        let mut snap = crate::runner::decode_snapshot_with_profile_backfill(&s)?;
        if snap.net.deployment.migrate_legacy_import() {
            let canonical = serde_json::to_string_pretty(&snap)?;
            persist_imported_network_payload(network_path, &canonical)?;
            startup_snapshot_json = Some(canonical);
        } else {
            startup_snapshot_json = Some(s);
        }
        net_cfg = snap.net;
        if let Some(contract) = io_contract.as_ref() {
            if apply_io_contract(&mut net_cfg, contract) {
                nm_log!(
                    "[info] Applied I/O contract from config {} after loading network snapshot: S={} O={}",
                    args.config,
                    net_cfg.num_sensory_neurons,
                    net_cfg.num_output_neurons
                );
            }
        }
    }

    if args.theta_input {
        net_cfg.theta_rhythm_enabled = true;
    }
    if args.sleep {
        net_cfg.sleep_enabled = true;
    }

    let loaded_from_snapshot = startup_snapshot_json.is_some();

    // AARNN-specific bootstrap defaults are only forced when we are not loading
    // an explicit snapshot payload. Snapshot/config values should remain authoritative.
    if matches!(args.neuron_model, NeuronModel::Aarnn) && !loaded_from_snapshot {
        net_cfg.growth_enabled = true;
        net_cfg.use_morphology = true;
        net_cfg.aarnn_layer_depth = 5;
    }
    resolve_deployment(&mut net_cfg, &args);
    apply_fpaa_cli_overrides(&mut net_cfg, &args)?;
    startup_config_json = serde_json::to_string(&net_cfg).ok();

    let mut remote_workspace_binding: Option<crate::runtime_api::RemoteWorkspaceBinding> = None;
    if let (Some(runtime_url), Some(workspace_id)) = (
        args.runtime_url.as_deref(),
        args.runtime_workspace.as_deref(),
    ) {
        let binding = crate::runtime_api::RemoteWorkspaceBinding {
            base_url: normalize_runtime_url(runtime_url),
            user_id: args.runtime_user.clone(),
            password: args.runtime_password.clone(),
            access_token: runtime_access_token(&args),
            workspace_id: workspace_id.to_string(),
            save_on_exit: args.runtime_save_on_exit,
        };
        let mut client = binding.client()?;
        if args.runtime_create_if_missing {
            if client.workspace_detail(workspace_id).is_err() {
                let _ = client.create_workspace(&WorkspaceCreateRequest {
                    workspace_id: Some(workspace_id.to_string()),
                    name: args.runtime_workspace_name.clone(),
                    config_json: startup_config_json.clone(),
                    snapshot_json: startup_snapshot_json.clone(),
                    neuron_model: Some(args.neuron_model.to_str().to_string()),
                    learning_rule: Some(args.learning.to_str().to_string()),
                    auto_start: Some(false),
                })?;
            }
        }
        let snapshot = client.workspace_snapshot(workspace_id).with_context(|| {
            format!(
                "failed to fetch runtime workspace '{}' from {}",
                workspace_id, binding.base_url
            )
        })?;
        let snap = crate::runner::decode_snapshot_with_profile_backfill(&snapshot.snapshot_json)?;
        net_cfg = snap.net;
        if let Some(contract) = io_contract.as_ref() {
            if apply_io_contract(&mut net_cfg, contract) {
                nm_log!(
                    "[info] Applied I/O contract from config {} after loading runtime workspace snapshot: S={} O={}",
                    args.config,
                    net_cfg.num_sensory_neurons,
                    net_cfg.num_output_neurons
                );
            }
        }
        resolve_deployment(&mut net_cfg, &args);
        apply_fpaa_cli_overrides(&mut net_cfg, &args)?;
        startup_snapshot_json = Some(snapshot.snapshot_json);
        startup_config_json = serde_json::to_string(&net_cfg).ok();
        remote_workspace_binding = Some(binding);
    }

    // A positive I/O contract can change the in-memory config after a snapshot
    // has been loaded. Align the actual matrices and persisted runtime arrays
    // before either the orchestrator advertises or workers import that payload.
    if let Some(snapshot_json) = startup_snapshot_json.as_deref() {
        let neuron_model = match args.neuron_model {
            NeuronModel::Lif => sim::NeuronModel::Lif,
            NeuronModel::Izh => {
                sim::NeuronModel::Izh(IzhikevichParams::from_preset(&args.izh_type, 1.0))
            }
            NeuronModel::Aarnn => sim::NeuronModel::Aarnn,
        };
        let learning = match args.learning {
            LearningRule::Stdp => sim::Learning::Stdp,
            LearningRule::Hebb => sim::Learning::Hebb,
            LearningRule::Oja => sim::Learning::Oja,
            LearningRule::Aarnn => sim::Learning::Aarnn,
        };
        let aligned = align_startup_snapshot_io(snapshot_json, &net_cfg, neuron_model, learning)?;
        if aligned != snapshot_json {
            nm_log!(
                "[info] Startup snapshot I/O aligned before distribution: sensory={} output={}",
                net_cfg.num_sensory_neurons,
                net_cfg.num_output_neurons
            );
            startup_snapshot_json = Some(aligned);
        }
    }

    let fpaa_status = crate::fpaa::startup_probe(&net_cfg.fpaa);
    if args.fpaa_print_status || args.fpaa_status_only {
        print_json_pretty(&fpaa_status)?;
    }
    log_fpaa_status(&fpaa_status);
    if let Some(err) = fpaa_status.unmet_requirement() {
        return Err(anyhow::anyhow!(err));
    }
    if args.fpaa_status_only {
        return Ok(());
    }

    // Initialize tracing/logging if requested via CLI.
    if args.trace {
        nm_log!("[trace] NetworkConfig initialized: {:#?}", net_cfg);
        unsafe {
            std::env::set_var("NM_TRACE", "1");
        }
    }

    // Initialize a shared Tokio runtime for async background tasks.
    // This runtime is reused by UI background tasks to avoid per-task runtimes.
    let mut rt_builder = tokio::runtime::Builder::new_multi_thread();
    rt_builder.enable_all();
    rt_builder.thread_name("nm-tokio");
    if let Some(worker_threads) = configured_tokio_worker_threads() {
        rt_builder.worker_threads(worker_threads);
    }
    crate::affinity::configure_tokio_runtime_affinity(&mut rt_builder, "nm-tokio");
    let rt = rt_builder.build()?;
    let _guard = rt.enter();

    let aer_cfg = {
        let mut cfg = AerIoConfig::default();
        cfg.listen_addr = args.aer_listen.clone();
        cfg.peer_addr = args.aer_peer.clone();
        cfg.sensory_base = args.aer_sensory_base;
        cfg.output_base = args.aer_output_base;
        cfg.max_events = args.aer_max_events;
        cfg.max_packet_bytes = args.aer_max_packet_bytes;
        if cfg.enabled() { Some(cfg) } else { None }
    };

    // Claim the IPC endpoint before distributed startup.  Node initialisation
    // may load a large snapshot or wait for orchestration; Webots uses socket
    // presence as its readiness signal and must be able to connect during that
    // work.  The bound server is transferred into the UI simulation thread.
    #[cfg(all(feature = "ui", feature = "robot_io", unix))]
    let early_ipc_service = if (args.ui || args.headless_ipc) && args.ipc {
        ui::bind_ipc_endpoint(&args.brain_id, &net_cfg, aer_cfg.as_ref())
    } else {
        None
    };

    // A compute node without the embodiment endpoint serves as a follower
    // shard when a neuron-shard group drives the body (`NM_BODY_SHARDS`).
    if args.node && !args.ipc && !args.orchestrator {
        let node_id = args
            .node_id
            .clone()
            .unwrap_or_else(|| args.brain_id.clone());
        neuron_shard::spawn_configured_follower(&node_id);
    }

    // Configure distributed simulation roles (Orchestrator or Compute Node).
    let mut distributed_node = None;
    if args.orchestrator || args.node {
        let distributed_start = std::time::Instant::now();
        nm_err!(
            "[startup] initialising distributed node (role={}, brain={}, snapshot_bytes={})",
            if args.orchestrator {
                "orchestrator"
            } else {
                "node"
            },
            args.brain_id,
            startup_snapshot_json.as_ref().map(String::len).unwrap_or(0)
        );
        distributed_node = Some(rt.block_on(async { start_distributed(&args).await })?);
        nm_err!(
            "[startup] distributed node ready after {:.3}s",
            distributed_start.elapsed().as_secs_f64()
        );
        if args.orchestrator {
            if let Some(node) = distributed_node.clone() {
                let default_playing = distributed_autostart_enabled();
                // Placement rebalancing parses (and may re-serialise) a held
                // snapshot while it owns the cluster state lock. A multi-GB
                // snapshot (the 20,048-neuron FAFB import is 2.7 GB) blocked
                // node registration for minutes, so placement never
                // completed. Nodes preload large snapshots from the local
                // file instead (NM_PRELOAD_NODE_NETWORK, on by default), so
                // unless NM_DISTRIBUTE_STARTUP_SNAPSHOT says otherwise the
                // orchestrator holds only snapshots up to
                // LARGE_STARTUP_SNAPSHOT_BYTES.
                let nodes_preload = std::env::var("NM_PRELOAD_NODE_NETWORK")
                    .ok()
                    .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
                    .unwrap_or(true);
                let distribute_startup_snapshot = distribute_startup_snapshot_setting();
                let hold_policy = crate::distributed::StartupHoldPolicy {
                    distribute: distribute_startup_snapshot,
                    nodes_preload,
                    large_bytes: LARGE_STARTUP_SNAPSHOT_BYTES,
                };
                let (build_context, startup_jobs) = plan_orchestrator_startup_networks(
                    &args,
                    &net_cfg,
                    startup_config_json.as_deref(),
                    startup_snapshot_json.as_deref(),
                    hold_policy,
                )?;
                let registration = crate::distributed::StartupRegistration {
                    current_dt: args.dt_ms,
                    playing: default_playing,
                    distribute: distribute_startup_snapshot,
                    retry: crate::distributed::StartupRetryPolicy::default(),
                };
                // Malformed JSON stops the start; a bad entry is ignored
                // with an [alert].
                let layer_pins = crate::distributed::LayerPins::from_env()
                    .map_err(|error| anyhow::anyhow!(error))?;
                let force_restores = crate::central_backup::ForceRestores::from_env()
                    .map_err(|error| anyhow::anyhow!(error))?;
                rt.block_on(async move {
                    // A retired network (a tombstone in the owner backups)
                    // is built only as a new release: a spec declaring a
                    // source other than the retired generation's. Its old
                    // directory is then moved aside; any other spec for it
                    // is dropped, loudly.
                    let release_specs = startup_jobs
                        .iter()
                        .map(|job| (job.network_id().to_owned(), job.release_identity()))
                        .collect::<std::collections::BTreeMap<_, _>>();
                    let still_retired = node.resolve_retired_startup_networks(&release_specs).await;
                    let startup_jobs = startup_jobs
                        .into_iter()
                        .filter(|job| !still_retired.contains(job.network_id()))
                        .collect::<Vec<_>>();
                    let startup_ids = startup_jobs
                        .iter()
                        .map(|job| job.network_id().to_owned())
                        .collect::<std::collections::BTreeSet<_>>();
                    let store_view = {
                        let state = node.state.read().await;
                        state
                            .owner_backups
                            .as_ref()
                            .map(|store| (store.config.root.clone(), store.catalogs.clone()))
                    };
                    if store_view.is_none() && !force_restores.networks.is_empty() {
                        nm_err!(
                            "[alert] {} needs the owner backups (NM_OWNER_BACKUP_DIR); ignored",
                            crate::central_backup::FORCE_RESTORE_ENV
                        );
                    }
                    // Networks with forced restores register once those are
                    // installed; the others never wait for them. Imports
                    // are digested (and copied when they are not on the
                    // store's filesystem) off the cluster lock: a multi-GB
                    // file read under it stalled every heartbeat (12 Dec
                    // 2026).
                    let forced = store_view
                        .as_ref()
                        .map(|_| {
                            force_restores
                                .networks
                                .keys()
                                .cloned()
                                .collect::<std::collections::BTreeSet<_>>()
                        })
                        .unwrap_or_default();
                    let forced_elsewhere = forced
                        .difference(&startup_ids)
                        .cloned()
                        .collect::<std::collections::BTreeSet<_>>();
                    // From here every startup network is registered, placed
                    // and sent as soon as its own preparation is done: the
                    // shared brain never waits while a 330 MB fly is read
                    // (it waited 28 s behind two of them, 15 Dec 2026).
                    node.begin_startup_registration(&startup_ids, &forced_elsewhere, layer_pins)
                        .await;
                    let (restores_installed, restores_gate) = tokio::sync::watch::channel(false);
                    let restores = store_view
                        .filter(|_| !forced.is_empty())
                        .map(|(root, catalogs)| {
                            let node = node.clone();
                            let known = startup_ids.clone();
                            tokio::spawn(async move {
                                let prepared = tokio::task::spawn_blocking(move || {
                                    crate::central_backup::prepare_force_restores(
                                        &root,
                                        &catalogs,
                                        &known,
                                        force_restores,
                                    )
                                })
                                .await
                                .unwrap_or_else(|error| {
                                    nm_err!(
                                        "[alert] {}: not prepared ({}); ignored",
                                        crate::central_backup::FORCE_RESTORE_ENV,
                                        error
                                    );
                                    Default::default()
                                });
                                let catalog_writes = {
                                    let mut state = node.state.write().await;
                                    let writes = state.owner_backups.as_mut().map_or_else(
                                        Vec::new,
                                        |store| {
                                            store.install_force_restores(
                                                prepared,
                                                std::time::SystemTime::now()
                                                    .duration_since(std::time::UNIX_EPOCH)
                                                    .map_or(0, |elapsed| {
                                                        elapsed.as_millis() as u64
                                                    }),
                                            )
                                        },
                                    );
                                    for network_id in &forced_elsewhere {
                                        state.startup_pending.remove(network_id);
                                    }
                                    // The restore points just installed name
                                    // the nodes placement waits for.
                                    state.refresh_placement_settle();
                                    writes
                                };
                                let written = tokio::task::spawn_blocking(move || {
                                    for write in catalog_writes {
                                        if let Err(error) = write.write() {
                                            nm_err!("[alert] Owner backups: {}", error);
                                        }
                                    }
                                })
                                .await;
                                if let Err(error) = written {
                                    nm_err!(
                                        "[alert] Owner backups: the forced restores' catalogs were not written ({})",
                                        error
                                    );
                                }
                                // Only now are the forced networks built:
                                // their restore points are read from the
                                // catalogs just written, never while they
                                // are written.
                                let _ = restores_installed.send(true);
                                // Networks restored here that no startup
                                // spec names register from their workers'
                                // reports, and are placed from now on.
                                node.rebalance_networks().await;
                            })
                        });
                    if let Some(restores) = restores {
                        tokio::spawn(async move {
                            if let Err(error) = restores.await {
                                nm_err!(
                                    "[alert] {}: installing the forced restores ended abnormally ({})",
                                    crate::central_backup::FORCE_RESTORE_ENV,
                                    error
                                );
                            }
                        });
                    }
                    // Shadow feeds (off unless configured), installed before
                    // any startup network is built: a route copies nothing
                    // until both of its networks are registered and is
                    // checked when the last of them registers, so no feed and
                    // no registered network waits for another's build.
                    node.install_shadow_feeds_from_env().await;
                    // Each startup network is read and prepared on a thread
                    // of its own (within the startup memory budget: a small
                    // one never waits), then registered under a brief lock
                    // and placed. One that failed is built again in the
                    // background while the others run: with backoff when its
                    // files could not be read, once they change when what it
                    // read does not build.
                    let budget = crate::distributed::StartupPrepareBudget::new(
                        crate::distributed::startup_prepare_budget_mb(),
                    );
                    let (outcomes, mut outcome) = tokio::sync::mpsc::unbounded_channel();
                    for job in startup_jobs {
                        let network_id = job.network_id().to_owned();
                        let gate = forced
                            .contains(&network_id)
                            .then(|| restores_gate.clone());
                        let node = node.clone();
                        let build_context = std::sync::Arc::clone(&build_context);
                        let budget = std::sync::Arc::clone(&budget);
                        let prepare: crate::distributed::StartupPrepareFn =
                            std::sync::Arc::new(move || {
                                let (network, permit) = build_orchestrator_startup_network(
                                    &build_context,
                                    &job,
                                    &budget,
                                )?;
                                let prepared = crate::distributed::prepare_startup_network(
                                    network,
                                    build_context.hold_policy,
                                );
                                drop(permit);
                                Ok(prepared)
                            });
                        let task_id = network_id.clone();
                        let task = tokio::spawn(async move {
                            node.run_startup_network(network_id, registration, gate, prepare)
                                .await
                        });
                        let outcomes = outcomes.clone();
                        tokio::spawn(async move {
                            let _ = outcomes.send((task_id, task.await));
                        });
                    }
                    drop(outcomes);
                    // The start goes on (the shutdown handler, the UI) once
                    // one startup network is registered or being built
                    // again; the others go on in the background, each placed
                    // when its own build is done, and the summary is logged
                    // when every first build is done. A start where every
                    // network failed for good stops, as it always did.
                    let (decided, decision) = tokio::sync::oneshot::channel::<Result<(), usize>>();
                    tokio::spawn(async move {
                        let mut decided = Some(decided);
                        let mut registered = 0;
                        let mut retrying = 0;
                        let mut failed = 0;
                        while let Some((network_id, task)) = outcome.recv().await {
                            match task {
                                Ok(crate::distributed::StartupOutcome::Registered) => {
                                    registered += 1
                                }
                                Ok(crate::distributed::StartupOutcome::Retrying) => retrying += 1,
                                Ok(crate::distributed::StartupOutcome::Failed(_)) => failed += 1,
                                Err(error) => {
                                    failed += 1;
                                    nm_err!(
                                        "[alert] Startup network {}: its startup task ended abnormally ({}); it stays pending, never registered with defaults",
                                        network_id,
                                        error
                                    );
                                }
                            }
                            if registered + retrying > 0
                                && let Some(decided) = decided.take()
                            {
                                let _ = decided.send(Ok(()));
                            }
                        }
                        nm_log!(
                            "[startup] Startup networks: {} registered, {} built again in the background, {} failed",
                            registered,
                            retrying,
                            failed
                        );
                        if let Some(decided) = decided.take() {
                            let _ = decided.send(Err(failed));
                        }
                    });
                    match decision.await {
                        Ok(Ok(())) => {}
                        // No startup network registered nor being built
                        // again: stop, as a failed start always did. One that
                        // failed beside others was said with an [alert]; they
                        // go on.
                        Ok(Err(failed)) => anyhow::bail!(
                            "no startup network could be registered ({} failed; see the [alert]s above)",
                            failed
                        ),
                        Err(_) => anyhow::bail!("the startup networks' outcomes were lost"),
                    }
                    anyhow::Ok(())
                })?;
            }
        }
    }

    let ga_search_enabled = args.ga_search || args.auto_ga;

    // Interactive Mode: Launch the real-time visualization interface.
    // This branches away from the standard batch execution path.
    #[cfg(feature = "ui")]
    if args.headless_ipc {
        return ui::launch_headless_ipc(
            net_cfg,
            args.brain_id.clone(),
            args.ipc,
            #[cfg(all(feature = "ui", feature = "robot_io", unix))]
            early_ipc_service,
            distributed_node,
            args.ui_remote_only,
            startup_snapshot_json,
            remote_workspace_binding,
            aer_cfg.clone(),
            configured_orchestrator_endpoints(&args),
            args.orchestrator_bearer_token.clone(),
            rt.handle().clone(),
        );
    }

    #[cfg(feature = "ui")]
    if args.ui {
        let mut net_cfg = net_cfg; // Re-use or reload config for UI consistency
        if (matches!(args.neuron_model, NeuronModel::Aarnn)
            || matches!(args.learning, LearningRule::Aarnn))
            && startup_snapshot_json.is_none()
        {
            net_cfg.growth_enabled = true;
            net_cfg.use_morphology = true;
            net_cfg.aarnn_layer_depth = 5;
        }
        return ui::launch_ui(
            net_cfg,
            args.brain_id.clone(),
            args.ipc,
            #[cfg(all(feature = "ui", feature = "robot_io", unix))]
            early_ipc_service,
            distributed_node,
            args.ui_remote_only,
            startup_snapshot_json,
            remote_workspace_binding,
            aer_cfg.clone(),
            configured_orchestrator_endpoints(&args),
            args.orchestrator_bearer_token.clone(),
            rt.handle().clone(),
        );
    }
    #[cfg(not(feature = "ui"))]
    if args.ui {
        nm_err!(
            "UI requested, but the binary was built without `--features ui`. Falling back to batch mode."
        );
    }
    let mut rng = StdRng::seed_from_u64(args.seed);

    // Initialize neuron and learning parameters with their respective defaults.
    let mut lif = LIFParams::default();
    lif.dt = args.dt_ms;
    let stdp = STDPParams::default();
    let izh = IzhikevichParams::from_preset(&args.izh_type, lif.dt);

    // Step 1: Network Construction
    // Instantiate the neural network based on the configuration (layers, connectivity).
    let built = network::build_network(&net_cfg, &mut rng);

    // Step 2: Input Generation
    // Create sensory spike trains to drive the sensory layer.
    let use_theta_input = args.theta_input || net_cfg.theta_rhythm_enabled;
    let (sensory_spikes, _pattern_id, _thirds) = if use_theta_input {
        sim::theta_input_patterns(
            args.simulation_time_ms,
            net_cfg.num_sensory_neurons,
            lif.dt,
            net_cfg.theta_rhythm_hz,
            net_cfg.theta_rhythm_duty,
            net_cfg.theta_rhythm_phase_jitter,
        )
    } else {
        sim::poisson_input_patterns(
            args.simulation_time_ms,
            net_cfg.num_sensory_neurons,
            lif.dt,
            &mut rng,
        )
    };

    // Step 3: Simulation Selection
    // Choose the appropriate neuron and learning models for the execution.
    let neuron_model = match args.neuron_model {
        NeuronModel::Lif => sim::NeuronModel::Lif,
        NeuronModel::Izh => sim::NeuronModel::Izh(izh),
        NeuronModel::Aarnn => sim::NeuronModel::Aarnn,
    };
    let mut learning = match args.learning {
        LearningRule::Stdp => sim::Learning::Stdp,
        LearningRule::Hebb => sim::Learning::Hebb,
        LearningRule::Oja => sim::Learning::Oja,
        LearningRule::Aarnn => sim::Learning::Aarnn,
    };
    if matches!(args.neuron_model, NeuronModel::Aarnn) {
        learning = sim::Learning::Aarnn;
    }

    // Branch to real-time continuous mode if requested.
    if args.continuous {
        return run_continuous(
            net_cfg,
            lif,
            stdp,
            neuron_model,
            learning,
            args.seed,
            aer_cfg,
        );
    }

    if ga_search_enabled && (args.orchestrator || args.node) {
        // Run GA search in background for distributed nodes/orchestrators
        let net_cfg_clone = net_cfg.clone();
        let seed = args.seed;
        let sim_time = args.simulation_time_ms;
        let dist_node_clone = distributed_node.clone();
        let rt_handle = rt.handle().clone();
        std::thread::spawn(move || {
            // Keep GA controller thread unpinned so worker budgeting and child pools
            // can see/use the full CPU set.
            if let Err(e) = run_ga_search(net_cfg_clone, seed, sim_time, dist_node_clone, rt_handle)
            {
                nm_err!("[error] Background GA search failed: {}", e);
            }
        });
    } else if ga_search_enabled {
        return run_ga_search(
            net_cfg,
            args.seed,
            args.simulation_time_ms,
            distributed_node,
            rt.handle().clone(),
        );
    }

    // Distributed nodes are driven over gRPC until a shutdown signal. They
    // then exit once the simulation supervisor has drained its workers and
    // autosaves, instead of idling until the service manager's SIGKILL.
    if args.orchestrator || args.node {
        rt.block_on(wait_for_distributed_exit());
        crate::obs::flush_log();
        std::process::exit(0);
    }

    // Step 4: Batch Simulation Execution
    // Perform the time-stepping simulation of the SNN.
    let sim_out = match sim::run_snn(
        args.simulation_time_ms,
        &lif,
        &stdp,
        &net_cfg,
        built,
        &sensory_spikes,
        neuron_model,
        learning,
    ) {
        Ok(sim_out) => sim_out,
        Err(msg) => {
            return Err(anyhow::anyhow!(
                "this network cannot run in batch mode: {msg}"
            ));
        }
    };

    // Step 5: Post-Simulation Analysis and Reporting
    let total_h_spikes: usize = sim_out
        .spikes_h
        .iter()
        .map(|s| s.iter().filter(|&&x| x != 0).count())
        .sum();
    let total_o_spikes: usize = sim_out.spikes_o.iter().filter(|&&x| x != 0).count();
    nm_log!(
        "[info] Simulation complete. Total spikes: hidden={}, output={}",
        total_h_spikes,
        total_o_spikes
    );

    nm_log!("[summary] Hidden layer neuron counts:");
    for (l, spikes) in sim_out.spikes_h.iter().enumerate() {
        let n = spikes.shape()[1];
        nm_log!("[summary]   Layer {}: {} neurons", l + 1, n);
    }
    nm_log!(
        "[summary] Output layer neuron count: {}",
        sim_out.spikes_o.shape()[1]
    );
    let mature_interneurons = sim_out
        .spikes_h
        .iter()
        .map(|layer| layer.shape()[1] as u64)
        .sum::<u64>();
    let ratio_view = net_cfg.growth_io_ratio_policy.view(
        mature_interneurons,
        net_cfg.num_sensory_neurons as u64,
        sim_out.spikes_o.shape()[1] as u64,
        net_cfg.io_channels_are_biological,
    );
    nm_log!(
        "[summary] Morphological I/O ratio profile: {}",
        ratio_view.profile
    );
    nm_log!(
        "[summary] Morphological I/O ratio: {}; {}",
        ratio_view.sensory_ratio_text(),
        ratio_view.motor_ratio_text()
    );
    nm_log!(
        "[summary] Morphological I/O populations: {}",
        ratio_view.population_text()
    );
    if !ratio_view.io_channels_are_biological {
        nm_log!(
            "[summary] Morphological I/O admission: external adapter/readout mapping (biological I/O admission disabled)"
        );
    }

    let w = &sim_out.weights;
    let count_nonzero =
        |arr: &ndarray::Array2<f64>| arr.iter().filter(|&&x| x.abs() > 1e-8).count();
    nm_log!("[summary] Connections:");
    nm_log!("[summary]   Sensory -> H1: {}", count_nonzero(&w.w_in));
    for (l, m) in w.w_hh_fwd.iter().enumerate() {
        nm_log!(
            "[summary]   H{} -> H{} (fwd): {}",
            l + 1,
            l + 2,
            count_nonzero(m)
        );
    }
    for (l, m) in w.w_hh_bwd.iter().enumerate() {
        nm_log!(
            "[summary]   H{} <- H{} (bwd): {}",
            l + 1,
            l + 2,
            count_nonzero(m)
        );
    }
    nm_log!("[summary]   H_last -> Output: {}", count_nonzero(&w.w_out));
    nm_log!(
        "[summary] Longterm connections: {} / {} ({:.2}%)",
        sim_out.longterm_conn,
        sim_out.total_conn,
        if sim_out.total_conn > 0 {
            100.0 * (sim_out.longterm_conn as f64) / (sim_out.total_conn as f64)
        } else {
            0.0
        }
    );

    // Step 6: Visualization
    // Export simulation results as various graphical diagrams.
    #[cfg(feature = "viz")]
    {
        viz::draw_network_diagram(
            "neuromorphic_network_diagram.png",
            &net_cfg,
            &sim_out.weights,
        )?;
        viz::draw_spike_raster(
            "spike_raster.png",
            &sim_out.spikes_h,
            &sim_out.spikes_o,
            lif.dt,
        )?;
        viz::draw_weight_histograms("weight_histograms.png", &sim_out.weights, false)?;
        viz::draw_weight_histograms("weight_histograms_output.png", &sim_out.weights, true)?;
        viz::draw_final_weighted_network("final_weighted_network.png", &net_cfg, &sim_out.weights)?;

        nm_log!(
            "Files generated:\n - neuromorphic_network_diagram.png\n - spike_raster.png\n - weight_histograms.png\n - final_weighted_network.png\n - weight_histograms_output.png"
        );
    }
    Ok(())
}

fn run_ga_search(
    base_cfg: NetworkConfig,
    seed: u64,
    sim_time_ms: f64,
    dist_node: Option<distributed::DistributedNode>,
    rt: tokio::runtime::Handle,
) -> anyhow::Result<()> {
    use crate::ga::{GARampController, GASearch, Individual};
    crate::ga::ga_mark_dirty();
    crate::ga::ga_set_stall_timeout_secs(base_cfg.ga_stall_timeout_secs);
    let mut rng = StdRng::seed_from_u64(seed);
    let pop_size = 20;
    let n_gen = 50;
    let _mutation_rate = 0.2;
    let n_elite = 2;

    let mut ga = GASearch::new(
        pop_size.max(1),
        &base_cfg,
        &mut rng,
        dist_node.clone(),
        false,
        Vec::new(),
    );
    let mut ramp = GARampController::new(pop_size.max(1), sim_time_ms);

    // Load existing leaderboard to pick up where we left off
    if let Err(e) = ga.load_leaderboard("leaderboard.json") {
        if std::path::Path::new("leaderboard.json").exists() {
            nm_err!("[warn] Failed to load leaderboard: {}", e);
        }
    } else if !ga.leaderboard.is_empty() {
        nm_log!(
            "[info] Loaded leaderboard with {} entries. Seeding population.",
            ga.leaderboard.len()
        );
        // Seed first individual with the best from leaderboard
        ga.population[0] = ga.leaderboard[0].clone();
    }

    let (status_tx, _status_rx) = std::sync::mpsc::channel();

    for gen_iter in 0..n_gen {
        nm_log!("\n=== Generation {}/{} ===", gen_iter + 1, n_gen);
        let gen_seed = rng.random::<u64>();
        let plan = ramp.generation_plan();
        crate::ga::ga_set_ramp_runtime(&plan, gen_iter);
        GARampController::apply_plan_overrides(&plan);
        ga.resize_population(plan.population_size, &base_cfg, &mut rng);
        rt.block_on(ga.evaluate_population(plan.sim_time_ms, gen_seed, &status_tx));
        ramp.note_generation_result(crate::ga::ga_abort_reason().is_none());

        // Pull best results from cluster if we are the orchestrator
        if let Some(dist) = &dist_node {
            let state = rt.block_on(async { dist.state.read().await });
            if state.is_orchestrator {
                for (node_id, node_status) in &state.nodes {
                    if let Some(res) = &node_status.resources {
                        if !res.ga_best_config_json.is_empty() && res.ga_best_fitness > 0.0 {
                            if let Ok(config) = serde_json::from_str(&res.ga_best_config_json) {
                                nm_log!(
                                    "[info] Incorporating best config from node {}: fitness {:.4}",
                                    node_id,
                                    res.ga_best_fitness
                                );
                                ga.add_to_leaderboard(Individual::new(config, res.ga_best_fitness));
                            }
                        }
                    }
                }
            }

            // Update local state for reporting back to orchestrator (if we are a node)
            let mut state_mut = rt.block_on(async { dist.state.write().await });
            state_mut.ga_running = true;
            state_mut.ga_generation = (gen_iter + 1) as u32;
            state_mut.ga_best_fitness = ga.best_fitness;
            if let Some(best) = &ga.best_config {
                state_mut.ga_best_config_json = serde_json::to_string(best).unwrap_or_default();
            }
        }

        // Sort and print results
        ga.population.sort_by(|a, b| {
            b.fitness
                .partial_cmp(&a.fitness)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (i, ind) in ga.population.iter().enumerate().take(5) {
            nm_log!(
                "  [{}] Fitness: {:.4} (p_in: {:.2}, p_hidden: {:.2}, p_out: {:.2})",
                i + 1,
                ind.fitness,
                ind.config.p_in,
                ind.config.p_hidden,
                ind.config.p_out
            );
        }

        if gen_iter < n_gen - 1 {
            if !crate::ga::ga_wait_for_generation_headroom() {
                break;
            }
            if crate::ga::ga_abort_reason().is_none() {
                // Main CLI search uses DK bias by default
                ga.evolve(n_elite, true, &mut rng);
            }
            // Optionally seed with best from leaderboard if evolved population is weak
            if !ga.leaderboard.is_empty() && ga.population[0].fitness < ga.leaderboard[0].fitness {
                ga.population[n_elite] = ga.leaderboard[0].clone();
            }
        }

        // Save leaderboard after each generation
        let _ = ga.save_leaderboard("leaderboard.json");
    }

    if let Some(best) = &ga.best_config {
        nm_log!("\n=== Search Complete ===");
        nm_log!("Best Fitness: {:.4}", ga.best_fitness);
        nm_log!("Best Params: {:#?}", best);

        // Save best config
        let s = serde_json::to_string_pretty(best)?;
        std::fs::write("best_config_ga.json", s)?;
        nm_log!("Best configuration saved to best_config_ga.json");
        let _ = ga.save_leaderboard("leaderboard.json");
    }
    crate::ga::ga_clear_eval_limits_override();
    crate::ga::ga_set_worker_limit_override(None);
    crate::ga::ga_mark_clean();

    Ok(())
}

/// Executes the simulation in an infinite loop, providing a real-time data stream.
///
/// This function is used by the UI and interactive modes to maintain a persistent
/// simulation state that can be observed and modified on-the-fly.
static CONT_ABORT: AtomicBool = AtomicBool::new(false);

fn run_continuous(
    net_cfg: NetworkConfig,
    lif: LIFParams,
    stdp: STDPParams,
    neuron_model: sim::NeuronModel,
    learning: sim::Learning,
    seed: u64,
    aer_cfg: Option<AerIoConfig>,
) -> anyhow::Result<()> {
    let mut runner = Runner::try_new(lif, stdp, net_cfg, neuron_model, learning)?;
    if let Some(note) = crate::fpaa_link::attach_from_env(&mut runner) {
        eprintln!("{note}");
    }
    let mut rng = StdRng::seed_from_u64(seed);
    let mut aer_link = aer_cfg.and_then(|cfg| AerLink::bind(cfg).ok());

    // Monitoring heuristics (defaults). Could be made configurable via CLI/env.
    let monitor_h = MonitorHeuristics::default();

    let mut avg_step_time_ms = 0.0;
    // Aim for ~10ms calculation time per step to leave room for system responsiveness
    let target_step_time_ms = 10.0;

    nm_log!("[info] Starting continuous simulation. Press Ctrl+C to stop.");
    nm_log!("[info] Initial dt: {:.3}ms", runner.lif.dt);

    let mut last_report = std::time::Instant::now();
    let mut total_hidden_spikes = 0;
    let mut total_output_spikes = 0;
    let mut steps_since_report = 0;

    loop {
        // Thermal guard: if the system is hot, wait until it cools.
        let waited = monitor::thermal_wait_blocking("continuous", &monitor_h, &CONT_ABORT);
        if waited.as_millis() > 0 {
            nm_log!(
                "[info] Continuous run paused for cooling: {}ms",
                waited.as_millis()
            );
        }

        observe_time!("run_continuous/step");
        let step_start = std::time::Instant::now();

        if let Some(link) = aer_link.as_mut() {
            link.poll();
        }

        // Generate continuous Poisson spikes
        let mut spikes = vec![0i8; runner.net.num_sensory_neurons];
        let base_rate = 200.0; // Hz (increased for profiling)
        let p = base_rate * runner.lif.dt / 1000.0;
        for s in &mut spikes {
            if rng.random::<f64>() < p {
                *s = 1;
            }
        }

        if let Some(link) = aer_link.as_mut() {
            let start_us = (runner.t_ms * 1000.0) as u64;
            let end_us = ((runner.t_ms + runner.lif.dt) * 1000.0) as u64;
            let aer_spikes = link.sensory_spikes(start_us, end_us, spikes.len());
            for (dst, src) in spikes.iter_mut().zip(aer_spikes.iter()) {
                if *src != 0 {
                    *dst = 1;
                }
            }
        }

        let out = runner.step(Some(&spikes));
        if let Some(link) = aer_link.as_mut() {
            let ts_us = (runner.t_ms * 1000.0) as u64;
            if let Some(out_spikes) = out.spk_o.as_slice() {
                link.send_output_spikes(ts_us, out_spikes);
            }
        }

        total_hidden_spikes += out
            .spk_h
            .iter()
            .map(|s| s.iter().filter(|&&x| x != 0).count())
            .sum::<usize>();
        total_output_spikes += out.spk_o.iter().filter(|&&x| x != 0).count();
        steps_since_report += 1;

        let step_elapsed = step_start.elapsed().as_secs_f32() * 1000.0;
        if avg_step_time_ms == 0.0 {
            avg_step_time_ms = step_elapsed;
        } else {
            avg_step_time_ms = 0.95 * avg_step_time_ms + 0.05 * step_elapsed;
        }

        // Auto-adjust dt primarily based on compute cost and lightly with resource pressure
        let current_dt = runner.lif.dt;
        if avg_step_time_ms > target_step_time_ms * 1.1 {
            // Simulation is too heavy, increase dt (coarser but faster)
            runner.set_dt((current_dt * 1.05).min(10.0));
        } else if avg_step_time_ms < target_step_time_ms * 0.9 {
            // Simulation is light, decrease dt (finer precision)
            runner.set_dt((current_dt * 0.95).max(0.01));
        }
        // Light-touch resource backoff
        let snap = monitor::get_safety_snapshot(None);
        let dt_now = runner.lif.dt;
        if let Some(free) = snap.mem_free_mb {
            if free < monitor_h.mem_free_min_mb {
                runner.set_dt((dt_now * 1.05).min(10.0));
            }
        }
        if let Some(rss) = snap.proc_rss_mb {
            if rss >= monitor_h.mem_rss_warn_mb {
                runner.set_dt((dt_now * 1.02).min(10.0));
            }
        }
        if let Some(temp) = snap.temp_c {
            if temp >= monitor_h.temp_warn_c {
                // System is warm, reduce calculation frequency
                runner.set_dt((dt_now * 1.05).min(10.0));
            }
        }

        if last_report.elapsed().as_secs() >= 1 {
            let snap = monitor::get_safety_snapshot(None);
            let sim_time = runner.t_ms;
            let temp_s = snap
                .temp_c
                .map(|v| format!("{:.0}C", v))
                .unwrap_or_else(|| "-".into());
            let free_s = snap
                .mem_free_mb
                .map(|v| format!("{}MB", v))
                .unwrap_or_else(|| "-".into());
            nm_log!(
                "[info] t={:.2}ms, dt={:.3}ms, avg_calc={:.2}ms, steps/s={}, spikes: H={}, O={}, temp={}, free_mem={}",
                sim_time,
                runner.lif.dt,
                avg_step_time_ms,
                steps_since_report,
                total_hidden_spikes,
                total_output_spikes,
                temp_s,
                free_s
            );
            last_report = std::time::Instant::now();
            steps_since_report = 0;
        }

        // Optional: brief yield if it's too fast, though "shortest interval" implies max speed
        if step_elapsed < 0.1 {
            std::thread::yield_now();
        }
    }
}

#[cfg(feature = "stable_executor_live")]
async fn open_stable_runtime_manifest(
    path: String,
    network_id: String,
) -> anyhow::Result<crate::managed_stable_executor::ManagedStableExecutor> {
    tokio::task::spawn_blocking(move || {
        let manifest = crate::stable_runtime_bootstrap::StableRuntimeBootstrapManifest::load(&path)
            .map_err(|error| {
                anyhow::anyhow!("failed to load stable runtime manifest {path}: {error}")
            })?;
        let bootstrap = manifest.open_for_network(&network_id).map_err(|error| {
            anyhow::anyhow!("failed to open stable runtime manifest {path}: {error}")
        })?;
        Ok(bootstrap.runtime)
    })
    .await
    .map_err(|error| anyhow::anyhow!("stable runtime bootstrap task failed: {error}"))?
}

#[cfg(feature = "stable_executor_live")]
async fn open_stable_worker_manifest(
    path: String,
    expected_node_id: String,
) -> anyhow::Result<crate::stable_runtime_bootstrap::StablePartialWorkerBootstrap> {
    tokio::task::spawn_blocking(move || {
        let manifest =
            crate::stable_runtime_bootstrap::StablePartialWorkerBootstrapManifest::load(&path)
                .map_err(|error| {
                    anyhow::anyhow!("failed to load stable worker manifest {path}: {error}")
                })?;
        if manifest.node_id != expected_node_id {
            return Err(anyhow::anyhow!(
                "stable worker manifest node {} does not match local node {}",
                manifest.node_id,
                expected_node_id
            ));
        }
        manifest.open().map_err(|error| {
            anyhow::anyhow!("failed to open stable worker manifest {path}: {error}")
        })
    })
    .await
    .map_err(|error| anyhow::anyhow!("stable worker bootstrap task failed: {error}"))?
}

/// Register the source runtime's migration executor from a deployment-owned
/// manifest.  Filesystem parsing and authority/registry opening happen on a
/// blocking worker; the async startup path only installs the already-validated
/// executor in the node-owned registry.
#[cfg(all(feature = "stable_executor_live", feature = "management_v1"))]
async fn register_deployment_migration_executor(
    node: crate::distributed::DistributedNode,
    network_id: String,
    path: String,
) -> anyhow::Result<()> {
    let (manifest_network_id, settings) = tokio::task::spawn_blocking(move || {
        let manifest = crate::migration_executor::StableMigrationDeploymentManifest::load(&path)
            .map_err(|error| {
                anyhow::anyhow!("failed to load stable migration spec {path}: {error}")
            })?;
        if manifest.network_id != network_id {
            return Err(anyhow::anyhow!(
                "stable migration spec network {} does not match startup network {}",
                manifest.network_id,
                network_id
            ));
        }
        let manifest_network_id = manifest.network_id.clone();
        let settings = manifest.into_settings().map_err(|error| {
            anyhow::anyhow!("failed to construct stable migration settings: {error}")
        })?;
        Ok::<_, anyhow::Error>((manifest_network_id, settings))
    })
    .await
    .map_err(|error| anyhow::anyhow!("stable migration manifest task failed: {error}"))??;

    let brain_id = node
        .register_stable_network_migration_executor(&manifest_network_id, settings)
        .await
        .map_err(|error| {
            anyhow::anyhow!("stable migration executor registration failed: {error}")
        })?;
    nm_log!(
        "[startup] registered stable migration executor for network {} and brain {}",
        manifest_network_id,
        brain_id
    );
    Ok(())
}

/// Start the opt-in live placement reconciler. The input is a deployment
/// controlled stable runtime catalogue; it is never assembled from discovery
/// or the legacy Runner. Each reconcile persists the placement before any
/// worker command is queued, and every per-node command remains independently
/// retryable after an orchestrator restart.
#[cfg(all(feature = "stable_executor_live", feature = "management_v1"))]
async fn start_automatic_placement_loop(
    node: crate::distributed::DistributedNode,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> anyhow::Result<()> {
    let enabled = std::env::var("NM_AUTOMATIC_PLACEMENT_ENABLED")
        .ok()
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false);
    let Some(spec_path) = std::env::var("NM_AUTOMATIC_PLACEMENT_SPEC")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    else {
        return Ok(());
    };
    if !enabled {
        nm_log!(
            "[placement] automatic placement spec is configured but disabled; set NM_AUTOMATIC_PLACEMENT_ENABLED=1 to opt in"
        );
        return Ok(());
    }
    let spec = crate::placement_automation::PlacementAutomationSpec::load(&spec_path)
        .map_err(|error| anyhow::anyhow!("automatic placement spec is invalid: {error}"))?;
    let registry_root = std::env::var("NM_PLACEMENT_REGISTRY_DIR").map_err(|_| {
        anyhow::anyhow!("NM_PLACEMENT_REGISTRY_DIR is required for automatic placement")
    })?;
    let registry_path = std::path::PathBuf::from(registry_root)
        .join(format!("brain-{}.json", spec.runtime.brain_id.raw()));
    let policy = crate::placement_controller::AutomaticPlacementPolicy::default();
    let coordinator = crate::placement_automation::PlacementAutomationCoordinator::open(
        spec,
        registry_path,
        policy,
    )
    .map_err(|error| anyhow::anyhow!("automatic placement coordinator failed to open: {error}"))?;
    let coordinator = std::sync::Arc::new(std::sync::Mutex::new(coordinator));
    let network_id = coordinator
        .lock()
        .map_err(|_| anyhow::anyhow!("automatic placement coordinator lock poisoned"))?
        .spec()
        .network_id
        .clone();
    let profile = {
        let guard = coordinator
            .lock()
            .map_err(|_| anyhow::anyhow!("automatic placement coordinator lock poisoned"))?;
        let mut profiles = guard
            .spec()
            .demands
            .iter()
            .map(|demand| demand.required_numerical_profile.clone())
            .collect::<std::collections::BTreeSet<_>>();
        if profiles.len() != 1 {
            return Err(anyhow::anyhow!(
                "automatic placement requires one deterministic numerical profile per runtime"
            ));
        }
        profiles
            .into_iter()
            .next()
            .expect("one profile was checked")
    };
    let interval_ms = std::env::var("NM_AUTOMATIC_PLACEMENT_INTERVAL_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(5_000)
        .clamp(250, 60_000);
    nm_log!(
        "[placement] automatic reconciler enabled for network {} with {}ms interval",
        network_id,
        interval_ms
    );

    let mut shutdown_rx = shutdown_rx;
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_millis(interval_ms));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() { break; }
                    continue;
                }
            }
            if *shutdown_rx.borrow() {
                break;
            }

            let (allowed_nodes, failure_domains, storage_bytes, network_bytes) = match coordinator
                .lock()
            {
                Ok(guard) => (
                    guard.spec().allowed_nodes.clone(),
                    guard.spec().failure_domains.clone(),
                    guard.spec().storage_bytes_per_node,
                    guard.spec().network_bytes_per_second_per_node,
                ),
                Err(_) => {
                    nm_err!("[placement] automatic coordinator lock poisoned; stopping reconciler");
                    break;
                }
            };
            let resources = node
                .get_placement_resource_observations(
                    &allowed_nodes,
                    &failure_domains,
                    &profile,
                    storage_bytes,
                    network_bytes,
                )
                .await;
            let brain_id = match coordinator.lock() {
                Ok(guard) => guard.spec().runtime.brain_id,
                Err(_) => break,
            };
            let tag = node
                .get_authoritative_placement_tag(&network_id, brain_id)
                .await;
            let coordinator_for_reconcile = coordinator.clone();
            let result = tokio::task::spawn_blocking(move || {
                let mut guard = coordinator_for_reconcile
                    .lock()
                    .map_err(|_| "automatic coordinator lock poisoned".to_owned())?;
                let retryable = guard
                    .retryable_activation_dispatches()
                    .map_err(|error| error.to_string())?;
                let active_migrations = retryable.len().min(u16::MAX as usize) as u16;
                let outcome = guard
                    .reconcile(
                        resources,
                        tag,
                        crate::placement::PlacementIntent::Automatic,
                        active_migrations,
                        None,
                    )
                    .map_err(|error| error.to_string());
                Ok::<_, String>((outcome, retryable))
            })
            .await;
            let (outcome, mut dispatches) = match result {
                Ok(Ok(value)) => value,
                Ok(Err(error)) => {
                    nm_err!("[placement] automatic reconcile failed: {}", error);
                    continue;
                }
                Err(error) => {
                    nm_err!("[placement] automatic reconcile task failed: {}", error);
                    continue;
                }
            };
            if let Ok(crate::placement_automation::PlacementReconcileOutcome::Applied {
                activations,
                ..
            }) = outcome
            {
                dispatches.extend(activations);
            }
            if dispatches.is_empty() {
                continue;
            }

            let attempts = futures_util::future::join_all(dispatches.into_iter().map(|dispatch| {
                let node = node.clone();
                async move {
                    let key = dispatch.activation_idempotency_key.clone();
                    let result = node.queue_stable_worker_activation(dispatch.command).await;
                    (key, result)
                }
            }))
            .await;
            for (activation_key, result) in attempts {
                let coordinator_for_status = coordinator.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let mut guard = coordinator_for_status
                        .lock()
                        .map_err(|_| "automatic coordinator lock poisoned".to_owned())?;
                    match result {
                        Ok(_) => guard
                            .registry_mut()
                            .record_activation_outcome(
                                activation_key,
                                crate::placement_registry::PlacementActivationState::Queued,
                                "",
                            )
                            .map_err(|error| error.to_string()),
                        Err(error) => guard
                            .registry_mut()
                            .record_activation_outcome(
                                activation_key,
                                crate::placement_registry::PlacementActivationState::Failed,
                                error,
                            )
                            .map_err(|error| error.to_string()),
                    }
                })
                .await;
            }
        }
    });
    Ok(())
}

/// Initializes a node for distributed simulation.
///
/// Depending on the CLI arguments, the node will either act as:
/// - **Orchestrator**: Manages the cluster, assigns partitions, and aggregates results.
/// - **Compute Node**: Performs a subset of the network simulation.
/// Startup snapshots above this size stay with the nodes (which preload them
/// from the local file) rather than in the orchestrator's placement state.
const LARGE_STARTUP_SNAPSHOT_BYTES: usize = 256 * 1024 * 1024;

async fn start_distributed(args: &Cli) -> anyhow::Result<crate::distributed::DistributedNode> {
    use crate::causal_transport::proto::causal_data_plane_server::CausalDataPlaneServer;
    use crate::distributed::proto::distributed_neuromorphic_client::DistributedNeuromorphicClient;
    use crate::distributed::proto::stable_checkpoint_transfer_server::StableCheckpointTransferServer;
    use crate::distributed::proto::{
        HeartbeatRequest, JoinRequest, NetworkCommand, NetworkCommandResult,
    };
    use crate::distributed::{DistributedNode, ManagedNetwork};
    #[cfg(feature = "management_v1")]
    use crate::generated_management::proto::management_server::ManagementServer;
    #[cfg(feature = "management_v1")]
    use crate::management::{
        ManagementOperationDispatcher, PersistedManagementOrchestrator,
        PlacementActivationDispatcher, Policy, SecuredManagementGrpcService,
    };
    use crate::stable_shard_transport::proto::stable_shard_data_plane_server::StableShardDataPlaneServer;
    use tonic::transport::{Channel, Server};

    let explicit_node_id = args
        .node_id
        .clone()
        .or_else(|| std::env::var("NM_NODE_ID").ok())
        .or_else(|| std::env::var("AARNN_NODE_ID").ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let node_id = if let Some(node_id) = explicit_node_id {
        #[cfg(feature = "openmpi")]
        {
            if let Ok(rank_s) = std::env::var("OMPI_COMM_WORLD_RANK") {
                if let Ok(rank) = rank_s.parse::<u32>() {
                    format!("{}_mpi{}", node_id, rank)
                } else {
                    node_id
                }
            } else {
                node_id
            }
        }
        #[cfg(not(feature = "openmpi"))]
        {
            node_id
        }
    } else {
        #[cfg(feature = "openmpi")]
        {
            if let Ok(rank_s) = std::env::var("OMPI_COMM_WORLD_RANK") {
                if let Ok(rank) = rank_s.parse::<u32>() {
                    format!("{}_mpi{}", args.brain_id, rank)
                } else {
                    format!("{}_{}", args.brain_id, fastrand::u32(..))
                }
            } else {
                format!("{}_{}", args.brain_id, fastrand::u32(..))
            }
        }
        #[cfg(not(feature = "openmpi"))]
        {
            format!("{}_{}", args.brain_id, fastrand::u32(..))
        }
    };
    if args.node {
        // FPAA leases and demand reports name this node and brain, as its
        // placement does (pool mode attaches per network; see fpaa_link).
        crate::fpaa_link::set_process_identity(&node_id, &args.brain_id);
    }
    if args.stable_runtime_manifest.is_some() {
        if !args.node && !args.orchestrator {
            return Err(anyhow::anyhow!(
                "--stable-runtime-manifest requires --node or --orchestrator"
            ));
        }
        #[cfg(not(feature = "stable_executor_live"))]
        return Err(anyhow::anyhow!(
            "--stable-runtime-manifest requires a binary built with --features stable_executor_live"
        ));
    }
    crate::distributed::validate_production_cutover_config(&node_id, args.orchestrator)
        .map_err(|error| anyhow::anyhow!(error))?;
    let node = DistributedNode::new(node_id.clone(), args.orchestrator);
    if args.orchestrator {
        // No placement until the startup networks are registered (after
        // this returns): joins are accepted from the moment gRPC is up.
        node.hold_placement_for_startup().await;
        if let Some(address) = args.orchestrator_addr.as_deref() {
            node.state.write().await._orchestrator_addr = Some(address.to_string());
        }
    }
    #[cfg(feature = "stable_executor_live")]
    if let Some(path) = args.stable_worker_manifest.as_ref() {
        let bootstrap = open_stable_worker_manifest(path.clone(), node_id.clone()).await?;
        let brain_id = bootstrap.manifest.runtime.brain_id;
        let network_id = args.brain_id.clone();
        let max_input_events = bootstrap.manifest.runtime.max_input_events;
        let max_steps_per_poll = bootstrap.manifest.runtime.max_steps_per_poll;
        node.register_stable_shard_receiver_for_network(
            network_id,
            max_input_events,
            max_steps_per_poll,
            bootstrap.receiver,
        )
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to register stable worker receiver for brain {brain_id}: {error}"
            )
        })?;
        node.register_stable_shard_dispatcher(brain_id, bootstrap.dispatcher)
            .map_err(|error| {
                anyhow::anyhow!(
                    "failed to register stable worker dispatcher for brain {brain_id}: {error}"
                )
            })?;
        nm_log!(
            "[startup] partial stable worker bootstrapped for brain {} on node {}",
            brain_id,
            node_id
        );
    }
    node.start_optional_mpi_spike_receiver().await;

    // In node role, or for an explicitly configured orchestrator-hosted stable
    // runtime, pre-load the startup config/snapshot from local files so a
    // large snapshot does not have to be delivered in one heartbeat response.
    // The orchestrator remains control-plane-only unless the operator supplies
    // the stable runtime manifest explicitly.
    let hosts_stable_runtime =
        args.node || (args.orchestrator && args.stable_runtime_manifest.is_some());
    if hosts_stable_runtime {
        let preload_enabled = std::env::var("NM_PRELOAD_NODE_NETWORK")
            .ok()
            .map(|v| !(v == "0" || v.eq_ignore_ascii_case("false")))
            .unwrap_or(true);
        if preload_enabled {
            let mut preload_snapshot_json: Option<String> = None;
            let mut preload_cfg: Option<NetworkConfig> = None;
            let preload_io_contract = load_io_contract_from_path(&args.config);

            if let Some(network_path) = args.network.as_deref() {
                // Admission control: stream the snapshot's dimensions, estimate
                // what the runner will need and refuse (clear error, clean exit)
                // rather than let the node grow into the OOM killer. The full
                // decode only ran to keep `net`; the metadata carries it.
                let path = std::path::Path::new(network_path);
                if let Ok(metadata) = crate::runner::decode_snapshot_metadata_from_path(path) {
                    let payload_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
                    let memory = crate::runner::estimate_runner_memory(&metadata, payload_bytes);
                    // Admission covers the load itself: the snapshot text and
                    // its decoded copy, then the import, at its high-water mark.
                    let load_peak = memory.load_peak_with_text(payload_bytes);
                    let sample = crate::monitor::admit_allocation(
                        &format!("node {} preload of {}", args.brain_id, network_path),
                        load_peak,
                    )
                    .map_err(|e| anyhow::anyhow!(e))?;
                    nm_log!(
                        "[startup] node {} admits {} (~{} MB steady, ~{} MB load peak, ~{} MB \
                         export peak estimated; {})",
                        args.brain_id,
                        network_path,
                        memory.steady / (1024 * 1024),
                        load_peak / (1024 * 1024),
                        memory.export_peak / (1024 * 1024),
                        sample.summary()
                    );
                    // Warn (run_sim.sh echoes this line) when the headroom
                    // leaves no room for the transient a re-import or full
                    // snapshot export needs later; that peak is what
                    // OOM-killed FAFB.
                    let transient = memory
                        .export_peak
                        .max(load_peak)
                        .saturating_sub(memory.steady);
                    if let Some(shortfall) = crate::monitor::peak_shortfall_bytes(
                        sample.headroom_bytes,
                        memory.steady,
                        transient,
                    ) {
                        nm_err!(
                            "[warn] memory-peak: node {} has no room for a runtime peak: ~{} MB \
                             steady + ~{} MB transient exceeds the {} MB headroom (min of the \
                             scope cap and MemAvailable) by ~{} MB; a re-import or full snapshot \
                             export may be OOM-killed. Free memory, close other applications or \
                             shard across more nodes.",
                            args.brain_id,
                            memory.steady / (1024 * 1024),
                            transient / (1024 * 1024),
                            sample.headroom_bytes.unwrap_or(0) / (1024 * 1024),
                            shortfall / (1024 * 1024)
                        );
                    }
                    if let Ok(s) = std::fs::read_to_string(network_path) {
                        preload_snapshot_json = Some(s);
                        preload_cfg = Some(metadata.net);
                    }
                }
            }

            if preload_cfg.is_none() {
                let cfg_path = std::path::Path::new(&args.config);
                if cfg_path.exists() {
                    if let Ok(s) = std::fs::read_to_string(cfg_path) {
                        if let Ok(snap) = crate::runner::decode_snapshot_with_profile_backfill(&s) {
                            preload_snapshot_json = Some(s);
                            preload_cfg = Some(snap.net);
                        } else if let Ok(cfg) =
                            crate::aarnn::nmda_retune::network_config_from_json_str(&s)
                        {
                            preload_cfg = Some(cfg);
                        }
                    }
                }
            }

            if preload_cfg.is_none() && args.stable_runtime_manifest.is_some() {
                return Err(anyhow::anyhow!(
                    "--stable-runtime-manifest requires a readable network snapshot or config"
                ));
            }

            if let Some(mut cfg) = preload_cfg {
                // Hash of the startup bytes, so an orchestrator resending the
                // same file needs no decode, and their length, so a reload of
                // another length is known not to be them without a fetch.
                let preload_raw_fingerprint = preload_snapshot_json
                    .as_ref()
                    .map(|json| {
                        (
                            crate::distributed::raw_payload_hash(json.as_bytes()),
                            json.len() as u64,
                        )
                    })
                    .or_else(|| {
                        serde_json::to_vec(&cfg).ok().map(|bytes| {
                            (
                                crate::distributed::raw_payload_hash(&bytes),
                                bytes.len() as u64,
                            )
                        })
                    });
                if (matches!(args.neuron_model, NeuronModel::Aarnn)
                    || matches!(args.learning, LearningRule::Aarnn))
                    && preload_snapshot_json.is_none()
                {
                    cfg.growth_enabled = true;
                    cfg.use_morphology = true;
                    cfg.aarnn_layer_depth = 5;
                }
                resolve_deployment(&mut cfg, args);
                if let Some(contract) = preload_io_contract.as_ref() {
                    if apply_io_contract(&mut cfg, contract) {
                        nm_log!(
                            "[info] Node preload I/O contract from config {} applied for {}: S={} O={}",
                            args.config,
                            args.brain_id,
                            cfg.num_sensory_neurons,
                            cfg.num_output_neurons
                        );
                    }
                }

                let model = match args.neuron_model {
                    NeuronModel::Lif => sim::NeuronModel::Lif,
                    NeuronModel::Izh => {
                        sim::NeuronModel::Izh(IzhikevichParams::from_preset(&args.izh_type, 1.0))
                    }
                    NeuronModel::Aarnn => sim::NeuronModel::Aarnn,
                };
                let learning = match args.learning {
                    LearningRule::Stdp => sim::Learning::Stdp,
                    LearningRule::Hebb => sim::Learning::Hebb,
                    LearningRule::Oja => sim::Learning::Oja,
                    LearningRule::Aarnn => sim::Learning::Aarnn,
                };

                let lif = LIFParams::default();
                let stdp = STDPParams::default();

                // Fingerprint the preloaded network the way the load path
                // fingerprints the orchestrator's later LoadNetwork, so an
                // identical configuration is not applied a second time. The
                // orchestrator derives its configuration from the same
                // network file and config contract (`metadata.net`, its
                // deployment overrides and `apply_io_contract`), and
                // deployment metadata is excluded from the hash, so `cfg`
                // here matches it. Before, this stored a hash of the raw file
                // bytes, which never matched; the first load re-applied the
                // FAFB configuration and the worker was OOM-killed.
                // Hash the whole checkpoint only when the orchestrator will
                // hold and send it (see `orchestrator_holds_startup_snapshot`);
                // for larger snapshots it sends the configuration only.
                let hash_snapshot = preload_snapshot_json
                    .as_ref()
                    .is_some_and(|json| orchestrator_holds_startup_snapshot(json.len()));
                // A startup snapshot goes into a shell runner
                // (`Runner::import_shell`, see `crate::node_preload`) rather
                // than one built for its own network first: the import
                // throws that build away, and for large networks it took
                // longer than the import itself. The decode, build and import
                // run on the node's bounded, lower-priority import pool, off
                // the async runtime, with a progress line every few seconds.
                // The preload builds `cfg` when there is no snapshot or its
                // import fails: a configuration this model cannot run is
                // refused here, as an error, not as a panic in the build.
                if let Some(msg) = crate::runner::synaptic_refusal(&cfg, model) {
                    anyhow::bail!(
                        "node {} startup network refused: [synaptic] {msg}",
                        args.brain_id
                    );
                }
                let preload_started = std::time::Instant::now();
                let progress = std::sync::Arc::new(crate::node_preload::PreloadProgress::new());
                let preloaded = {
                    let recipe = crate::node_preload::RunnerRecipe {
                        lif,
                        stdp,
                        model,
                        learning,
                    };
                    let cfg = cfg.clone();
                    let json = preload_snapshot_json.take();
                    let label = args.brain_id.clone();
                    let task_progress = progress.clone();
                    crate::node_preload::log_progress_until(
                        crate::node_loads::run_background(move || {
                            crate::node_preload::preload_startup_runner(
                                &recipe,
                                &cfg,
                                json,
                                hash_snapshot,
                                &label,
                                &task_progress,
                            )
                        }),
                        &progress,
                        &args.brain_id,
                        crate::node_preload::PROGRESS_LOG_EVERY,
                    )
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("node {} startup preload failed: {}", args.brain_id, e)
                    })?
                };
                let mut runner = preloaded.runner;
                let preload_snapshot_hash = preloaded.snapshot_hash;
                nm_log!(
                    "[startup] node {} preloaded its startup network in {:.1}s ({:?} built in \
                     {:.3}s)",
                    args.brain_id,
                    preload_started.elapsed().as_secs_f64(),
                    preloaded.base,
                    preloaded.base_build.as_secs_f64()
                );
                if preloaded.snapshot_imported {
                    // What the loaded copy holds, next to the admission
                    // estimate logged above.
                    let mut held = runner.heap_bytes_breakdown();
                    held.sort_by(|a, b| b.1.cmp(&a.1));
                    let total: usize = held.iter().map(|(_, b)| b).sum();
                    let largest: Vec<String> = held
                        .iter()
                        .take(4)
                        .map(|(name, b)| format!("{name} {} MB", b >> 20))
                        .collect();
                    nm_log!(
                        "[startup] node {} runner holds ~{} MB in its large containers ({})",
                        args.brain_id,
                        total >> 20,
                        largest.join(", ")
                    );
                }
                // A sparse preload that did not import keeps the import
                // shell (`crate::node_preload::import_into_new_runner`), not
                // this network: no fingerprint, so the orchestrator's
                // `LoadNetwork` of it is applied.
                let preload_config_fingerprint = preload_raw_fingerprint
                    .filter(|_| !runner.is_import_shell())
                    .map(|(raw, raw_len)| {
                        crate::distributed::ConfigFingerprint::preloaded(
                            raw,
                            Some(raw_len),
                            &cfg,
                            preload_snapshot_hash,
                        )
                    });

                // Ensure robot/runtime I/O contract comes from the active config,
                // even when startup snapshots carry stale S/O dimensions.
                let io_mismatch = runner.net.num_sensory_neurons != cfg.num_sensory_neurons
                    || runner.net.num_output_neurons != cfg.num_output_neurons
                    || runner.net.sensory_target_layer != cfg.sensory_target_layer
                    || runner.net.output_source_layer != cfg.output_source_layer
                    || runner.net.spike_io.profile != cfg.spike_io.profile;
                if io_mismatch {
                    let mut aligned = runner.net.clone();
                    aligned.num_sensory_neurons = cfg.num_sensory_neurons.max(1);
                    aligned.num_output_neurons = cfg.num_output_neurons.max(1);
                    aligned.sensory_target_layer = cfg.sensory_target_layer;
                    aligned.output_source_layer = cfg.output_source_layer;
                    aligned.spike_io = cfg.spike_io.clone();
                    // A refused alignment is logged by `apply_config`.
                    if runner.apply_config(aligned) {
                        nm_log!(
                            "[info] IO alignment from config applied for {}: S={} O={} in_layer={:?} out_layer={:?}",
                            args.brain_id,
                            runner.net.num_sensory_neurons,
                            runner.net.num_output_neurons,
                            runner.net.sensory_target_layer,
                            runner.net.output_source_layer
                        );
                    }
                }
                #[cfg(feature = "stable_executor_live")]
                let mut stable_runtime = if let Some(path) = args.stable_runtime_manifest.as_ref() {
                    Some(open_stable_runtime_manifest(path.clone(), args.brain_id.clone()).await?)
                } else {
                    None
                };

                let total_layers = (runner.net.num_hidden_layers + 1) as u32;
                let assigned_layers: Vec<u32> = (0..total_layers).collect();
                let desired_depth = runner.net.aarnn_layer_depth as u32;
                let initial_config = runner.net.clone();

                let mut state = node.state.write().await;
                let workspace_binding = state.workspace_bindings.get(&args.brain_id).cloned();
                #[cfg(feature = "replicated_durability")]
                let durable_owner = if {
                    #[cfg(feature = "stable_executor_live")]
                    {
                        stable_runtime.is_some()
                    }
                    #[cfg(not(feature = "stable_executor_live"))]
                    {
                        false
                    }
                } {
                    None
                } else {
                    crate::distributed::open_managed_durability(
                        &args.brain_id,
                        &state.node_id,
                        &mut runner,
                    )
                };
                #[cfg(feature = "replicated_durability")]
                if crate::managed_durability::configured_root().is_some()
                    && durable_owner.is_none()
                    && {
                        #[cfg(feature = "stable_executor_live")]
                        {
                            stable_runtime.is_none()
                        }
                        #[cfg(not(feature = "stable_executor_live"))]
                        {
                            true
                        }
                    }
                {
                    return Err(anyhow::anyhow!(
                        "configured durable shard profile could not open its authoritative owner"
                    ));
                }
                #[cfg(not(feature = "replicated_durability"))]
                if crate::managed_durability::configured_root().is_some() {
                    return Err(anyhow::anyhow!(
                        "NM_DURABLE_SHARD_ROOT requires the replicated_durability feature"
                    ));
                }
                let autostart_enabled = distributed_autostart_enabled();
                let mut managed_network = ManagedNetwork::new(
                    args.brain_id.clone(),
                    runner,
                    initial_config.clone(),
                    model,
                    learning,
                    lif.clone(),
                    stdp.clone(),
                );
                managed_network.assigned_layers = assigned_layers;
                managed_network.desired_aarnn_depth = desired_depth;
                managed_network.playing = initial_managed_network_playing(autostart_enabled, false);
                managed_network.initial_config = initial_config;
                managed_network.initial_lif = lif;
                managed_network.initial_stdp = stdp;
                managed_network.last_config_fingerprint = preload_config_fingerprint;
                managed_network.workspace_binding = workspace_binding;
                #[cfg(feature = "replicated_durability")]
                {
                    managed_network.durable_owner = durable_owner;
                }
                #[cfg(feature = "stable_executor_live")]
                if let Some(runtime) = stable_runtime.take() {
                    managed_network
                        .register_stable_executor(runtime)
                        .map_err(|error| anyhow::anyhow!(error))?;
                    managed_network.playing =
                        initial_managed_network_playing(autostart_enabled, true);
                    nm_log!(
                        "[startup] stable runtime bootstrapped for local network {}; legacy Runner is projection-only",
                        args.brain_id
                    );
                }
                // A worker's preload is its own startup network, not yet the
                // cluster's: until the orchestrator's LoadNetwork arrives it
                // must not answer as the brain's sensory or output owner.
                #[cfg(feature = "stable_executor_live")]
                let awaits_placement = args.node && !managed_network.stable_executor_registered();
                #[cfg(not(feature = "stable_executor_live"))]
                let awaits_placement = args.node;
                if awaits_placement {
                    state.insert_provisional_network(args.brain_id.clone(), managed_network);
                } else {
                    state.insert_managed_network(args.brain_id.clone(), managed_network);
                }
            }
        }
    }

    async fn connect_and_join(
        orchestrator_addr: &str,
        node_id: &str,
        advertise_addr: &str,
        node: &DistributedNode,
    ) -> Result<DistributedNeuromorphicClient<Channel>, String> {
        let grpc_max_msg_bytes = grpc_max_message_bytes();
        let connect_timeout = std::env::var("NM_ORCHESTRATOR_CONNECT_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
            .unwrap_or_else(|| std::time::Duration::from_secs(4));
        let rpc_timeout = std::env::var("NM_ORCHESTRATOR_RPC_TIMEOUT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
            .unwrap_or_else(|| std::time::Duration::from_secs(8));
        let endpoint = crate::management::grpc_client_endpoint(orchestrator_addr)
            .map_err(|e| format!("invalid endpoint: {e}"))?
            .connect_timeout(connect_timeout)
            .timeout(rpc_timeout);
        let channel = endpoint
            .connect()
            .await
            .map_err(|e| format!("connect: {e}"))?;
        let mut client = crate::distributed::with_grpc_compression(
            DistributedNeuromorphicClient::new(channel)
                .max_decoding_message_size(grpc_max_msg_bytes)
                .max_encoding_message_size(grpc_max_msg_bytes),
            crate::distributed::grpc_client_compression(),
        );
        let resources = node.get_resources().await;
        let network_resources = node.get_network_resources().await;
        let stable_executors = node.get_stable_executor_registrations().await;
        let stable_executor_capabilities = node.get_stable_executor_capabilities().await;
        let join_req = JoinRequest {
            node_id: node_id.to_string(),
            address: advertise_addr.to_string(),
            resources: Some(resources),
            network_resources,
            stable_executors,
            stable_executor_capabilities,
        };
        let mut join_request = tonic::Request::new(join_req);
        crate::node_auth::attach_node_metadata(&mut join_request, node_id)
            .map_err(|error| format!("join session identity: {error}"))?;
        client
            .join(join_request)
            .await
            .map_err(|e| format!("join: {e}"))?;
        Ok(client)
    }

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    if args.orchestrator {
        DistributedNode::start_discovery_beacon(
            args.grpc_addr.clone(),
            resolved_advertise_addr(args),
            shutdown_rx.clone(),
        )
        .await?;

        // Register the implicit brain only when the orchestrator has no
        // explicit startup network specification. When both are present, the
        // old implicit entry becomes a blank, depth-zero registry record while
        // the configured network is registered later from its real payload.
        let explicit_network_ids = std::env::var("NM_ORCHESTRATOR_NETWORK_SPECS")
            .ok()
            .and_then(|raw| {
                serde_json::from_str::<Vec<OrchestratorNetworkSpec>>(&raw)
                    .ok()
                    .map(|specs| {
                        specs
                            .into_iter()
                            .map(|spec| spec.network_id)
                            .collect::<std::collections::HashSet<_>>()
                    })
            });
        let register_implicit = explicit_network_ids
            .as_ref()
            .map(|ids| ids.is_empty() || ids.contains(&args.brain_id))
            .unwrap_or(true);
        if register_implicit {
            let default_playing = distributed_autostart_enabled();
            let mut state = node.state.write().await;
            let mut status = crate::distributed::proto::NetworkStatus {
                network_id: args.brain_id.clone(),
                distribution: std::collections::HashMap::new(),
                current_dt: args.dt_ms,
                total_neurons: 0,
                num_layers: (args.num_hidden_layers + 1) as u32,
                desired_aarnn_depth: 5, // Default to max realism depth
                config_json: String::new(),
                neuron_model: NeuronModel::Aarnn.to_str().to_string(),
                learning_rule: LearningRule::Aarnn.to_str().to_string(),
                playing: default_playing,
                ..Default::default()
            };
            crate::distributed::sync_network_status_deployment_from_payload(&mut status, "");
            state.network_registry.insert(args.brain_id.clone(), status);
        }
    }

    if let Some(path) = args.stable_migration_spec.clone() {
        #[cfg(all(feature = "stable_executor_live", feature = "management_v1"))]
        register_deployment_migration_executor(node.clone(), args.brain_id.clone(), path).await?;
        #[cfg(not(all(feature = "stable_executor_live", feature = "management_v1")))]
        {
            let _ = path;
            return Err(anyhow::anyhow!(
                "--stable-migration-spec requires stable_executor_live and management_v1 features"
            ));
        }
    }

    let addr: std::net::SocketAddr = args.grpc_addr.parse()?;
    nm_log!("[info] Starting distributed node {} at {}", node_id, addr);

    let node_clone = node.clone();
    #[cfg_attr(not(feature = "management_v1"), allow(unused_variables))]
    let is_orchestrator = args.orchestrator;
    #[cfg(feature = "management_v1")]
    let migration_executor_registry = node.migration_executor_registry();
    #[cfg(feature = "management_v1")]
    let migration_dispatcher = if exposes_management_service(is_orchestrator) {
        Some(migration_executor_registry.handler())
    } else {
        None
    };
    #[cfg(feature = "management_v1")]
    let management_dispatcher: Option<ManagementOperationDispatcher> =
        if exposes_management_service(is_orchestrator) {
            let dispatch_node = node.clone();
            Some(std::sync::Arc::new(move |brain_id, operation| {
                let dispatch_node = dispatch_node.clone();
                Box::pin(async move {
                    dispatch_node
                        .execute_management_operation(&brain_id, operation)
                        .await
                })
            }))
        } else {
            None
        };
    #[cfg(feature = "management_v1")]
    let placement_activation_dispatcher: Option<PlacementActivationDispatcher> =
        if exposes_management_service(is_orchestrator) {
            let dispatch_node = node.clone();
            Some(std::sync::Arc::new(move |command| {
                let dispatch_node = dispatch_node.clone();
                Box::pin(async move {
                    dispatch_node
                        .queue_stable_worker_activation(command)
                        .await
                        .map(|_| ())
                })
            }))
        } else {
            None
        };
    #[cfg(feature = "management_v1")]
    let management_service = if exposes_management_service(is_orchestrator) {
        crate::management::validate_management_auth_config()
            .map_err(|error| anyhow::anyhow!(error))?;
        crate::management::required_management_grpc_tls()
            .map_err(|error| anyhow::anyhow!(error))?;
        // Retiring a network is granted on its own list (empty by default):
        // an operator is never a retirer by being an operator.
        let policy = Policy::from_principal_lists(
            &std::env::var(crate::management::MANAGEMENT_PRINCIPALS_ENV).unwrap_or_default(),
            &std::env::var(crate::management::MANAGEMENT_RETIRE_PRINCIPALS_ENV).unwrap_or_default(),
        );
        let state_path = std::env::var("NM_MANAGEMENT_STATE_PATH").map_err(|_| {
            anyhow::anyhow!("NM_MANAGEMENT_STATE_PATH is required when management_v1 is enabled")
        })?;
        Some(
            SecuredManagementGrpcService::with_dispatchers_and_activation(
                PersistedManagementOrchestrator::open(
                    state_path,
                    crate::deterministic::LeaseTerm::new(
                        std::env::var("NM_LEASE_TERM")
                            .ok()
                            .and_then(|value| value.parse().ok())
                            .unwrap_or(1),
                    )
                    .unwrap_or(crate::deterministic::LeaseTerm::INITIAL),
                    policy,
                )?,
                management_dispatcher,
                migration_dispatcher,
                placement_activation_dispatcher,
            ),
        )
    } else {
        // Workers expose only the data-plane service. Management clients must
        // not be able to bypass the orchestrator by addressing a worker.
        None
    };
    #[cfg(feature = "management_v1")]
    if let Some(service) = management_service.as_ref() {
        let activation_service = service.clone();
        let handler: crate::distributed::StableActivationResultHandler =
            std::sync::Arc::new(move |result| {
                if let Err(error) = activation_service.record_stable_activation_result(&result) {
                    nm_err!(
                        "[warn] stable activation result could not update placement registry: {}",
                        error
                    );
                }
            });
        node.set_stable_activation_result_handler(Some(handler))
            .map_err(|error| anyhow::anyhow!(error))?;
        let registration_service = service.clone();
        let registration_handler: crate::distributed::StableWorkerRegistrationHandler =
            std::sync::Arc::new(move |node_id, registration| {
                if let Err(error) =
                    registration_service.record_stable_worker_registration(&node_id, &registration)
                {
                    nm_err!(
                        "[warn] stable worker registration did not activate placement: {}",
                        error
                    );
                }
            });
        node.set_stable_worker_registration_handler(Some(registration_handler))
            .map_err(|error| anyhow::anyhow!(error))?;
    }
    #[cfg(feature = "management_v1")]
    if is_orchestrator {
        if let Some(service) = management_service.as_ref() {
            // Recovery is deliberately asynchronous. A restarted
            // orchestrator may start before workers have re-enrolled; the
            // bounded loop retries only until each durable command has been
            // accepted into the authenticated node session.
            let service = service.clone();
            let mut shutdown_rx_recovery = shutdown_rx.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = tokio::time::sleep(tokio::time::Duration::from_secs(2)) => {
                            if let Err(error) = service.recover_pending_placement_activations().await {
                                nm_err!("[warn] placement activation recovery failed: {}", error);
                            }
                        }
                        changed = shutdown_rx_recovery.changed() => {
                            if changed.is_err() || *shutdown_rx_recovery.borrow() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    }
    #[cfg(all(feature = "stable_executor_live", feature = "management_v1"))]
    if is_orchestrator {
        start_automatic_placement_loop(node.clone(), shutdown_rx.clone()).await?;
    }
    // TLS is required for management and for the explicitly enabled live
    // causal data plane. The reference worker profile may still use local
    // plaintext tests when neither profile is enabled.
    let grpc_tls =
        crate::management::configured_grpc_server_tls().map_err(|error| anyhow::anyhow!(error))?;
    crate::distributed::validate_live_causal_transport_config(&node_id)
        .map_err(|error| anyhow::anyhow!(error))?;
    // AARNN_RUST-G03: remote DistributedNeuromorphic callers need mTLS or the
    // shared cluster bearer; with neither, only same-host callers are served
    // unless NM_INSECURE_TRUSTED_NETWORK=1. See `cluster_auth`.
    let cluster_auth = std::sync::Arc::new(crate::cluster_auth::ClusterAuthPolicy::from_env(
        grpc_tls.is_some(),
    ));
    match cluster_auth.mode() {
        crate::cluster_auth::ClusterAuthMode::InsecureTrustedNetwork
        | crate::cluster_auth::ClusterAuthMode::BearerNotEnforced(_)
        | crate::cluster_auth::ClusterAuthMode::LoopbackOnly => {
            nm_err!("[warn] {}", cluster_auth.describe())
        }
        _ => nm_log!("[info] {}", cluster_auth.describe()),
    }
    let checkpoint_transfer_service =
        crate::checkpoint_transfer::StableCheckpointTransferService::from_env(node_id.clone())
            .map_err(|error| anyhow::anyhow!(error))?;
    if is_orchestrator && let Some(config) = crate::central_backup::OwnerBackupConfig::from_env() {
        // Before anything is served: a worker reporting a retired network
        // is refused, and the status lists it, while the store opens.
        node.read_tombstones_early(config.root).await;
    }
    let mut shutdown_rx_server = shutdown_rx.clone();
    tokio::spawn(async move {
        let grpc_max_msg_bytes = grpc_max_message_bytes();
        loop {
            if *shutdown_rx_server.borrow() {
                break;
            }
            let mut shutdown_rx_attempt = shutdown_rx_server.clone();
            let shutdown = async move {
                while !*shutdown_rx_attempt.borrow() {
                    if shutdown_rx_attempt.changed().await.is_err() {
                        break;
                    }
                }
            };
            #[cfg(feature = "management_v1")]
            let result = if exposes_management_service(is_orchestrator) {
                let mut builder = match Server::builder().tls_config(
                    grpc_tls
                        .clone()
                        .expect("management_v1 validates TLS for its orchestrator listener"),
                ) {
                    Ok(builder) => builder,
                    Err(error) => {
                        nm_err!("[error] gRPC TLS configuration failed: {}", error);
                        return;
                    }
                };
                let server = crate::distributed::configure_grpc_server(builder)
                    .add_service(crate::cluster_auth::ClusterAuthService::new(
                        crate::distributed::distributed_grpc_service(node_clone.clone()),
                        cluster_auth.clone(),
                    ))
                    .add_service(
                        CausalDataPlaneServer::new(node_clone.clone())
                            .max_decoding_message_size(grpc_max_msg_bytes)
                            .max_encoding_message_size(grpc_max_msg_bytes),
                    )
                    .add_service(StableShardDataPlaneServer::new(
                        node_clone.stable_shard_data_plane_service(),
                    ))
                    .add_service(StableCheckpointTransferServer::new(
                        checkpoint_transfer_service.clone(),
                    ))
                    .add_service(ManagementServer::with_interceptor(
                        management_service
                            .as_ref()
                            .expect("orchestrator management service")
                            .clone(),
                        crate::management::management_auth_interceptor,
                    ));
                server.serve_with_shutdown(addr, shutdown).await
            } else {
                let mut builder = match grpc_tls.clone() {
                    Some(tls) => match Server::builder().tls_config(tls) {
                        Ok(builder) => builder,
                        Err(error) => {
                            nm_err!("[error] gRPC TLS configuration failed: {}", error);
                            return;
                        }
                    },
                    None => Server::builder(),
                };
                let server = crate::distributed::configure_grpc_server(builder)
                    .add_service(crate::cluster_auth::ClusterAuthService::new(
                        crate::distributed::distributed_grpc_service(node_clone.clone()),
                        cluster_auth.clone(),
                    ))
                    .add_service(
                        CausalDataPlaneServer::new(node_clone.clone())
                            .max_decoding_message_size(grpc_max_msg_bytes)
                            .max_encoding_message_size(grpc_max_msg_bytes),
                    )
                    .add_service(StableShardDataPlaneServer::new(
                        node_clone.stable_shard_data_plane_service(),
                    ))
                    .add_service(StableCheckpointTransferServer::new(
                        checkpoint_transfer_service.clone(),
                    ));
                server.serve_with_shutdown(addr, shutdown).await
            };
            #[cfg(not(feature = "management_v1"))]
            let result = {
                let server = crate::distributed::configure_grpc_server(Server::builder())
                    .add_service(crate::cluster_auth::ClusterAuthService::new(
                        crate::distributed::distributed_grpc_service(node_clone.clone()),
                        cluster_auth.clone(),
                    ))
                    .add_service(
                        CausalDataPlaneServer::new(node_clone.clone())
                            .max_decoding_message_size(grpc_max_msg_bytes)
                            .max_encoding_message_size(grpc_max_msg_bytes),
                    )
                    .add_service(StableShardDataPlaneServer::new(
                        node_clone.stable_shard_data_plane_service(),
                    ))
                    .add_service(StableCheckpointTransferServer::new(
                        checkpoint_transfer_service.clone(),
                    ));
                server.serve_with_shutdown(addr, shutdown).await
            };
            match result {
                Ok(()) => break,
                Err(e) => {
                    nm_err!("[warn] gRPC server failed; retrying in 1s: {}", e);
                    tokio::select! {
                        _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                        changed = shutdown_rx_server.changed() => {
                            if changed.is_err() || *shutdown_rx_server.borrow() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    });

    let node_sim = node.clone();
    let shutdown_rx_sim = shutdown_rx.clone();
    tokio::spawn(async move {
        node_sim.run_simulation(shutdown_rx_sim).await;
    });
    if is_orchestrator && let Some(config) = crate::central_backup::OwnerBackupConfig::from_env() {
        // Central backup of the owners' state (D7, NM_OWNER_BACKUP_DIR): open
        // the store before any network is placed, then back up and watch.
        node.enable_owner_backups(config).await;
        node.spawn_owner_backup_task(shutdown_rx.clone());
    } else if is_orchestrator {
        // The tombstones live in the store: without it nothing is known
        // to be retired.
        nm_err!(
            "[alert] Owner backups off (NM_OWNER_BACKUP_DIR unset): retired networks are not enforced, so a worker reporting one registers it again, and no network can be retired"
        );
    }

    // Orchestrator runtime stalls, for the eviction stall discount (returns
    // at once on a worker; crate::node_liveness).
    let node_stalls = node.clone();
    let shutdown_rx_stalls = shutdown_rx.clone();
    tokio::spawn(async move {
        node_stalls.run_stall_monitor(shutdown_rx_stalls).await;
    });

    // Orchestrator: judge silent workers on a timer, not in every heartbeat
    // (returns at once on a worker; F02).
    let node_eviction = node.clone();
    let shutdown_rx_eviction = shutdown_rx.clone();
    tokio::spawn(async move {
        node_eviction.run_eviction_judge(shutdown_rx_eviction).await;
    });

    // Orchestrator capacity policy (NM_AUTOSCALE=1; returns at once when off
    // or on a worker): other node, new node and FPAA before any depth cut.
    let node_capacity = node.clone();
    let shutdown_rx_capacity = shutdown_rx.clone();
    tokio::spawn(async move {
        node_capacity
            .run_capacity_policy(shutdown_rx_capacity)
            .await;
    });

    // Partial stable workers have an independent bounded lifecycle. Keep it
    // separate from the compatibility simulation loop so a slow data-plane
    // peer cannot delay legacy networks or unrelated shard workers.
    let node_partial_workers = node.clone();
    let shutdown_rx_partial_workers = shutdown_rx.clone();
    tokio::spawn(async move {
        node_partial_workers
            .run_partial_shard_workers(shutdown_rx_partial_workers)
            .await;
    });

    let shutdown_tx_signal = shutdown_tx.clone();
    tokio::spawn(async move {
        match crate::obs::wait_for_shutdown_signal().await {
            Ok(signal) => {
                crate::obs::note_shutdown_signal(signal);
                let _ = shutdown_tx_signal.send(true);
            }
            Err(error) => nm_err!("[shutdown] signal_listener=failed error={error}"),
        }
    });

    // Opt-in final snapshot: with NM_NODE_SNAPSHOT_ON_EXIT_DIR set, a worker
    // writes every hosted network's runner snapshot (the JSON that --network
    // loads) to <dir>/<network_id>.json when it is asked to shut down, then
    // exits. This keeps the state a closed-loop run learned, so it can be
    // analysed or reduced afterwards instead of an approximation of it.
    if args.node {
        if let Some(dir) =
            std::env::var_os("NM_NODE_SNAPSHOT_ON_EXIT_DIR").filter(|dir| !dir.is_empty())
        {
            let node_snapshot = node.clone();
            let mut shutdown_rx_snapshot = shutdown_rx.clone();
            tokio::spawn(async move {
                while !*shutdown_rx_snapshot.borrow() {
                    if shutdown_rx_snapshot.changed().await.is_err() {
                        break;
                    }
                }
                let dir = std::path::PathBuf::from(dir);
                let written = write_node_snapshots_on_exit(&node_snapshot, &dir).await;
                nm_log!("[shutdown] final_snapshots={written} dir={}", dir.display());
                crate::obs::flush_log();
                std::process::exit(0);
            });
        }
    }

    if args.node {
        let node_id_inner = node_id.clone();
        let node_inner = node.clone();
        let advertise_addr =
            resolved_advertise_addr(args).unwrap_or_else(|| args.grpc_addr.clone());
        let mut orchestrator_endpoints = configured_orchestrator_endpoints(args);
        let configured_endpoints = orchestrator_endpoints.clone();
        // NM_INSECURE_TRUSTED_NETWORK does not widen a configured endpoint
        // list (see `discovery_admissible`); only this explicit flag does.
        let accept_unlisted_discovery =
            std::env::var("NM_DISCOVERY_ACCEPT_UNLISTED").is_ok_and(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                )
            });
        let mut shutdown_rx_node = shutdown_rx.clone();

        tokio::spawn(async move {
            let reconnect_interval = std::time::Duration::from_secs(2);
            let heartbeat_interval = std::time::Duration::from_secs(5);
            let discovery_window = std::time::Duration::from_secs(2);
            let rpc_timeout = std::env::var("NM_ORCHESTRATOR_RPC_TIMEOUT_MS")
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(std::time::Duration::from_millis)
                .unwrap_or_else(|| std::time::Duration::from_secs(8));

            // Results are retained across reconnects. If the heartbeat
            // carrying an acknowledgement is lost, the orchestrator can
            // safely receive the identical digest-bound result again.
            let mut command_results: Vec<NetworkCommandResult> = Vec::new();
            // The last full cluster view the orchestrator sent, applied again
            // when a heartbeat response says it is unchanged (F02).
            let mut view_copy = crate::distributed::HeartbeatViewCopy::default();
            let mut pending_commands: std::collections::VecDeque<NetworkCommand> =
                std::collections::VecDeque::new();
            let mut in_flight_loads = std::collections::HashSet::new();
            let (command_tx, mut command_rx) = tokio::sync::mpsc::channel::<NetworkCommand>(128);
            let (result_tx, mut result_rx) =
                tokio::sync::mpsc::channel::<NetworkCommandResult>(128);
            // Unbounded: the completion is sent from a drop guard, which
            // cannot wait for room.
            let (load_complete_tx, mut load_complete_rx) =
                tokio::sync::mpsc::unbounded_channel::<String>();
            let command_worker_node = node_inner.clone();
            let command_worker_shutdown = shutdown_rx_node.clone();
            // The command task fetches by-reference load payloads over the
            // current orchestrator connection, outside the heartbeat loop.
            let (orchestrator_client_tx, orchestrator_client_rx) =
                tokio::sync::watch::channel(None);
            // One lane per network (`node_loads::run_command_lanes`): a
            // network's commands run in the order they arrived, while
            // different networks' commands run side by side, so a small
            // network's load or Start never waits for a large network's
            // load. Loads share the node's memory budget
            // (`DistributedNode::run_queued_command`).
            tokio::spawn(crate::node_loads::run_command_lanes(
                command_rx,
                command_worker_shutdown,
                move |command: crate::distributed::proto::NetworkCommand| {
                    let node = command_worker_node.clone();
                    let client_rx = orchestrator_client_rx.clone();
                    let result_tx = result_tx.clone();
                    let load_complete_tx = load_complete_tx.clone();
                    async move {
                        let is_load = command.r#type
                            == crate::distributed::proto::network_command::CommandType::LoadNetwork
                                as i32;
                        // Sent however the load ends, a panic included:
                        // until then later loads of the network are dropped.
                        let _completion = is_load.then(|| {
                            crate::node_loads::LoadCompletion::new(
                                command.network_id.clone(),
                                load_complete_tx,
                            )
                        });
                        // The client is taken after the wait for the load
                        // budget, so a fetch after a failover uses the new
                        // connection.
                        if let Some(result) = node
                            .run_queued_command(move || client_rx.borrow().clone(), command)
                            .await
                        {
                            let _ = result_tx.send(result).await;
                        }
                    }
                },
            ));

            'connection_manager: loop {
                if *shutdown_rx_node.borrow() {
                    return;
                }

                let mut connected = None;
                for endpoint in orchestrator_endpoints.clone() {
                    match connect_and_join(&endpoint, &node_id_inner, &advertise_addr, &node_inner)
                        .await
                    {
                        Ok(client) => {
                            connected = Some((endpoint, client));
                            break;
                        }
                        Err(err) => {
                            nm_err!("[info] Waiting for orchestrator at {}: {}", endpoint, err)
                        }
                    }
                }

                if connected.is_none() {
                    // Only admissible beacons are returned: a configured
                    // endpoint, or a beacon signed with this node's cluster
                    // bearer when none is configured (AARNN_RUST-G03).
                    match tokio::time::timeout(
                        discovery_window,
                        DistributedNode::discover_orchestrator(
                            &configured_endpoints,
                            accept_unlisted_discovery,
                        ),
                    )
                    .await
                    {
                        Ok(Ok(discovered)) => {
                            let discovered = normalize_runtime_url(&discovered);
                            if !orchestrator_endpoints.contains(&discovered) {
                                nm_log!(
                                    "[info] Added discovered orchestrator candidate {}",
                                    discovered
                                );
                                orchestrator_endpoints.insert(0, discovered);
                            }
                            continue;
                        }
                        Ok(Err(err)) => nm_err!("[warn] Discovery failed: {}", err),
                        Err(_) => {}
                    }
                    tokio::select! {
                        _ = shutdown_rx_node.changed() => continue 'connection_manager,
                        _ = tokio::time::sleep(reconnect_interval) => {}
                    }
                    continue;
                }

                let (orchestrator_addr, mut client) = connected.expect("connected checked above");
                orchestrator_client_tx.send_replace(Some(client.clone()));
                orchestrator_endpoints.retain(|endpoint| endpoint != &orchestrator_addr);
                orchestrator_endpoints.insert(0, orchestrator_addr.clone());
                {
                    let mut state = node_inner.state.write().await;
                    state._orchestrator_addr = Some(orchestrator_addr.clone());
                }
                nm_log!(
                    "[info] Successfully joined orchestrator at {} (advertising {})",
                    orchestrator_addr,
                    advertise_addr
                );

                loop {
                    tokio::select! {
                        _ = shutdown_rx_node.changed() => continue 'connection_manager,
                        _ = tokio::time::sleep(heartbeat_interval) => {}
                    }
                    if *shutdown_rx_node.borrow() {
                        return;
                    }
                    while let Ok(result) = result_rx.try_recv() {
                        if !command_results.iter().any(|existing| {
                            existing.network_id == result.network_id
                                && existing.request_id == result.request_id
                        }) {
                            command_results.push(result);
                        }
                    }
                    while let Ok(network_id) = load_complete_rx.try_recv() {
                        in_flight_loads.remove(&network_id);
                    }
                    while let Some(command) = pending_commands.pop_front() {
                        let load_network_id = (command.r#type
                            == crate::distributed::proto::network_command::CommandType::LoadNetwork
                                as i32)
                            .then(|| command.network_id.clone());
                        if load_network_id
                            .as_ref()
                            .is_some_and(|network_id| in_flight_loads.contains(network_id))
                        {
                            continue;
                        }
                        match command_tx.try_send(command) {
                            Ok(()) => {
                                if let Some(network_id) = load_network_id {
                                    in_flight_loads.insert(network_id);
                                }
                            }
                            Err(tokio::sync::mpsc::error::TrySendError::Full(command)) => {
                                pending_commands.push_front(command);
                                break;
                            }
                            Err(tokio::sync::mpsc::error::TrySendError::Closed(command)) => {
                                pending_commands.push_front(command);
                                nm_err!("[error] network command worker queue closed");
                                break;
                            }
                        }
                    }
                    {
                        let mut state = node_inner.state.write().await;
                        state.prune_peer_maps(
                            std::time::Instant::now(),
                            crate::distributed::PEER_STALE_AFTER,
                        );
                    }
                    let resources = node_inner.get_resources().await;
                    let network_resources = node_inner.get_network_resources().await;
                    let stable_executors = node_inner.get_stable_executor_registrations().await;
                    let stable_executor_capabilities =
                        node_inner.get_stable_executor_capabilities().await;
                    // Run the stable worker lifecycle independently of the
                    // control-plane RPC. Outboxes are durable, destinations
                    // are flushed concurrently, and a bounded timeout keeps
                    // a slow data-plane peer from delaying rejoin/heartbeat.
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(500),
                        node_inner.flush_stable_shard_outboxes(),
                    )
                    .await
                    {
                        Ok(Ok(acknowledged)) if acknowledged > 0 => nm_log!(
                            "[stable-worker] acknowledged {} outbound shard records",
                            acknowledged
                        ),
                        Ok(Err(error)) => {
                            nm_err!("[warn] stable-worker outbox flush deferred: {}", error)
                        }
                        Err(_) => nm_err!(
                            "[warn] stable-worker outbox flush exceeded its 500ms budget; records remain durable"
                        ),
                        _ => {}
                    }
                    let hb_req = HeartbeatRequest {
                        node_id: node_id_inner.clone(),
                        resources: Some(resources),
                        network_resources,
                        stable_executors,
                        stable_executor_capabilities,
                        command_results: command_results.clone(),
                        load_payload_fetch: true,
                        known_view_generation: view_copy.known_generation(),
                        load_memory_model: crate::runner::LOAD_MEMORY_MODEL_CURRENT,
                        reset_lineage: true,
                    };
                    let mut heartbeat_request = tonic::Request::new(hb_req);
                    if let Err(error) = crate::node_auth::attach_node_metadata(
                        &mut heartbeat_request,
                        &node_id_inner,
                    ) {
                        nm_err!(
                            "[error] Cannot authenticate orchestrator heartbeat: {}",
                            error
                        );
                        continue 'connection_manager;
                    }
                    match tokio::time::timeout(rpc_timeout, client.heartbeat(heartbeat_request))
                        .await
                    {
                        Ok(Ok(resp)) => {
                            // The orchestrator accepted this heartbeat and
                            // validated all submitted results. New results
                            // produced by commands below are retained for the
                            // next heartbeat.
                            command_results.clear();
                            let mut resp = resp.into_inner();
                            {
                                // Capacity policy: networks whose depth must
                                // not be lowered while compute is added.
                                let hold = crate::distributed::DepthHold {
                                    networks: std::mem::take(&mut resp.aarnn_depth_hold_networks)
                                        .into_iter()
                                        .collect(),
                                    all: resp.aarnn_depth_hold_all,
                                    permitted: std::mem::take(
                                        &mut resp.aarnn_depth_permit_networks,
                                    )
                                    .into_iter()
                                    .collect(),
                                    at: std::time::Instant::now(),
                                };
                                node_inner.state.write().await.aarnn_depth_hold = Some(hold);
                            }
                            // An "unchanged" response is completed from the
                            // copy; one naming a view this worker does not
                            // hold leaves its view as it is (the next
                            // heartbeat asks for the whole view).
                            let view_known = view_copy.resolve(&mut resp);
                            if !view_known {
                                nm_err!(
                                    "[warn] Heartbeat response names cluster view {} that this worker does not hold; keeping its view",
                                    resp.view_generation
                                );
                            } else if !resp.peers.is_empty() || !resp.network_peers.is_empty() {
                                let mut state = node_inner.state.write().await;
                                if !resp.peers.is_empty() {
                                    let now = std::time::Instant::now();
                                    // A single delayed heartbeat response can
                                    // legitimately omit a peer while the
                                    // orchestrator is refreshing its view.
                                    // Refresh observations that are present and
                                    // let the bounded stale grace period expire
                                    // an actually lost peer. Clearing this map on
                                    // every partial response made worker comms
                                    // flicker between active and inactive.
                                    for (node_id, address) in resp.peers.drain() {
                                        state.peers.insert(node_id.clone(), address);
                                        state.peer_last_seen.insert(node_id, now);
                                    }
                                }
                                let mut network_peers = std::collections::HashMap::new();
                                let mut network_sensory_ingress_node =
                                    std::collections::HashMap::new();
                                let mut network_peer_layers = std::collections::HashMap::new();
                                let mut network_layer_owners = std::collections::HashMap::new();
                                let mut copies_refreshed_from_backups =
                                    std::collections::HashSet::new();
                                for (network_id, route) in resp.network_peers.drain() {
                                    if route.copies_refresh_from_backups {
                                        copies_refreshed_from_backups.insert(network_id.clone());
                                    }
                                    if !route.sensory_ingress_node_id.is_empty() {
                                        network_sensory_ingress_node.insert(
                                            network_id.clone(),
                                            route.sensory_ingress_node_id,
                                        );
                                    }
                                    if !route.peer_layers.is_empty() {
                                        network_peer_layers
                                            .insert(network_id.clone(), route.peer_layers);
                                    }
                                    if !route.layer_owners.is_empty() {
                                        network_layer_owners
                                            .insert(network_id.clone(), route.layer_owners);
                                    }
                                    network_peers.insert(network_id, route.node_ids);
                                }
                                state.network_peers = network_peers;
                                state.network_peer_layers = network_peer_layers;
                                state.network_sensory_ingress_node = network_sensory_ingress_node;
                                state.network_layer_owners = network_layer_owners;
                                state.network_copies_refreshed_from_backups =
                                    copies_refreshed_from_backups;
                                state.prune_peer_maps(
                                    std::time::Instant::now(),
                                    crate::distributed::PEER_STALE_AFTER,
                                );
                            } else {
                                let mut state = node_inner.state.write().await;
                                state.network_peers.clear();
                                state.network_peer_layers.clear();
                                state.network_sensory_ingress_node.clear();
                                state.network_layer_owners.clear();
                                state.network_copies_refreshed_from_backups.clear();
                            }
                            for command in resp.commands {
                                queue_received_worker_command(
                                    &mut pending_commands,
                                    &in_flight_loads,
                                    command,
                                    |command| node_inner.supersede_waiting_warm_load(command),
                                );
                            }
                            while let Some(command) = pending_commands.pop_front() {
                                let load_network_id = (command.r#type
                                    == crate::distributed::proto::network_command::CommandType::LoadNetwork as i32)
                                    .then(|| command.network_id.clone());
                                if load_network_id
                                    .as_ref()
                                    .is_some_and(|network_id| in_flight_loads.contains(network_id))
                                {
                                    continue;
                                }
                                match command_tx.try_send(command) {
                                    Ok(()) => {
                                        if let Some(network_id) = load_network_id {
                                            in_flight_loads.insert(network_id);
                                        }
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Full(command)) => {
                                        pending_commands.push_front(command);
                                        break;
                                    }
                                    Err(tokio::sync::mpsc::error::TrySendError::Closed(
                                        command,
                                    )) => {
                                        pending_commands.push_front(command);
                                        nm_err!("[error] network command worker queue closed");
                                        break;
                                    }
                                }
                            }
                            continue;
                        }
                        Ok(Err(err)) => nm_err!(
                            "[warn] Heartbeat to {} failed; rediscovering: {}",
                            orchestrator_addr,
                            err
                        ),
                        Err(_) => nm_err!(
                            "[warn] Heartbeat to {} timed out after {:?}; rediscovering",
                            orchestrator_addr,
                            rpc_timeout
                        ),
                    }
                    break;
                }
            }
        });
    }

    if args.orchestrator {
        let node_inner = node.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(tokio::time::Duration::from_secs(10)).await;

                // Periodically rebalance to account for new nodes or resource changes
                node_inner.rebalance_networks().await;

                let state = node_inner.state.read().await;
                nm_log!("\n--- DASHBOARD ---");
                nm_log!("Nodes connected: {}", state.nodes.len());
                for (id, status) in &state.nodes {
                    if let Some(res) = &status.resources {
                        nm_log!(
                            " - Node {}: CPU={:.1}%, RAM={}/{} MB, Neurons={}, Redundant={}, Depth={}/{}, Networks={:?}",
                            id,
                            res.cpu_usage,
                            res.available_ram / 1024 / 1024,
                            res.total_ram / 1024 / 1024,
                            res.num_neurons,
                            res.redundant_neurons,
                            res.current_aarnn_depth,
                            res.desired_aarnn_depth,
                            status.active_networks
                        );
                    }
                }
                nm_log!("Active Networks: {}", state.network_registry.len());
                for (id, net) in &state.network_registry {
                    // Calculate estimated nodes for 1ms cycle
                    let mut total_workload_ms = 0.0;
                    let mut total_cluster_neurons = 0;
                    for node_status in state.nodes.values() {
                        if let Some(res) = &node_status.resources {
                            total_workload_ms += res.avg_step_time_ms;
                            total_cluster_neurons += res.num_neurons;
                        }
                    }

                    let avg_ms_per_neuron = if total_cluster_neurons > 0 {
                        total_workload_ms / total_cluster_neurons as f32
                    } else {
                        0.0
                    };

                    let est_nodes_1ms = if avg_ms_per_neuron > 0.0 {
                        (net.total_neurons as f32 * avg_ms_per_neuron) / 1.0
                    } else {
                        0.0
                    };

                    nm_log!(
                        " - Network {}: dt={:.3}ms, Total Neurons={}, Distributed across {} nodes, Est. nodes for 1ms: {:.1}",
                        id,
                        net.current_dt,
                        net.total_neurons,
                        net.distribution.len(),
                        est_nodes_1ms
                    );
                }
                drop(state);
                // Cluster lock holds since the last dashboard: a hold above
                // NM_CLUSTER_LOCK_WARN_MS stalls every network's heartbeats
                // and spike routes (crate::cluster_lock).
                for line in crate::cluster_lock::dashboard_lines(5) {
                    nm_log!("{}", line);
                }
                nm_log!("-----------------\n");
            }
        });
    }

    Ok(node)
}

/// Management is an orchestrator control-plane capability. Keeping this
/// policy in one small function makes the worker cutover auditable and keeps
/// the non-management build free of role-only dead-code warnings.
#[cfg(any(feature = "management_v1", test))]
fn management_enabled_from_env(value: Option<&str>) -> bool {
    match value.map(str::trim).map(str::to_ascii_lowercase) {
        // Keep existing all-feature local launchers compatible. Production
        // deployment templates opt out explicitly unless they provide the
        // complete authenticated management profile.
        None => true,
        Some(value) => matches!(value.as_str(), "1" | "true" | "yes" | "on"),
    }
}

/// Resolve a worker's initial run state independently of its Cargo feature
/// profile. A registered stable runtime is ready to run; otherwise the normal
/// distributed autostart policy applies to the compatibility Runner.
fn initial_managed_network_playing(autostart_enabled: bool, stable_runtime_ready: bool) -> bool {
    autostart_enabled || stable_runtime_ready
}

#[cfg(any(feature = "management_v1", test))]
fn exposes_management_service(is_orchestrator: bool) -> bool {
    is_orchestrator
        && management_enabled_from_env(std::env::var("NM_MANAGEMENT_ENABLED").ok().as_deref())
}

#[cfg(test)]
mod management_startup_tests {
    use super::{
        Cli, apply_io_contract, exposes_management_service, initial_managed_network_playing,
        management_enabled_from_env, normalize_ui_mode,
    };
    use crate::config::NetworkConfig;
    use clap::Parser;

    #[test]
    fn remote_only_mode_selects_ui_without_a_local_role() {
        let mut args = Cli::try_parse_from(["aarnn_rust", "--ui-remote-only"]).unwrap();

        normalize_ui_mode(&mut args).unwrap();

        assert!(args.ui);
        assert!(args.ui_remote_only);
        assert!(!args.orchestrator);
        assert!(!args.node);
    }

    #[test]
    fn remote_only_mode_rejects_local_orchestrator_role() {
        let mut args =
            Cli::try_parse_from(["aarnn_rust", "--ui-remote-only", "--orchestrator"]).unwrap();

        let error = normalize_ui_mode(&mut args).unwrap_err().to_string();

        assert!(error.contains("cannot be combined with --orchestrator"));
    }

    #[test]
    fn workers_do_not_expose_management_service() {
        assert!(!exposes_management_service(false));
        assert!(management_enabled_from_env(None));
    }

    #[test]
    fn management_profile_requires_explicit_enablement_when_overridden() {
        assert!(management_enabled_from_env(Some("1")));
        assert!(management_enabled_from_env(Some("true")));
        assert!(!management_enabled_from_env(Some("0")));
        assert!(!management_enabled_from_env(Some("false")));
        assert!(!management_enabled_from_env(Some("unexpected")));
    }

    #[test]
    fn worker_autostart_is_independent_of_stable_executor_feature_presence() {
        assert!(initial_managed_network_playing(true, false));
        assert!(!initial_managed_network_playing(false, false));
        assert!(initial_managed_network_playing(false, true));
    }

    #[test]
    fn zero_io_contract_dimensions_do_not_resize_an_explicit_snapshot() {
        let mut snapshot_cfg = NetworkConfig {
            num_sensory_neurons: 8,
            num_output_neurons: 96,
            ..NetworkConfig::default()
        };
        let contract = NetworkConfig::default();

        assert!(!apply_io_contract(&mut snapshot_cfg, &contract));
        assert_eq!(snapshot_cfg.num_sensory_neurons, 8);
        assert_eq!(snapshot_cfg.num_output_neurons, 96);
    }

    #[test]
    fn positive_io_contract_dimensions_can_override_snapshot_shape() {
        let mut snapshot_cfg = NetworkConfig {
            num_sensory_neurons: 8,
            num_output_neurons: 96,
            ..NetworkConfig::default()
        };
        let contract = NetworkConfig {
            num_sensory_neurons: 4,
            num_output_neurons: 12,
            ..NetworkConfig::default()
        };

        assert!(apply_io_contract(&mut snapshot_cfg, &contract));
        assert_eq!(snapshot_cfg.num_sensory_neurons, 4);
        assert_eq!(snapshot_cfg.num_output_neurons, 12);
    }
}

#[cfg(test)]
mod orchestrator_endpoint_tests {
    use super::explicit_or_autodetected_endpoints;
    use crate::distributed::discovered_orchestrator_admissible;

    const ESTATE: &str = "http://192.0.2.65:50051";

    #[test]
    fn an_explicit_orchestrator_excludes_the_autodetected_one() {
        let endpoints =
            explicit_or_autodetected_endpoints(vec!["127.0.0.1:50061".to_string()], || {
                Some(ESTATE.to_string())
            });
        assert_eq!(endpoints, vec!["http://127.0.0.1:50061".to_string()]);
        // The estate's beacon is therefore not admissible either.
        assert!(!discovered_orchestrator_admissible(
            &endpoints, ESTATE, false
        ));
        assert!(discovered_orchestrator_admissible(
            &endpoints,
            "127.0.0.1:50061",
            false
        ));
    }

    #[test]
    fn the_autodetected_orchestrator_is_the_default_without_an_explicit_one() {
        let endpoints = explicit_or_autodetected_endpoints(Vec::new(), || Some(ESTATE.to_string()));
        assert_eq!(endpoints, vec![ESTATE.to_string()]);
        let blank =
            explicit_or_autodetected_endpoints(vec!["  ".to_string()], || Some(ESTATE.to_string()));
        assert_eq!(blank, vec![ESTATE.to_string()]);
    }

    #[test]
    fn autodetection_is_not_consulted_when_an_address_is_given() {
        let endpoints = explicit_or_autodetected_endpoints(
            vec!["http://10.0.0.5:50051,10.0.0.6:50051".to_string()],
            || panic!("autodetection must not run"),
        );
        assert_eq!(
            endpoints,
            vec![
                "http://10.0.0.5:50051".to_string(),
                "http://10.0.0.6:50051".to_string()
            ]
        );
    }
}

#[cfg(test)]
mod worker_command_queue_tests {
    use super::queue_received_worker_command;
    use crate::distributed::proto::{NetworkCommand, network_command::CommandType};
    use std::collections::{HashSet, VecDeque};

    fn load_command(config_json: &'static [u8]) -> NetworkCommand {
        NetworkCommand {
            r#type: CommandType::LoadNetwork as i32,
            network_id: "alpha".to_owned(),
            config_json: config_json.to_vec(),
            layers: vec![0, 1],
            redundant_layers: Vec::new(),
            desired_aarnn_depth: 3,
            neuron_model: "aarnn".to_owned(),
            learning_rule: "aarnn".to_owned(),
            payload_bytes: 0,
            load_fingerprint: 0,
            load_memory_bytes: 0,
            load_memory_model: 0,
            legacy_load_memory_bytes: 0,
            control_issued_at_ms: 0,
            point_reconstruction: None,
            reset_issued_at_ms: 0,
            reset_hold: 0,
        }
    }

    #[test]
    fn repeated_load_delivery_is_bounded_and_pending_assignment_is_replaced() {
        let mut pending = VecDeque::new();
        let no_load_in_flight = HashSet::new();
        let first = load_command(b"snapshot-a");

        assert!(queue_received_worker_command(
            &mut pending,
            &no_load_in_flight,
            first.clone(),
            |_| unreachable!("nothing is in flight")
        ));
        assert!(queue_received_worker_command(
            &mut pending,
            &no_load_in_flight,
            first.clone(),
            |_| unreachable!("nothing is in flight")
        ));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.front(), Some(&first));

        let revised = load_command(b"snapshot-b");
        assert!(queue_received_worker_command(
            &mut pending,
            &no_load_in_flight,
            revised.clone(),
            |_| unreachable!("nothing is in flight")
        ));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.front(), Some(&revised));

        let load_in_flight = HashSet::from(["alpha".to_owned()]);
        let mut asked = Vec::new();
        assert!(!queue_received_worker_command(
            &mut pending,
            &load_in_flight,
            load_command(b"snapshot-c"),
            |command| {
                asked.push(command.network_id.clone());
                true
            }
        ));
        assert_eq!(pending.len(), 1);
        assert_eq!(pending.front(), Some(&revised));
        assert_eq!(
            asked,
            vec!["alpha".to_owned()],
            "the in-flight network's waiting warm load is asked to stop"
        );
    }
}

#[cfg(test)]
mod startup_builder_tests {
    use super::{
        Cli, OrchestratorNetworkSpec, StartupBuildContext, StartupNetworkJob,
        build_orchestrator_startup_network, build_startup_network_once,
        check_startup_spec_settings, legacy_migrations_written, load_network_config_or_snapshot,
        owner_backup_restore_path, planned_startup_io_contract, planned_startup_io_contracts,
    };
    use crate::config::{LIFParams, NetworkConfig, STDPParams};
    use crate::deployment::ExecutionMode;
    use crate::distributed::{StartupFailureKind, StartupRetry};
    use crate::runner::Runner;
    use crate::sim;
    use clap::Parser;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "nm-startup-builder-{name}-{}-{}",
            std::process::id(),
            fastrand::u64(..)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A checkpoint whose deployment is already distributed and sharded
    /// (no legacy migration), or not (`legacy`).
    fn checkpoint(legacy: bool) -> (NetworkConfig, String) {
        let mut config = NetworkConfig {
            num_sensory_neurons: 3,
            num_hidden_layers: 2,
            num_hidden_per_layer_initial: 6,
            num_output_neurons: 2,
            ..NetworkConfig::default()
        };
        if !legacy {
            config.deployment.add_mode(ExecutionMode::Distributed);
            config.deployment.add_mode(ExecutionMode::Sharded);
            config.deployment.normalize();
        }
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            config.clone(),
            sim::NeuronModel::Aarnn,
            sim::Learning::Aarnn,
        );
        (config, runner.export_network_json().expect("checkpoint"))
    }

    fn write(dir: &std::path::Path, name: &str, text: &str) -> String {
        let path = dir.join(name);
        std::fs::write(&path, text).expect("write");
        path.to_string_lossy().into_owned()
    }

    /// The everything outside `net`, as raw text: the bytes a splice keeps.
    fn outside_net(text: &str) -> Vec<(String, String)> {
        let members: std::collections::BTreeMap<String, Box<serde_json::value::RawValue>> =
            serde_json::from_str(text).expect("object");
        members
            .into_iter()
            .filter(|(key, _)| key != "net")
            .map(|(key, value)| (key, value.get().to_owned()))
            .collect()
    }

    /// PR-7: the startup loader reads a checkpoint by its metadata pass only
    /// (the worker decodes it once, in full); the text it holds is the
    /// file's, byte for byte, and its configuration the one a full decode
    /// gives.
    #[test]
    fn a_startup_checkpoint_is_read_by_its_metadata_and_kept_byte_for_byte() {
        let dir = temp_dir("metadata");
        let (_, text) = checkpoint(false);
        let path = write(&dir, "net.json", &text);
        let (cfg, snapshot) = load_network_config_or_snapshot(&path).expect("loaded");
        let snapshot = snapshot.expect("a checkpoint");
        assert_eq!(snapshot.json, text);
        let full = crate::runner::decode_snapshot_with_profile_backfill(&text).expect("decodes");
        let mut expected = full.net.clone();
        expected.deployment.normalize();
        assert_eq!(cfg, expected);
        assert_eq!(
            snapshot.metadata.expect("metadata kept").net,
            full.net,
            "the metadata pass gives the full decode's configuration"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A checkpoint is never read as a fresh configuration: one whose state
    /// does not decode is still a checkpoint (the worker refuses it), and
    /// one whose configuration does not decode is an error. On main, both
    /// fell back to `NetworkConfig`'s defaults: a fresh network.
    #[test]
    fn a_broken_startup_checkpoint_is_never_a_fresh_network() {
        let dir = temp_dir("broken");
        let (config, text) = checkpoint(false);
        let mut value: serde_json::Value = serde_json::from_str(&text).expect("checkpoint");
        value["w_in"]["data"][0] = serde_json::json!("not a weight");
        let state_broken = serde_json::to_string(&value).expect("json");
        let path = write(&dir, "state.json", &state_broken);
        let (cfg, snapshot) = load_network_config_or_snapshot(&path).expect("still a checkpoint");
        assert_eq!(snapshot.expect("held as a checkpoint").json, state_broken);
        assert_eq!(
            cfg.num_hidden_per_layer_initial,
            config.num_hidden_per_layer_initial
        );
        assert_ne!(cfg, NetworkConfig::default());

        value["net"] = serde_json::json!({ "num_sensory_neurons": "three" });
        let path = write(&dir, "net.json", &serde_json::to_string(&value).unwrap());
        let error = load_network_config_or_snapshot(&path).expect_err("never a configuration");
        assert!(format!("{error:#}").contains("never read as a fresh network configuration"));

        // A bare configuration is read as one, as before.
        let bare = serde_json::to_string(&config).expect("config");
        let path = write(&dir, "bare.json", &bare);
        let (cfg, snapshot) = load_network_config_or_snapshot(&path).expect("config");
        assert!(snapshot.is_none());
        assert_eq!(
            cfg.num_hidden_per_layer_initial,
            config.num_hidden_per_layer_initial
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A legacy import's deployment is migrated and the file rewritten
    /// once, with only its `net` member changed (main re-encoded the whole
    /// checkpoint: every `0` became `0.0`).
    #[test]
    fn a_legacy_startup_checkpoint_is_migrated_by_a_splice() {
        let dir = temp_dir("legacy");
        let (_, text) = checkpoint(true);
        let path = write(&dir, "legacy.json", &text);
        let (cfg, snapshot) = load_network_config_or_snapshot(&path).expect("loaded");
        assert!(cfg.deployment.has_mode(ExecutionMode::Distributed));
        assert!(cfg.deployment.has_mode(ExecutionMode::Sharded));
        let snapshot = snapshot.expect("checkpoint");
        let written = std::fs::read_to_string(&path).expect("rewritten");
        assert_eq!(written, snapshot.json);
        assert_ne!(written, text);
        assert_eq!(outside_net(&written), outside_net(&text));
        assert_eq!(
            snapshot.metadata.expect("metadata").net.deployment,
            cfg.deployment
        );
        let (again, _) = load_network_config_or_snapshot(&path).expect("loaded again");
        assert_eq!(again, cfg);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written, "once");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn context(args: Cli) -> StartupBuildContext {
        StartupBuildContext {
            fallback_cfg: NetworkConfig::default(),
            fallback_config_json: None,
            fallback_snapshot_json: None,
            default_model: args.neuron_model.to_str().to_owned(),
            default_learning: args.learning.to_str().to_owned(),
            args,
            environment_io_contract: None,
            environment_io_contract_network_ids: None,
            depth_env_pin: None,
            hold_policy: crate::distributed::StartupHoldPolicy {
                distribute: Some(true),
                nodes_preload: true,
                large_bytes: usize::MAX,
            },
        }
    }

    /// One spec network built alone: the checkpoint read once (the I/O
    /// contract naming the same file is not read again), its text kept, the
    /// CLI overrides in the registered configuration, and a share of the
    /// startup budget held until the payload is prepared.
    #[test]
    fn a_spec_network_is_built_from_one_read_of_its_checkpoint() {
        let dir = temp_dir("spec");
        let (config, text) = checkpoint(false);
        let path = write(&dir, "fly.json", &text);
        let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
        let context = context(args);
        let spec: OrchestratorNetworkSpec = serde_json::from_value(serde_json::json!({
            "network_id": "fly",
            "network_path": path,
            "config_path": path,
            "neuron_model": "aarnn",
            "learning_rule": "aarnn",
            "desired_aarnn_depth": 2,
        }))
        .expect("spec");
        let budget = crate::distributed::StartupPrepareBudget::new(100);
        let (network, permit) = build_orchestrator_startup_network(
            &context,
            &StartupNetworkJob::Spec {
                network_id: "fly".to_owned(),
                spec: Box::new(spec),
                contract: None,
            },
            &budget,
        )
        .expect("built");
        assert!(
            permit.is_some(),
            "the budget share lasts until it is prepared"
        );
        assert_eq!(network.network_id, "fly");
        assert_eq!(network.desired_aarnn_depth, 2);
        assert_eq!(network.num_layers, (config.num_hidden_layers + 1) as u32);
        let snapshot = network.snapshot.expect("checkpoint");
        assert_eq!(snapshot.json, text, "aligned as it was: not rewritten");
        assert!(snapshot.metadata.is_some(), "its metadata pass is reused");
        let registered: NetworkConfig =
            serde_json::from_str(&network.config_json).expect("registered");
        assert!(registered.deployment.has_mode(ExecutionMode::Sharded));
        assert!(!network.preload_only);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154, item 1: startup networks are built in parallel, so
    /// two specs naming one legacy file (two networks restored from one
    /// checkpoint, a shared configuration) migrate it at the same time.
    /// The migration of a file is serialised and done once: every reader
    /// gets the migrated checkpoint, the file is a whole one (never a
    /// truncated temporary file renamed into place), only its `net` member
    /// changed, and no temporary file is left.
    #[test]
    fn specs_sharing_a_legacy_file_migrate_it_once() {
        let dir = temp_dir("shared-legacy");
        let (_, text) = checkpoint(true);
        let path = write(&dir, "shared.json", &text);
        let start = std::sync::Arc::new(std::sync::Barrier::new(6));
        let readers = (0..6)
            .map(|_| {
                let path = path.clone();
                let start = std::sync::Arc::clone(&start);
                std::thread::spawn(move || {
                    start.wait();
                    load_network_config_or_snapshot(&path).expect("loaded")
                })
            })
            .collect::<Vec<_>>();
        let loaded = readers
            .into_iter()
            .map(|reader| reader.join().expect("reader"))
            .collect::<Vec<_>>();
        let written = std::fs::read_to_string(&path).expect("file");
        assert!(crate::runner::decode_snapshot_with_profile_backfill(&written).is_ok());
        assert_eq!(outside_net(&written), outside_net(&text));
        for (cfg, snapshot) in loaded {
            assert!(cfg.deployment.has_mode(ExecutionMode::Distributed));
            assert_eq!(snapshot.expect("checkpoint").json, written);
        }
        let leftovers = std::fs::read_dir(&dir)
            .expect("dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name != "shared.json")
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "temporary files left: {leftovers:?}");
        assert_eq!(
            legacy_migrations_written(&path),
            1,
            "six readers, one migration written"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154, item 3: what is wrong with a spec alone (an unknown
    /// neuron model or learning rule, an I/O contract of its own that does
    /// not parse) stops the start when it is planned, as it always did; a
    /// contract that is not there yet is read when the network is built,
    /// where its failure is tried again.
    #[test]
    fn spec_errors_stop_the_start_and_missing_files_are_tried_again() {
        let dir = temp_dir("spec-errors");
        let (_, text) = checkpoint(false);
        let network = write(&dir, "net.json", &text);
        let contract = write(&dir, "contract.json", "{\"num_sensory_neurons\": 3}");
        let unreadable = write(&dir, "bad-contract.json", "{ not json");
        let missing = dir.join("later.json").to_string_lossy().into_owned();
        let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
        let spec = |config_path: &str, model: &str, learning: &str| {
            serde_json::from_value::<OrchestratorNetworkSpec>(serde_json::json!({
                "network_id": "fly",
                "network_path": network,
                "config_path": config_path,
                "neuron_model": model,
                "learning_rule": learning,
            }))
            .expect("spec")
        };
        let good = spec(&contract, "aarnn", "aarnn");
        check_startup_spec_settings(&args, "fly", &good).expect("a good spec");
        let planned = planned_startup_io_contract("fly", &good).expect("a good contract");
        assert_eq!(planned.expect("read when planned").num_sensory_neurons, 3);
        for bad in [
            spec(&contract, "hodgkin", "aarnn"),
            spec(&contract, "aarnn", "backprop"),
        ] {
            assert!(check_startup_spec_settings(&args, "fly", &bad).is_err());
        }
        assert!(planned_startup_io_contract("fly", &spec(&unreadable, "aarnn", "aarnn")).is_err());
        assert!(
            planned_startup_io_contracts(
                &[
                    ("fly".to_owned(), good.clone()),
                    ("bad".to_owned(), spec(&unreadable, "aarnn", "aarnn")),
                ],
                std::time::Duration::from_secs(30),
                planned_startup_io_contract,
            )
            .is_err(),
            "a contract that does not parse stops the start"
        );
        assert!(
            planned_startup_io_contract("fly", &spec(&missing, "aarnn", "aarnn"))
                .expect("not there yet: not a spec error")
                .is_none()
        );

        let context = context(args);
        let budget = crate::distributed::StartupPrepareBudget::new(100);
        let failure = build_orchestrator_startup_network(
            &context,
            &StartupNetworkJob::Spec {
                network_id: "fly".to_owned(),
                spec: Box::new(spec(&missing, "aarnn", "aarnn")),
                contract: None,
            },
            &budget,
        )
        .expect_err("its contract is not there yet");
        assert_eq!(failure.retry, StartupRetry::Backoff, "{}", failure.reason);
        assert_eq!(failure.kind, StartupFailureKind::FilesMissing);
        let gone = dir.join("gone.json").to_string_lossy().into_owned();
        let failure = build_orchestrator_startup_network(
            &context,
            &StartupNetworkJob::Spec {
                network_id: "fly".to_owned(),
                spec: Box::new(
                    serde_json::from_value(serde_json::json!({
                        "network_id": "fly",
                        "network_path": gone,
                    }))
                    .expect("spec"),
                ),
                contract: None,
            },
            &budget,
        )
        .expect_err("its file is not there yet");
        assert_eq!(failure.retry, StartupRetry::Backoff, "{}", failure.reason);
        assert!(failure.reason.contains("gone.json"), "{}", failure.reason);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154 (second round), A: a network file that was read but
    /// does not build (here, a checkpoint whose configuration does not
    /// decode) is built again only once its files change, never on every
    /// tick; one whose contract does not parse when it is built likewise.
    #[test]
    fn a_spec_network_whose_files_do_not_build_waits_for_a_change() {
        let dir = temp_dir("no-build");
        let broken = write(
            &dir,
            "broken.json",
            "{\"net\": {\"num_hidden_layers\": \"two\"}}",
        );
        let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
        let context = context(args);
        let budget = crate::distributed::StartupPrepareBudget::new(100);
        let job = |value: serde_json::Value| StartupNetworkJob::Spec {
            network_id: "fly".to_owned(),
            spec: Box::new(serde_json::from_value(value).expect("spec")),
            contract: None,
        };
        let failure = build_orchestrator_startup_network(
            &context,
            &job(serde_json::json!({"network_id": "fly", "network_path": broken})),
            &budget,
        )
        .expect_err("it does not decode");
        assert_eq!(
            failure.kind,
            StartupFailureKind::Decode,
            "{}",
            failure.reason
        );
        let StartupRetry::OnChange(seen) = &failure.retry else {
            panic!("an unchanged file is not built again: {:?}", failure.retry);
        };
        assert_eq!(seen.current(), *seen, "unchanged: nothing to build again");
        std::fs::write(&broken, "{}").expect("changed");
        assert_ne!(seen.current(), *seen, "built again once it changes");

        let (_, text) = checkpoint(false);
        let network = write(&dir, "net.json", &text);
        let contract = dir.join("contract.json").to_string_lossy().into_owned();
        // Not there when planned (read when the network is built), and
        // then not a contract.
        std::fs::write(&contract, "{ not json").expect("contract");
        let failure = build_orchestrator_startup_network(
            &context,
            &job(serde_json::json!({
                "network_id": "fly",
                "network_path": network,
                "config_path": contract,
            })),
            &budget,
        )
        .expect_err("its contract does not parse");
        assert_eq!(
            failure.kind,
            StartupFailureKind::Contract,
            "{}",
            failure.reason
        );
        assert!(matches!(failure.retry, StartupRetry::OnChange(_)));
        assert_eq!(budget.used_mb(), 0, "its share was given back");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154 (third round), 2: a plan-time I/O contract is used
    /// while its file is unchanged; a build after the file changed (a
    /// retry) reads it again.
    #[test]
    fn a_changed_plan_time_contract_is_read_again() {
        let dir = temp_dir("planned-changed");
        let (config, text) = checkpoint(false);
        let network = write(&dir, "net.json", &text);
        let contract = write(
            &dir,
            "contract.json",
            &serde_json::to_string(&config).expect("config"),
        );
        let spec: OrchestratorNetworkSpec = serde_json::from_value(serde_json::json!({
            "network_id": "fly",
            "network_path": network,
            "config_path": contract,
        }))
        .expect("spec");
        let planned = planned_startup_io_contracts(
            &[("fly".to_owned(), spec.clone())],
            std::time::Duration::from_secs(30),
            planned_startup_io_contract,
        )
        .expect("planned")
        .remove("fly")
        .flatten()
        .expect("read when planned");
        let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
        let context = context(args);
        let budget = crate::distributed::StartupPrepareBudget::new(100);
        let job = StartupNetworkJob::Spec {
            network_id: "fly".to_owned(),
            spec: Box::new(spec),
            contract: Some(planned),
        };
        drop(
            build_orchestrator_startup_network(&context, &job, &budget)
                .expect("built with the planned contract"),
        );
        // Coarse kernel timestamps: the change lands in a later tick.
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::fs::write(&contract, "{ not json").expect("changed");
        let failure = build_orchestrator_startup_network(&context, &job, &budget)
            .expect_err("read again, it no longer parses");
        assert_eq!(
            failure.kind,
            StartupFailureKind::Contract,
            "{}",
            failure.reason
        );
        assert!(matches!(failure.retry, StartupRetry::OnChange(_)));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154 (third round), pre-existing: an owner backup catalog
    /// that exists but cannot be read is built again with backoff, one that
    /// does not decode once it changes (the catalog is one of the build's
    /// input files); neither restores from the configured file in place of
    /// the latest backup. No catalog keeps the pre-D7 path.
    #[test]
    fn an_unusable_owner_backup_catalog_is_a_startup_failure() {
        let root = temp_dir("catalog");
        let config = crate::central_backup::OwnerBackupConfig::with_root(root.clone());
        assert_eq!(
            owner_backup_restore_path(Some(&config), "net").expect("no catalog"),
            None
        );
        assert_eq!(
            owner_backup_restore_path(None, "net").expect("no store"),
            None
        );
        let catalog = crate::central_backup::catalog_path(&root, "net");
        std::fs::create_dir_all(catalog.parent().expect("network dir")).expect("network dir");
        std::fs::write(&catalog, "{ not json").expect("catalog");
        let undecodable =
            owner_backup_restore_path(Some(&config), "net").expect_err("does not decode");
        assert_eq!(undecodable.kind, StartupFailureKind::Decode);
        assert!(!undecodable.backoff, "built again once it changes");
        std::fs::remove_file(&catalog).expect("catalog");
        std::fs::create_dir(&catalog).expect("not a file");
        let unreadable =
            owner_backup_restore_path(Some(&config), "net").expect_err("cannot be read");
        assert_eq!(unreadable.kind, StartupFailureKind::Io);
        assert!(unreadable.backoff, "built again with backoff");
        let _ = std::fs::remove_dir_all(root);
    }

    /// Review of #154 (third round), 4: a legacy file whose migration cannot
    /// be written (a read-only, full or forbidden filesystem) is built again
    /// with backoff, not once the file changes (no change to it fixes
    /// that), and the file is left as it was.
    #[cfg(unix)]
    #[test]
    fn a_migration_that_cannot_be_written_is_built_again_with_backoff() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("legacy-read-only");
        let (_, text) = checkpoint(true);
        let path = write(&dir, "legacy.json", &text);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("read-only");
        let writable = std::fs::File::create(dir.join("probe")).is_ok();
        let failure = (!writable).then(|| {
            let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
            let context = context(args);
            let budget = crate::distributed::StartupPrepareBudget::new(100);
            build_orchestrator_startup_network(
                &context,
                &StartupNetworkJob::Spec {
                    network_id: "fly".to_owned(),
                    spec: Box::new(
                        serde_json::from_value(serde_json::json!({
                            "network_id": "fly",
                            "network_path": path,
                        }))
                        .expect("spec"),
                    ),
                    contract: None,
                },
                &budget,
            )
            .expect_err("its migration cannot be written")
        });
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .expect("writable again");
        // As root the directory is writable anyway: nothing to check.
        if let Some(failure) = failure {
            assert_eq!(
                failure.kind,
                StartupFailureKind::Migration,
                "{}",
                failure.reason
            );
            assert_eq!(failure.retry, StartupRetry::Backoff, "{}", failure.reason);
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                text,
                "left as it was"
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154 (second round), C: the specs' I/O contracts are read
    /// off the main thread, all at once, within a bounded wait. One that
    /// does not answer (a hung NFS mount) is read when its network is
    /// built: the start goes on without waiting for it.
    #[test]
    fn a_hung_spec_contract_never_holds_up_the_start() {
        let (_, text) = checkpoint(false);
        let dir = temp_dir("hung");
        let network = write(&dir, "net.json", &text);
        let contract = write(&dir, "contract.json", "{\"num_sensory_neurons\": 3}");
        let spec = |network_id: &str| {
            serde_json::from_value::<OrchestratorNetworkSpec>(serde_json::json!({
                "network_id": network_id,
                "network_path": network,
                "config_path": contract,
            }))
            .expect("spec")
        };
        let (release, hung) = std::sync::mpsc::channel::<()>();
        let hung = std::sync::Arc::new(std::sync::Mutex::new(hung));
        let started = std::time::Instant::now();
        let contracts = planned_startup_io_contracts(
            &[
                ("nao_0".to_owned(), spec("nao_0")),
                ("hung".to_owned(), spec("hung")),
            ],
            std::time::Duration::from_millis(300),
            move |network_id, spec| {
                if network_id == "hung" {
                    // A read stuck in the kernel until the test ends.
                    let _ = hung
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .recv();
                }
                planned_startup_io_contract(network_id, spec)
            },
        )
        .expect("the start goes on");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "bounded: {:?}",
            started.elapsed()
        );
        assert_eq!(
            contracts["nao_0"]
                .as_ref()
                .expect("read when planned")
                .config
                .num_sensory_neurons,
            3
        );
        assert!(contracts["hung"].is_none(), "read when it is built");
        drop(release);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Review of #154 (second round), B: a build that yielded its resize
    /// to another network's takes the larger share before it reads its
    /// file again, so its resize then needs no more.
    #[test]
    fn a_build_after_a_yield_takes_its_larger_share_first() {
        let dir = temp_dir("after-yield");
        let (_, text) = checkpoint(false);
        let path = write(&dir, "fly.json", &text);
        let args = Cli::try_parse_from(["aarnn_rust", "--orchestrator"]).expect("args");
        let context = context(args);
        let budget = crate::distributed::StartupPrepareBudget::new(1000);
        let built = build_startup_network_once(
            &context,
            StartupNetworkJob::Spec {
                network_id: "fly".to_owned(),
                spec: Box::new(
                    serde_json::from_value(serde_json::json!({
                        "network_id": "fly",
                        "network_path": path,
                    }))
                    .expect("spec"),
                ),
                contract: None,
            },
            &budget,
            300 << 20,
        );
        let Ok((_, permit)) = built else {
            panic!("built");
        };
        assert_eq!(
            budget.used_mb(),
            300,
            "the share wanted, taken before the read"
        );
        drop(permit);
        assert_eq!(budget.used_mb(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod startup_snapshot_io_tests {
    use super::{
        align_startup_snapshot_io, apply_startup_io_contract, stable_snapshot_seed,
        startup_environment_contract_applies_to_network,
    };
    use crate::config::{LIFParams, NetworkConfig, STDPParams};
    use crate::runner::{Runner, decode_snapshot_with_profile_backfill};
    use crate::sim;
    use std::collections::HashSet;

    fn zero_width_snapshot() -> String {
        let config = NetworkConfig {
            num_sensory_neurons: 0,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 8,
            num_output_neurons: 2,
            growth_enabled: false,
            use_morphology: false,
            ..NetworkConfig::default()
        };
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            config,
            sim::NeuronModel::Lif,
            sim::Learning::Stdp,
        );
        runner.rng.seed(0xA0D1_0C0F_2026);
        runner.export_network_json().expect("export test snapshot")
    }

    fn zero_output_snapshot() -> String {
        let config = NetworkConfig {
            num_sensory_neurons: 32,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 8,
            num_output_neurons: 0,
            growth_enabled: false,
            use_morphology: false,
            ..NetworkConfig::default()
        };
        let mut runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            config,
            sim::NeuronModel::Lif,
            sim::Learning::Stdp,
        );
        runner.rng.seed(0xA0D1_0C0F_2026);
        runner
            .export_network_json()
            .expect("export zero-output snapshot")
    }

    #[test]
    fn startup_snapshot_dimensions_and_runtime_state_match_io_contract() {
        let source = zero_width_snapshot();
        let target = NetworkConfig {
            num_sensory_neurons: 4,
            num_output_neurons: 3,
            ..NetworkConfig::default()
        };

        let first =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .expect("align first copy");
        let second =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .expect("align second copy");
        assert_eq!(first, second, "resized snapshots must be reproducible");

        let snapshot = decode_snapshot_with_profile_backfill(&first).expect("decode aligned data");
        assert_eq!(snapshot.net.num_sensory_neurons, 4);
        assert_eq!(snapshot.net.num_output_neurons, 3);
        assert_eq!((snapshot.w_in.rows, snapshot.w_in.cols), (8, 4));
        assert_eq!((snapshot.w_out.rows, snapshot.w_out.cols), (3, 8));
        let input_presence = snapshot.p_in.expect("input presence matrix is retained");
        assert_eq!((input_presence.rows, input_presence.cols), (8, 4));

        let runtime = snapshot.runtime_state.expect("runtime state is retained");
        assert_eq!(runtime.x_pre_in.len(), 4);
        assert_eq!(runtime.pred_s.len(), 4);
        assert!(runtime.spk_hist_s.iter().all(|frame| frame.len() == 4));
        assert_eq!(runtime.v_o.len(), 3);
    }

    #[test]
    fn orchestrator_startup_contract_restores_missing_output_width_deterministically() {
        let source = zero_output_snapshot();
        let source_snapshot = decode_snapshot_with_profile_backfill(&source)
            .expect("decode zero-output source snapshot");
        assert_eq!(source_snapshot.net.num_sensory_neurons, 32);
        assert_eq!(source_snapshot.net.num_output_neurons, 0);

        let contract = NetworkConfig {
            num_sensory_neurons: 32,
            num_output_neurons: 16,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 8,
            growth_enabled: false,
            use_morphology: false,
            ..NetworkConfig::default()
        };
        let mut first_config = source_snapshot.net.clone();
        let mut second_config = source_snapshot.net.clone();
        let startup = |json: String| crate::distributed::StartupSnapshot {
            json,
            metadata: None,
        };
        // A resize decodes the checkpoint in full: the caller is told first
        // (it grows its share of the startup memory budget).
        let mut full_decodes = 0;
        let first = apply_startup_io_contract(
            &mut first_config,
            Some(startup(source.clone())),
            Some(&contract),
            "lif",
            "stdp",
            "v2",
            &mut |_, _| {
                full_decodes += 1;
                true
            },
        )
        .expect("apply first startup contract")
        .expect("aligned snapshot")
        .json;
        let second = apply_startup_io_contract(
            &mut second_config,
            Some(startup(source)),
            Some(&contract),
            "lif",
            "stdp",
            "v2",
            &mut |_, _| {
                full_decodes += 1;
                true
            },
        )
        .expect("apply second startup contract")
        .expect("aligned snapshot")
        .json;
        assert_eq!(full_decodes, 2);

        assert_eq!(first, second, "snapshot alignment must be reproducible");
        assert_eq!(first_config.num_sensory_neurons, 32);
        assert_eq!(first_config.num_output_neurons, 16);
        let aligned =
            decode_snapshot_with_profile_backfill(&first).expect("decode aligned startup snapshot");
        assert_eq!(aligned.net.num_sensory_neurons, 32);
        assert_eq!(aligned.net.num_output_neurons, 16);
        assert_eq!((aligned.w_out.rows, aligned.w_out.cols), (16, 8));
        assert_eq!(
            aligned
                .runtime_state
                .expect("aligned runtime state")
                .v_o
                .len(),
            16
        );
    }

    #[test]
    fn environment_startup_io_contract_can_be_scoped_to_simulated_networks() {
        let scoped = HashSet::from([
            "neuralmimicry-shared-snn".to_owned(),
            "tenant-aarnn".to_owned(),
        ]);
        assert!(startup_environment_contract_applies_to_network(
            "neuralmimicry-shared-snn",
            Some(&scoped)
        ));
        assert!(!startup_environment_contract_applies_to_network(
            "unrelated-customer-network",
            Some(&scoped)
        ));
        assert!(startup_environment_contract_applies_to_network(
            "unrelated-customer-network",
            None
        ));
    }

    #[test]
    fn aligned_positive_snapshot_is_returned_without_rewriting() {
        let source_runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig {
                num_sensory_neurons: 2,
                num_hidden_layers: 1,
                num_hidden_per_layer_initial: 8,
                num_output_neurons: 2,
                growth_enabled: false,
                use_morphology: false,
                ..NetworkConfig::default()
            },
            sim::NeuronModel::Lif,
            sim::Learning::Stdp,
        );
        let source = source_runner
            .export_network_json()
            .expect("export snapshot");
        let target = decode_snapshot_with_profile_backfill(&source)
            .expect("decode source")
            .net;

        let aligned =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .expect("preserve matching snapshot");

        assert_eq!(aligned, source);
    }

    #[test]
    fn startup_io_metadata_only_preserves_every_other_raw_payload() {
        type Fields = std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>;
        let mut raw: Fields = serde_json::from_str(&zero_output_snapshot()).unwrap();
        raw.insert(
            "unknown_future_state".into(),
            serde_json::value::RawValue::from_string(
                r#"{"precise":1.2345678901234567890123456789,"id":18446744073709551615}"#.into(),
            )
            .unwrap(),
        );
        let source = serde_json::to_string(&raw).unwrap();
        let mut target = decode_snapshot_with_profile_backfill(&source).unwrap().net;
        target.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::ZebraFish;
        let aligned = align_startup_snapshot_io(
            &source,
            &target,
            sim::NeuronModel::Aarnn,
            sim::Learning::Aarnn,
        )
        .unwrap();
        let mut result: Fields = serde_json::from_str(&aligned).unwrap();
        let original_net: Fields = serde_json::from_str(raw.remove("net").unwrap().get()).unwrap();
        let result_net: Fields = serde_json::from_str(result.remove("net").unwrap().get()).unwrap();
        for (key, value) in &raw {
            assert_eq!(
                result[key].get(),
                value.get(),
                "changed snapshot field {key}"
            );
        }
        assert_eq!(raw.len(), result.len());
        for (key, value) in &original_net {
            if !["spike_io", "sensory_target_layer", "output_source_layer"].contains(&key.as_str())
            {
                assert_eq!(
                    result_net[key].get(),
                    value.get(),
                    "changed biological config {key}"
                );
            }
        }
        assert_eq!(
            serde_json::from_str::<crate::spike_io::profiles::SpikeIoConfig>(
                result_net["spike_io"].get()
            )
            .unwrap(),
            target.spike_io
        );
        assert_eq!(
            align_startup_snapshot_io(
                &aligned,
                &target,
                sim::NeuronModel::Aarnn,
                sim::Learning::Aarnn
            )
            .unwrap(),
            aligned
        );
    }

    #[test]
    fn legacy_snapshot_without_rng_seed_gets_a_stable_alignment_seed() {
        let mut legacy: serde_json::Value =
            serde_json::from_str(&zero_width_snapshot()).expect("parse test snapshot");
        legacy["rng_seed"] = serde_json::Value::Null;
        let source = serde_json::to_string(&legacy).expect("serialise legacy snapshot");
        let target = NetworkConfig {
            num_sensory_neurons: 4,
            num_output_neurons: 2,
            num_hidden_layers: 1,
            num_hidden_per_layer_initial: 8,
            growth_enabled: false,
            use_morphology: false,
            ..NetworkConfig::default()
        };

        let first =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .expect("align first legacy copy");
        let second =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .expect("align second legacy copy");

        assert_eq!(first, second);
        let aligned = decode_snapshot_with_profile_backfill(&first).expect("decode aligned data");
        assert_eq!(aligned.rng_seed, Some(stable_snapshot_seed(&source)));
    }

    #[test]
    fn metadata_only_legacy_alignment_also_materializes_the_existing_stable_seed() {
        let mut source: serde_json::Value = serde_json::from_str(&zero_output_snapshot()).unwrap();
        source["rng_seed"] = serde_json::Value::Null;
        let source = serde_json::to_string(&source).unwrap();
        let mut target = decode_snapshot_with_profile_backfill(&source).unwrap().net;
        target.spike_io.profile = crate::spike_io::profiles::NetworkIoProfileSelector::ZebraFish;
        let aligned =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .unwrap();
        let decoded = decode_snapshot_with_profile_backfill(&aligned).unwrap();
        assert_eq!(decoded.rng_seed, Some(stable_snapshot_seed(&source)));
        assert_eq!(
            aligned,
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .unwrap()
        );
    }

    #[test]
    fn single_layer_default_routing_preserves_snapshot_state_without_reimport() {
        type Fields = std::collections::BTreeMap<String, Box<serde_json::value::RawValue>>;
        let runner = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig {
                num_sensory_neurons: 2,
                num_hidden_layers: 1,
                num_hidden_per_layer_initial: 8,
                num_output_neurons: 2,
                clumping_design: crate::config::ClumpingDesign::None,
                growth_enabled: false,
                use_morphology: false,
                ..NetworkConfig::default()
            },
            sim::NeuronModel::Lif,
            sim::Learning::Stdp,
        );
        assert_eq!(runner.net.num_hidden_layers, 1);
        assert_eq!(runner.get_io_layers(), (0, 0));
        let mut source: serde_json::Value =
            serde_json::from_str(&runner.export_network_json().unwrap()).unwrap();
        source["net"]["sensory_target_layer"] = serde_json::json!(0);
        source["net"]["output_source_layer"] = serde_json::json!(0);
        source["unknown_future_state"] = serde_json::json!({"retain": "opaque state"});
        let source = serde_json::to_string(&source).unwrap();
        let mut target = decode_snapshot_with_profile_backfill(&source).unwrap().net;
        target.sensory_target_layer = None;
        target.output_source_layer = None;
        let aligned =
            align_startup_snapshot_io(&source, &target, sim::NeuronModel::Lif, sim::Learning::Stdp)
                .unwrap();
        let mut before: Fields = serde_json::from_str(&source).unwrap();
        let mut after: Fields = serde_json::from_str(&aligned).unwrap();
        let before_net: Fields = serde_json::from_str(before.remove("net").unwrap().get()).unwrap();
        let after_net: Fields = serde_json::from_str(after.remove("net").unwrap().get()).unwrap();
        assert_eq!(before.len(), after.len());
        for (key, value) in before {
            assert_eq!(value.get(), after[&key].get(), "changed state {key}");
        }
        for (key, value) in before_net {
            if !["sensory_target_layer", "output_source_layer"].contains(&key.as_str()) {
                assert_eq!(value.get(), after_net[&key].get(), "changed config {key}");
            }
        }
        assert_eq!(after_net["sensory_target_layer"].get(), "null");
        assert_eq!(after_net["output_source_layer"].get(), "null");
    }
}

/// Upper bound on how long a distributed process waits, after a shutdown
/// signal, for its simulation supervisor to finish. 15 s stays inside the
/// native unit's TimeoutStopSec (20 s) and the Kubernetes default grace (30 s).
/// With NM_NODE_SNAPSHOT_ON_EXIT_DIR the final-snapshot task exits the process
/// itself once it has written, so the bound is longer and the supervisor is not
/// waited for. NM_SHUTDOWN_GRACE_MS overrides either default.
fn distributed_exit_grace(snapshot_on_exit: bool) -> std::time::Duration {
    let default_ms = if snapshot_on_exit { 600_000 } else { 15_000 };
    let ms = std::env::var("NM_SHUTDOWN_GRACE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default_ms);
    std::time::Duration::from_millis(ms)
}

/// Block until a shutdown signal arrives, then until the simulation supervisor
/// reports it has stopped or the exit grace elapses.
async fn wait_for_distributed_exit() {
    while crate::obs::shutdown_signal_name().is_none() {
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let snapshot_on_exit =
        std::env::var_os("NM_NODE_SNAPSHOT_ON_EXIT_DIR").is_some_and(|dir| !dir.is_empty());
    let grace = distributed_exit_grace(snapshot_on_exit);
    let started = std::time::Instant::now();
    while started.elapsed() < grace
        && (snapshot_on_exit || !crate::obs::simulation_supervisor_stopped())
    {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    nm_log!(
        "[shutdown] distributed_exit supervisor_stopped={} after_ms={}",
        crate::obs::simulation_supervisor_stopped(),
        started.elapsed().as_millis()
    );
}

/// Write each network hosted by this node to `<dir>/<network_id>.json`
/// (atomically, through a temporary file). Returns the number written.
async fn write_node_snapshots_on_exit(
    node: &crate::distributed::DistributedNode,
    dir: &std::path::Path,
) -> usize {
    if let Err(error) = std::fs::create_dir_all(dir) {
        nm_err!(
            "[shutdown] final_snapshot_dir={} error={error}",
            dir.display()
        );
        return 0;
    }
    let networks: Vec<(String, std::sync::Arc<tokio::sync::RwLock<_>>)> = {
        let state = node.state.read().await;
        state
            .networks
            .iter()
            .map(|(id, network)| (id.clone(), network.clone()))
            .collect()
    };
    let mut written = 0;
    for (id, network) in networks {
        let safe: String = id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let path = dir.join(format!("{safe}.json"));
        // Serialised from the runner straight into the file (temporary
        // file, fsync, rename), off the async workers: neither a copy of
        // the state nor its text is held.
        let target = path.clone();
        let exported = tokio::task::spawn_blocking(move || {
            network
                .blocking_read()
                .runner
                .export_network_to_path(&target, crate::runner::SnapshotJsonStyle::Pretty)
                .map_err(|error| format!("{error:#}"))
        })
        .await
        .map_err(|error| error.to_string())
        .and_then(|exported| exported);
        match exported {
            Ok(_) => {
                written += 1;
                nm_log!(
                    "[shutdown] final_snapshot network={id} path={}",
                    path.display()
                );
            }
            Err(error) => nm_err!("[shutdown] final_snapshot network={id} error={error}"),
        }
    }
    written
}

#[allow(dead_code)]
async fn run_distributed(args: Cli) -> anyhow::Result<()> {
    let _node = start_distributed(&args).await?;
    // Keep running
    loop {
        tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
    }
}
